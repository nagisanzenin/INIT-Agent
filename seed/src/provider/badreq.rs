//! `INIT_TEST_BAD_REQUEST=<n>` (boot.md §4.1; providers-v2 §3.10.1 L6): in test mode only, the body
//! sends one request the provider must refuse with a 400, to check that the refusal is classified,
//! not retried, and costs nothing. Armed once at boot from `Vars::test_count`, which is None outside
//! test mode, so a normal body never arms it and `apply` does nothing.
//!
//! It fires once, on the n-th request this body process sends or the first later one it can change
//! (a Chat Completions request with no assistant tool-call turn has nothing to corrupt yet). The
//! corrupted body is valid JSON that the kernel proxy's and the Root's request inspection pass
//! unchanged (neither reads `messages`, `input` or `reasoning_content`):
//! - Chat Completions: `reasoning_content` is removed from every assistant message with `tool_calls`
//!   (DeepSeek's thinking mode requires it on those turns);
//! - Messages: `messages` becomes a string; Responses: `input` becomes a number.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use serde_json::Value;

use super::http::HttpRequest;
use crate::context::model::Api;

/// The process-wide hook; armed only by `arm`.
static HOOK: Hook = Hook::new();

/// Boot only, in test mode only (`boot::run`).
pub fn arm(n: u32) {
    HOOK.arm(n);
}

/// Called by the transport on every request this body sends, before the first attempt.
pub fn apply(api: Api, req: &mut HttpRequest) {
    if let Some(body) = HOOK.next(api, &req.body) {
        req.body = body;
    }
}

/// The counter and the once-only flag (a struct, so tests use their own instead of the global).
struct Hook {
    armed: OnceLock<u32>,
    sent: AtomicU32,
    fired: AtomicBool,
}

impl Hook {
    const fn new() -> Hook {
        Hook { armed: OnceLock::new(), sent: AtomicU32::new(0), fired: AtomicBool::new(false) }
    }

    fn arm(&self, n: u32) {
        let _ = self.armed.set(n);
    }

    /// The replacement body for this request, if this is the one to corrupt.
    fn next(&self, api: Api, body: &[u8]) -> Option<Vec<u8>> {
        let &n = self.armed.get()?;
        let index = self.sent.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        if index < n || self.fired.load(Ordering::SeqCst) {
            return None;
        }
        let bad = corrupt(api, body)?;
        (!self.fired.swap(true, Ordering::SeqCst)).then_some(bad)
    }
}

/// The corrupted body, or None when there is nothing to corrupt (or the body is not a JSON object).
pub fn corrupt(api: Api, body: &[u8]) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let o = v.as_object_mut()?;
    match api {
        Api::ChatCompletions => {
            let mut changed = false;
            for m in o.get_mut("messages")?.as_array_mut()? {
                let Some(m) = m.as_object_mut() else { continue };
                let tool_turn = m.get("role").and_then(Value::as_str) == Some("assistant")
                    && m.get("tool_calls").and_then(Value::as_array).is_some_and(|c| !c.is_empty());
                if tool_turn && m.remove("reasoning_content").is_some() {
                    changed = true;
                }
            }
            if !changed {
                return None;
            }
        }
        Api::Messages => {
            o.get("messages")?;
            o.insert("messages".into(), Value::String("pv19 L6: messages must be an array".into()));
        }
        Api::Responses => {
            o.get("input")?;
            o.insert("input".into(), Value::from(19));
        }
        Api::GeminiGenerate => return None,
    }
    serde_json::to_vec(&v).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bytes(v: Value) -> Vec<u8> {
        serde_json::to_vec(&v).unwrap()
    }

    fn chat() -> Value {
        json!({"model": "deepseek-flash", "stream": true, "max_tokens": 64, "messages": [
            {"role": "system", "content": "s"},
            {"role": "user", "content": "u"},
            {"role": "assistant", "content": "", "reasoning_content": "r1",
             "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "c1", "content": "ok"},
            {"role": "assistant", "content": "done", "reasoning_content": "r2"},
        ]})
    }

    /// Chat Completions: only the tool-call turns lose `reasoning_content`; everything else stays.
    #[test]
    fn chat_drops_reasoning_on_tool_turns_only() {
        let out: Value = serde_json::from_slice(&corrupt(Api::ChatCompletions, &bytes(chat())).unwrap()).unwrap();
        let mut want = chat();
        want["messages"][2].as_object_mut().unwrap().remove("reasoning_content");
        assert_eq!(out, want);
        assert_eq!(out["messages"][4]["reasoning_content"], "r2");
        // no tool-call turn with reasoning: nothing to corrupt
        let mut plain = chat();
        plain["messages"][2].as_object_mut().unwrap().remove("reasoning_content");
        assert_eq!(corrupt(Api::ChatCompletions, &bytes(plain)), None);
        let mut empty_calls = chat();
        empty_calls["messages"][2]["tool_calls"] = json!([]);
        assert_eq!(corrupt(Api::ChatCompletions, &bytes(empty_calls)), None);
    }

    /// Messages and Responses: valid JSON, the list replaced by a wrong-typed value; every field the
    /// kernel and the Root inspect (`model`, `stream`, the output cap, `tools`, `store`) unchanged.
    #[test]
    fn messages_and_responses_get_a_wrong_typed_list() {
        let m = json!({"model": "deepseek-flash", "stream": true, "max_tokens": 64, "system": [], "tools": [],
                       "messages": [{"role": "user", "content": "u"}]});
        let out: Value = serde_json::from_slice(&corrupt(Api::Messages, &bytes(m.clone())).unwrap()).unwrap();
        assert!(out["messages"].is_string());
        for k in ["model", "stream", "max_tokens", "system", "tools"] {
            assert_eq!(out[k], m[k], "{k}");
        }
        let r = json!({"model": "deepseek-flash", "stream": true, "store": false, "max_output_tokens": 64,
                       "input": [{"role": "user", "content": "u"}]});
        let out: Value = serde_json::from_slice(&corrupt(Api::Responses, &bytes(r.clone())).unwrap()).unwrap();
        assert!(out["input"].is_number());
        for k in ["model", "stream", "store", "max_output_tokens"] {
            assert_eq!(out[k], r[k], "{k}");
        }
        // a body without the list, a non-object body, or not JSON: untouched
        assert_eq!(corrupt(Api::Messages, &bytes(json!({"model": "m"}))), None);
        assert_eq!(corrupt(Api::Responses, b"[1]"), None);
        assert_eq!(corrupt(Api::Responses, b"not json"), None);
        assert_eq!(corrupt(Api::GeminiGenerate, &bytes(json!({"contents": []}))), None);
    }

    /// Armed with n: requests before the n-th pass; the n-th (or the first later one that has
    /// something to corrupt) is corrupted; every later request passes. Exactly once.
    #[test]
    fn armed_hook_fires_once_at_the_nth_request() {
        let ok = bytes(json!({"model": "m", "max_tokens": 64, "messages": [{"role": "user", "content": "u"}]}));
        let h = Hook::new();
        h.arm(3);
        h.arm(9); // the first arming wins
        assert_eq!(h.next(Api::Messages, &ok), None, "request 1");
        assert_eq!(h.next(Api::Messages, &ok), None, "request 2");
        assert!(h.next(Api::Messages, &ok).is_some(), "request 3");
        for i in 4..8 {
            assert_eq!(h.next(Api::Messages, &ok), None, "request {i}");
        }
        // Chat Completions: the 2nd request has no tool-call turn yet, so the 3rd is corrupted
        let mut plain = chat();
        plain["messages"] = json!([{"role": "user", "content": "u"}]);
        let h = Hook::new();
        h.arm(2);
        assert_eq!(h.next(Api::ChatCompletions, &bytes(chat())), None, "request 1");
        assert_eq!(h.next(Api::ChatCompletions, &bytes(plain)), None, "request 2: nothing to corrupt");
        assert!(h.next(Api::ChatCompletions, &bytes(chat())).is_some(), "request 3");
        assert_eq!(h.next(Api::ChatCompletions, &bytes(chat())), None, "request 4");
    }

    /// Not armed (every normal body: `arm` is only reached from `Vars::test_count`, None outside
    /// test mode): no request is ever changed, the global hook included (no unit test arms it).
    #[test]
    fn unarmed_hook_changes_nothing() {
        let h = Hook::new();
        for api in [Api::ChatCompletions, Api::Messages, Api::Responses] {
            for _ in 0..3 {
                assert_eq!(h.next(api, &bytes(chat())), None);
            }
        }
        assert!(HOOK.armed.get().is_none());
        let body = bytes(json!({"model": "m", "messages": chat()["messages"], "input": []}));
        for api in [Api::ChatCompletions, Api::Messages, Api::Responses] {
            let mut req = HttpRequest { path: "/deepseek/x".into(), headers: vec![], body: body.clone() };
            apply(api, &mut req);
            assert_eq!(req.body, body);
        }
    }
}
