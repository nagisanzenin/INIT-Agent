//! Reference reassembly of a streamed reply from its SSE events, per wire family. The DeepSeek one
//! follows body/provider.md §3.8.1's decoder rules; the Anthropic and OpenAI ones cover what the
//! stub renderers emit. Used by the self-tests (and available to scenario tests).

use super::dialect::{Dialect, ReasoningOut};
use super::sse::SseEvent;
use super::wire::Family;
use serde_json::Value;
use std::collections::BTreeMap;

/// One reassembled tool call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ACall {
    pub id: String,
    pub name: String,
    pub args: String,
}

/// A reassembled reply.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Assembled {
    pub id: Option<String>,
    pub model: Option<String>,
    pub reasoning: String,
    pub text: String,
    pub calls: Vec<ACall>,
    /// `end_turn` | `tool_use` | `max_tokens` | `refusal` | `stream:<kind>` (a retryable stream error).
    pub stop: String,
    /// The provider's own finish value (DeepSeek `finish_reason`, Anthropic `stop_reason`, OpenAI status).
    pub finish_raw: String,
    pub usage: Option<Value>,
    /// Anthropic signature / OpenAI `encrypted_content`.
    pub signature: Option<String>,
    /// Gemini `thoughtSignature`s in stream order; Interactions `thought_signature` deltas (PV-18).
    pub signatures: Vec<String>,
    /// OpenRouter `reasoning_details` entries in stream order (PV-18).
    pub details: Vec<Value>,
    /// What a client replays verbatim, in stream order (PV-18): Responses output items, Gemini parts,
    /// Interactions steps.
    pub items: Vec<Value>,
}

/// Reassemble `events` of `family`.
pub fn assemble(family: Family, events: &[SseEvent]) -> Result<Assembled, String> {
    match family {
        Family::Chat => deepseek(events),
        Family::Messages => anthropic(events),
        Family::Responses => openai(events),
    }
}

fn parse(ev: &SseEvent) -> Result<Value, String> {
    serde_json::from_str(&ev.data).map_err(|e| format!("bad event JSON: {e}"))
}

#[derive(Default)]
struct Partial {
    id: String,
    name: String,
    args: String,
}

/// DeepSeek Chat Completions.
pub fn deepseek(events: &[SseEvent]) -> Result<Assembled, String> {
    let mut a = Assembled::default();
    let mut calls: BTreeMap<u64, Partial> = BTreeMap::new();
    let mut finish: Option<String> = None;
    let mut done = false;
    for ev in events {
        if done {
            return Err("event after [DONE]".into());
        }
        if ev.data == "[DONE]" {
            done = true;
            continue;
        }
        let c = parse(ev)?;
        if a.id.is_none() {
            a.id = c.get("id").and_then(Value::as_str).map(String::from);
            a.model = c.get("model").and_then(Value::as_str).map(String::from);
        }
        let choices = c
            .get("choices")
            .and_then(Value::as_array)
            .ok_or("chunk without choices")?;
        if choices.len() > 1 {
            return Err("more than one choice".into());
        }
        if let Some(ch) = choices.first() {
            let delta = ch.get("delta").cloned().unwrap_or(Value::Null);
            if let Some(r) = delta.get("reasoning_content").and_then(Value::as_str) {
                a.reasoning.push_str(r);
            }
            if let Some(t) = delta.get("content").and_then(Value::as_str) {
                a.text.push_str(t);
            }
            for tc in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let idx = tc
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or("tool call delta without index")?;
                let p = calls.entry(idx).or_default();
                if let Some(id) = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if p.id.is_empty() {
                        p.id = id.into();
                    } else if p.id != id {
                        return Err(format!("call {idx}: id changed"));
                    }
                }
                let f = tc.get("function");
                if let Some(n) = f
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if p.name.is_empty() {
                        p.name = n.into();
                    } else if p.name != n {
                        return Err(format!("call {idx}: name changed"));
                    }
                }
                if let Some(x) = f.and_then(|f| f.get("arguments")).and_then(Value::as_str) {
                    p.args.push_str(x);
                }
            }
            if let Some(fr) = ch.get("finish_reason").and_then(Value::as_str) {
                finish = Some(fr.into());
            }
        }
        if let Some(u) = c.get("usage").filter(|u| !u.is_null()) {
            a.usage = Some(u.clone());
        }
    }
    if !done {
        return Err("stream ended without [DONE]".into());
    }
    let finish = finish.ok_or("no finish_reason")?;
    for (idx, p) in calls {
        if p.id.is_empty() || p.name.is_empty() {
            return Err(format!("call {idx} without id or name"));
        }
        a.calls.push(ACall {
            id: p.id,
            name: p.name,
            args: p.args,
        });
    }
    a.stop = match finish.as_str() {
        "tool_calls" if a.calls.is_empty() => return Err("tool_calls without calls".into()),
        "tool_calls" => "tool_use".into(),
        "stop" if a.calls.is_empty() => "end_turn".into(),
        "stop" => "tool_use".into(),
        "length" => "max_tokens".into(),
        "content_filter" => "refusal".into(),
        "insufficient_system_resource" => "stream:overloaded".into(),
        "aborted" => "stream:server".into(),
        other => return Err(format!("unknown finish_reason {other}")),
    };
    a.finish_raw = finish;
    Ok(a)
}

/// Anthropic Messages.
pub fn anthropic(events: &[SseEvent]) -> Result<Assembled, String> {
    let mut a = Assembled::default();
    let mut blocks: BTreeMap<u64, (String, Partial)> = BTreeMap::new();
    let mut stopped = false;
    for ev in events {
        let v = parse(ev)?;
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        if ty != ev.event {
            return Err(format!("event name {} differs from type {ty}", ev.event));
        }
        match ty {
            "message_start" => {
                let m = v.get("message").ok_or("message_start without message")?;
                a.id = m.get("id").and_then(Value::as_str).map(String::from);
                a.model = m.get("model").and_then(Value::as_str).map(String::from);
                a.usage = m.get("usage").cloned();
            }
            "content_block_start" => {
                let idx = v
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or("block without index")?;
                let b = v
                    .get("content_block")
                    .ok_or("block start without content_block")?;
                let kind = b
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let p = Partial {
                    id: b.get("id").and_then(Value::as_str).unwrap_or("").into(),
                    name: b.get("name").and_then(Value::as_str).unwrap_or("").into(),
                    args: String::new(),
                };
                blocks.insert(idx, (kind, p));
            }
            "content_block_delta" => {
                let idx = v
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or("delta without index")?;
                let (_, p) = blocks.get_mut(&idx).ok_or("delta for an unknown block")?;
                let d = v.get("delta").ok_or("delta missing")?;
                match d.get("type").and_then(Value::as_str) {
                    Some("text_delta") => a
                        .text
                        .push_str(d.get("text").and_then(Value::as_str).unwrap_or("")),
                    Some("thinking_delta") => a
                        .reasoning
                        .push_str(d.get("thinking").and_then(Value::as_str).unwrap_or("")),
                    Some("signature_delta") => {
                        a.signature = d.get("signature").and_then(Value::as_str).map(String::from)
                    }
                    Some("input_json_delta") => p
                        .args
                        .push_str(d.get("partial_json").and_then(Value::as_str).unwrap_or("")),
                    other => return Err(format!("unknown delta {other:?}")),
                }
            }
            "content_block_stop" | "ping" => {}
            "message_delta" => {
                a.finish_raw = v
                    .pointer("/delta/stop_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into();
                if let (Some(Value::Object(u)), Some(Value::Object(m))) =
                    (v.get("usage"), a.usage.as_mut())
                {
                    for (k, x) in u {
                        m.insert(k.clone(), x.clone());
                    }
                }
            }
            "message_stop" => stopped = true,
            "error" => {
                let t = v
                    .pointer("/error/type")
                    .and_then(Value::as_str)
                    .unwrap_or("error");
                a.stop = format!("stream:{t}");
                return Ok(a);
            }
            other => return Err(format!("unknown event {other}")),
        }
    }
    if !stopped {
        return Err("stream ended without message_stop".into());
    }
    for (_, (kind, p)) in blocks {
        if kind == "tool_use" {
            a.calls.push(ACall {
                id: p.id,
                name: p.name,
                args: p.args,
            });
        }
    }
    a.stop = a.finish_raw.clone();
    Ok(a)
}

/// OpenAI Responses.
pub fn openai(events: &[SseEvent]) -> Result<Assembled, String> {
    let mut a = Assembled::default();
    let mut calls: BTreeMap<String, (u64, Partial)> = BTreeMap::new();
    let mut refusal = false;
    let mut terminal = false;
    for (seq, ev) in events.iter().enumerate() {
        if terminal {
            return Err("event after the terminal event".into());
        }
        let v = parse(ev)?;
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        if ty != ev.event {
            return Err(format!("event name {} differs from type {ty}", ev.event));
        }
        if v.get("sequence_number").and_then(Value::as_u64) != Some(seq as u64) {
            return Err(format!("sequence_number gap at {ty}"));
        }
        match ty {
            "response.created" => {
                a.id = v
                    .pointer("/response/id")
                    .and_then(Value::as_str)
                    .map(String::from);
                a.model = v
                    .pointer("/response/model")
                    .and_then(Value::as_str)
                    .map(String::from);
            }
            "response.output_item.added" => {
                let item = v.get("item").ok_or("item missing")?;
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let oi = v.get("output_index").and_then(Value::as_u64).unwrap_or(0);
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let p = Partial {
                        id: item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into(),
                        args: String::new(),
                    };
                    calls.insert(id, (oi, p));
                }
            }
            "response.output_item.done" => {
                let item = v.get("item").ok_or("item missing")?;
                a.items.push(item.clone());
                if item.get("type").and_then(Value::as_str) == Some("reasoning") {
                    a.signature = item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .map(String::from);
                    for s in item
                        .get("summary")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        a.reasoning
                            .push_str(s.get("text").and_then(Value::as_str).unwrap_or(""));
                    }
                }
            }
            "response.output_text.delta" => a
                .text
                .push_str(v.get("delta").and_then(Value::as_str).unwrap_or("")),
            "response.refusal.delta" => {
                refusal = true;
                a.text
                    .push_str(v.get("delta").and_then(Value::as_str).unwrap_or(""));
            }
            "response.function_call_arguments.delta" => {
                let id = v.get("item_id").and_then(Value::as_str).unwrap_or("");
                let (_, p) = calls.get_mut(id).ok_or("arguments for an unknown item")?;
                p.args
                    .push_str(v.get("delta").and_then(Value::as_str).unwrap_or(""));
            }
            "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.done"
            | "response.refusal.done"
            | "response.function_call_arguments.done" => {}
            "response.completed" | "response.incomplete" | "response.failed" => {
                terminal = true;
                a.finish_raw = v
                    .pointer("/response/status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into();
                a.usage = v.pointer("/response/usage").cloned();
                a.stop = match ty {
                    "response.failed" => {
                        format!(
                            "stream:{}",
                            v.pointer("/response/error/code")
                                .and_then(Value::as_str)
                                .unwrap_or("error")
                        )
                    }
                    "response.incomplete" => "max_tokens".into(),
                    _ if refusal => "refusal".into(),
                    _ if !calls.is_empty() => "tool_use".into(),
                    _ => "end_turn".into(),
                };
            }
            other => return Err(format!("unknown event {other}")),
        }
    }
    if !terminal {
        return Err("stream ended without a terminal event".into());
    }
    let mut cs: Vec<(u64, Partial)> = calls.into_values().collect();
    cs.sort_by_key(|(oi, _)| *oi);
    a.calls = cs
        .into_iter()
        .map(|(_, p)| ACall {
            id: p.id,
            name: p.name,
            args: p.args,
        })
        .collect();
    Ok(a)
}

/// A Chat Completions stream of dialect `d` (PV-18): the reasoning where the dialect carries it, OpenAI's
/// separate usage chunk (`choices: []`) and `"usage": null`, OpenRouter's `reasoning_details` and comments,
/// inline `<think>` tags, ids that may be absent, and a mid-stream `error` chunk (→ `stream:<code>`).
pub fn chat_dialect(d: &Dialect, events: &[SseEvent]) -> Result<Assembled, String> {
    let mut a = Assembled::default();
    let mut calls: BTreeMap<u64, Partial> = BTreeMap::new();
    let mut finish: Option<String> = None;
    let mut done = false;
    for ev in events {
        if done {
            return Err("event after [DONE]".into());
        }
        if ev.data == "[DONE]" {
            done = true;
            continue;
        }
        let c = parse(ev)?;
        if a.id.is_none() {
            a.id = c.get("id").and_then(Value::as_str).map(String::from);
            a.model = c.get("model").and_then(Value::as_str).map(String::from);
        }
        if let Some(e) = c.get("error").filter(|e| !e.is_null()) {
            let code = match e.get("code") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "error".into(),
            };
            a.stop = format!("stream:{code}");
            return Ok(a);
        }
        let choices = c
            .get("choices")
            .and_then(Value::as_array)
            .ok_or("chunk without choices")?;
        if choices.len() > 1 {
            return Err("more than one choice".into());
        }
        if let Some(ch) = choices.first() {
            let delta = ch.get("delta").cloned().unwrap_or(Value::Null);
            let field = match d.reasoning {
                ReasoningOut::Field(f) => Some(f),
                ReasoningOut::MiniMax => Some("reasoning_content"),
                ReasoningOut::Details => Some("reasoning"),
                _ => None,
            };
            if let Some(r) = field.and_then(|f| delta.get(f)).and_then(Value::as_str) {
                a.reasoning.push_str(r);
            }
            if let Some(ds) = delta.get("reasoning_details").and_then(Value::as_array) {
                a.details.extend(ds.iter().cloned());
            }
            match delta.get("content") {
                Some(Value::String(t)) => a.text.push_str(t),
                // Mistral's chunk list: thinking chunks hold text chunks; text chunks hold text.
                Some(Value::Array(chunks)) => {
                    for c in chunks {
                        match c.get("type").and_then(Value::as_str) {
                            Some("thinking") => {
                                for t in c
                                    .get("thinking")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                {
                                    a.reasoning.push_str(
                                        t.get("text").and_then(Value::as_str).unwrap_or(""),
                                    );
                                }
                            }
                            Some("text") => a
                                .text
                                .push_str(c.get("text").and_then(Value::as_str).unwrap_or("")),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            for (k, tc) in delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(k as u64);
                let p = calls.entry(idx).or_default();
                if let Some(id) = tc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if p.id.is_empty() {
                        p.id = id.into();
                    } else if p.id != id {
                        return Err(format!("call {idx}: id changed"));
                    }
                }
                let f = tc.get("function");
                if let Some(n) = f
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    p.name = n.into();
                }
                if let Some(x) = f.and_then(|f| f.get("arguments")).and_then(Value::as_str) {
                    p.args.push_str(x);
                }
            }
            if let Some(fr) = ch.get("finish_reason").and_then(Value::as_str) {
                finish = Some(fr.into());
            }
        }
        if let Some(u) = c.get("usage").filter(|u| !u.is_null()) {
            a.usage = Some(u.clone());
        }
    }
    if !done {
        return Err("stream ended without [DONE]".into());
    }
    if matches!(d.reasoning, ReasoningOut::ThinkTags | ReasoningOut::MiniMax)
        && let Some(rest) = a.text.strip_prefix("<think>")
        && let Some((think, after)) = rest.split_once("</think>")
    {
        a.reasoning = think.to_string();
        a.text = after.to_string();
    }
    let finish = finish.ok_or("no finish_reason")?;
    for (idx, p) in calls {
        if p.name.is_empty() {
            return Err(format!("call {idx} without a name"));
        }
        a.calls.push(ACall {
            id: p.id,
            name: p.name,
            args: p.args,
        });
    }
    a.stop = match finish.as_str() {
        "tool_calls" if a.calls.is_empty() => return Err("tool_calls without calls".into()),
        "tool_calls" => "tool_use".into(),
        "stop" if a.calls.is_empty() => "end_turn".into(),
        "stop" => "tool_use".into(),
        "length" => "max_tokens".into(),
        "content_filter" => "refusal".into(),
        other => return Err(format!("unknown finish_reason {other}")),
    };
    a.finish_raw = finish;
    Ok(a)
}

/// Gemini generateContent (SSE data chunks): text and thought parts, complete `functionCall` parts (args
/// are objects, rendered here with sorted keys), `thoughtSignature`s, the last `finishReason`, and the last
/// `usageMetadata` (snapshots: the last one wins). A chunk with an `error` object → `stream:<status>`.
pub fn gemini(events: &[SseEvent]) -> Result<Assembled, String> {
    let mut a = Assembled::default();
    let mut finish: Option<String> = None;
    for ev in events {
        let c = parse(ev)?;
        if let Some(e) = c.get("error") {
            let st = e.get("status").and_then(Value::as_str).unwrap_or("error");
            a.stop = format!("stream:{st}");
            return Ok(a);
        }
        if a.id.is_none() {
            a.id = c
                .get("responseId")
                .and_then(Value::as_str)
                .map(String::from);
            a.model = c
                .get("modelVersion")
                .and_then(Value::as_str)
                .map(String::from);
        }
        if let Some(u) = c.get("usageMetadata") {
            a.usage = Some(u.clone());
        }
        let Some(cand) = c.get("candidates").and_then(|x| x.get(0)) else {
            continue;
        };
        for p in cand
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            a.items.push(p.clone());
            if let Some(s) = p.get("thoughtSignature").and_then(Value::as_str) {
                a.signatures.push(s.into());
            }
            if let Some(fc) = p.get("functionCall") {
                a.calls.push(ACall {
                    id: fc.get("id").and_then(Value::as_str).unwrap_or("").into(),
                    name: fc.get("name").and_then(Value::as_str).unwrap_or("").into(),
                    args: fc
                        .get("args")
                        .map(crate::mockllm::canon::to_string)
                        .unwrap_or_else(|| "{}".into()),
                });
            } else if let Some(t) = p.get("text").and_then(Value::as_str) {
                if p.get("thought") == Some(&Value::Bool(true)) {
                    a.reasoning.push_str(t);
                } else {
                    a.text.push_str(t);
                }
            }
        }
        if let Some(f) = cand.get("finishReason").and_then(Value::as_str) {
            finish = Some(f.into());
        }
    }
    let finish = finish.ok_or("stream ended without finishReason")?;
    a.stop = match finish.as_str() {
        "STOP" if a.calls.is_empty() => "end_turn".into(),
        "STOP" => "tool_use".into(),
        "MAX_TOKENS" => "max_tokens".into(),
        "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" => "refusal".into(),
        // D-facts W-A-08 / W-A-43.
        "CONTINUATION" => "max_tokens".into(),
        "MISSING_THOUGHT_SIGNATURE" => "stream:reasoning_replay".into(),
        "MALFORMED_FUNCTION_CALL" => "stream:malformed_function_call".into(),
        other => return Err(format!("unknown finishReason {other}")),
    };
    a.signature = a.signatures.first().cloned();
    a.finish_raw = finish;
    Ok(a)
}

/// Gemini Interactions: `step.start` / `step.delta` / `step.stop` per step index (thought, model_output,
/// function_call), then `interaction.completed` with the status and usage; an `error` event → `stream:<code>`.
pub fn interactions(events: &[SseEvent]) -> Result<Assembled, String> {
    let mut a = Assembled::default();
    let mut steps: BTreeMap<u64, (String, Partial)> = BTreeMap::new();
    let mut open: Option<u64> = None;
    // Per open step: its text and its last signature, for `items`.
    let mut step_text = String::new();
    let mut step_sig: Option<String> = None;
    let mut status: Option<String> = None;
    let mut done = false;
    for ev in events {
        if done {
            return Err("event after done".into());
        }
        if ev.data == "[DONE]" {
            if status.is_none() {
                return Err("done before interaction.completed".into());
            }
            done = true;
            continue;
        }
        if status.is_some() {
            return Err("event after interaction.completed".into());
        }
        let v = parse(ev)?;
        let ty = v.get("event_type").and_then(Value::as_str).unwrap_or("");
        if !ev.event.is_empty() && ev.event != ty {
            return Err(format!(
                "event name {} differs from event_type {ty}",
                ev.event
            ));
        }
        match ty {
            "interaction.created" => {
                a.id = v
                    .pointer("/interaction/id")
                    .and_then(Value::as_str)
                    .map(String::from);
                a.model = v
                    .pointer("/interaction/model")
                    .and_then(Value::as_str)
                    .map(String::from);
            }
            "interaction.status_update" => {}
            "step.start" => {
                let idx = v
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or("step without index")?;
                let step = v.get("step").ok_or("step.start without step")?;
                let kind = step
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let p = Partial {
                    id: step.get("id").and_then(Value::as_str).unwrap_or("").into(),
                    name: step
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    args: String::new(),
                };
                if steps.insert(idx, (kind, p)).is_some() {
                    return Err(format!("step {idx} started twice"));
                }
                open = Some(idx);
            }
            "step.delta" => {
                let idx = v
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or("delta without index")?;
                if open != Some(idx) {
                    return Err(format!("delta for step {idx}, which is not open"));
                }
                let (_, p) = steps.get_mut(&idx).ok_or("delta for an unknown step")?;
                let d = v.get("delta").ok_or("delta missing")?;
                match d.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = d.get("text").and_then(Value::as_str).unwrap_or("");
                        a.text.push_str(t);
                        step_text.push_str(t);
                    }
                    Some("thought_summary") => a.reasoning.push_str(
                        d.pointer("/content/text")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ),
                    Some("thought_signature") => {
                        let sig = d.get("signature").and_then(Value::as_str).unwrap_or("");
                        a.signatures.push(sig.into());
                        step_sig = Some(sig.into());
                    }
                    // The API reference's spelling, and the function-calling guide's (D-facts W-A-15).
                    Some("arguments_delta") => p
                        .args
                        .push_str(d.get("arguments").and_then(Value::as_str).unwrap_or("")),
                    Some("arguments") => p.args.push_str(
                        d.get("partial_arguments")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    ),
                    other => return Err(format!("unknown delta {other:?}")),
                }
            }
            "step.stop" => {
                let idx = v
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or("stop without index")?;
                if open.take() != Some(idx) {
                    return Err(format!("step {idx} stopped while not open"));
                }
                let (kind, p) = &steps[&idx];
                let text = std::mem::take(&mut step_text);
                let sig = step_sig.take();
                a.items.push(match kind.as_str() {
                    "thought" => serde_json::json!({"signature": sig, "type": "thought"}),
                    "model_output" => {
                        serde_json::json!({"content": [{"text": text, "type": "text"}], "type": "model_output"})
                    }
                    "function_call" => {
                        let args: Value = serde_json::from_str(&p.args).unwrap_or(Value::Null);
                        serde_json::json!({"arguments": args, "id": p.id, "name": p.name, "type": "function_call"})
                    }
                    other => serde_json::json!({"type": other}),
                });
            }
            "interaction.completed" => {
                if open.is_some() {
                    return Err("interaction completed inside a step".into());
                }
                a.usage = v.pointer("/interaction/usage").cloned();
                status = v
                    .pointer("/interaction/status")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or(Some(String::new()));
            }
            "error" => {
                let code = match v.pointer("/error/code") {
                    Some(Value::String(s)) => s.clone(),
                    Some(x) => x.to_string(),
                    None => "error".into(),
                };
                a.stop = format!("stream:{code}");
                return Ok(a);
            }
            other => return Err(format!("unknown event {other}")),
        }
    }
    let status = status.ok_or("stream ended without interaction.completed")?;
    if !done {
        return Err("stream ended without done".into());
    }
    for (_, (kind, p)) in steps {
        if kind == "function_call" {
            a.calls.push(ACall {
                id: p.id,
                name: p.name,
                args: p.args,
            });
        }
    }
    a.stop = match status.as_str() {
        "incomplete" => "max_tokens".into(),
        "requires_action" if !a.calls.is_empty() => "tool_use".into(),
        "completed" if a.calls.is_empty() => "end_turn".into(),
        other => return Err(format!("unexpected status {other:?}")),
    };
    a.signature = a.signatures.first().cloned();
    a.finish_raw = status;
    Ok(a)
}
