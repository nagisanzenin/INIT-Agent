//! `--strict thinking-binding` (PV-18, for the history-edit tests HE-01…06 of docs/providers-v2.md §8).
//!
//! **Messages** (Claude 5.x preserved thinking: body/provider.md §3.8.2, log-context.md §3.10.2; the rules
//! lane D verified, build/status/lanes-060/D-facts.md W-A-27 and W-A-30). A thinking block is bound to the
//! model and to the exact earlier `system`, `tools` and messages. In this mode the mock signs every thinking
//! block it streams `mock-sig-<n>-<k>-<model>-<prefix>`: `k` is the block's place in the chain of thinking
//! blocks (the previous kept block's `k` + 1, or 0), `model` a hash of the model, `prefix` a hash of `system`,
//! `tools` and every earlier message with its thinking blocks removed. It then checks every request
//! statelessly:
//! - a signature it did not issue: 400 "Invalid `signature` in `thinking` block" (corrupt; never dropped);
//! - a block from another model: always dropped, listed in `message_start.message.input_transformations`
//!   with `reason: model_binding_mismatch`;
//! - a block whose prefix changed (an edited, masked or compacted earlier message, a rebuilt `system` or
//!   `tools`), or kept after a removed middle block (removing blocks from the start, from the end, or all of
//!   them is valid; removing one in the middle is not): with `thinking.block_binding.prefix_mismatch_behavior:
//!   "drop_block"` it and every thinking block after it are dropped (`reason: prefix_binding_mismatch`);
//!   otherwise (`"error"`, or no `block_binding`, as for accounts created on or after 2026-08-31) 400
//!   "Invalid `signature` in `thinking` block. The block is bound to a different conversation …";
//! - an open tool round (the request ends with `tool_result`s) whose assistant message was streamed with a
//!   thinking block must still start with it, kept: 400 "… blocks in the latest assistant message cannot be
//!   modified" otherwise. The mock marks such rounds by suffixing their tool_use ids with [`TOOL_SUFFIX`];
//! - `thinking.block_binding` without `anthropic-beta: thinking-binding-controls-2026-08-01`: 400 "Extra inputs
//!   are not permitted"; with a thinking type other than `adaptive`: 400.
//!
//! **Gemini generateContent** (D-facts W-A-01/02): only the current turn is validated (everything after the
//! newest `user` content with a text part): in it, the first `functionCall` part of each model step must
//! return its `thoughtSignature` exactly as streamed (`mock-ts-<m>` for the m-th model content of the
//! request), else 400 `INVALID_ARGUMENT` "… is missing a `thought_signature` …". The documented skip values
//! are accepted.
//!
//! The leading texts of the 400s are the vendors' (D-facts); the rest is the mock's.

use super::canon;
use serde_json::{Value, json};

/// The binding-controls beta (body/provider.md §3.8.2).
pub const BETA: &str = "thinking-binding-controls-2026-08-01";
/// Appended to the tool_use ids of a reply that carries a thinking block.
pub const TOOL_SUFFIX: &str = "_t";
/// The signature values Gemini documents for function calls it did not generate (D-facts W-A-03).
pub const GEMINI_SKIP: [&str; 2] = [
    "skip_thought_signature_validator",
    "context_engineering_is_the_way_to_go",
];

fn is_thinking(b: &Value) -> bool {
    matches!(
        b.get("type").and_then(Value::as_str),
        Some("thinking" | "redacted_thinking")
    )
}

/// `m` without its thinking blocks.
fn strip_thinking(m: &Value) -> Value {
    let mut m = m.clone();
    if let Some(blocks) = m.get_mut("content").and_then(Value::as_array_mut) {
        blocks.retain(|b| !is_thinking(b));
    }
    m
}

fn hex16(s: &str, len: usize) -> String {
    super::sha256_hex(s.as_bytes())[..len].to_string()
}

/// The prefix hash of a reply at message index `upto`: `system`, `tools`, then `messages[..upto]` without
/// thinking blocks, in canonical JSON. 16 hex digits.
pub fn prefix_hash(v: &Value, upto: usize) -> String {
    let mut buf = String::new();
    for k in ["system", "tools"] {
        canon::write(&mut buf, v.get(k).unwrap_or(&Value::Null));
        buf.push('\n');
    }
    let msgs = v.get("messages").and_then(Value::as_array);
    for m in msgs.into_iter().flatten().take(upto) {
        canon::write(&mut buf, &strip_thinking(m));
        buf.push('\n');
    }
    hex16(&buf, 16)
}

fn model_hash(v: &Value) -> String {
    hex16(v.get("model").and_then(Value::as_str).unwrap_or(""), 8)
}

/// One parsed mock signature.
struct Sig<'a> {
    k: u64,
    model: &'a str,
    prefix: &'a str,
}

fn parse_sig(sig: &str) -> Option<Sig<'_>> {
    let mut it = sig.strip_prefix("mock-sig-")?.split('-');
    let (n, k, model, prefix) = (it.next()?, it.next()?, it.next()?, it.next()?);
    let hex = |s: &str, l| s.len() == l && s.bytes().all(|b| b.is_ascii_hexdigit());
    (it.next().is_none() && n.parse::<u64>().is_ok() && hex(model, 8) && hex(prefix, 16)).then_some(
        Sig {
            k: k.parse().ok()?,
            model,
            prefix,
        },
    )
}

fn sig_of(b: &Value) -> &str {
    b.get("signature")
        .or_else(|| b.get("data"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// The signature the mock streams for reply `n` of request `v` (its reply lands at index `messages.len()`).
pub fn signature(v: &Value, n: usize) -> String {
    let msgs: &[Value] = v
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    // The chain place: one past the newest thinking block in the request that carries a mock signature.
    let k = msgs
        .iter()
        .rev()
        .flat_map(|m| {
            let mut blocks = m
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            blocks.reverse();
            blocks
        })
        .filter(is_thinking)
        .find_map(|b| parse_sig(sig_of(&b)).map(|s| s.k + 1))
        .unwrap_or(0);
    format!(
        "mock-sig-{n}-{k}-{}-{}",
        model_hash(v),
        prefix_hash(v, msgs.len())
    )
}

/// Anthropic's error body.
pub fn anthropic_error(message: &str) -> Value {
    json!({"error": {"message": message, "type": "invalid_request_error"}, "type": "error"})
}

/// Check a Messages request. `Ok` holds the `input_transformations` entries (dropped blocks); `Err` the
/// 400 message.
pub fn check_messages(headers: &[(String, String)], v: &Value) -> Result<Vec<Value>, String> {
    let binding = v.pointer("/thinking/block_binding");
    if binding.is_some() {
        let beta = headers
            .iter()
            .filter(|(k, _)| k == "anthropic-beta")
            .any(|(_, val)| val.split(',').any(|b| b.trim() == BETA));
        if !beta {
            return Err("thinking.block_binding: Extra inputs are not permitted".into());
        }
        if v.pointer("/thinking/type").and_then(Value::as_str) != Some("adaptive") {
            return Err(
                "thinking.block_binding: only allowed with thinking.type \"adaptive\"".into(),
            );
        }
    }
    let drop = match binding
        .and_then(|b| b.get("prefix_mismatch_behavior"))
        .map(|x| x.as_str())
    {
        None | Some(Some("error")) => false,
        Some(Some("drop_block")) => true,
        _ => {
            return Err(
                "thinking.block_binding.prefix_mismatch_behavior: Input should be 'error' or 'drop_block'"
                    .into(),
            );
        }
    };
    let msgs: &[Value] = v
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let model = model_hash(v);
    let mut dropped = Vec::new();
    // (message index, content index) of the blocks that survive.
    let mut kept: Vec<(usize, usize)> = Vec::new();
    let mut prev_k: Option<u64> = None;
    // Under drop_block, a failing block drops every thinking block after it.
    let mut dropping = false;
    for (i, m) in msgs.iter().enumerate() {
        if m.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let blocks = m.get("content").and_then(Value::as_array);
        for (j, b) in blocks.into_iter().flatten().enumerate() {
            if !is_thinking(b) {
                continue;
            }
            let Some(sig) = parse_sig(sig_of(b)) else {
                return Err(format!(
                    "messages.{i}.content.{j}: Invalid `signature` in `thinking` block"
                ));
            };
            let path = format!("messages.{i}.content.{j}");
            if sig.model != model {
                dropped.push(json!({"path": path, "reason": "model_binding_mismatch", "type": "thinking_dropped"}));
                continue;
            }
            let chained = prev_k.is_none_or(|p| sig.k == p + 1);
            let bound = sig.prefix == prefix_hash(v, i) && chained;
            if dropping || !bound {
                if !drop {
                    return Err(format!(
                        "{path}: Invalid `signature` in `thinking` block. The block is bound to a different \
                         conversation (the system prompt, tools or an earlier message changed, or a block before \
                         it was removed)."
                    ));
                }
                dropping = true;
                dropped.push(json!({"path": path, "reason": "prefix_binding_mismatch", "type": "thinking_dropped"}));
                continue;
            }
            prev_k = Some(sig.k);
            kept.push((i, j));
        }
    }
    let thinking_on = v.pointer("/thinking/type").and_then(Value::as_str) != Some("disabled");
    // The latest assistant message and the first message after it that is not a mid-conversation
    // `system` note (INIT puts its harness notes after the tool results on Claude).
    let role = |m: &Value| m.get("role").and_then(Value::as_str).map(str::to_string);
    let latest = msgs
        .iter()
        .rposition(|m| role(m).as_deref() == Some("assistant"));
    let after = latest.and_then(|i| {
        msgs[i + 1..]
            .iter()
            .find(|m| role(m).as_deref() != Some("system"))
    });
    if thinking_on
        && let (Some(i), Some(last)) = (latest, after)
        && open_round(&msgs[i], last)
    {
        let a = &msgs[i];
        let first = a
            .get("content")
            .and_then(Value::as_array)
            .and_then(|b| b.first());
        if !(first.is_some_and(is_thinking) && kept.contains(&(i, 0))) {
            return Err(format!(
                "messages.{i}.content.0: `thinking` or `redacted_thinking` blocks in the latest assistant message \
                 cannot be modified. The open tool round must return its thinking block unchanged."
            ));
        }
    }
    Ok(dropped)
}

/// `a` opened a tool round with a thinking block (its tool_use ids carry [`TOOL_SUFFIX`]) and `last` returns
/// its results.
fn open_round(a: &Value, last: &Value) -> bool {
    let blocks = |m: &Value| -> Vec<Value> {
        m.get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    a.get("role").and_then(Value::as_str) == Some("assistant")
        && last.get("role").and_then(Value::as_str) == Some("user")
        && blocks(last)
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        && blocks(a).iter().any(|b| {
            b.get("type").and_then(Value::as_str) == Some("tool_use")
                && b.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.ends_with(TOOL_SUFFIX))
        })
}

/// Gemini's 400 body.
pub fn gemini_error(message: &str) -> Value {
    json!({"error": {"code": 400, "message": message, "status": "INVALID_ARGUMENT"}})
}

/// Check a generateContent request: in the current turn, the first `functionCall` part of each model
/// content carries the signature streamed with it. `Err` holds the 400 message.
pub fn check_gemini(v: &Value) -> Result<(), String> {
    let contents: &[Value] = v
        .get("contents")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let is_text_user = |c: &Value| {
        c.get("role").and_then(Value::as_str) != Some("model")
            && c.get("parts")
                .and_then(Value::as_array)
                .is_some_and(|ps| ps.iter().any(|p| p.get("text").is_some()))
    };
    let turn_start = contents.iter().rposition(is_text_user).map_or(0, |i| i + 1);
    let mut m = 0usize;
    for (k, c) in contents.iter().enumerate() {
        if c.get("role").and_then(Value::as_str) != Some("model") {
            continue;
        }
        let this = m;
        m += 1;
        if k < turn_start {
            continue;
        }
        let parts = c.get("parts").and_then(Value::as_array);
        let Some(p) = parts
            .into_iter()
            .flatten()
            .find(|p| p.get("functionCall").is_some())
        else {
            continue;
        };
        let name = p
            .pointer("/functionCall/name")
            .and_then(Value::as_str)
            .unwrap_or("");
        match p.get("thoughtSignature").and_then(Value::as_str) {
            None => {
                return Err(format!(
                    "Function call is missing a `thought_signature` in functionCall parts. This is required for \
                     tools to work correctly. Additional data, function call `default_api:{name}`, position {k}."
                ));
            }
            Some(s) if GEMINI_SKIP.contains(&s) => {}
            Some(s) if s != super::render::gemini_signature(this) => {
                return Err(format!("Corrupted thought signature at contents[{k}]."));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr() -> Vec<(String, String)> {
        vec![("anthropic-beta".into(), BETA.into())]
    }

    fn req(messages: Value, mode: &str) -> Value {
        json!({"max_tokens": 100, "messages": messages, "model": "claude-mock", "stream": true,
               "system": [{"text": "S", "type": "text"}], "tools": [{"input_schema": {}, "name": "bash"}],
               "thinking": {"block_binding": {"prefix_mismatch_behavior": mode}, "type": "adaptive"}})
    }

    fn n_of(r: &Value) -> usize {
        r["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "assistant")
            .count()
    }

    /// The reply the mock streamed for `r`: a thinking block and one tool call.
    fn call_reply(r: &Value) -> Value {
        let n = n_of(r);
        json!({"content": [{"signature": signature(r, n), "thinking": "", "type": "thinking"},
                           {"id": format!("toolu_mock{n}_0{TOOL_SUFFIX}"), "input": {"command": "ls"}, "name": "bash", "type": "tool_use"}],
               "role": "assistant"})
    }

    /// The reply the mock streamed for `r`: a thinking block and text.
    fn text_reply(r: &Value) -> Value {
        let n = n_of(r);
        json!({"content": [{"signature": signature(r, n), "thinking": "", "type": "thinking"},
                           {"text": "done", "type": "text"}], "role": "assistant"})
    }

    fn result(id: &str, out: &str) -> Value {
        json!({"content": [{"content": out, "tool_use_id": id, "type": "tool_result"}], "role": "user"})
    }

    /// user, (thinking + call, result) × rounds.
    fn rounds(n: usize, mode: &str) -> Vec<Value> {
        let mut msgs = vec![json!({"content": "go", "role": "user"})];
        for i in 0..n {
            let r = req(Value::Array(msgs.clone()), mode);
            assert_eq!(check_messages(&hdr(), &r), Ok(vec![]), "round {i}");
            msgs.push(call_reply(&r));
            msgs.push(result(
                &format!("toolu_mock{i}_0{TOOL_SUFFIX}"),
                &format!("out {i}"),
            ));
        }
        msgs
    }

    #[test]
    fn unchanged_history_and_valid_strips_are_accepted() {
        let msgs = rounds(3, "error");
        assert_eq!(
            check_messages(&hdr(), &req(Value::Array(msgs.clone()), "error")),
            Ok(vec![])
        );
        // Strip from the start: rounds 0 and 1 lose their blocks, the open round keeps its own.
        let mut start = msgs.clone();
        start[1] = strip_thinking(&start[1]);
        start[3] = strip_thinking(&start[3]);
        assert_eq!(
            check_messages(&hdr(), &req(Value::Array(start.clone()), "error")),
            Ok(vec![])
        );
        // A new block after a strip from the start continues the chain.
        let r = req(Value::Array(start.clone()), "error");
        start.push(text_reply(&r));
        start.push(json!({"content": "next", "role": "user"}));
        assert_eq!(
            check_messages(&hdr(), &req(Value::Array(start), "error")),
            Ok(vec![])
        );
    }

    #[test]
    fn a_removed_middle_block_is_refused() {
        let mut msgs = rounds(3, "error");
        msgs[3] = strip_thinking(&msgs[3]);
        let e = check_messages(&hdr(), &req(Value::Array(msgs), "error")).unwrap_err();
        assert!(
            e.starts_with(
                "messages.5.content.0: Invalid `signature` in `thinking` block. The block is bound"
            ),
            "{e}"
        );
    }

    #[test]
    fn he02_mask_inside_an_open_round() {
        let mut msgs = rounds(2, "error");
        // Mask the first round's output: the open round's block is bound to the old prefix.
        msgs[2] = result("toolu_mock0_0_t", "[init:masked]");
        let e = check_messages(&hdr(), &req(Value::Array(msgs.clone()), "error")).unwrap_err();
        assert!(e.contains("bound to a different conversation"), "{e}");
        let unbound = {
            let mut v = req(Value::Array(msgs.clone()), "error");
            v["thinking"]
                .as_object_mut()
                .unwrap()
                .remove("block_binding");
            v
        };
        assert!(
            check_messages(&[], &unbound).is_err(),
            "enforced without the beta too"
        );
        // drop_block drops it; the open round then lacks its block.
        let e = check_messages(&hdr(), &req(Value::Array(msgs.clone()), "drop_block")).unwrap_err();
        assert!(e.contains("cannot be modified"), "{e}");
        // Stripping every block (strip_thinking_before_epoch) without round-close: the same 400.
        for i in [1, 3] {
            msgs[i] = strip_thinking(&msgs[i]);
        }
        let e = check_messages(&hdr(), &req(Value::Array(msgs), "error")).unwrap_err();
        assert!(e.contains("cannot be modified"), "{e}");
    }

    /// A trailing mid-conversation `system` note (INIT's harness notes on Claude) does not hide the open
    /// round (found by lane BODY's HE-02 negative control).
    #[test]
    fn open_round_rule_looks_past_trailing_system_notes() {
        let mut msgs = rounds(2, "error");
        for i in [1, 3] {
            msgs[i] = strip_thinking(&msgs[i]);
        }
        msgs.push(json!({"content": "[init:signals] L0", "role": "system"}));
        let e = check_messages(&hdr(), &req(Value::Array(msgs.clone()), "error")).unwrap_err();
        assert!(
            e.starts_with("messages.3.content.0:") && e.contains("cannot be modified"),
            "{e}"
        );
        // With the round's block kept, the same request is accepted.
        let mut ok = rounds(2, "error");
        ok.push(json!({"content": "[init:signals] L0", "role": "system"}));
        assert_eq!(
            check_messages(&hdr(), &req(Value::Array(ok), "error")),
            Ok(vec![])
        );
    }

    #[test]
    fn he01_round_close_is_accepted() {
        let mut msgs = rounds(2, "error");
        msgs[2] = result("toolu_mock0_0_t", "[init:masked]");
        for i in [1, 3] {
            msgs[i] = strip_thinking(&msgs[i]);
        }
        // Round-close (providers-v2 §3.3.12): the open round flattened, the request ends with a user message.
        msgs[3] = json!({"content": [{"text": "[called bash {\"command\":\"ls\"}]", "type": "text"}], "role": "assistant"});
        msgs[4] = json!({"content": [{"text": "[result of bash (toolu_mock1_0_t)]\nout 1", "type": "text"}], "role": "user"});
        let r = req(Value::Array(msgs.clone()), "error");
        assert_eq!(check_messages(&hdr(), &r), Ok(vec![]));
        // The new block binds to the new prefix and starts the chain again.
        msgs.push(call_reply(&r));
        msgs.push(result("toolu_mock2_0_t", "out 2"));
        assert_eq!(
            check_messages(&hdr(), &req(Value::Array(msgs), "error")),
            Ok(vec![])
        );
    }

    #[test]
    fn drop_block_reports_closed_rounds_and_model_switches() {
        let mut msgs = vec![json!({"content": "go", "role": "user"})];
        let r = req(Value::Array(msgs.clone()), "drop_block");
        msgs.push(text_reply(&r));
        msgs.push(json!({"content": "next", "role": "user"}));
        msgs[0] = json!({"content": "go (edited)", "role": "user"});
        let t = check_messages(&hdr(), &req(Value::Array(msgs.clone()), "drop_block")).unwrap();
        assert_eq!(
            t,
            vec![
                json!({"path": "messages.1.content.0", "reason": "prefix_binding_mismatch", "type": "thinking_dropped"})
            ]
        );
        // Another model: dropped even in error mode.
        msgs[0] = json!({"content": "go", "role": "user"});
        let mut other = req(Value::Array(msgs), "error");
        other["model"] = json!("claude-other");
        let t = check_messages(&hdr(), &other).unwrap();
        assert_eq!(t[0]["reason"], "model_binding_mismatch");
    }

    #[test]
    fn signatures_beta_and_thinking_type_are_checked() {
        let msgs = json!([{"content": "go", "role": "user"},
            {"content": [{"signature": "EqQBCkgIAxAB", "thinking": "", "type": "thinking"}], "role": "assistant"},
            {"content": "x", "role": "user"}]);
        let e = check_messages(&hdr(), &req(msgs.clone(), "drop_block")).unwrap_err();
        assert_eq!(
            e, "messages.1.content.0: Invalid `signature` in `thinking` block",
            "corrupt: never dropped"
        );
        let e = check_messages(
            &[],
            &req(json!([{"content": "go", "role": "user"}]), "error"),
        )
        .unwrap_err();
        assert!(e.contains("Extra inputs are not permitted"), "{e}");
        let e = check_messages(&hdr(), &req(json!([]), "maybe")).unwrap_err();
        assert!(e.contains("prefix_mismatch_behavior"), "{e}");
        let mut enabled = req(json!([]), "error");
        enabled["thinking"]["type"] = json!("enabled");
        assert!(
            check_messages(&hdr(), &enabled)
                .unwrap_err()
                .contains("adaptive")
        );
    }

    #[test]
    fn gemini_current_turn_signatures() {
        let call = |sig: Option<&str>| {
            let mut p = json!({"functionCall": {"args": {}, "id": "fc", "name": "bash"}});
            if let Some(s) = sig {
                p["thoughtSignature"] = json!(s);
            }
            json!({"parts": [p], "role": "model"})
        };
        let user = json!({"parts": [{"text": "go"}], "role": "user"});
        let resp = json!({"parts": [{"functionResponse": {"id": "fc", "name": "bash", "response": {"output": "x"}}}], "role": "user"});
        let ok = json!({"contents": [user, call(Some("mock-ts-0")), resp, call(Some("mock-ts-1")), resp]});
        assert_eq!(check_gemini(&ok), Ok(()));
        let missing = json!({"contents": [user, call(None), resp]});
        assert!(
            check_gemini(&missing)
                .unwrap_err()
                .contains("is missing a `thought_signature`")
        );
        let swapped = json!({"contents": [user, call(Some("mock-ts-1")), resp]});
        assert!(check_gemini(&swapped).unwrap_err().contains("Corrupted"));
        // Earlier turns are not validated; the skip value is accepted.
        let earlier = json!({"contents": [user, call(None), resp, {"parts": [{"text": "next"}], "role": "user"},
                                          call(Some("skip_thought_signature_validator")), resp]});
        assert_eq!(check_gemini(&earlier), Ok(()));
    }
}
