//! Messages ↔ Gemini `Content` (providers-v2 §3.3.5): the request's `contents` from normalized
//! messages. The decoder (`super::GenDecoder`) keeps each model turn's parts as the native replay.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::model::{AssistantMessage, ContentBlock, Message, ModelInfo, ToolResult};
use crate::provider::handoff::NO_VISIBLE_OUTPUT;

/// Call ids the decoder makes up when Gemini sends none (W-A-04): `gc_<response id>_<index>`. A
/// response to such a call carries the name only, as the call did.
pub const SYNTH_ID_PREFIX: &str = "gc_";

fn user_parts(content: &[ContentBlock]) -> Vec<Value> {
    content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } if !text.is_empty() => Some(json!({"text": text})),
            ContentBlock::Image { media_type, data_b64 } => {
                Some(json!({"inlineData": {"data": data_b64, "mimeType": media_type}}))
            }
            _ => None,
        })
        .collect()
}

/// A model turn: its own native parts when this model wrote them (the handoff filter keeps only
/// those), signatures and all, verbatim; else its text and calls rebuilt, without signatures, which
/// Gemini accepts outside the current turn (W-A-03).
fn model_parts(a: &AssistantMessage) -> Vec<Value> {
    for b in &a.content {
        if let ContentBlock::Thinking(t) = b
            && let Some(Value::Array(parts)) = &t.native
            && !parts.is_empty()
        {
            return parts.clone();
        }
    }
    let mut out = Vec::new();
    for b in &a.content {
        match b {
            ContentBlock::Text { text } if !text.is_empty() => out.push(json!({"text": text})),
            ContentBlock::ToolCall(c) => {
                let mut fc = json!({"args": c.input, "name": c.name});
                if !c.id.starts_with(SYNTH_ID_PREFIX) {
                    fc["id"] = c.id.clone().into();
                }
                out.push(json!({"functionCall": fc}));
            }
            _ => {}
        }
    }
    if out.is_empty() {
        out.push(json!({"text": NO_VISIBLE_OUTPUT}));
    }
    out
}

fn function_response(r: &ToolResult, name: &str) -> Value {
    let text: String = r
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let key = if r.is_error { "error" } else { "output" };
    let mut fr = json!({"name": name, "response": {key: text}});
    if !r.call_id.starts_with(SYNTH_ID_PREFIX) {
        fr["id"] = r.call_id.clone().into();
    }
    json!({"functionResponse": fr})
}

/// The `contents` array. The user-side messages between two model turns become one `user` Content:
/// a `functionResponse` part per result (with its images after it), then the text of steers and
/// notes (§3.3.11: notes are user text on Gemini). A request never ends with a model turn.
pub fn contents(msgs: &[Message], _info: &ModelInfo) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut user: Vec<Value> = Vec::new();
    let mut names: BTreeMap<String, String> = BTreeMap::new(); // call id → name, from the last turn
    let flush = |out: &mut Vec<Value>, user: &mut Vec<Value>| {
        if !user.is_empty() {
            out.push(json!({"parts": std::mem::take(user), "role": "user"}));
        }
    };
    for m in msgs {
        match m {
            Message::User { content } => user.extend(user_parts(content)),
            Message::Note { text } => user.push(json!({"text": text})),
            Message::ToolResults(rs) => {
                for r in rs {
                    let name = names.get(&r.call_id).map(String::as_str).unwrap_or("");
                    user.push(function_response(r, name));
                    user.extend(user_parts(&r.content).into_iter().filter(|p| p.get("inlineData").is_some()));
                }
            }
            Message::Assistant(a) => {
                flush(&mut out, &mut user);
                names = a.tool_calls().map(|c| (c.id.clone(), c.name.clone())).collect();
                out.push(json!({"parts": model_parts(a), "role": "model"}));
            }
        }
    }
    flush(&mut out, &mut user);
    out
}
