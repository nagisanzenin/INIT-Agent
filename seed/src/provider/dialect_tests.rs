//! PV-11: the Chat Completions dialects (providers-v2 §3.3.6; CDX-10…24), one set per dialect.
//!
//! - **The body's own requests against the strict mock**: for every dialect row, the body's client runs
//!   the conformance cases (parallel calls, a nested-JSON argument, four chained calls with replay,
//!   reasoning interleaved with tools, a max-tokens stop) against `init-mockllm` with `--strict dialect`,
//!   which refuses a request that breaks the dialect's rules (reasoning replay, refused and required
//!   fields, call ids). Each decoded message is checked against the mock's conformance responder.
//! - **The conformance corpus through the body's decoders**: the mock's own runner
//!   (`init-mockllm conformance --record`) records the transcript of every dialect; each 200 response is
//!   decoded by this body's decoder and each 4xx classified (the 400 shape, the overflow message).
//! - Unit tests that need no mock: both renderers agree for every row, never-send lists, `extra`
//!   objects, call-id rules, think-tag splitting, synthesized ids, usage shapes, `drop_after_final` on the
//!   running path and its byte cache.
//!
//! The mock tests skip (with a note) when no `init-mockllm` with PV-18's flags is available.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::chat::dialects::{ChatDialect, IdRule, ROWS};
use super::chat::tests::{result, tools, user};
use super::chat::{self, ChatDecoder};
use super::client::{Client, cx};
use super::dialect::Dialect;
use super::mock_tests::{Home, MockLlm, mock_bin};
use super::testutil::decode;
use super::transport::Transport;
use super::{Decoder, Prompt, PromptHead, Provider, models};
use crate::model::{
    Abort, AssistantMessage, ContentBlock, Effort, EffortMap, ErrorKind, Message, ModelInfo,
    Purpose, Replay, StopReason, StreamEvent,
};

const SID: &str = "20261103-120000-a1b2c3";

/// The replay rule a catalog row of this dialect carries (providers-v2 §3.3.8).
fn replay_of(d: &ChatDialect) -> Replay {
    match d.id {
        "deepseek" | "deepseek-host" | "deepseek-together" | "kimi" => Replay::MandatoryWithTools,
        "qwen" | "glm" | "minimax" | "mistral" => Replay::Recommended,
        "gpt-oss" => Replay::DropAfterFinal,
        "openrouter" => Replay::Mandatory,
        _ => Replay::None,
    }
}

/// A model of dialect `d` served by the mock at `/_dialect/<id>/mock/chat/completions`.
fn info_for(d: &'static ChatDialect) -> &'static ModelInfo {
    let mut i = models::lookup("mock", "mock-frontier-1").unwrap().clone();
    i.id = models::intern(&format!("m-{}", d.id));
    i.dialect = Dialect::Chat(d);
    i.route = models::intern(&format!("/_dialect/{}/mock/chat/completions", d.id));
    i.replay = replay_of(d);
    i.effort = EffortMap::SAME;
    Box::leak(Box::new(i))
}

fn prompt<'a>(msgs: &'a [Message], ts: &'a [crate::model::ToolSpec]) -> Prompt<'a> {
    Prompt {
        head: PromptHead {
            core: "You are INIT (test).",
            self_: "# SELF.md\n\ntest",
        },
        tools: ts,
        messages: msgs,
        b3: None,
        max_tokens: 4_096,
        effort: Effort::High,
        session: SID,
    }
}

/// The conformance responder's reply to step `k` of `case` (kernel init-testkit conformance.rs):
/// (reasoning, text, calls as (name, canonical arguments), stop).
fn expected(case: &str, k: usize) -> (String, String, Vec<(String, String)>, StopReason) {
    let nested = r#"{"data":{"list":[1,2.5,{"deep":{"q":"a \"quoted\" é ✓ \\ / \n line"}}],"none":null,"t":true},"path":"x.json"}"#;
    let call = |n: &str, a: &str| vec![(n.to_string(), a.to_string())];
    let done = |t: &str| ("The results are in.".to_string(), t.to_string(), vec![], StopReason::EndTurn);
    match (case, k) {
        ("parallel", 0) => (
            "Two independent calls.".into(),
            String::new(),
            vec![("bash".into(), r#"{"command":"ls"}"#.into()), ("read".into(), r#"{"path":"README.md"}"#.into())],
            StopReason::ToolUse,
        ),
        ("parallel", _) => done("parallel done"),
        ("nested-json", 0) => ("Write the nested object.".into(), String::new(), call("write_json", nested), StopReason::ToolUse),
        ("nested-json", _) => done("nested done"),
        ("chain-4", k) if k < 4 => (
            format!("Step {} of 4.", k + 1),
            String::new(),
            call("bash", &format!(r#"{{"command":"echo step {}"}}"#, k + 1)),
            StopReason::ToolUse,
        ),
        ("chain-4", _) => done("chain done"),
        ("interleaved", 0) => ("First look at the tree.".into(), "Looking first.".into(), call("bash", r#"{"command":"ls"}"#), StopReason::ToolUse),
        ("interleaved", 1) => ("Then read the file.".into(), String::new(), call("read", r#"{"path":"a.txt"}"#), StopReason::ToolUse),
        ("interleaved", _) => done("interleaved done"),
        ("max-tokens", _) => (
            "Plan a long essay.".into(),
            "The sea is wide and the essay is cut off by the output lim".into(),
            vec![],
            StopReason::MaxTokens,
        ),
        other => panic!("no expectation for {other:?}"),
    }
}

/// Whether the mock streams reasoning on this dialect's route (OpenAI's and xAI's Chat Completions
/// return none).
fn shows_reasoning(d: &ChatDialect) -> bool {
    !matches!(d.id, "openai" | "xai")
}

fn reasoning_of(m: &AssistantMessage) -> String {
    m.content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Thinking(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect()
}

/// The calls as (name, parsed arguments).
fn calls_of(m: &AssistantMessage) -> Vec<(String, Value)> {
    m.tool_calls()
        .map(|c| {
            let v: Value = serde_json::from_str(c.raw_arguments.as_deref().unwrap_or("{}")).unwrap();
            (c.name.clone(), v)
        })
        .collect()
}

fn check(d: &ChatDialect, case: &str, k: usize, m: &AssistantMessage) {
    let (think, text, calls, stop) = expected(case, k);
    let want_think = if shows_reasoning(d) { think } else { String::new() };
    assert_eq!(reasoning_of(m), want_think, "{} {case} {k}: reasoning", d.id);
    assert_eq!(m.text(), text, "{} {case} {k}: text", d.id);
    let calls: Vec<(String, Value)> =
        calls.into_iter().map(|(n, a)| (n, serde_json::from_str(&a).unwrap())).collect();
    assert_eq!(calls_of(m), calls, "{} {case} {k}: calls", d.id);
    assert_eq!(m.stop, stop, "{} {case} {k}: stop", d.id);
    for c in m.tool_calls() {
        assert!(!c.id.is_empty(), "{} {case}: a call without an id", d.id);
    }
}

/// Runs one conformance case as a conversation through the body's client; returns the decoded
/// messages. `msgs` holds the conversation so far (cases may continue one another).
fn converse(client: &Client, d: &ChatDialect, case: &str, msgs: &mut Vec<Message>) -> Vec<AssistantMessage> {
    let ts = tools();
    let a = Abort::new(|_| {});
    msgs.push(user(&format!("[init:conformance {case}] Follow the probe.")));
    let mut out = Vec::new();
    for _ in 0..8 {
        let evs: Vec<StreamEvent> = client
            .send_prompt(&prompt(msgs, &ts), cx(SID, Purpose::Turn, Some("in-1"), None), &a)
            .unwrap()
            .collect();
        let m = match evs.last() {
            Some(StreamEvent::Done(m)) => m.clone(),
            other => panic!("{} {case}: {other:?}", d.id),
        };
        msgs.push(Message::Assistant(m.clone()));
        let tool_use = m.stop == StopReason::ToolUse;
        if tool_use {
            let rs = m.tool_calls().enumerate().map(|(i, c)| result(&c.id, &format!("ok {}", i + 1), false));
            msgs.push(Message::ToolResults(rs.collect()));
        }
        out.push(m);
        if !tool_use {
            break;
        }
    }
    out
}

/// Whether this mock binary has PV-18's dialect routes and conformance responder.
fn mock_has_pv18() -> bool {
    let Some(bin) = mock_bin() else { return false };
    let help = Command::new(bin).arg("--help").output().map(|o| String::from_utf8_lossy(&o.stderr).into_owned());
    help.is_ok_and(|h| h.contains("--conformance-responder"))
}

fn skip(name: &str) -> bool {
    if mock_has_pv18() {
        return false;
    }
    eprintln!("SKIP {name}: needs an init-mockllm with PV-18's dialects (set INIT_MOCKLLM_BIN)");
    true
}

fn fast(sock: &std::path::Path) -> Transport {
    let mut t = Transport::new(sock);
    t.backoff_base = Duration::from_millis(5);
    t.timeouts.idle = Duration::from_secs(5);
    t
}

/// CDX-10…24, the body's half: every dialect's requests pass the mock's strict rules over every case,
/// and every reply decodes to what the responder sent.
#[test]
fn every_dialect_through_the_strict_mock() {
    if skip("every_dialect_through_the_strict_mock") {
        return;
    }
    let args = ["--strict", "deepseek", "--strict", "dialect", "--conformance-responder"];
    let Some(mock) = MockLlm::start_flags("pv11-strict", "", &args) else {
        return;
    };
    for d in ROWS {
        let client = Client::new(info_for(d), fast(&mock.sock));
        for case in ["parallel", "nested-json", "chain-4", "interleaved", "max-tokens"] {
            let mut msgs = Vec::new();
            let got = converse(&client, d, case, &mut msgs);
            let want_len = match case {
                "parallel" | "nested-json" => 2,
                "chain-4" => 5,
                "interleaved" => 3,
                _ => 1,
            };
            assert_eq!(got.len(), want_len, "{} {case}", d.id);
            for (k, m) in got.iter().enumerate() {
                check(d, case, k, m);
            }
        }
    }
    let log = mock.log();
    let refused: Vec<&Value> = log.iter().filter(|l| l["status"] != 200).collect();
    assert!(refused.is_empty(), "requests refused by the strict mock: {refused:#?}");
}

/// Calls without ids (some local servers): the decoder gives them deterministic ones, and the
/// results pair with them under the strict mock's pairing check.
#[test]
fn synthesized_call_ids_pair_under_the_strict_mock() {
    if skip("synthesized_call_ids_pair_under_the_strict_mock") {
        return;
    }
    let args = ["--strict", "deepseek", "--strict", "dialect", "--conformance-responder", "--omit-call-ids"];
    let Some(mock) = MockLlm::start_flags("pv11-noids", "", &args) else {
        return;
    };
    for d in ROWS.into_iter().filter(|d| d.synth_call_ids) {
        let client = Client::new(info_for(d), fast(&mock.sock));
        let got = converse(&client, d, "parallel", &mut Vec::new());
        let ids: Vec<String> = got[0].tool_calls().map(|c| c.id.clone()).collect();
        assert_eq!(ids.len(), 2, "{}", d.id);
        assert_ne!(ids[0], ids[1], "{}", d.id);
        assert!(ids.iter().all(|i| i.starts_with("call_")), "{}: {ids:?}", d.id);
        check(d, "parallel", 1, &got[1]);
    }
    assert!(mock.log().iter().all(|l| l["status"] == 200));
}

/// gpt-oss's `drop_after_final` on the wire: after a final answer the earlier turns carry no
/// `reasoning`; the turns after it do.
#[test]
fn gpt_oss_drops_reasoning_up_to_the_final_answer() {
    if skip("gpt_oss_drops_reasoning_up_to_the_final_answer") {
        return;
    }
    let args = ["--strict", "deepseek", "--strict", "dialect", "--conformance-responder", "--record-bodies", "all"];
    let Some(mock) = MockLlm::start_flags("pv11-gptoss", "", &args) else {
        return;
    };
    let d = &chat::dialects::GPT_OSS;
    let client = Client::new(info_for(d), fast(&mock.sock));
    let mut msgs = Vec::new();
    converse(&client, d, "parallel", &mut msgs); // a call, then a final answer
    converse(&client, d, "interleaved", &mut msgs); // three more requests
    let bodies = mock.bodies();
    assert_eq!(bodies.len(), 5);
    let reasoning_on = |b: &Value| -> Vec<bool> {
        b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "assistant")
            .map(|m| m.get("reasoning").is_some())
            .collect()
    };
    // Request 2: the first turn is before any final answer, so it keeps its reasoning.
    assert_eq!(reasoning_on(&bodies[1]), vec![true]);
    // Requests 3-5: the first two turns (the call and the final answer) lose theirs; later turns keep it.
    assert_eq!(reasoning_on(&bodies[2]), vec![false, false]);
    assert_eq!(reasoning_on(&bodies[3]), vec![false, false, true]);
    assert_eq!(reasoning_on(&bodies[4]), vec![false, false, true, true]);
}

/// The mock's own conformance transcript of every dialect through this body's decoders (the
/// corpus of kernel init-testkit's fixtures/conformance, regenerated by the same binary).
#[test]
fn conformance_corpus_through_the_body_decoders() {
    if skip("conformance_corpus_through_the_body_decoders") {
        return;
    }
    // G0 runs the body's tests in the kernel zone, whose profile allows Unix sockets only (no loopback TCP); the
    // conformance client speaks HTTP over TCP, so the corpus runs wherever loopback TCP binds (every other run).
    if let Err(e) = std::net::TcpListener::bind("127.0.0.1:0") {
        eprintln!("SKIP conformance_corpus_through_the_body_decoders: loopback TCP is denied here ({e}; G0's kernel zone)");
        return;
    }
    let bin = mock_bin().unwrap();
    let home = Home::new("pv11-corpus");
    let pf = home.path.join("port");
    let mut server = Command::new(&bin)
        .args(["--mode", "upstream", "--listen", "127.0.0.1:0", "--conformance-responder", "--strict", "dialect", "--port-file"])
        .arg(&pf)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let t0 = Instant::now();
    while !pf.exists() {
        assert!(t0.elapsed() < Duration::from_secs(20), "no port file");
        std::thread::sleep(Duration::from_millis(20));
    }
    let port = std::fs::read_to_string(&pf).unwrap().trim().to_string();
    let mut checked = 0;
    for d in ROWS {
        let rec: PathBuf = home.path.join(format!("{}.jsonl", d.id));
        let base = if d.id == "deepseek" { String::new() } else { format!("/_dialect/{}/v1", d.id) };
        let out = Command::new(&bin)
            .args(["conformance", "--url", &format!("http://127.0.0.1:{port}"), "--api", &format!("chat_completions:{}", d.id),
                   "--model", "conf-model", "--base", &base, "--overflow", "--record"])
            .arg(&rec)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}: {}", d.id, String::from_utf8_lossy(&out.stdout));
        let info = info_for(d);
        let provider = super::for_model(info);
        for line in std::fs::read_to_string(&rec).unwrap().lines() {
            let e: Value = serde_json::from_str(line).unwrap();
            let (case, step) = (e["case"].as_str().unwrap(), e["step"].as_u64().unwrap() as usize);
            let body = e["response"].as_str().unwrap().as_bytes();
            let status = e["status"].as_u64().unwrap() as u16;
            if status != 200 {
                let v: Value = serde_json::from_slice(body).unwrap();
                let msg = super::error_message(Some(&v), body);
                let want = if case == "overflow" { ErrorKind::ContextOverflow } else { ErrorKind::InvalidRequest };
                assert_eq!(provider.classify(status, &[], Some(&v), &msg), want, "{} {case}: {msg}", d.id);
                continue;
            }
            let mut dec = ChatDecoder::new(info.provider, info.id);
            dec.dialect = d;
            let (_, m) = decode(Box::new(dec), body);
            check(d, case, step, &m.unwrap_or_else(|e| panic!("{} {case} {step}: {e}", d.id)));
            checked += 1;
        }
    }
    let _ = server.kill(); // our own child, by handle
    let _ = server.wait();
    assert!(checked >= ROWS.len() * 12, "{checked}");
}

// ---------------------------------------------------------------------------------------------
// Without a mock
// ---------------------------------------------------------------------------------------------

/// A conversation with this model's reasoning, results and a final answer, as log-context projects it.
fn projected(info: &ModelInfo) -> Vec<crate::context::project::Msg> {
    use crate::context::project::{Msg, ToolRes};
    use crate::log::event::Block;
    let details = json!([{"format": "unknown", "index": 0, "text": "plan", "type": "reasoning.text"},
                         {"format": "unknown", "index": 0, "signature": "sig", "text": "", "type": "reasoning.text"}]);
    vec![
        Msg::User { blocks: vec![Block::text("go")], tokens: 1 },
        Msg::Assistant {
            event: 1,
            blocks: vec![
                Block::Thinking { provider: info.provider.into(), model: info.id.into(), text: "plan".into(), native: Some(details) },
                Block::ToolUse {
                    call_id: "call_00_ab".into(),
                    name: "bash".into(),
                    input: crate::model::ToolCall::parse_input(r#"{"command":"ls"}"#),
                    raw_arguments: Some(r#"{"command": "ls"}"#.into()),
                },
            ],
            tokens: 1,
        },
        Msg::ToolResults(vec![ToolRes {
            event: 2,
            call_id: "call_00_ab".into(),
            name: "bash".into(),
            content: vec![Block::text("a.rs")],
            is_error: false,
            tokens: 1,
        }]),
        Msg::Assistant { event: 3, blocks: vec![Block::text("done")], tokens: 1 },
        Msg::User { blocks: vec![Block::text("again")], tokens: 1 },
    ]
}

/// The same conversation as the adapter's normalized messages.
fn history(info: &ModelInfo) -> Vec<Message> {
    let origin = crate::model::Origin { provider: info.provider.into(), api: info.api, model: info.id.into(), response_id: None };
    super::handoff::from_msgs(&projected(info), None, &origin)
}

fn head(ts: &[crate::model::ToolSpec]) -> crate::context::Head {
    crate::context::Head {
        core: "You are INIT (test).".into(),
        self_: "# SELF.md\n\ntest".into(),
        tools: ts.iter().map(|t| t.to_value()).collect(),
        warnings: Vec::new(),
    }
}

/// Both renderers give the same bytes for every row (the adapter's `build_body` and the running
/// body's context renderer, with `drop_after_final` applied the way the engine applies it), every
/// request carries the row's `extra` keys and none of its never-send fields, and the output-limit
/// field is the row's.
#[test]
fn both_renderers_agree_and_respect_the_row() {
    use crate::context::render::{Renderer, layout};
    for d in ROWS {
        let info = info_for(d);
        let ts = tools();
        let msgs = history(info);
        let adapter = chat::build_body(&prompt(&msgs, &ts), info).unwrap();
        let body: Value = serde_json::from_slice(&adapter).unwrap();
        for f in d.never_send {
            assert!(body.get(*f).is_none(), "{} sends {f}", d.id);
        }
        if !d.extra.is_empty() {
            let x: Value = serde_json::from_str(d.extra).unwrap();
            for (k, v) in x.as_object().unwrap() {
                assert_eq!(&body[k], v, "{}: extra {k}", d.id);
            }
        }
        assert!(body.get(d.max_tokens_field).is_some(), "{}", d.id);
        let other = if d.max_tokens_field == "max_tokens" { "max_completion_tokens" } else { "max_tokens" };
        assert!(body.get(other).is_none(), "{}", d.id);
        assert_eq!(body.get("parallel_tool_calls").and_then(Value::as_bool), d.parallel_tool_calls, "{}", d.id);
        // The running path: the context's renderer, message by message.
        let t = models::target(info, Some(Effort::High));
        let r = Renderer { target: &t, home: std::path::Path::new("/nonexistent") };
        let msgs = projected(info);
        let last_final = (info.replay == Replay::DropAfterFinal).then_some(3);
        // The engine's own path: the target's layout (its lead is the system message) and pieces.
        let l = layout(&head(&ts), &t, std::path::Path::new("/nonexistent"), "s").unwrap();
        let mut pieces = vec![l.lead.clone()];
        for i in 0..msgs.len() {
            pieces.push(r.piece(&msgs, i, last_final.is_none_or(|f| i > f)).unwrap());
        }
        let refs: Vec<&[u8]> = pieces.iter().map(Vec::as_slice).collect();
        let running = l.request(4_096, &refs).unwrap();
        assert_eq!(String::from_utf8(running).unwrap(), String::from_utf8(adapter).unwrap(), "{}", d.id);
    }
}

/// Where each carrier puts the reasoning on replay, and the `""` rule.
#[test]
fn replay_per_carrier() {
    let first = |d: &'static ChatDialect| -> Value {
        let info = info_for(d);
        let msgs = history(info);
        let ts = tools();
        let body: Value = serde_json::from_slice(&chat::build_body(&prompt(&msgs, &ts), info).unwrap()).unwrap();
        body["messages"][2].clone()
    };
    assert_eq!(first(&chat::dialects::DEEPSEEK)["reasoning_content"], "plan");
    assert_eq!(first(&chat::dialects::DEEPSEEK_TOGETHER)["reasoning"], "plan");
    assert_eq!(first(&chat::dialects::OPENROUTER)["reasoning_details"][1]["signature"], "sig");
    assert!(first(&chat::dialects::OPENROUTER).get("reasoning").is_none());
    let m = first(&chat::dialects::MISTRAL);
    assert_eq!(m["content"], json!([{"thinking": [{"text": "plan", "type": "text"}], "type": "thinking"}]));
    // A foreign id becomes nine alphanumerics (written out, not through `IdRule::apply`).
    let id = m["tool_calls"][0]["id"].as_str().unwrap();
    assert!(id != "call_00_ab" && id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric()), "{id}");
    assert_eq!(id, IdRule::Alnum9.apply("call_00_ab"));
    for d in [&chat::dialects::OPENAI, &chat::dialects::XAI, &chat::dialects::OLLAMA, &chat::dialects::JAN] {
        let m = first(d);
        assert!(m.get("reasoning").is_none() && m.get("reasoning_content").is_none(), "{}", d.id);
    }
    // The final answer has no reasoning: `""` where the dialect wants the field, else nothing.
    let last = |d: &'static ChatDialect| -> Value {
        let info = info_for(d);
        let msgs = history(info);
        let ts = tools();
        let body: Value = serde_json::from_slice(&chat::build_body(&prompt(&msgs, &ts), info).unwrap()).unwrap();
        body["messages"][4].clone()
    };
    assert_eq!(last(&chat::dialects::KIMI)["reasoning_content"], "");
    assert!(last(&chat::dialects::GPT_OSS).get("reasoning").is_none());
    // gpt-oss through the adapter: everything up to the last final answer lost its reasoning.
    assert!(first(&chat::dialects::GPT_OSS).get("reasoning").is_none());
    // Mistral's results pair with the mapped id.
    let info = info_for(&chat::dialects::MISTRAL);
    let ts = tools();
    let body: Value = serde_json::from_slice(&chat::build_body(&prompt(&history(info), &ts), info).unwrap()).unwrap();
    assert_eq!(body["messages"][3]["tool_call_id"], body["messages"][2]["tool_calls"][0]["id"]);
}

/// OpenRouter's effort and routing object: `reasoning.effort`, the dialect's plugins, and the
/// model's own object merged in.
#[test]
fn openrouter_effort_and_extra_objects() {
    let mut i = info_for(&chat::dialects::OPENROUTER).clone();
    i.extra = r#"{"provider":{"allow_fallbacks":false,"only":["anthropic"]}}"#;
    let info: &'static ModelInfo = Box::leak(Box::new(i));
    let ts = tools();
    let body: Value = serde_json::from_slice(&chat::build_body(&prompt(&[user("hi")], &ts), info).unwrap()).unwrap();
    assert_eq!(body["reasoning"], json!({"effort": "high"}));
    assert_eq!(body["plugins"], json!([{"enabled": false, "id": "context-compression"}]));
    assert_eq!(body["provider"]["only"], json!(["anthropic"]));
    assert!(body.get("stream_options").is_none());
}

fn sse(chunks: &[Value]) -> Vec<u8> {
    let mut out = String::new();
    for c in chunks {
        out.push_str(&format!("data: {}\n\n", c));
    }
    out.push_str("data: [DONE]\n\n");
    out.into_bytes()
}

fn delta(d: Value, finish: Value) -> Value {
    json!({"choices": [{"delta": d, "finish_reason": finish, "index": 0}], "id": "r1"})
}

/// Inline `<think>` split out of the content at every delta boundary, and kept when it is not a tag.
#[test]
fn think_tags_split_at_any_boundary() {
    let full = "  <think>plan the <b>fix</b></think>Done.";
    let d = &chat::dialects::JAN;
    for cut in 0..=full.len() {
        for cut2 in cut..=full.len() {
            if !full.is_char_boundary(cut) || !full.is_char_boundary(cut2) {
                continue;
            }
            let parts = [&full[..cut], &full[cut..cut2], &full[cut2..]];
            let mut chunks: Vec<Value> = parts.iter().map(|p| delta(json!({"content": p}), Value::Null)).collect();
            chunks.push(delta(json!({}), json!("stop")));
            let mut dec = ChatDecoder::new("mock", "m-jan");
            dec.dialect = d;
            let (_, m) = decode(Box::new(dec), &sse(&chunks));
            let m = m.unwrap();
            assert_eq!(reasoning_of(&m), "plan the <b>fix</b>", "cut {cut}/{cut2}");
            assert_eq!(m.text(), "Done.", "cut {cut}/{cut2}");
        }
    }
    let mut dec = ChatDecoder::new("mock", "m-jan");
    dec.dialect = d;
    let (_, m) = decode(Box::new(dec), &sse(&[delta(json!({"content": "<thin"}), Value::Null), delta(json!({"content": "g> is a tag?"}), json!("stop"))]));
    assert_eq!(m.unwrap().text(), "<thing> is a tag?");
    // An unterminated block is reasoning.
    let mut dec = ChatDecoder::new("mock", "m-jan");
    dec.dialect = d;
    let (_, m) = decode(Box::new(dec), &sse(&[delta(json!({"content": "<think>cut off"}), json!("length"))]));
    let m = m.unwrap();
    assert_eq!((reasoning_of(&m).as_str(), m.text()), ("cut off", String::new()));
}

/// Synthesized ids are deterministic and distinct; a dialect without the rule refuses an id-less call.
#[test]
fn synthesized_ids_and_usage_shapes() {
    let chunks = [
        delta(json!({"tool_calls": [{"function": {"arguments": "{}", "name": "bash"}, "index": 0},
                                    {"function": {"arguments": "{}", "name": "read"}, "index": 1}]}), Value::Null),
        delta(json!({}), json!("tool_calls")),
    ];
    let run = |d: &'static ChatDialect| {
        let mut dec = ChatDecoder::new("mock", "m");
        dec.dialect = d;
        decode(Box::new(dec), &sse(&chunks)).1
    };
    let a = run(&chat::dialects::OLLAMA).unwrap();
    let b = run(&chat::dialects::OLLAMA).unwrap();
    let ids: Vec<&str> = a.tool_calls().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, b.tool_calls().map(|c| c.id.as_str()).collect::<Vec<_>>());
    assert_ne!(ids[0], ids[1]);
    assert!(run(&chat::dialects::DEEPSEEK).is_err(), "DeepSeek always sends ids");
    // Kimi and OpenRouter report cache writes apart; DeepSeek's hit tokens still win.
    let u = chat::map_usage(&json!({"completion_tokens": 5, "prompt_tokens": 100,
        "prompt_tokens_details": {"cache_write_tokens": 30, "cached_tokens": 50}}));
    assert_eq!((u.input, u.cache_read, u.cache_write, u.output), (100, 50, 30, 5));
    let u = chat::map_usage(&json!({"prompt_cache_hit_tokens": 7, "prompt_tokens": 10, "prompt_tokens_details": {"cached_tokens": 3}}));
    assert_eq!((u.cache_read, u.cache_write), (7, 0));
}

/// Each dialect's overflow wording is a context overflow; other 400s are invalid requests.
#[test]
fn overflow_patterns() {
    let p = chat::Chat::new(info_for(&chat::dialects::LLAMA_SERVER), &chat::dialects::LLAMA_SERVER);
    let m = "the request exceeds the available context size, try increasing it";
    assert_eq!(p.classify(400, &[], None, m), ErrorKind::ContextOverflow);
    let g = chat::Chat::new(info_for(&chat::dialects::GENERIC), &chat::dialects::GENERIC);
    assert_eq!(g.classify(400, &[], None, m), ErrorKind::InvalidRequest, "a llama.cpp wording only on its row");
    assert_eq!(g.classify(400, &[], None, "messages: at least one message is required"), ErrorKind::InvalidRequest);
}

/// Mistral's thinking chunks are decoded; a string content still works on the same route.
#[test]
fn mistral_think_chunks_decode() {
    let d = &chat::dialects::MISTRAL;
    let chunks = [
        delta(json!({"content": [{"thinking": [{"text": "pl", "type": "text"}, {"text": "an", "type": "text"}], "type": "thinking"}]}), Value::Null),
        delta(json!({"content": "Done."}), json!("stop")),
    ];
    let mut dec = ChatDecoder::new("mock", "m-mistral");
    dec.dialect = d;
    let m = decode(Box::new(dec), &sse(&chunks)).1.unwrap();
    assert_eq!((reasoning_of(&m).as_str(), m.text()), ("plan", "Done.".to_string()));
}

/// OpenRouter's `reasoning_details` are kept whole and in order for replay.
#[test]
fn openrouter_details_are_kept_for_replay() {
    let d = &chat::dialects::OPENROUTER;
    let chunks = [
        delta(json!({"reasoning": "pl", "reasoning_details": [{"index": 0, "text": "pl", "type": "reasoning.text"}]}), Value::Null),
        delta(json!({"reasoning": "an", "reasoning_details": [{"index": 0, "text": "an", "type": "reasoning.text"}]}), Value::Null),
        delta(json!({"content": "ok"}), json!("stop")),
    ];
    let mut dec = ChatDecoder::new("mock", "m-openrouter");
    dec.dialect = d;
    let m = decode(Box::new(dec), &sse(&chunks)).1.unwrap();
    match &m.content[0] {
        ContentBlock::Thinking(t) => {
            assert_eq!(t.text, "plan");
            assert_eq!(t.native.as_ref().unwrap().as_array().unwrap().len(), 2);
        }
        other => panic!("{other:?}"),
    }
}

/// Every row's id appears once in the provider-level table, and `Box<dyn Decoder>` from the adapter
/// carries the row (its decoder reads that row's carrier).
#[test]
fn adapters_carry_their_row() {
    for d in ROWS {
        let p = chat::Chat::new(info_for(d), d);
        let dec: Box<dyn Decoder> = p.decoder();
        let field = d.reasoning_in.stream_keys().first().copied();
        let chunk = match field {
            Some(f) => delta(json!({f: "x"}), json!("stop")),
            None => delta(json!({"content": ""}), json!("stop")),
        };
        let m = decode(dec, &sse(&[chunk])).1.unwrap();
        assert_eq!(!reasoning_of(&m).is_empty(), field.is_some(), "{}", d.id);
    }
}

// ---- REV-D P-1 (SEEDFIX): finish reasons beyond OpenAI's enum ----
// Each mapped value is in its vendor's own API reference (build/status/lanes-060/SEEDFIX.md has the URLs and the
// quoted enums); a value no reference lists is `stop` with a Warning, never a protocol error.

type Decoded = (Vec<StreamEvent>, Result<AssistantMessage, crate::model::ProviderError>);

/// A reply with text (and, if asked, one complete call) that ends with `reason`.
fn ends_with(d: &'static ChatDialect, reason: &str, with_call: bool) -> Decoded {
    let mut chunks = vec![delta(json!({"content": "the answer"}), Value::Null)];
    if with_call {
        chunks.push(delta(
            json!({"tool_calls": [{"index": 0, "id": "call1abcd", "type": "function",
                "function": {"name": "read", "arguments": "{\"path\":\"a\"}"}}]}),
            Value::Null,
        ));
    }
    chunks.push(delta(json!({}), json!(reason)));
    let mut dec = ChatDecoder::new("mock", "m");
    dec.dialect = d;
    decode(Box::new(dec), &sse(&chunks))
}

fn unknown_warnings(evs: &[StreamEvent]) -> usize {
    evs.iter()
        .filter(|e| matches!(e, StreamEvent::Warning { code: "unknown_finish_reason", .. }))
        .count()
}

/// The mapped value ends as `stop`, the text kept, and nothing is warned.
fn assert_stop(d: &'static ChatDialect, reason: &str, want: StopReason) {
    let (evs, m) = ends_with(d, reason, false);
    let m = m.unwrap_or_else(|e| panic!("{} {reason}: {e:?}", d.id));
    assert_eq!(m.stop, want, "{} {reason}", d.id);
    assert_eq!(m.text(), "the answer", "{} {reason}", d.id);
    assert_eq!(unknown_warnings(&evs), 0, "{} {reason}", d.id);
}

/// The mapped value is a retryable server error (the attempt's output is void; the transport retries).
fn assert_server_error(d: &'static ChatDialect, reason: &str) {
    let (evs, r) = ends_with(d, reason, false);
    match r {
        Err(e @ crate::model::ProviderError::Stream { kind: ErrorKind::Server, .. }) => {
            assert!(e.retryable(), "{} {reason}", d.id)
        }
        other => panic!("{} {reason}: {other:?}", d.id),
    }
    assert_eq!(unknown_warnings(&evs), 0, "{} {reason}", d.id);
}

#[test]
fn p1_mistral_model_length_is_a_context_window_stop() {
    assert_stop(&chat::dialects::MISTRAL, "model_length", StopReason::ContextWindow);
}

#[test]
fn p1_mistral_error_is_a_retryable_server_error() {
    assert_server_error(&chat::dialects::MISTRAL, "error");
}

#[test]
fn p1_together_eos_is_stop() {
    let d = &chat::dialects::DEEPSEEK_TOGETHER;
    assert_stop(d, "eos", StopReason::EndTurn);
    let (evs, m) = ends_with(d, "eos", true);
    let m = m.unwrap();
    assert_eq!((m.stop.clone(), m.tool_calls().count()), (StopReason::ToolUse, 1));
    assert_eq!(unknown_warnings(&evs), 0);
}

#[test]
fn p1_glm_sensitive_is_a_refusal() {
    assert_stop(
        &chat::dialects::GLM,
        "sensitive",
        StopReason::Refusal {
            category: Some("sensitive".into()),
        },
    );
}

#[test]
fn p1_glm_model_context_window_exceeded_is_a_context_window_stop() {
    assert_stop(&chat::dialects::GLM, "model_context_window_exceeded", StopReason::ContextWindow);
}

#[test]
fn p1_glm_network_error_is_a_retryable_server_error() {
    assert_server_error(&chat::dialects::GLM, "network_error");
}

#[test]
fn p1_openrouter_error_is_a_retryable_server_error() {
    assert_server_error(&chat::dialects::OPENROUTER, "error");
}

/// OpenAI's deprecated `function_call` (still in its enum) is the same end as `tool_calls` on every row.
#[test]
fn p1_function_call_is_tool_use_on_every_row() {
    for d in ROWS {
        let (evs, m) = ends_with(d, "function_call", true);
        let m = m.unwrap_or_else(|e| panic!("{}: {e:?}", d.id));
        assert_eq!((m.stop.clone(), m.tool_calls().count()), (StopReason::ToolUse, 1), "{}", d.id);
        assert_eq!(unknown_warnings(&evs), 0, "{}", d.id);
    }
}

/// The unknown rule, on every row: a value neither OpenAI nor the row's vendor documents keeps the complete reply,
/// ends as `stop` (`ToolUse` with calls, `EndTurn` without) and is said once as a Warning, even when the value is
/// repeated on a later chunk. A row's own values never redefine OpenAI's.
#[test]
fn p1_unknown_finish_reason_is_stop_with_a_warning() {
    let openai = ["stop", "length", "tool_calls", "content_filter", "function_call"];
    for d in ROWS {
        assert!(d.finish_reasons.iter().all(|(v, _)| !openai.contains(v)), "{}", d.id);
        let (evs, m) = ends_with(d, "brand_new_reason", false);
        let m = m.unwrap_or_else(|e| panic!("{}: {e:?}", d.id));
        assert_eq!((m.stop.clone(), m.text()), (StopReason::EndTurn, "the answer".to_string()), "{}", d.id);
        assert_eq!(unknown_warnings(&evs), 1, "{}", d.id);
        let (evs, m) = ends_with(d, "brand_new_reason", true);
        let m = m.unwrap_or_else(|e| panic!("{}: {e:?}", d.id));
        assert_eq!((m.stop.clone(), m.tool_calls().count()), (StopReason::ToolUse, 1), "{}", d.id);
        assert_eq!(unknown_warnings(&evs), 1, "{}", d.id);
    }
    // A vendor value on another vendor's row is unknown there (Together's `eos` from a Kimi row).
    let (evs, m) = ends_with(&chat::dialects::KIMI, "eos", false);
    assert_eq!(m.unwrap().stop, StopReason::EndTurn);
    assert_eq!(unknown_warnings(&evs), 1);
    // Repeated on the usage chunk: one Warning.
    let chunks = [
        delta(json!({"content": "x"}), json!("brand_new_reason")),
        json!({"choices": [{"delta": {}, "finish_reason": "brand_new_reason", "index": 0}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1}}),
    ];
    let mut dec = ChatDecoder::new("mock", "m");
    dec.dialect = &chat::dialects::GENERIC;
    let (evs, m) = decode(Box::new(dec), &sse(&chunks));
    assert_eq!(m.unwrap().stop, StopReason::EndTurn);
    assert_eq!(unknown_warnings(&evs), 1);
}

/// REV-D P-4: a local server that sends each parallel call whole on `index` 0, each with its own id, gives two calls in
/// arrival order (later fragments on that index continue the newest); a server-hosted row keeps the protocol error.
#[test]
fn p4_reused_index_with_a_new_id_starts_the_next_call() {
    let call = |id: &str, name: &str, args: &str| {
        delta(
            json!({"tool_calls": [{"index": 0, "id": id, "type": "function",
                "function": {"name": name, "arguments": args}}]}),
            Value::Null,
        )
    };
    let more = |args: &str| delta(json!({"tool_calls": [{"index": 0, "function": {"arguments": args}}]}), Value::Null);
    let chunks = [
        call("call_a", "read", "{\"path\":\"a\"}"),
        call("call_b", "read", "{\"path\":"),
        more("\"b\"}"),
        delta(json!({}), json!("tool_calls")),
    ];
    for d in ROWS.into_iter().filter(|d| d.synth_call_ids) {
        let mut dec = ChatDecoder::new("mock", "m");
        dec.dialect = d;
        let (_, m) = decode(Box::new(dec), &sse(&chunks));
        let m = m.unwrap_or_else(|e| panic!("{}: {e:?}", d.id));
        let got: Vec<(String, String)> =
            m.tool_calls().map(|c| (c.id.clone(), c.raw_arguments.clone().unwrap())).collect();
        assert_eq!(
            got,
            [("call_a".into(), "{\"path\":\"a\"}".into()), ("call_b".into(), "{\"path\":\"b\"}".into())],
            "{}",
            d.id
        );
        assert_eq!(m.stop, StopReason::ToolUse, "{}", d.id);
    }
    for d in ROWS.into_iter().filter(|d| !d.synth_call_ids) {
        let mut dec = ChatDecoder::new("mock", "m");
        dec.dialect = d;
        let (_, r) = decode(Box::new(dec), &sse(&chunks));
        assert!(matches!(r, Err(crate::model::ProviderError::Protocol(_))), "{}: {r:?}", d.id);
    }
}

// ---- REV-F F-S1: the undocumented-finish rule is conservative ----

/// Rule 1: `""` and `"null"` are "not finished yet" on every row: skipped on intermediate chunks, and a stream that
/// never sends a real reason is still the protocol error at [DONE], never a complete `EndTurn`.
#[test]
fn f_s1_empty_and_null_finish_reason_are_not_an_end() {
    for d in ROWS {
        for blank in ["", "null"] {
            let chunks = [delta(json!({"content": "par"}), json!(blank))];
            let mut dec = ChatDecoder::new("mock", "m");
            dec.dialect = d;
            let (evs, r) = decode(Box::new(dec), &sse(&chunks));
            assert!(matches!(r, Err(crate::model::ProviderError::Protocol(_))), "{} {blank:?}: {r:?}", d.id);
            assert_eq!(unknown_warnings(&evs), 0, "{} {blank:?}", d.id);
            let chunks = [
                delta(json!({"content": "one "}), json!(blank)),
                delta(json!({"content": "two"}), json!("stop")),
            ];
            let mut dec = ChatDecoder::new("mock", "m");
            dec.dialect = d;
            let (evs, m) = decode(Box::new(dec), &sse(&chunks));
            let m = m.unwrap_or_else(|e| panic!("{} {blank:?}: {e:?}", d.id));
            assert_eq!((m.stop.clone(), m.text()), (StopReason::EndTurn, "one two".to_string()), "{}", d.id);
            assert_eq!(unknown_warnings(&evs), 0, "{} {blank:?}", d.id);
        }
    }
}

/// Rule 2a: the local rows and the generic row list `abort` and `error` as server failures (silently: no Warning).
#[test]
fn f_s1_local_rows_abort_and_error_are_server_errors() {
    let rows: Vec<&'static ChatDialect> = ROWS.into_iter().filter(|d| d.synth_call_ids).collect();
    assert!(rows.iter().any(|d| d.id == "vllm") && rows.iter().any(|d| d.id == "localai") && rows.iter().any(|d| d.id == "generic"));
    for d in rows {
        for v in ["abort", "error"] {
            assert_eq!(d.finish_meaning(v), Some(chat::dialects::FinishMeaning::ServerError), "{} {v}", d.id);
            assert_server_error(d, v);
        }
    }
}

/// Rule 2b: an undocumented value is read by its name on any row: failure words are a retryable server error, filter
/// words a refusal with the value as category, anything else a stop; each said in one Warning. A row-specific value
/// does not leak: GLM's `sensitive` / `network_error` on other rows fall under this rule, not under GLM's map.
#[test]
fn f_s1_undocumented_values_are_read_conservatively() {
    use chat::dialects::{GENERIC, KIMI, OPENAI, Undocumented, undocumented};
    for d in [&GENERIC, &KIMI, &OPENAI] {
        for v in ["network_error", "timeout", "cancelled", "upstream_failure", "server_overloaded"] {
            assert_eq!(undocumented(v), Undocumented::Failure, "{v}");
            let (evs, r) = ends_with(d, v, true);
            assert!(
                matches!(&r, Err(crate::model::ProviderError::Stream { kind: ErrorKind::Server, .. })),
                "{} {v}: {r:?}",
                d.id
            );
            assert_eq!(unknown_warnings(&evs), 1, "{} {v}", d.id);
        }
        for v in ["sensitive", "content_blocked", "safety_stop"] {
            let (evs, m) = ends_with(d, v, true);
            let m = m.unwrap_or_else(|e| panic!("{} {v}: {e:?}", d.id));
            assert_eq!(m.stop, StopReason::Refusal { category: Some(v.into()) }, "{} {v}", d.id);
            assert_eq!(unknown_warnings(&evs), 1, "{} {v}", d.id);
        }
        let (_, m) = ends_with(d, "eos", false);
        assert_eq!(m.unwrap().stop, StopReason::EndTurn, "{}", d.id);
    }
}

/// Rule 4: an undocumented plain ending with a call cut mid-JSON returns that call, but not as runnable: its arguments
/// do not parse (`args_error`), so the tool layer answers `invalid_json`; a filter-word ending is a refusal, under which
/// the loop runs no call at all.
#[test]
fn f_s1_cut_call_on_an_undocumented_ending_is_not_runnable() {
    let d = &chat::dialects::GENERIC;
    let chunks = |reason: &str| {
        [
            delta(
                json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                    "function": {"name": "read", "arguments": "{\"path\":\"a"}}]}),
                Value::Null,
            ),
            delta(json!({}), json!(reason)),
        ]
    };
    let mut dec = ChatDecoder::new("mock", "m");
    dec.dialect = d;
    let m = decode(Box::new(dec), &sse(&chunks("brand_new_reason"))).1.unwrap();
    assert_eq!(m.stop, StopReason::ToolUse);
    let c = m.tool_calls().next().unwrap();
    assert!(c.args_error().is_some(), "a cut argument JSON must not parse: {:?}", c.raw_arguments);
    let mut dec = ChatDecoder::new("mock", "m");
    dec.dialect = d;
    let m = decode(Box::new(dec), &sse(&chunks("sensitive"))).1.unwrap();
    assert!(matches!(m.stop, StopReason::Refusal { .. }), "{:?}", m.stop);
}
