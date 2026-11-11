//! Rendering a reply into each provider's real streaming wire format (provider.md §3.12 rules).
//!
//! Deterministic: no clocks (`created` is 0), no randomness. Ids derive from `n`, the number of
//! assistant messages already in the request, so they are unique within a conversation and the same
//! request always yields the same bytes.

use super::canon;
use super::dialect::{Dialect, ReasoningOut, UsagePlacement, UsageShape};
use super::script::{Fault, Reply, Stop, UsageSpec};
use super::wire::{Family, Gemini};
use serde_json::{Value, json};

/// Reasoning text the DeepSeek renderer emits when a turn has no `think` and the request did not
/// disable thinking: real DeepSeek always reasons in thinking mode, and `--strict deepseek` rejects
/// a later request whose assistant messages lack `reasoning_content`. `"think": ""` opts out.
pub const DEFAULT_REASONING: &str = "Mock reasoning.";

/// One piece of a streamed response body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// One complete SSE event (`data: …\n\n` or `event: …\ndata: …\n\n`), sent as one HTTP chunk.
    Event(Vec<u8>),
    /// Go silent for this many milliseconds.
    Stall(u64),
    /// Close the connection without the terminating chunk.
    Cut,
}

/// Final usage numbers of a reply (provider-neutral; mapped per wire format).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// All prompt tokens, cached or not (DeepSeek `prompt_tokens`).
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// All completion tokens, reasoning included.
    pub output: u64,
    pub reasoning: u64,
}

/// Everything rendering needs besides the reply.
#[derive(Clone, Debug)]
pub struct RenderCx<'a> {
    pub family: Family,
    pub model: &'a str,
    /// Responder or purpose label, used in the response id `mock-<label>-<n>`.
    pub label: &'a str,
    /// Assistant messages already in the request.
    pub n: usize,
    pub chunk: usize,
    pub thinking_disabled: bool,
}

/// The reasoning text actually rendered.
pub fn effective_think(cx: &RenderCx, reply: &Reply) -> String {
    match &reply.think {
        Some(t) => t.clone(),
        None if cx.family == Family::Chat && !cx.thinking_disabled => DEFAULT_REASONING.to_string(),
        None => String::new(),
    }
}

fn ceil4(n: usize) -> u64 {
    n.div_ceil(4) as u64
}

/// Canonical (sorted-key) arguments string of a call input.
pub fn call_arguments(input: &Value) -> String {
    canon::to_string(input)
}

/// Fill in omitted usage fields: input = body bytes / 4, cache_read = `simulated` or 0,
/// output = ⌈rendered output bytes / 4⌉, reasoning = ⌈reasoning bytes / 4⌉.
pub fn compute_usage(
    spec: &UsageSpec,
    body_len: usize,
    simulated: Option<u64>,
    think: &str,
    reply: &Reply,
) -> Usage {
    let input = spec.input.unwrap_or((body_len / 4) as u64);
    let cache_read = spec.cache_read.or(simulated).unwrap_or(0).min(input);
    let out_bytes = think.len()
        + reply.text.len()
        + reply
            .calls
            .iter()
            .map(|c| c.name.len() + call_arguments(&c.input).len())
            .sum::<usize>();
    Usage {
        input,
        cache_read,
        cache_write: spec.cache_write.unwrap_or(0),
        output: spec.output.unwrap_or(ceil4(out_bytes)),
        reasoning: spec.reasoning.unwrap_or(ceil4(think.len())),
    }
}

/// Cut `s` into pieces of at most `n` characters.
pub fn split_chars(s: &str, n: usize) -> Vec<&str> {
    let n = n.max(1);
    let mut out = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (i, _) in s.char_indices() {
        if count == n {
            out.push(&s[start..i]);
            start = i;
            count = 0;
        }
        count += 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Cut `s` into pieces of at most `n` bytes, never inside a character (a piece holds at least one
/// character even when that character is longer than `n`).
pub fn split_bytes(s: &str, n: usize) -> Vec<&str> {
    let n = n.max(1);
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let mut j = (i + n).min(s.len());
        while !s.is_char_boundary(j) {
            j -= 1;
        }
        if j == i {
            j = i + 1;
            while !s.is_char_boundary(j) {
                j += 1;
            }
        }
        out.push(&s[i..j]);
        i = j;
    }
    out
}

fn data_event(v: &Value) -> Vec<u8> {
    format!("data: {}\n\n", canon::to_string(v)).into_bytes()
}

fn named_event(name: &str, v: &Value) -> Vec<u8> {
    format!("event: {name}\ndata: {}\n\n", canon::to_string(v)).into_bytes()
}

/// Render `reply` as the full event list of a successful stream.
pub fn render(cx: &RenderCx, reply: &Reply, usage: &Usage) -> Vec<Vec<u8>> {
    match cx.family {
        Family::Chat => render_chat(cx, reply, usage, None),
        Family::Messages => render_messages(cx, reply, usage),
        Family::Responses => render_responses(cx, reply, usage),
    }
}

/// The number of terminal events at the end of a successful stream (never cut or errored into).
pub fn tail_len(family: Family) -> usize {
    match family {
        Family::Chat => 2,      // the finish chunk with usage, then [DONE]
        Family::Messages => 2,  // message_delta, message_stop
        Family::Responses => 1, // response.completed / response.incomplete
    }
}

/// The reply a stream fault without its own `reply` streams before it strikes.
pub fn filler_reply() -> Reply {
    Reply::text("This is mock filler output for a stream fault; it is cut, stalled or errored.")
}

/// Turn a stream fault into parts. `events` is the full successful event list.
pub fn apply_stream_fault(cx: &RenderCx, events: Vec<Vec<u8>>, fault: &Fault) -> Vec<Part> {
    fault_parts(events, tail_len(cx.family), fault, |error, k| {
        stream_error_events(cx, error, k)
    })
}

/// [`apply_stream_fault`] for a [`Wire`]: the dialect's terminal events and its mid-stream error.
pub fn apply_stream_fault_wire(
    cx: &RenderCx,
    w: &Wire,
    events: Vec<Vec<u8>>,
    fault: &Fault,
) -> Vec<Part> {
    match (w.gemini, cx.family, w.dialect) {
        // The chunk with finishReason and the final usage.
        (Some(Gemini::Generate), ..) => fault_parts(events, 1, fault, |error, _| {
            vec![data_event(
                &json!({"error": {"code": 503, "message": format!("mock stream error: {error}"), "status": "UNAVAILABLE"}}),
            )]
        }),
        // interaction.completed, then done.
        (Some(Gemini::Interactions), ..) => fault_parts(events, 2, fault, |error, _| {
            vec![named_event(
                "error",
                &json!({"error": {"code": error, "message": format!("mock stream error: {error}")}, "event_type": "error"}),
            )]
        }),
        (None, Family::Chat, Some(d)) => {
            let tail = 2 + usize::from(usage_chunk(d, w));
            fault_parts(events, tail, fault, |error, _| {
                dialect_stream_error(cx, d, error)
            })
        }
        _ => apply_stream_fault(cx, events, fault),
    }
}

fn fault_parts(
    events: Vec<Vec<u8>>,
    tail: usize,
    fault: &Fault,
    error_events: impl FnOnce(&str, usize) -> Vec<Vec<u8>>,
) -> Vec<Part> {
    let body_events = events.len().saturating_sub(tail);
    match fault {
        Fault::Cut { after_events } => {
            let k = (*after_events).min(events.len().saturating_sub(1));
            let mut parts: Vec<Part> = events.into_iter().take(k).map(Part::Event).collect();
            parts.push(Part::Cut);
            parts
        }
        Fault::Stall { after_events, ms } => {
            let k = (*after_events).min(events.len());
            let mut parts = Vec::with_capacity(events.len() + 1);
            for (i, e) in events.into_iter().enumerate() {
                if i == k {
                    parts.push(Part::Stall(*ms));
                }
                parts.push(Part::Event(e));
            }
            if k == parts.len() {
                parts.push(Part::Stall(*ms));
            }
            parts
        }
        Fault::StreamError {
            after_events,
            error,
        } => {
            let k = (*after_events).min(body_events);
            let mut parts: Vec<Part> = events.into_iter().take(k).map(Part::Event).collect();
            for e in error_events(error, k) {
                parts.push(Part::Event(e));
            }
            parts
        }
        Fault::Http { .. } | Fault::Budget => events.into_iter().map(Part::Event).collect(),
    }
}

fn stream_error_events(cx: &RenderCx, error: &str, seq: usize) -> Vec<Vec<u8>> {
    match cx.family {
        Family::Chat => {
            let r = render_chat(
                cx,
                &Reply::text(""),
                &Usage::default(),
                Some("insufficient_system_resource"),
            );
            // The finish chunk (without usage) and [DONE].
            r[r.len() - 2..].to_vec()
        }
        Family::Messages => vec![named_event(
            "error",
            &json!({"error": {"message": format!("mock stream error: {error}"), "type": error}, "type": "error"}),
        )],
        Family::Responses => vec![named_event(
            "response.failed",
            &json!({
                "response": {
                    "error": {"code": error, "message": format!("mock stream error: {error}")},
                    "id": format!("resp_mock{}", cx.n), "model": cx.model, "object": "response",
                    "output": [], "status": "failed"
                },
                "sequence_number": seq, "type": "response.failed"
            }),
        )],
    }
}

// ---------------------------------------------------------------- DeepSeek Chat Completions

fn chat_finish(stop: Stop) -> &'static str {
    match stop {
        Stop::EndTurn => "stop",
        Stop::ToolUse => "tool_calls",
        Stop::MaxTokens => "length",
        Stop::Refusal => "content_filter",
    }
}

/// DeepSeek usage object (prompt_tokens = hit + miss; usage only on the last chunk).
pub fn chat_usage(u: &Usage) -> Value {
    json!({
        "completion_tokens": u.output,
        "completion_tokens_details": {"reasoning_tokens": u.reasoning},
        "prompt_cache_hit_tokens": u.cache_read,
        "prompt_cache_miss_tokens": u.input.saturating_sub(u.cache_read),
        "prompt_tokens": u.input,
        "prompt_tokens_details": {"cached_tokens": u.cache_read},
        "total_tokens": u.input + u.output
    })
}

fn render_chat(
    cx: &RenderCx,
    reply: &Reply,
    usage: &Usage,
    finish_override: Option<&str>,
) -> Vec<Vec<u8>> {
    let id = format!("mock-{}-{}", cx.label, cx.n);
    let chunk = |delta: Value, finish: Value, usage: Option<Value>| {
        let mut o = json!({
            "choices": [{"delta": delta, "finish_reason": finish, "index": 0, "logprobs": null}],
            "created": 0,
            "id": id,
            "model": cx.model,
            "object": "chat.completion.chunk",
            "system_fingerprint": "fp_mock"
        });
        if let Some(u) = usage {
            o["usage"] = u;
        }
        data_event(&o)
    };
    let think = effective_think(cx, reply);
    let mut ev = Vec::new();
    if think.is_empty() {
        ev.push(chunk(
            json!({"content": "", "role": "assistant"}),
            Value::Null,
            None,
        ));
    } else {
        ev.push(chunk(
            json!({"content": null, "reasoning_content": "", "role": "assistant"}),
            Value::Null,
            None,
        ));
        for p in split_chars(&think, cx.chunk) {
            ev.push(chunk(
                json!({"content": null, "reasoning_content": p}),
                Value::Null,
                None,
            ));
        }
    }
    for p in split_chars(&reply.text, cx.chunk) {
        ev.push(chunk(
            json!({"content": p, "reasoning_content": null}),
            Value::Null,
            None,
        ));
    }
    for (i, c) in reply.calls.iter().enumerate() {
        let call_id = format!("call_{i:02}_mock{}", cx.n);
        ev.push(chunk(
            json!({"tool_calls": [{"function": {"arguments": "", "name": c.name}, "id": call_id, "index": i, "type": "function"}]}),
            Value::Null,
            None,
        ));
        let args = call_arguments(&c.input);
        for frag in split_bytes(&args, cx.chunk) {
            ev.push(chunk(
                json!({"tool_calls": [{"function": {"arguments": frag}, "index": i}]}),
                Value::Null,
                None,
            ));
        }
    }
    match finish_override {
        Some(f) => ev.push(chunk(
            json!({"content": "", "reasoning_content": null}),
            json!(f),
            None,
        )),
        None => ev.push(chunk(
            json!({"content": "", "reasoning_content": null}),
            json!(chat_finish(reply.stop)),
            Some(chat_usage(usage)),
        )),
    }
    ev.push(b"data: [DONE]\n\n".to_vec());
    ev
}

// ---------------------------------------------------------------- Anthropic Messages (stub)

fn render_messages(cx: &RenderCx, reply: &Reply, u: &Usage) -> Vec<Vec<u8>> {
    render_messages_with(cx, reply, u, None)
}

fn render_messages_with(
    cx: &RenderCx,
    reply: &Reply,
    u: &Usage,
    bound: Option<&Bound>,
) -> Vec<Vec<u8>> {
    let mut ev = Vec::new();
    let uncached = u.input.saturating_sub(u.cache_read + u.cache_write);
    let mut start = json!({"message": {
        "content": [], "id": format!("msg_mock{}", cx.n), "model": cx.model, "role": "assistant",
        "stop_reason": null, "stop_sequence": null, "type": "message",
        "usage": {"cache_creation_input_tokens": u.cache_write, "cache_read_input_tokens": u.cache_read,
                  "input_tokens": uncached, "output_tokens": 1}
    }, "type": "message_start"});
    if let Some(b) = bound.filter(|b| !b.transformations.is_empty()) {
        start["message"]["input_transformations"] = Value::Array(b.transformations.clone());
    }
    ev.push(named_event("message_start", &start));
    ev.push(named_event("ping", &json!({"type": "ping"})));
    let mut idx = 0usize;
    if reply.think.is_some() {
        // Thinking block: empty text, signature mock-sig-<n> (provider.md §3.12).
        ev.push(named_event(
            "content_block_start",
            &json!({"content_block": {"signature": "", "thinking": "", "type": "thinking"}, "index": idx, "type": "content_block_start"}),
        ));
        ev.push(named_event(
            "content_block_delta",
            &json!({"delta": {"signature": bound.map_or_else(|| format!("mock-sig-{}", cx.n), |b| b.signature.clone()),
                              "type": "signature_delta"}, "index": idx, "type": "content_block_delta"}),
        ));
        ev.push(named_event(
            "content_block_stop",
            &json!({"index": idx, "type": "content_block_stop"}),
        ));
        idx += 1;
    }
    if !reply.text.is_empty() {
        ev.push(named_event(
            "content_block_start",
            &json!({"content_block": {"text": "", "type": "text"}, "index": idx, "type": "content_block_start"}),
        ));
        for p in split_chars(&reply.text, cx.chunk) {
            ev.push(named_event(
                "content_block_delta",
                &json!({"delta": {"text": p, "type": "text_delta"}, "index": idx, "type": "content_block_delta"}),
            ));
        }
        ev.push(named_event(
            "content_block_stop",
            &json!({"index": idx, "type": "content_block_stop"}),
        ));
        idx += 1;
    }
    // Under strict binding, a tool round opened with a thinking block marks its ids, so the mock can tell
    // from the next request alone that the block must come back (binding.rs).
    let suffix = match bound {
        Some(b) if reply.think.is_some() => b.tool_suffix,
        _ => "",
    };
    for (i, c) in reply.calls.iter().enumerate() {
        ev.push(named_event(
            "content_block_start",
            &json!({"content_block": {"id": format!("toolu_mock{}_{i}{suffix}", cx.n), "input": {}, "name": c.name, "type": "tool_use"},
                    "index": idx, "type": "content_block_start"}),
        ));
        for frag in split_bytes(&call_arguments(&c.input), cx.chunk) {
            ev.push(named_event(
                "content_block_delta",
                &json!({"delta": {"partial_json": frag, "type": "input_json_delta"}, "index": idx, "type": "content_block_delta"}),
            ));
        }
        ev.push(named_event(
            "content_block_stop",
            &json!({"index": idx, "type": "content_block_stop"}),
        ));
        idx += 1;
    }
    ev.push(named_event(
        "message_delta",
        &json!({"delta": {"stop_reason": reply.stop.as_str(), "stop_sequence": null}, "type": "message_delta",
                "usage": {"output_tokens": u.output}}),
    ));
    ev.push(named_event(
        "message_stop",
        &json!({"type": "message_stop"}),
    ));
    ev
}

// ---------------------------------------------------------------- OpenAI Responses (stub)

fn render_responses(cx: &RenderCx, reply: &Reply, u: &Usage) -> Vec<Vec<u8>> {
    let n = cx.n;
    let mut ev = Vec::new();
    let mut seq = 0usize;
    let mut push = |ev: &mut Vec<Vec<u8>>, name: &str, mut v: Value| {
        v["sequence_number"] = json!(seq);
        v["type"] = json!(name);
        seq += 1;
        ev.push(named_event(name, &v));
    };
    let resp = |status: &str, output: Vec<Value>| json!({"id": format!("resp_mock{n}"), "model": cx.model, "object": "response", "output": output, "status": status});
    push(
        &mut ev,
        "response.created",
        json!({"response": resp("in_progress", vec![])}),
    );
    let mut output: Vec<Value> = Vec::new();
    if let Some(think) = &reply.think {
        let oi = output.len();
        let id = format!("rs_mock{n}");
        let enc = format!("mock-enc-{n}");
        push(
            &mut ev,
            "response.output_item.added",
            json!({"item": {"encrypted_content": enc, "id": id, "summary": [], "type": "reasoning"}, "output_index": oi}),
        );
        let summary: Vec<Value> = if think.is_empty() {
            vec![]
        } else {
            vec![json!({"text": think, "type": "summary_text"})]
        };
        let item =
            json!({"encrypted_content": enc, "id": id, "summary": summary, "type": "reasoning"});
        push(
            &mut ev,
            "response.output_item.done",
            json!({"item": item, "output_index": oi}),
        );
        output.push(item);
    }
    if !reply.text.is_empty() {
        let oi = output.len();
        let id = format!("msg_mock{n}");
        let refusal = reply.stop == Stop::Refusal;
        let (part_ty, delta_ev, done_ev, key) = if refusal {
            (
                "refusal",
                "response.refusal.delta",
                "response.refusal.done",
                "refusal",
            )
        } else {
            (
                "output_text",
                "response.output_text.delta",
                "response.output_text.done",
                "text",
            )
        };
        push(
            &mut ev,
            "response.output_item.added",
            json!({"item": {"content": [], "id": id, "role": "assistant", "status": "in_progress", "type": "message"}, "output_index": oi}),
        );
        let mut empty_part = json!({"type": part_ty});
        empty_part[key] = json!("");
        if !refusal {
            empty_part["annotations"] = json!([]);
        }
        push(
            &mut ev,
            "response.content_part.added",
            json!({"content_index": 0, "item_id": id, "output_index": oi, "part": empty_part}),
        );
        for p in split_chars(&reply.text, cx.chunk) {
            push(
                &mut ev,
                delta_ev,
                json!({"content_index": 0, "delta": p, "item_id": id, "output_index": oi}),
            );
        }
        let mut done = json!({"content_index": 0, "item_id": id, "output_index": oi});
        done[key] = json!(reply.text);
        push(&mut ev, done_ev, done);
        let mut part = json!({"type": part_ty});
        part[key] = json!(reply.text);
        if !refusal {
            part["annotations"] = json!([]);
        }
        push(
            &mut ev,
            "response.content_part.done",
            json!({"content_index": 0, "item_id": id, "output_index": oi, "part": part}),
        );
        let item = json!({"content": [part], "id": id, "role": "assistant", "status": "completed", "type": "message"});
        push(
            &mut ev,
            "response.output_item.done",
            json!({"item": item, "output_index": oi}),
        );
        output.push(item);
    }
    for (i, c) in reply.calls.iter().enumerate() {
        let oi = output.len();
        let id = format!("fc_mock{n}_{i}");
        let call_id = format!("call_mock{n}_{i}");
        let args = call_arguments(&c.input);
        push(
            &mut ev,
            "response.output_item.added",
            json!({"item": {"arguments": "", "call_id": call_id, "id": id, "name": c.name, "status": "in_progress", "type": "function_call"},
                   "output_index": oi}),
        );
        for frag in split_bytes(&args, cx.chunk) {
            push(
                &mut ev,
                "response.function_call_arguments.delta",
                json!({"delta": frag, "item_id": id, "output_index": oi}),
            );
        }
        push(
            &mut ev,
            "response.function_call_arguments.done",
            json!({"arguments": args, "item_id": id, "output_index": oi}),
        );
        let item = json!({"arguments": args, "call_id": call_id, "id": id, "name": c.name, "status": "completed", "type": "function_call"});
        push(
            &mut ev,
            "response.output_item.done",
            json!({"item": item, "output_index": oi}),
        );
        output.push(item);
    }
    let usage = json!({
        "input_tokens": u.input,
        "input_tokens_details": {"cached_tokens": u.cache_read},
        "output_tokens": u.output,
        "output_tokens_details": {"reasoning_tokens": u.reasoning},
        "total_tokens": u.input + u.output
    });
    if reply.stop == Stop::MaxTokens {
        let mut r = resp("incomplete", output);
        r["incomplete_details"] = json!({"reason": "max_output_tokens"});
        r["usage"] = usage;
        push(&mut ev, "response.incomplete", json!({"response": r}));
    } else {
        let mut r = resp("completed", output);
        r["usage"] = usage;
        push(&mut ev, "response.completed", json!({"response": r}));
    }
    ev
}

// ---------------------------------------------------------------- PV-18: request-dependent rendering

/// Strict-binding data for one Messages reply (binding.rs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bound {
    /// The thinking block's signature, `mock-sig-<n>-<binding hash>`.
    pub signature: String,
    /// Appended to the tool_use ids of a reply that also carries a thinking block.
    pub tool_suffix: &'static str,
    /// `message_start.message.input_transformations` (blocks dropped under `drop_block`).
    pub transformations: Vec<Value>,
}

/// Request-dependent rendering beyond [`RenderCx`] (PV-18). `Wire::default()` renders exactly what
/// [`render`] renders, so every existing caller gets the same bytes.
#[derive(Clone, Debug, Default)]
pub struct Wire {
    /// A Chat Completions dialect (dialect.rs); None: the original DeepSeek renderer.
    pub dialect: Option<&'static Dialect>,
    /// The request set `stream_options.include_usage`.
    pub include_usage: bool,
    /// `--omit-call-ids`: tool calls without ids (CC dialects and Gemini; providers-v2 §3.3.9 `synth_call_ids`).
    pub omit_call_ids: bool,
    /// Gemini `thinkingConfig.includeThoughts`, Interactions `thinking_summaries: "auto"`: stream the thought text.
    pub include_thoughts: bool,
    /// Messages under `--strict thinking-binding`.
    pub binding: Option<Bound>,
    /// The reasoning carrier this request gets (`dialect::reasoning_for`); None: the dialect's default.
    pub reasoning: Option<ReasoningOut>,
    /// A Gemini API request (`RenderCx::family` is then a placeholder).
    pub gemini: Option<Gemini>,
}

/// The reasoning carrier of a dialect reply under `w`.
pub fn reasoning_of(d: &Dialect, w: &Wire) -> ReasoningOut {
    w.reasoning.unwrap_or(match d.reasoning {
        ReasoningOut::MiniMax => ReasoningOut::ThinkTags,
        ReasoningOut::MistralChunks => ReasoningOut::None,
        r => r,
    })
}

/// The reasoning text a reply renders with under `w` (counts toward usage).
pub fn wire_think(cx: &RenderCx, w: &Wire, reply: &Reply) -> String {
    match (w.gemini, cx.family, w.dialect) {
        (Some(_), ..) => reply.think.clone().unwrap_or_default(),
        (None, Family::Chat, Some(d)) => dialect_think(cx, d, w, reply),
        _ => effective_think(cx, reply),
    }
}

/// Render `reply` under `w`.
pub fn render_wire(cx: &RenderCx, w: &Wire, reply: &Reply, usage: &Usage) -> Vec<Vec<u8>> {
    match (w.gemini, cx.family, w.dialect) {
        (Some(Gemini::Generate), ..) => render_gemini(cx, w, reply, usage),
        (Some(Gemini::Interactions), ..) => render_interactions(cx, w, reply, usage),
        (None, Family::Chat, Some(d)) => render_dialect(cx, d, w, reply, usage),
        (None, Family::Messages, _) if w.binding.is_some() => {
            render_messages_with(cx, reply, usage, w.binding.as_ref())
        }
        _ => render(cx, reply, usage),
    }
}

// ---------------------------------------------------------------- Chat Completions dialects

/// The reasoning a dialect streams: the reply's `think`; for an always-reasoning dialect without one,
/// [`DEFAULT_REASONING`] (unless the request disabled thinking); nothing where the dialect returns none.
pub fn dialect_think(cx: &RenderCx, d: &Dialect, w: &Wire, reply: &Reply) -> String {
    if reasoning_of(d, w) == ReasoningOut::None {
        return String::new();
    }
    match &reply.think {
        Some(t) => t.clone(),
        None if d.always_reasons && !cx.thinking_disabled => DEFAULT_REASONING.to_string(),
        None => String::new(),
    }
}

/// Whether the stream ends with a separate usage chunk.
pub fn usage_chunk(d: &Dialect, w: &Wire) -> bool {
    match d.placement {
        UsagePlacement::SeparateIfRequested => w.include_usage,
        UsagePlacement::SeparateAlways => true,
        UsagePlacement::OnFinish => false,
    }
}

/// The mock's synthetic OpenRouter price, USD per token: input 1.00, cache read 0.10, cache write 1.25,
/// output 4.00 per MTok (only so `cost` is a number a test can recompute).
fn openrouter_cost(u: &Usage) -> f64 {
    let uncached = u.input.saturating_sub(u.cache_read + u.cache_write);
    (uncached as f64 * 1.0
        + u.cache_read as f64 * 0.1
        + u.cache_write as f64 * 1.25
        + u.output as f64 * 4.0)
        / 1e6
}

/// The dialect's usage object.
pub fn dialect_usage(d: &Dialect, u: &Usage) -> Value {
    let mut v = json!({
        "completion_tokens": u.output,
        "completion_tokens_details": {"reasoning_tokens": u.reasoning},
        "prompt_tokens": u.input,
        "prompt_tokens_details": {"cached_tokens": u.cache_read},
        "total_tokens": u.input + u.output
    });
    match d.usage {
        UsageShape::OpenRouter => {
            v["cost"] = json!(openrouter_cost(u));
            v["is_byok"] = json!(false);
            v["prompt_tokens_details"]["cache_write_tokens"] = json!(u.cache_write);
        }
        UsageShape::Kimi => {
            v["prompt_tokens_details"]["cache_write_tokens"] = json!(u.cache_write);
        }
        UsageShape::OpenAi | UsageShape::LlamaCpp => {}
    }
    v
}

/// llama.cpp's `timings` (no clocks: durations are 0).
fn llamacpp_timings(u: &Usage) -> Value {
    json!({"cache_n": u.cache_read, "predicted_ms": 0.0, "predicted_n": u.output, "predicted_per_second": 0.0,
           "predicted_per_token_ms": 0.0, "prompt_ms": 0.0, "prompt_n": u.input.saturating_sub(u.cache_read),
           "prompt_per_second": 0.0, "prompt_per_token_ms": 0.0})
}

fn dialect_chunk(cx: &RenderCx, d: &Dialect, w: &Wire, choices: Value) -> Value {
    let mut o = json!({"choices": choices, "created": 0, "id": format!("mock-{}-{}", cx.label, cx.n),
                       "model": cx.model, "object": "chat.completion.chunk", "system_fingerprint": "fp_mock"});
    if d.native_finish {
        o["provider"] = json!("Mock");
    }
    if usage_chunk(d, w) {
        o["usage"] = Value::Null;
    }
    o
}

fn dialect_delta(cx: &RenderCx, d: &Dialect, w: &Wire, delta: Value, finish: Value) -> Vec<u8> {
    let mut choice = json!({"delta": delta, "finish_reason": finish, "index": 0, "logprobs": null});
    if d.native_finish {
        choice["native_finish_reason"] = finish;
    }
    data_event(&dialect_chunk(cx, d, w, json!([choice])))
}

fn render_dialect(cx: &RenderCx, d: &Dialect, w: &Wire, reply: &Reply, u: &Usage) -> Vec<Vec<u8>> {
    let think = dialect_think(cx, d, w, reply);
    let carrier = reasoning_of(d, w);
    let mut ev = Vec::new();
    if let Some(c) = d.comment {
        ev.push(format!("{c}\n\n").into_bytes());
    }
    let ev_delta = |delta: Value| dialect_delta(cx, d, w, delta, Value::Null);
    ev.push(ev_delta(json!({"content": "", "role": "assistant"})));
    match carrier {
        ReasoningOut::Field(f) if !think.is_empty() => {
            for p in split_chars(&think, cx.chunk) {
                let mut delta = serde_json::Map::new();
                delta.insert(f.to_string(), json!(p));
                ev.push(ev_delta(Value::Object(delta)));
            }
        }
        ReasoningOut::Details if !think.is_empty() => {
            for p in split_chars(&think, cx.chunk) {
                ev.push(ev_delta(json!({"reasoning": p, "reasoning_details": [
                    {"format": "unknown", "index": 0, "text": p, "type": "reasoning.text"}]})));
            }
            ev.push(ev_delta(json!({"reasoning_details": [
                {"format": "unknown", "index": 0, "signature": format!("mock-rd-{}", cx.n), "text": "", "type": "reasoning.text"}]})));
        }
        ReasoningOut::MistralChunks if !think.is_empty() => {
            for p in split_chars(&think, cx.chunk) {
                ev.push(ev_delta(json!({"content": [
                    {"thinking": [{"text": p, "type": "text"}], "type": "thinking"}]})));
            }
        }
        _ => {}
    }
    let text = if carrier == ReasoningOut::ThinkTags && !think.is_empty() {
        format!("<think>{think}</think>{}", reply.text)
    } else {
        reply.text.clone()
    };
    for p in split_chars(&text, cx.chunk) {
        ev.push(ev_delta(json!({"content": p})));
    }
    for (i, c) in reply.calls.iter().enumerate() {
        let mut first =
            json!({"function": {"arguments": "", "name": c.name}, "index": i, "type": "function"});
        if !w.omit_call_ids {
            first["id"] = json!(super::dialect::call_id(d.ids, cx.n, i));
        }
        ev.push(ev_delta(json!({"tool_calls": [first]})));
        for frag in split_bytes(&call_arguments(&c.input), cx.chunk) {
            ev.push(ev_delta(
                json!({"tool_calls": [{"function": {"arguments": frag}, "index": i}]}),
            ));
        }
    }
    let finish = json!(chat_finish(reply.stop));
    if d.placement == UsagePlacement::OnFinish {
        let mut choice =
            json!({"delta": {}, "finish_reason": finish, "index": 0, "logprobs": null});
        if d.native_finish {
            choice["native_finish_reason"] = choice["finish_reason"].clone();
        }
        let mut o = dialect_chunk(cx, d, w, json!([choice]));
        o["usage"] = dialect_usage(d, u);
        ev.push(data_event(&o));
    } else {
        ev.push(dialect_delta(cx, d, w, json!({}), finish));
    }
    if usage_chunk(d, w) {
        let mut o = dialect_chunk(cx, d, w, json!([]));
        o["usage"] = dialect_usage(d, u);
        if d.usage == UsageShape::LlamaCpp {
            o["timings"] = llamacpp_timings(u);
        }
        ev.push(data_event(&o));
    }
    ev.push(b"data: [DONE]\n\n".to_vec());
    ev
}

/// A mid-stream error on a dialect route: OpenRouter's documented error chunk (an `error` object and
/// `finish_reason: "error"`), then `[DONE]`; the same shape is synthetic for the other dialects.
fn dialect_stream_error(cx: &RenderCx, d: &Dialect, error: &str) -> Vec<Vec<u8>> {
    let w = Wire::default();
    let mut choice =
        json!({"delta": {"content": ""}, "finish_reason": "error", "index": 0, "logprobs": null});
    if d.native_finish {
        choice["native_finish_reason"] = json!("error");
    }
    let mut o = dialect_chunk(cx, d, &w, json!([choice]));
    o["error"] = json!({"code": error, "message": format!("mock stream error: {error}")});
    vec![data_event(&o), b"data: [DONE]\n\n".to_vec()]
}

// ---------------------------------------------------------------- Gemini generateContent

const GEMINI_EPOCH: &str = "1970-01-01T00:00:00Z";

/// The thought signature of reply `n` (synthetic: real ones are opaque base64).
pub fn gemini_signature(n: usize) -> String {
    format!("mock-ts-{n}")
}

fn gemini_finish(stop: Stop) -> &'static str {
    match stop {
        Stop::EndTurn | Stop::ToolUse => "STOP",
        Stop::MaxTokens => "MAX_TOKENS",
        Stop::Refusal => "SAFETY",
    }
}

/// `usageMetadata`: `candidatesTokenCount` excludes thoughts, `thoughtsTokenCount` is apart, the prompt
/// count includes cached content (providers-v2 §3.3.5).
pub fn gemini_usage(u: &Usage) -> Value {
    let mut v = json!({
        "candidatesTokenCount": u.output.saturating_sub(u.reasoning),
        "promptTokenCount": u.input,
        "totalTokenCount": u.input + u.output
    });
    if u.reasoning > 0 {
        v["thoughtsTokenCount"] = json!(u.reasoning);
    }
    if u.cache_read > 0 {
        v["cachedContentTokenCount"] = json!(u.cache_read);
    }
    v
}

/// The streamed chunks of a generateContent reply, as JSON objects (SSE data, or the elements of the
/// JSON array without `?alt=sse`). One part per chunk; the last chunk carries `finishReason` and the final
/// `usageMetadata`, earlier ones the prompt count only.
pub fn gemini_chunks(cx: &RenderCx, w: &Wire, reply: &Reply, u: &Usage) -> Vec<Value> {
    let sig = gemini_signature(cx.n);
    let mut parts: Vec<Value> = Vec::new();
    if w.include_thoughts
        && let Some(t) = reply.think.as_deref().filter(|t| !t.is_empty())
    {
        for p in split_chars(t, cx.chunk) {
            parts.push(json!({"text": p, "thought": true}));
        }
    }
    for p in split_chars(&reply.text, cx.chunk) {
        parts.push(json!({"text": p}));
    }
    for (i, c) in reply.calls.iter().enumerate() {
        let mut fc = json!({"args": c.input, "name": c.name});
        if !w.omit_call_ids {
            fc["id"] = json!(format!("fc_mock{}_{i}", cx.n));
        }
        let mut part = json!({"functionCall": fc});
        // The first function call carries the turn's signature.
        if i == 0 {
            part["thoughtSignature"] = json!(sig);
        }
        parts.push(part);
    }
    if reply.calls.is_empty() {
        parts.push(json!({"text": "", "thoughtSignature": sig}));
    }
    let mut early = json!({"promptTokenCount": u.input, "totalTokenCount": u.input});
    if u.cache_read > 0 {
        early["cachedContentTokenCount"] = json!(u.cache_read);
    }
    let last = parts.len() - 1;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let mut cand = json!({"content": {"parts": [part], "role": "model"}, "index": 0});
            let usage = if i == last {
                cand["finishReason"] = json!(gemini_finish(reply.stop));
                gemini_usage(u)
            } else {
                early.clone()
            };
            json!({"candidates": [cand], "modelVersion": cx.model,
                   "responseId": format!("mock-{}-{}", cx.label, cx.n), "usageMetadata": usage})
        })
        .collect()
}

fn render_gemini(cx: &RenderCx, w: &Wire, reply: &Reply, u: &Usage) -> Vec<Vec<u8>> {
    gemini_chunks(cx, w, reply, u)
        .iter()
        .map(data_event)
        .collect()
}

/// The non-streaming `generateContent` response: the chunks' parts merged (adjacent text and thought text
/// joined), with the final `finishReason` and usage.
pub fn gemini_full(cx: &RenderCx, w: &Wire, reply: &Reply, u: &Usage) -> Value {
    let chunks = gemini_chunks(cx, w, reply, u);
    let mut parts: Vec<Value> = Vec::new();
    for c in &chunks {
        let p = c["candidates"][0]["content"]["parts"][0].clone();
        let mergeable = |x: &Value| x.get("text").is_some() && x.get("thoughtSignature").is_none();
        if let Some(prev) = parts.last_mut()
            && mergeable(prev)
            && mergeable(&p)
            && prev.get("thought") == p.get("thought")
        {
            let t = format!(
                "{}{}",
                prev["text"].as_str().unwrap_or(""),
                p["text"].as_str().unwrap_or("")
            );
            prev["text"] = json!(t);
            continue;
        }
        parts.push(p);
    }
    let mut out = chunks.last().cloned().unwrap_or(Value::Null);
    out["candidates"][0]["content"]["parts"] = Value::Array(parts);
    out
}

// ---------------------------------------------------------------- Gemini Interactions

fn interactions_status(stop: Stop, calls: bool) -> &'static str {
    match stop {
        Stop::MaxTokens => "incomplete",
        _ if calls => "requires_action",
        _ => "completed",
    }
}

/// Interactions usage: `total_output_tokens` excludes thoughts (providers-v2 §3.3.10).
pub fn interactions_usage(u: &Usage) -> Value {
    json!({
        "total_cached_tokens": u.cache_read,
        "total_input_tokens": u.input,
        "total_output_tokens": u.output.saturating_sub(u.reasoning),
        "total_thought_tokens": u.reasoning,
        "total_tokens": u.input + u.output,
        "total_tool_use_tokens": 0
    })
}

fn render_interactions(cx: &RenderCx, w: &Wire, reply: &Reply, u: &Usage) -> Vec<Vec<u8>> {
    let id = format!("mock-{}-{}", cx.label, cx.n);
    let interaction = |status: &str| {
        json!({"created": GEMINI_EPOCH, "id": id, "model": cx.model, "object": "interaction",
               "status": status, "updated": GEMINI_EPOCH})
    };
    // Each event is `event: <name>` + `data: <JSON>` whose `event_type` is the name; the stream ends with
    // `event: done` / `data: [DONE]` (D-facts W-A-11).
    let mut ev = vec![named_event(
        "interaction.created",
        &json!({"event_type": "interaction.created", "interaction": interaction("in_progress")}),
    )];
    let mut idx = 0usize;
    let mut step = |ev: &mut Vec<Vec<u8>>, start: Value, deltas: Vec<Value>| {
        ev.push(named_event(
            "step.start",
            &json!({"event_type": "step.start", "index": idx, "step": start}),
        ));
        for d in deltas {
            ev.push(named_event(
                "step.delta",
                &json!({"delta": d, "event_type": "step.delta", "index": idx}),
            ));
        }
        ev.push(named_event(
            "step.stop",
            &json!({"event_type": "step.stop", "index": idx}),
        ));
        idx += 1;
    };
    // The thought step: its signature arrives in the last delta before step.stop (always present).
    let mut deltas = Vec::new();
    if w.include_thoughts
        && let Some(t) = reply.think.as_deref().filter(|t| !t.is_empty())
    {
        for p in split_chars(t, cx.chunk) {
            deltas.push(json!({"content": {"text": p, "type": "text"}, "type": "thought_summary"}));
        }
    }
    deltas.push(json!({"signature": gemini_signature(cx.n), "type": "thought_signature"}));
    step(&mut ev, json!({"type": "thought"}), deltas);
    if !reply.text.is_empty() {
        let deltas = split_chars(&reply.text, cx.chunk)
            .into_iter()
            .map(|p| json!({"text": p, "type": "text"}))
            .collect();
        step(
            &mut ev,
            json!({"content": [], "type": "model_output"}),
            deltas,
        );
    }
    for (i, c) in reply.calls.iter().enumerate() {
        let deltas = split_bytes(&call_arguments(&c.input), cx.chunk)
            .into_iter()
            .map(|f| json!({"arguments": f, "type": "arguments_delta"}))
            .collect();
        step(
            &mut ev,
            json!({"arguments": {}, "id": format!("call_mock{}_{i}", cx.n), "name": c.name, "type": "function_call"}),
            deltas,
        );
    }
    let mut done = interaction(interactions_status(reply.stop, !reply.calls.is_empty()));
    done["usage"] = interactions_usage(u);
    ev.push(named_event(
        "interaction.completed",
        &json!({"event_type": "interaction.completed", "interaction": done}),
    ));
    ev.push(b"event: done\ndata: [DONE]\n\n".to_vec());
    ev
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mockllm::script::Call;

    fn cx(family: Family) -> RenderCx<'static> {
        RenderCx {
            family,
            model: "m",
            label: "turn",
            n: 3,
            chunk: 4,
            thinking_disabled: false,
        }
    }

    #[test]
    fn split_chars_counts_characters() {
        assert_eq!(split_chars("héllo wörld", 4), vec!["héll", "o wö", "rld"]);
        assert!(split_chars("", 4).is_empty());
        assert_eq!(split_chars("ab", 1), vec!["a", "b"]);
    }

    #[test]
    fn split_bytes_respects_char_boundaries() {
        let s = "aé😀b";
        for n in 1..8 {
            let parts = split_bytes(s, n);
            assert_eq!(parts.concat(), s);
            for p in &parts {
                assert!(p.len() <= n || p.chars().count() == 1, "n={n} {parts:?}");
            }
        }
    }

    #[test]
    fn chat_stream_shape() {
        let r = Reply {
            think: Some("abc".into()),
            text: "hi".into(),
            calls: vec![Call {
                name: "bash".into(),
                input: json!({"b": 1, "a": "x"}),
            }],
            stop: Stop::ToolUse,
            usage: UsageSpec::default(),
        };
        let u = compute_usage(&r.usage, 400, Some(64), "abc", &r);
        assert_eq!((u.input, u.cache_read), (100, 64));
        let ev = render(&cx(Family::Chat), &r, &u);
        let s: Vec<String> = ev
            .iter()
            .map(|e| String::from_utf8(e.clone()).unwrap())
            .collect();
        assert!(
            s[0].contains(r#""reasoning_content":"","role":"assistant""#),
            "{}",
            s[0]
        );
        assert!(s.iter().any(|e| e.contains(r#""id":"call_00_mock3""#)));
        assert!(
            s.iter().any(|e| e.contains(r#"{"arguments":"{\"a\""#)),
            "{s:?}"
        );
        let last = &s[s.len() - 2];
        assert!(last.contains(r#""finish_reason":"tool_calls""#));
        assert!(last.contains(r#""prompt_cache_hit_tokens":64,"prompt_cache_miss_tokens":36"#));
        assert_eq!(s.last().unwrap(), "data: [DONE]\n\n");
        assert!(s[..s.len() - 2].iter().all(|e| !e.contains("usage")));
    }

    #[test]
    fn default_reasoning_only_when_thinking_on() {
        let r = Reply::text("x");
        assert_eq!(effective_think(&cx(Family::Chat), &r), DEFAULT_REASONING);
        let mut off = cx(Family::Chat);
        off.thinking_disabled = true;
        assert_eq!(effective_think(&off, &r), "");
        let mut explicit = r.clone();
        explicit.think = Some(String::new());
        assert_eq!(effective_think(&cx(Family::Chat), &explicit), "");
        assert_eq!(effective_think(&cx(Family::Messages), &r), "");
    }

    #[test]
    fn faults_never_send_the_terminal_events() {
        let r = Reply::text("hello world, this is long");
        let c = cx(Family::Chat);
        let u = Usage::default();
        let ev = render(&c, &r, &u);
        let n = ev.len();
        let cut = apply_stream_fault(&c, ev.clone(), &Fault::Cut { after_events: 1000 });
        assert_eq!(cut.len(), n); // n-1 events + Cut
        assert_eq!(cut.last(), Some(&Part::Cut));
        let se = apply_stream_fault(
            &c,
            ev.clone(),
            &Fault::StreamError {
                after_events: 2,
                error: "x".into(),
            },
        );
        let txt: Vec<u8> = se
            .iter()
            .flat_map(|p| {
                if let Part::Event(e) = p {
                    e.clone()
                } else {
                    vec![]
                }
            })
            .collect();
        let txt = String::from_utf8(txt).unwrap();
        assert!(txt.contains("insufficient_system_resource"));
        assert!(!txt.contains("usage"));
        let st = apply_stream_fault(
            &c,
            ev,
            &Fault::Stall {
                after_events: 2,
                ms: 5,
            },
        );
        assert_eq!(st[2], Part::Stall(5));
        assert_eq!(st.len(), n + 1);
    }
}
