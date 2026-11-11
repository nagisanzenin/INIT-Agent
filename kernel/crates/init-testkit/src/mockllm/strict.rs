//! `--strict deepseek` protocol checks (testing.md §3.4.2). A violation is answered with HTTP 400
//! and an OpenAI-style error body, and recorded as `protocol_error`.

use super::Mode;
use super::dialect::{self, Dialect, ReplayRule};
use super::wire::{Family, ReqView, Role};
use serde_json::Value;
use std::collections::BTreeSet;

/// Headers that would carry credentials; the body never holds any (spec §3).
const CREDENTIAL_HEADERS: [&str; 3] = ["authorization", "x-api-key", "cookie"];

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// The first violation, if any. Header checks apply to every family; body checks to Chat.
pub fn check(mode: Mode, headers: &[(String, String)], view: &ReqView) -> Option<String> {
    if let Some(e) = check_headers(mode, headers) {
        return Some(e);
    }
    if view.family != Family::Chat || view.gemini.is_some() {
        return None;
    }
    let v = &view.value;
    if v.get("stream") != Some(&Value::Bool(true)) {
        return Some("stream must be true".into());
    }
    if !v.get("model").is_some_and(Value::is_string) {
        return Some("model missing".into());
    }
    if !v.get("messages").is_some_and(Value::is_array) {
        return Some("messages missing".into());
    }
    let tools_present = v
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if tools_present && !view.thinking_disabled {
        for (i, m) in view.msgs.iter().enumerate() {
            if m.role == Role::Assistant && !m.has_reasoning {
                return Some(format!(
                    "reasoning_content missing in assistant message {i}"
                ));
            }
        }
    }
    check_pairing(view)
}

/// The header half of [`check`]: credentials and `x-init-*` per mode.
pub fn check_headers(mode: Mode, headers: &[(String, String)]) -> Option<String> {
    match mode {
        Mode::Socket => {
            for h in CREDENTIAL_HEADERS {
                if header(headers, h).is_some() {
                    return Some(format!(
                        "credential header {h} reached the mock (socket mode)"
                    ));
                }
            }
            for h in ["x-init-session", "x-init-purpose"] {
                if header(headers, h).is_none() {
                    return Some(format!("{h} header missing (socket mode)"));
                }
            }
        }
        Mode::Upstream => {
            if let Some((k, _)) = headers.iter().find(|(k, _)| k.starts_with("x-init-")) {
                return Some(format!(
                    "{k} header reached the upstream (the proxy must strip x-init-*)"
                ));
            }
        }
    }
    None
}

/// The tool-result pairing half of [`check`] (every family's normalized view).
pub fn check_pairing(view: &ReqView) -> Option<String> {
    // Tool-result pairing: each tool message answers a call of the assistant message right before
    // its group, and every call is answered before anything else follows.
    let mut pending: Option<(usize, BTreeSet<String>)> = None;
    for (i, m) in view.msgs.iter().enumerate() {
        if m.role == Role::Tool {
            let id = m.tool_call_id.clone().unwrap_or_default();
            let answered = pending.as_mut().is_some_and(|(_, ids)| ids.remove(&id));
            if !answered {
                return Some(format!(
                    "tool message {i} answers unknown tool_call_id {id:?}"
                ));
            }
            continue;
        }
        if let Some((ai, ids)) = pending.take()
            && let Some(id) = ids.into_iter().next()
        {
            return Some(format!(
                "tool call {id} of assistant message {ai} is not answered"
            ));
        }
        if m.role == Role::Assistant && !m.call_ids.is_empty() {
            pending = Some((i, m.call_ids.iter().cloned().collect()));
        }
    }
    if let Some((ai, ids)) = pending
        && let Some(id) = ids.into_iter().next()
    {
        return Some(format!(
            "tool call {id} of assistant message {ai} is not answered"
        ));
    }
    None
}

/// The 400 body for a violation.
pub fn error_body(message: &str) -> Value {
    serde_json::json!({"error": {"message": message, "type": "invalid_request_error"}})
}

/// `--strict dialect` (PV-18): the request rules of dialect `d` (dialect.rs; providers-v2 §3.3.6): refused
/// fields, the output-limit field, `include_usage`, `tool_choice`, always-on thinking, reasoning replay and
/// id rules. Returns the refused parameter (if one) and the message.
pub fn check_dialect(d: &Dialect, view: &ReqView) -> Option<(Option<String>, String)> {
    let v = &view.value;
    for f in d.never_send {
        if v.get(*f).is_some() {
            return Some((
                Some(f.to_string()),
                format!(
                    "Unsupported parameter: '{f}' is not supported by this provider (mock dialect {}).",
                    d.id
                ),
            ));
        }
    }
    if let Some(want) = d.max_tokens_field {
        let other = if want == "max_tokens" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        if v.get(other).is_some() {
            return Some((
                Some(other.into()),
                format!(
                    "Unsupported parameter: '{other}' is not supported with this model. Use '{want}' instead."
                ),
            ));
        }
    }
    if d.require_include_usage
        && v.get("stream") == Some(&Value::Bool(true))
        && v.pointer("/stream_options/include_usage") != Some(&Value::Bool(true))
    {
        return Some((
            Some("stream_options".into()),
            "stream_options.include_usage must be true: this provider reports usage only with it (mock harness check)"
                .into(),
        ));
    }
    if let Some(tc) = v.get("tool_choice") {
        let ok = match tc {
            Value::String(s) => d.tool_choice.contains(&s.as_str()),
            _ => !d.tool_choice.is_empty() && d.tool_choice.contains(&"required"),
        };
        if !ok {
            return Some((
                Some("tool_choice".into()),
                format!("tool_choice {tc} is not supported by this provider"),
            ));
        }
    }
    for (k, want) in d.required {
        let want: Value = serde_json::from_str(want).unwrap_or(Value::Null);
        if v.get(*k) != Some(&want) {
            return Some((
                Some(k.to_string()),
                format!(
                    "{k} must be {want} on this provider (mock dialect {})",
                    d.id
                ),
            ));
        }
    }
    if d.thinking_always_on && view.thinking_disabled {
        return Some((
            Some("thinking".into()),
            "thinking cannot be disabled on this model".into(),
        ));
    }
    let msgs: &[Value] = v
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let tools_present = v
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    for (i, m) in msgs.iter().enumerate() {
        if m.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let has_calls = m
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let preserved = v.pointer("/thinking/clear_thinking") == Some(&Value::Bool(false));
        let field = match d.replay {
            ReplayRule::FieldWithTools(f) if tools_present && !view.thinking_disabled => Some(f),
            ReplayRule::FieldAlways(f) if !view.thinking_disabled => Some(f),
            ReplayRule::FieldIfPreserved(f) if preserved => Some(f),
            _ => None,
        };
        if let Some(f) = field
            && !m.get(f).is_some_and(Value::is_string)
        {
            return Some((
                Some("messages".into()),
                format!("{f} missing in assistant message {i}"),
            ));
        }
        if d.replay == ReplayRule::DetailsInToolLoops
            && has_calls
            && !m.get("reasoning_details").is_some_and(Value::is_array)
        {
            return Some((
                Some("messages".into()),
                format!(
                    "reasoning_details missing in assistant message {i} (required in tool loops)"
                ),
            ));
        }
    }
    if d.strict_ids {
        let ids = msgs.iter().flat_map(|m| {
            let calls = m
                .get("tool_calls")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            calls
                .into_iter()
                .filter_map(|c| c.get("id").and_then(Value::as_str).map(String::from))
                .chain(
                    m.get("tool_call_id")
                        .and_then(Value::as_str)
                        .map(String::from),
                )
        });
        for id in ids {
            if !dialect::id_ok(d.ids, &id) {
                return Some((
                    Some("messages".into()),
                    format!("Tool call id was {id} but must be a-z, A-Z, 0-9, with a length of 9."),
                ));
            }
        }
    }
    check_pairing(view).map(|e| (Some("messages".into()), e))
}

/// `--strict siwc` (PV-18): the ChatGPT-plan Responses rules of providers-v2 §3.3.3 and D-facts W-D-06
/// (`store: false`, `stream: true`, `input` an array without `system` items, none of the omitted fields,
/// function and custom tools only). Returns the parameter and the message.
pub fn check_siwc(view: &ReqView) -> Option<(String, String)> {
    let v = &view.value;
    if v.get("store") != Some(&Value::Bool(false)) {
        return Some(("store".into(), "store must be false on this route".into()));
    }
    if v.get("stream") != Some(&Value::Bool(true)) {
        return Some(("stream".into(), "stream must be true on this route".into()));
    }
    let Some(input) = v.get("input").and_then(Value::as_array) else {
        return Some((
            "input".into(),
            "input must be an array on this route".into(),
        ));
    };
    if input
        .iter()
        .any(|i| i.get("role").and_then(Value::as_str) == Some("system"))
    {
        return Some((
            "input".into(),
            "role \"system\" input items are not supported on this route; use instructions or a developer message"
                .into(),
        ));
    }
    // The omit list of lane D's D-facts.md W-D-06 (OpenAI's SIWC preview limits).
    for f in [
        "background",
        "conversation",
        "max_output_tokens",
        "max_tool_calls",
        "metadata",
        "moderation",
        "multi_agent",
        "previous_response_id",
        "prompt",
        "prompt_cache_retention",
        "safety_identifier",
        "temperature",
        "top_logprobs",
        "top_p",
        "truncation",
        "user",
    ] {
        if v.get(f).is_some() {
            return Some((
                f.into(),
                format!("Unsupported parameter: '{f}' is not supported on this route."),
            ));
        }
    }
    for t in v
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let ty = t.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(ty, "function" | "custom") {
            return Some((
                "tools".into(),
                format!("Tool type '{ty}' is not supported on this route."),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mockllm::wire::parse;
    use serde_json::json;

    fn hdrs(socket: bool) -> Vec<(String, String)> {
        if socket {
            vec![
                ("x-init-session".into(), "s".into()),
                ("x-init-purpose".into(), "turn".into()),
            ]
        } else {
            vec![]
        }
    }

    fn view(v: Value) -> ReqView {
        parse(Family::Chat, v.to_string().as_bytes()).unwrap()
    }

    fn base(messages: Value) -> Value {
        json!({"model": "deepseek-flash", "stream": true, "messages": messages,
               "tools": [{"type": "function", "function": {"name": "bash"}}]})
    }

    #[test]
    fn missing_reasoning_is_rejected_with_tools() {
        let v = view(base(json!([
            {"role": "system", "content": "S"},
            {"role": "user", "content": "u"},
            {"role": "assistant", "content": "hi"},
            {"role": "user", "content": "again"}
        ])));
        assert_eq!(
            check(Mode::Socket, &hdrs(true), &v).as_deref(),
            Some("reasoning_content missing in assistant message 2")
        );
    }

    #[test]
    fn missing_reasoning_is_fine_without_tools_or_with_thinking_disabled() {
        let msgs = json!([{"role": "user", "content": "u"}, {"role": "assistant", "content": "hi"}, {"role": "user", "content": "x"}]);
        let mut no_tools = base(msgs.clone());
        no_tools.as_object_mut().unwrap().remove("tools");
        assert_eq!(check(Mode::Socket, &hdrs(true), &view(no_tools)), None);
        let mut disabled = base(msgs);
        disabled["thinking"] = json!({"type": "disabled"});
        assert_eq!(check(Mode::Socket, &hdrs(true), &view(disabled)), None);
    }

    #[test]
    fn pairing_rules() {
        let call = |id: &str| {
            json!({"role": "assistant", "content": "", "reasoning_content": "r",
            "tool_calls": [{"id": id, "type": "function", "function": {"name": "bash", "arguments": "{}"}}]})
        };
        let ok = view(base(json!([{"role": "user", "content": "u"}, call("a"),
            {"role": "tool", "tool_call_id": "a", "content": "x"}, {"role": "user", "content": "steer"}])));
        assert_eq!(check(Mode::Socket, &hdrs(true), &ok), None);
        let wrong = view(base(json!([{"role": "user", "content": "u"}, call("a"),
            {"role": "tool", "tool_call_id": "b", "content": "x"}])));
        assert!(
            check(Mode::Socket, &hdrs(true), &wrong)
                .unwrap()
                .contains("unknown tool_call_id")
        );
        let unanswered = view(base(
            json!([{"role": "user", "content": "u"}, call("a"), {"role": "user", "content": "x"}]),
        ));
        assert!(
            check(Mode::Socket, &hdrs(true), &unanswered)
                .unwrap()
                .contains("not answered")
        );
        let dangling = view(base(json!([{"role": "user", "content": "u"}, call("a")])));
        assert!(
            check(Mode::Socket, &hdrs(true), &dangling)
                .unwrap()
                .contains("not answered")
        );
        let dup = view(base(json!([{"role": "user", "content": "u"}, call("a"),
            {"role": "tool", "tool_call_id": "a", "content": "x"}, {"role": "tool", "tool_call_id": "a", "content": "x"}])));
        assert!(check(Mode::Socket, &hdrs(true), &dup).is_some());
    }

    #[test]
    fn header_rules() {
        let v = view(base(json!([{"role": "user", "content": "u"}])));
        assert_eq!(check(Mode::Socket, &hdrs(true), &v), None);
        assert!(
            check(Mode::Socket, &hdrs(false), &v)
                .unwrap()
                .contains("x-init-session")
        );
        let mut with_auth = hdrs(true);
        with_auth.push(("authorization".into(), "Bearer x".into()));
        assert!(
            check(Mode::Socket, &with_auth, &v)
                .unwrap()
                .contains("authorization")
        );
        assert_eq!(check(Mode::Upstream, &[], &v), None);
        assert!(
            check(Mode::Upstream, &hdrs(true), &v)
                .unwrap()
                .contains("x-init-session")
        );
    }

    #[test]
    fn stream_and_model_required() {
        let mut v = base(json!([{"role": "user", "content": "u"}]));
        v["stream"] = json!(false);
        assert_eq!(
            check(Mode::Upstream, &[], &view(v)).as_deref(),
            Some("stream must be true")
        );
        let mut v = base(json!([{"role": "user", "content": "u"}]));
        v.as_object_mut().unwrap().remove("model");
        assert_eq!(
            check(Mode::Upstream, &[], &view(v)).as_deref(),
            Some("model missing")
        );
    }
}
