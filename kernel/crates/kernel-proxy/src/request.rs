//! Request side: attribution headers, header allowlists, the minimal borrowed parse and the
//! pre-flight checks (kernel/proxy.md §3.6, §4.1).

use crate::hash;
use crate::scope::call_key;
use crate::tap::{Family, TOOL_CALLS_MAX};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};

/// `[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}`.
pub fn valid_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// The `x-init-*` attribution headers (§3.6). Malformed values are treated as absent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attribution {
    pub session: Option<String>,
    pub purpose: Option<String>,
    pub attempt: Option<u32>,
    pub task: Option<String>,
    pub subtask: Option<String>,
}

impl Attribution {
    /// Read from `(lowercase name, value)` pairs.
    pub fn from_headers<'a>(headers: impl Iterator<Item = (&'a str, &'a str)>) -> Attribution {
        let mut a = Attribution::default();
        for (k, v) in headers {
            match k {
                "x-init-session" if valid_id(v) => a.session = Some(v.into()),
                "x-init-purpose" if matches!(v, "turn" | "probe" | "compaction") => {
                    a.purpose = Some(v.into())
                }
                "x-init-attempt" => {
                    a.attempt = v
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=99).contains(n) && !v.starts_with('0'))
                }
                "x-init-task" if valid_id(v) => a.task = Some(v.into()),
                "x-init-subtask" if valid_id(v) => a.subtask = Some(v.into()),
                _ => {}
            }
        }
        a
    }
}

/// Request headers forwarded from the body to the egress (§3.6 allowlist).
pub const FORWARD_REQUEST: [&str; 6] = [
    "content-type",
    "accept",
    "anthropic-version",
    "anthropic-beta",
    "openai-beta",
    "idempotency-key",
];

/// Response headers forwarded from the egress to the body (§4.1 allowlist; prefixes end in `-`).
pub fn forward_response_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "retry-after"
            | "retry-after-ms"
            | "request-id"
            | "x-request-id"
            | "x-ds-trace-id"
            | "openai-processing-ms"
    ) || name.starts_with("anthropic-ratelimit-")
        || name.starts_with("x-ratelimit-")
}

#[derive(Deserialize)]
struct StreamOptions {
    #[serde(default)]
    include_usage: Option<bool>,
}

/// The minimal borrowed view (§3.6). Unknown keys are ignored.
#[derive(Deserialize)]
struct ReqView<'a> {
    #[serde(borrow, default)]
    model: Option<Cow<'a, str>>,
    #[serde(default)]
    stream: Option<bool>,
    #[serde(default)]
    max_tokens: Option<u64>,
    #[serde(default)]
    max_completion_tokens: Option<u64>,
    #[serde(default)]
    max_output_tokens: Option<u64>,
    #[serde(borrow, default)]
    tools: Option<&'a RawValue>,
    #[serde(borrow, default)]
    system: Option<&'a RawValue>,
    #[serde(borrow, default)]
    instructions: Option<&'a RawValue>,
    #[serde(borrow, default)]
    messages: Option<&'a RawValue>,
    #[serde(borrow, default)]
    input: Option<&'a RawValue>,
    #[serde(default)]
    stream_options: Option<StreamOptions>,
    #[serde(borrow, default)]
    service_tier: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    speed: Option<Cow<'a, str>>,
    // Head params (log-context.md §3.10.4), kept raw for the head object.
    #[serde(borrow, default)]
    reasoning_effort: Option<&'a RawValue>,
    #[serde(borrow, default)]
    thinking: Option<&'a RawValue>,
    #[serde(borrow, default)]
    tool_choice: Option<&'a RawValue>,
    #[serde(borrow, default)]
    user_id: Option<&'a RawValue>,
    #[serde(borrow, default)]
    output_config: Option<&'a RawValue>,
    #[serde(borrow, default)]
    prompt_cache_options: Option<&'a RawValue>,
    #[serde(borrow, default)]
    reasoning: Option<&'a RawValue>,
    #[serde(borrow, default)]
    text: Option<&'a RawValue>,
    // Gemini generateContent and Interactions (providers v2 PV-09).
    #[serde(borrow, default)]
    contents: Option<&'a RawValue>,
    #[serde(borrow, default, rename = "systemInstruction")]
    system_instruction_g: Option<&'a RawValue>,
    #[serde(borrow, default)]
    system_instruction: Option<&'a RawValue>,
    #[serde(borrow, default, rename = "generationConfig")]
    generation_config_g: Option<&'a RawValue>,
    #[serde(borrow, default, rename = "toolConfig")]
    tool_config_g: Option<&'a RawValue>,
    #[serde(borrow, default)]
    generation_config: Option<&'a RawValue>,
}

/// Minimal view of one message / input item, for roles and tool-result ids.
#[derive(Deserialize)]
struct ItemView<'a> {
    #[serde(borrow, default)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow, default, rename = "type")]
    ty: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    tool_call_id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    call_id: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    content: Option<&'a RawValue>,
    /// Gemini `contents[].parts`.
    #[serde(borrow, default)]
    parts: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct BlockView<'a> {
    #[serde(borrow, default, rename = "type")]
    ty: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    tool_use_id: Option<Cow<'a, str>>,
}

/// What the proxy extracts from a metered request body.
#[derive(Clone, Debug, Default)]
pub struct Parsed {
    pub model: Option<String>,
    pub stream: bool,
    /// `max_tokens | max_completion_tokens | max_output_tokens`.
    pub max_out: Option<u64>,
    pub include_usage: Option<bool>,
    pub service_tier: Option<String>,
    pub speed: Option<String>,
    /// Byte range of the message list (`messages`, or `input` when an array), brackets included.
    pub list: Option<(usize, usize)>,
    pub elements: Vec<(usize, usize)>,
    pub prefix_hash: String,
    pub head_bytes_hash: String,
    pub tools_sha256: String,
    /// `(name, schema_sha256)` in request order.
    pub tools: Vec<(String, String)>,
    /// Call ids of tool results carried by the request (for `tool_round_trip`).
    pub tool_result_ids: Vec<String>,
    /// REV-D K-4: the [`call_key`]s of the calls its trailing tool results answer (for `tool_round_trip` with a
    /// provider whose calls carry no id; `result_keys`).
    pub tool_result_keys: Vec<String>,
}

/// REV-D K-4: the [`call_key`]s of the calls that the request's trailing tool results answer. Trailing: after the
/// last model turn (Gemini: the `functionResponse` parts of the `contents` after the last `model` one; Chat: the
/// `tool` messages after the last `assistant` one). Each result is paired with a call of that turn (Gemini by name:
/// the k-th response named N with the k-th `functionCall` named N; Chat by the `tool_call_id` that one of the turn's
/// `tool_calls` carries), and keyed by that call's name, position among the turn's calls and arguments. The scope
/// counts a round trip on a key only if the provider's stream emitted a call without an id under the same key
/// (P-14). Results before the last model turn answered earlier turns and are never paired with its calls; a result
/// that pairs with no call has no key.
///
/// REV-E E-K1 (KSFIX2): linear in the request. A turn with more than [`TOOL_CALLS_MAX`] calls yields no key at all (the
/// tap records at most that many calls of a response, so no such turn was recorded whole), and results pair through a
/// map from what they name (Chat: the call's id; Gemini: its name) to that name's unused calls in order, one lookup
/// each; before, each result scanned the turn's calls, quadratic in a body of up to 32 MiB. REV-E E-N1: roles and the
/// turn's calls are read through borrowed views; only those calls (at most 1,024) and the trailing items are parsed into
/// values, not every item of every request.
fn result_keys(family: Family, items: &[&RawValue]) -> Vec<String> {
    let model_role = match family {
        Family::Gemini => "model",
        Family::OpenAiChat | Family::None => "assistant",
        Family::Anthropic | Family::OpenAiResponses | Family::GeminiInteractions => return Vec::new(),
    };
    let Some(last) = items
        .iter()
        .rposition(|r| item_view(r).is_some_and(|v| v.role.as_deref() == Some(model_role)))
    else {
        return Vec::new();
    };
    // The last model turn's calls, borrowed and counted before any is materialized (one more than the cap at most).
    let turn = serde_json::from_str::<TurnView>(items[last].get()).ok();
    let raw: Vec<&RawValue> = match (family, turn) {
        (Family::Gemini, Some(TurnView { parts: Some(p), .. })) => p
            .iter()
            .filter_map(|p| serde_json::from_str::<PartView>(p.get()).ok()?.function_call)
            .take(TOOL_CALLS_MAX + 1)
            .collect(),
        (_, Some(TurnView { tool_calls: Some(c), .. })) if family != Family::Gemini => {
            c.into_iter().take(TOOL_CALLS_MAX + 1).collect()
        }
        _ => Vec::new(),
    };
    if raw.len() > TOOL_CALLS_MAX {
        return Vec::new();
    }
    let s = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").to_string();
    let args = |v: Option<&Value>| match v {
        Some(Value::String(t)) => t.clone(),
        Some(x) => x.to_string(),
        None => String::new(),
    };
    // (id, name, arguments) of the turn's calls, in order.
    let calls: Vec<(String, String, String)> = raw
        .iter()
        .map(|r| {
            let c: Value = serde_json::from_str(r.get()).unwrap_or(Value::Null);
            if family == Family::Gemini {
                (String::new(), s(c.get("name")), args(c.get("args")))
            } else {
                (s(c.get("id")), s(c.pointer("/function/name")), args(c.pointer("/function/arguments")))
            }
        })
        .collect();
    let mut free: HashMap<&str, VecDeque<usize>> = HashMap::new();
    for (j, c) in calls.iter().enumerate() {
        let by = if family == Family::Gemini { &c.1 } else { &c.0 };
        free.entry(by.as_str()).or_default().push_back(j);
    }
    let mut keys = Vec::new();
    let mut answer = |free: &mut HashMap<&str, VecDeque<usize>>, by: &str| {
        #[cfg(test)]
        PAIR_STEPS.with(|n| n.set(n.get() + 1));
        if let Some(q) = free.get_mut(by)
            && let Some(j) = q.pop_front()
        {
            if q.is_empty() {
                free.remove(by);
            }
            keys.extend(call_key(family, &calls[j].1, j, &calls[j].2));
        }
    };
    for r in &items[last + 1..] {
        if free.is_empty() {
            break; // every call is answered
        }
        let Some(iv) = item_view(r) else { continue };
        if family == Family::Gemini {
            for part in raw_value(iv.parts).as_ref().and_then(Value::as_array).into_iter().flatten() {
                if let Some(fr) = part.get("functionResponse") {
                    answer(&mut free, &s(fr.get("name")));
                }
            }
        } else if iv.role.as_deref() == Some("tool") {
            let id = iv.tool_call_id.as_deref().unwrap_or("");
            if !id.is_empty() {
                answer(&mut free, id);
            }
        }
    }
    keys
}

fn item_view(r: &RawValue) -> Option<ItemView<'_>> {
    serde_json::from_str(r.get()).ok()
}

/// A model turn's calls, borrowed ([`result_keys`]): Chat's `tool_calls`, Gemini's `parts`.
#[derive(Deserialize)]
struct TurnView<'a> {
    #[serde(borrow, default)]
    tool_calls: Option<Vec<&'a RawValue>>,
    #[serde(borrow, default)]
    parts: Option<Vec<&'a RawValue>>,
}

/// A Gemini part's `functionCall`, borrowed.
#[derive(Deserialize)]
struct PartView<'a> {
    #[serde(borrow, default, rename = "functionCall")]
    function_call: Option<&'a RawValue>,
}

#[cfg(test)]
thread_local! {
    /// REV-E E-K1: the lookups [`result_keys`] made pairing results with calls (the work bound's test).
    static PAIR_STEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn offset(buf: &[u8], raw: &RawValue) -> (usize, usize) {
    let s = raw.get().as_ptr() as usize - buf.as_ptr() as usize;
    (s, s + raw.get().len())
}

fn raw_value(r: Option<&RawValue>) -> Option<Value> {
    r.and_then(|r| serde_json::from_str(r.get()).ok())
}

/// One pass over a metered request (§3.6). `Err` = not valid JSON (`request.bad_json`).
pub fn parse(provider: &str, family: Family, buf: &[u8]) -> Result<Parsed, String> {
    parse_with(provider, family, buf, None)
}

/// [`parse`] for a templated route (providers v2 §3.5.2): `path_model` is the model the path names, used when the
/// body names none (Gemini generateContent).
pub fn parse_with(provider: &str, family: Family, buf: &[u8], path_model: Option<&str>) -> Result<Parsed, String> {
    let text = std::str::from_utf8(buf).map_err(|e| e.to_string())?;
    let v: ReqView = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let nested = |r: Option<&RawValue>, k: &str| raw_value(r).and_then(|x| x.get(k).and_then(Value::as_u64));
    let mut p = Parsed {
        model: v.model.as_deref().map(str::to_string).or_else(|| path_model.map(str::to_string)),
        stream: v.stream.unwrap_or(false),
        max_out: v
            .max_tokens
            .or(v.max_completion_tokens)
            .or(v.max_output_tokens)
            .or_else(|| nested(v.generation_config_g, "maxOutputTokens"))
            .or_else(|| nested(v.generation_config, "max_output_tokens")),
        include_usage: v.stream_options.as_ref().and_then(|s| s.include_usage),
        service_tier: v.service_tier.as_deref().map(str::to_string),
        speed: v.speed.as_deref().map(str::to_string),
        ..Parsed::default()
    };
    // The message list.
    let list_raw = match family {
        Family::OpenAiResponses | Family::GeminiInteractions => v.input.filter(|r| r.get().trim_start().starts_with('[')),
        Family::Gemini => v.contents.filter(|r| r.get().trim_start().starts_with('[')),
        _ => v.messages.filter(|r| r.get().trim_start().starts_with('[')),
    };
    let mut items: Vec<&RawValue> = Vec::new();
    if let Some(l) = list_raw {
        p.list = Some(offset(buf, l));
        items = serde_json::from_str::<Vec<&RawValue>>(l.get()).map_err(|e| e.to_string())?;
        p.elements = items.iter().map(|e| offset(buf, e)).collect();
    }
    // Leading system items and tool-result ids from the message list.
    let mut leading_sys: Vec<&RawValue> = Vec::new();
    let mut leading_vals: Vec<Value> = Vec::new();
    let mut in_lead = true;
    for it in &items {
        let Ok(iv) = serde_json::from_str::<ItemView>(it.get()) else {
            in_lead = false;
            continue;
        };
        let role = iv.role.as_deref().unwrap_or("");
        let sys_roles: &[&str] = match family {
            Family::OpenAiResponses => &["system", "developer"],
            Family::Anthropic | Family::Gemini | Family::GeminiInteractions => &[],
            _ => &["system"],
        };
        if in_lead && sys_roles.contains(&role) {
            leading_sys.push(it);
            if let Ok(val) = serde_json::from_str::<Value>(it.get()) {
                leading_vals.push(val);
            }
        } else {
            in_lead = false;
        }
        match family {
            Family::OpenAiChat | Family::None => {
                if role == "tool"
                    && let Some(id) = iv.tool_call_id
                {
                    p.tool_result_ids.push(id.into_owned());
                }
            }
            Family::Anthropic => {
                if let Some(c) = iv.content.filter(|c| c.get().trim_start().starts_with('['))
                    && let Ok(blocks) = serde_json::from_str::<Vec<BlockView>>(c.get())
                {
                    for b in blocks {
                        if b.ty.as_deref() == Some("tool_result")
                            && let Some(id) = b.tool_use_id
                        {
                            p.tool_result_ids.push(id.into_owned());
                        }
                    }
                }
            }
            Family::OpenAiResponses | Family::GeminiInteractions => {
                if matches!(
                    iv.ty.as_deref(),
                    Some("function_call_output" | "custom_tool_call_output" | "function_result")
                ) && let Some(id) = iv.call_id
                {
                    p.tool_result_ids.push(id.into_owned());
                }
            }
            Family::Gemini => {
                for part in raw_value(iv.parts).as_ref().and_then(Value::as_array).into_iter().flatten() {
                    if let Some(id) = part.pointer("/functionResponse/id").and_then(Value::as_str) {
                        p.tool_result_ids.push(id.to_string());
                    }
                }
            }
        }
    }
    p.tool_result_keys = result_keys(family, &items);
    // The head object, built only from the head keys.
    let mut head = serde_json::Map::new();
    let put = |m: &mut serde_json::Map<String, Value>, k: &str, r: Option<&RawValue>| {
        if let Some(x) = raw_value(r) {
            m.insert(k.to_string(), x);
        }
    };
    // The body's own `model` only: a model the path names (Gemini, Claude on Vertex) is not in the body's head object.
    if let Some(m) = v.model.as_deref() {
        head.insert("model".into(), Value::String(m.to_string()));
    }
    put(&mut head, "tools", v.tools);
    put(&mut head, "system", v.system);
    put(&mut head, "instructions", v.instructions);
    put(&mut head, "systemInstruction", v.system_instruction_g);
    put(&mut head, "system_instruction", v.system_instruction);
    put(&mut head, "generationConfig", v.generation_config_g);
    put(&mut head, "toolConfig", v.tool_config_g);
    put(&mut head, "generation_config", v.generation_config);
    for (k, r) in [
        ("reasoning_effort", v.reasoning_effort),
        ("thinking", v.thinking),
        ("tool_choice", v.tool_choice),
        ("user_id", v.user_id),
        ("output_config", v.output_config),
        ("prompt_cache_options", v.prompt_cache_options),
        ("reasoning", v.reasoning),
        ("text", v.text),
    ] {
        put(&mut head, k, r);
    }
    if let Some(s) = &p.speed {
        head.insert("speed".into(), Value::String(s.clone()));
    }
    let lead_key = if family == Family::OpenAiResponses {
        "input"
    } else {
        "messages"
    };
    head.insert(lead_key.into(), Value::Array(leading_vals));
    let head = Value::Object(head);
    p.prefix_hash = hash::prefix_hash(provider, family, &head);
    let mut sys_items: Vec<&[u8]> = Vec::new();
    match family {
        Family::Anthropic => {
            if let Some(s) = v.system {
                sys_items.push(s.get().as_bytes());
            }
        }
        Family::OpenAiResponses => {
            if let Some(s) = v.instructions {
                sys_items.push(s.get().as_bytes());
            }
            sys_items.extend(leading_sys.iter().map(|r| r.get().as_bytes()));
        }
        Family::Gemini | Family::GeminiInteractions => {
            if let Some(s) = v.system_instruction_g.or(v.system_instruction) {
                sys_items.push(s.get().as_bytes());
            }
        }
        _ => sys_items.extend(leading_sys.iter().map(|r| r.get().as_bytes())),
    }
    p.head_bytes_hash = hash::head_bytes_hash(
        family,
        p.model.as_deref().unwrap_or(""),
        v.tools.map(|t| t.get().as_bytes()),
        &sys_items,
    );
    let (ts, per) = hash::tools_sha256(family, head.get("tools"));
    p.tools_sha256 = ts;
    p.tools = per;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn attribution_grammar() {
        let h = [
            ("x-init-session", "20261019-132407-a1b2c3"),
            ("x-init-purpose", "turn"),
            ("x-init-attempt", "2"),
            ("x-init-task", "2026-10-20-03"),
            ("x-init-subtask", "-bad"),
        ];
        let a = Attribution::from_headers(h.iter().copied());
        assert_eq!(a.session.as_deref(), Some("20261019-132407-a1b2c3"));
        assert_eq!(a.attempt, Some(2));
        assert_eq!(a.task.as_deref(), Some("2026-10-20-03"));
        assert_eq!(a.subtask, None);
        let b = Attribution::from_headers(
            [("x-init-attempt", "100"), ("x-init-purpose", "chat")].into_iter(),
        );
        assert_eq!((b.attempt, b.purpose), (None, None));
        assert!(!valid_id(&"a".repeat(65)));
    }

    #[test]
    fn parse_offsets_and_hashes() {
        let body = json!({"model":"deepseek-flash","stream":true,"max_tokens":100,
            "messages":[{"role":"system","content":"S"},{"role":"user","content":"hi"},
                        {"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"bash","arguments":"{}"}}]},
                        {"role":"tool","tool_call_id":"call_1","content":"ok"}],
            "tools":[{"type":"function","function":{"name":"bash","parameters":{"type":"object"}}}],
            "thinking":{"type":"enabled"}});
        let buf = serde_json::to_vec(&body).unwrap();
        let p = parse("deepseek", Family::OpenAiChat, &buf).unwrap();
        assert_eq!(p.model.as_deref(), Some("deepseek-flash"));
        assert_eq!(p.max_out, Some(100));
        assert!(p.stream);
        let (s, e) = p.list.unwrap();
        assert_eq!(buf[s], b'[');
        assert_eq!(buf[e - 1], b']');
        assert_eq!(p.elements.len(), 4);
        let el: Value = serde_json::from_slice(&buf[p.elements[3].0..p.elements[3].1]).unwrap();
        assert_eq!(el["tool_call_id"], "call_1");
        assert_eq!(p.tool_result_ids, vec!["call_1".to_string()]);
        // The proxy's prefix_hash equals the hash of the full body's head object.
        assert_eq!(
            p.prefix_hash,
            hash::prefix_hash("deepseek", Family::OpenAiChat, &body)
        );
        assert_eq!(p.tools[0].0, "bash");
        assert!(parse("deepseek", Family::OpenAiChat, b"{not json").is_err());
        // Whitespace-only change: both hashes unchanged; key reorder in a schema: head_bytes only.
        let pretty = serde_json::to_vec_pretty(&body).unwrap();
        let q = parse("deepseek", Family::OpenAiChat, &pretty).unwrap();
        assert_eq!(
            (q.prefix_hash.clone(), q.head_bytes_hash.clone()),
            (p.prefix_hash.clone(), p.head_bytes_hash.clone())
        );
        let reordered = String::from_utf8(buf.clone()).unwrap().replace(
            r#"{"function":{"name":"bash","parameters":{"type":"object"}},"type":"function"}"#,
            r#"{"type":"function","function":{"parameters":{"type":"object"},"name":"bash"}}"#,
        );
        assert_ne!(reordered.as_bytes(), buf.as_slice());
        let r = parse("deepseek", Family::OpenAiChat, reordered.as_bytes()).unwrap();
        assert_eq!(r.prefix_hash, p.prefix_hash);
        assert_ne!(r.head_bytes_hash, p.head_bytes_hash);
    }

    #[test]
    fn anthropic_and_responses_tool_results() {
        let a = json!({"model":"claude-opus-5-5","system":"S","max_tokens":5,
            "messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"x"}]}]});
        let p = parse(
            "anthropic",
            Family::Anthropic,
            &serde_json::to_vec(&a).unwrap(),
        )
        .unwrap();
        assert_eq!(p.tool_result_ids, vec!["toolu_1".to_string()]);
        assert_eq!(
            p.prefix_hash,
            hash::prefix_hash("anthropic", Family::Anthropic, &a)
        );
        let r = json!({"model":"gpt-6-luna","instructions":"I","max_output_tokens":7,
            "input":[{"role":"developer","content":"D"},{"type":"function_call_output","call_id":"call_9","output":"o"}]});
        let p = parse(
            "openai",
            Family::OpenAiResponses,
            &serde_json::to_vec(&r).unwrap(),
        )
        .unwrap();
        assert_eq!(p.tool_result_ids, vec!["call_9".to_string()]);
        assert_eq!(p.max_out, Some(7));
        assert_eq!(
            p.prefix_hash,
            hash::prefix_hash("openai", Family::OpenAiResponses, &r)
        );
        assert_eq!(p.elements.len(), 2);
    }

    /// REV-E E-K1 (KSFIX2): pairing a request's trailing results with its last model turn's calls is linear, one
    /// lookup per result ([`PAIR_STEPS`]) however many the body sends; a turn with more calls than the tap ever records
    /// (1,024) yields no key, so it cannot show a round trip through the id-less path, not even when its first call is
    /// one the provider emitted on the scope. Before, each result scanned the turn's calls (quadratic in the body) and
    /// 1,025 answered calls gave 1,025 keys.
    #[test]
    fn ksfix2_e_k1_result_pairing_is_linear_and_capped() {
        let steps = || PAIR_STEPS.with(|n| n.replace(0));
        let chat = |calls: usize, results: &[String]| {
            let mut b = String::from(r#"{"model":"m","messages":[{"role":"user","content":"go"},{"role":"assistant","content":"","tool_calls":["#);
            for i in 0..calls {
                let sep = if i > 0 { "," } else { "" };
                b.push_str(&format!(r#"{sep}{{"id":"c{i}","type":"function","function":{{"name":"bash","arguments":"{{\"n\":{i}}}"}}}}"#));
            }
            b.push_str("]}");
            for id in results {
                b.push_str(&format!(r#",{{"role":"tool","tool_call_id":"{id}","content":"x"}}"#));
            }
            b + "]}"
        };
        let ids = |r: std::ops::Range<usize>| r.map(|i| format!("c{i}")).collect::<Vec<_>>();
        let parsed = |body: &str| parse("p", Family::OpenAiChat, body.as_bytes()).unwrap();
        let args = |j: usize| format!(r#"{{"n":{j}}}"#);
        // Over the cap: no key and no pairing at all.
        steps();
        assert!(parsed(&chat(1025, &ids(0..1025))).tool_result_keys.is_empty(), "1,025 answered calls");
        assert_eq!(steps(), 0);
        let p = parsed(&chat(200_000, &ids(0..200_000)));
        assert!(p.tool_result_keys.is_empty());
        assert_eq!((steps(), p.tool_result_ids.len()), (0, 200_000), "the id path reads the results as before");
        let mut o = crate::scope::Observations::default();
        o.emitted_call_keys.push_back(call_key(Family::OpenAiChat, "bash", 0, &args(0)).unwrap());
        let obs = crate::scope::RequestObs {
            req_id: "r".into(),
            model: "m".into(),
            family: Family::OpenAiChat,
            prefix_hash: "p".into(),
            head_bytes_hash: "h".into(),
            tools_sha256: "t".into(),
            session: None,
            tools: vec![],
        };
        o.on_request(obs.clone(), &p.tool_result_ids, &p.tool_result_keys);
        assert!(!o.tool_round_trip, "the emitted call at position 0, answered in a turn over the cap");
        // At the cap: 200,000 results that name no call, then the 1,024 answers in reverse order: one lookup each, and
        // each call's key at its own position. The same turn with the answers alone shows the round trip.
        let mut res = vec!["nope".to_string(); 200_000];
        res.extend(ids(0..1024).into_iter().rev());
        let p = parsed(&chat(1024, &res));
        assert_eq!(steps(), 201_024);
        let want: Vec<String> = (0..1024).rev().map(|j| call_key(Family::OpenAiChat, "bash", j, &args(j)).unwrap()).collect();
        assert_eq!(p.tool_result_keys, want);
        o.on_request(obs, &[], &parsed(&chat(1024, &ids(0..1))).tool_result_keys);
        assert!(o.tool_round_trip);
        // Gemini, by name: the k-th response named `f` answers the k-th call named `f`.
        let gemini = |calls: usize, answers: usize| {
            let fc = (0..calls).map(|i| format!(r#"{{"functionCall":{{"name":"f","args":{{"n":{i}}}}}}}"#)).collect::<Vec<_>>().join(",");
            let fr = vec![r#"{"functionResponse":{"name":"f","response":{}}}"#; answers].join(",");
            let body = format!(r#"{{"contents":[{{"role":"user","parts":[{{"text":"go"}}]}},{{"role":"model","parts":[{fc}]}},{{"role":"user","parts":[{fr}]}}]}}"#);
            parse_with("p", Family::Gemini, body.as_bytes(), Some("m")).unwrap().tool_result_keys
        };
        steps();
        assert!(gemini(1025, 1025).is_empty());
        assert_eq!(steps(), 0);
        let k = gemini(1024, 1029);
        assert_eq!(steps(), 1029);
        assert_eq!(k, (0..1024).map(|j| call_key(Family::Gemini, "f", j, &args(j)).unwrap()).collect::<Vec<_>>());
    }
}
