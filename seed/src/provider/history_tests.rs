//! History edits per codec (providers-v2 §3.3.12; tests HE-01…06 of §8, and the A2 cache-prefix
//! checks per api at $0): the running body's requests (`context::Context`) sent through `Client` to
//! `init-mockllm`, whose `--strict thinking-binding` mode signs every thinking block with the prefix
//! it is bound to and refuses an edited one, and whose `prefix: "same"` expectation checks that a
//! request continues the previous one byte for byte. Skipped (with a note) without a mock binary.

use serde_json::Value;

use super::client::{Client, cx};
use super::golden_tests::{NoSummary, Sig, ctx_with};
use super::mock_tests::MockLlm;
use super::models;
use crate::context::compact::{ForkRequest, Summarizer, SummaryReply};
use crate::context::{AssistantIn, BoundaryIn, CallStart, Context, OwnerIn, ResultIn, Target};
use crate::log::event::{Block, EventBody};
use crate::log::testutil::TempHome;
use crate::model::{Abort, AssistantMessage, ContentBlock, EditRule, Purpose, StreamEvent};

/// A Messages target with a small window, so the forced epochs have outputs to mask.
fn claude(window: u64) -> Target {
    let mut t = models::target(models::lookup("anthropic", "claude-opus-5-5").unwrap(), None);
    t.context_window = window;
    t.profile.model_window = window as u32;
    t.max_tokens = 4_096;
    t.profile.max_output = 4_096;
    t
}

fn to_log(m: &AssistantMessage) -> AssistantIn {
    let content = m
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(Block::text(text.clone())),
            ContentBlock::Thinking(t) => Some(Block::Thinking {
                provider: t.provider.clone(),
                model: t.model.clone(),
                text: t.text.clone(),
                native: t.native.clone(),
            }),
            ContentBlock::ToolCall(c) => Some(Block::ToolUse {
                call_id: c.id.clone(),
                name: c.name.clone(),
                input: c.input.clone(),
                raw_arguments: c.raw_arguments.clone(),
            }),
            ContentBlock::Opaque { api, raw } => Some(Block::Opaque { api: api.as_str().into(), raw: raw.clone() }),
            _ => None,
        })
        .collect();
    AssistantIn {
        content,
        provider: m.origin.provider.clone(),
        api: m.origin.api.as_str().into(),
        model: m.origin.model.clone(),
        response_id: m.origin.response_id.clone(),
        stop_reason: m.stop.log_str().into(),
        stop_details: None,
        usage: m.usage.to_log(None),
        wall_ms: Some(10),
        ttft_ms: Some(5),
    }
}

/// Sends the next request; returns its body and the model's reply (or the error).
fn send(c: &mut Context, client: &Client) -> (Vec<u8>, Result<AssistantMessage, String>) {
    let req = c.next_request(&mut Sig, c.target.max_tokens).unwrap();
    let a = Abort::new(|_| {});
    let evs: Vec<StreamEvent> = client
        .send_body(req.body.clone(), cx(crate::log::testutil::SID, Purpose::Turn, Some("in-1"), None), &a)
        .collect();
    let r = match evs.last() {
        Some(StreamEvent::Done(m)) => Ok(m.clone()),
        other => Err(format!("{other:?}")),
    };
    (req.body, r)
}

/// Logs the reply and answers each of its calls with `bytes` of output. `prompt` overrides the
/// reported prompt size (the context's estimate starts from it, §3.14).
fn answer(c: &mut Context, m: &AssistantMessage, bytes: usize, prompt: Option<u64>) {
    let started: Vec<CallStart> = m
        .tool_calls()
        .map(|t| CallStart { call_id: t.id.clone(), name: t.name.clone(), idempotency_key: None })
        .collect();
    let mut a = to_log(m);
    if let Some(p) = prompt {
        a.usage.input_tokens = p;
    }
    c.on_response(a, &started).unwrap();
    let results = m
        .tool_calls()
        .map(|t| ResultIn {
            call_id: t.id.clone(),
            name: t.name.clone(),
            output: vec![Block::text("x".repeat(bytes))],
            is_error: false,
            spill_path: None,
            exit_code: Some(0),
            signal: None,
            wall_ms: Some(5),
        })
        .collect();
    c.boundary_append(BoundaryIn { results, ..Default::default() }).unwrap();
}

fn owner(text: &str) -> BoundaryIn {
    BoundaryIn {
        owner: vec![OwnerIn { input_id: "in-1".into(), text: text.into(), channel: None }],
        ..Default::default()
    }
}

/// A Messages turn with thinking and one bash call (the mock signs the block and ends the call id in
/// `_t`, its open-round mark), `n` of them, then a final answer.
fn tool_turns(n: usize, prefix_same_from: usize) -> String {
    let mut lines = vec![r#"{"v":1,"kind":"meta","provider":"anthropic","model":"claude-opus-5-5","name":"he","chunk":9}"#.to_string()];
    for i in 0..n {
        let expect = if i >= prefix_same_from { r#""prefix":"same""# } else { "" };
        lines.push(format!(
            r#"{{"v":1,"kind":"turn","expect":{{{expect}}},"reply":{{"think":"step {i}","text":"","calls":[{{"name":"bash","input":{{"command":"echo {i}"}}}}],"stop":"tool_use"}}}}"#
        ));
    }
    lines.push(r#"{"v":1,"kind":"turn","reply":{"think":"done","text":"Done.","stop":"end_turn"}}"#.into());
    lines.join("\n")
}

fn messages(body: &[u8]) -> Vec<Value> {
    let v: Value = serde_json::from_slice(body).unwrap();
    v["messages"].as_array().unwrap().clone()
}

fn thinking_blocks(msgs: &[Value]) -> usize {
    msgs.iter()
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .filter(|b| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")))
        .count()
}

/// HE-01 and HE-05: a mask epoch while a round is open, on a `closed_round` codec. The request
/// carries no thinking, the open round is flattened and the request ends with a user message; the
/// strict mock accepts it, and the next requests repeat the flattened bytes (`prefix: "same"`, the
/// A2 cache check for Messages) with `round_closed` recorded in the epoch event.
#[test]
fn he_01_05_round_close_at_a_mask_epoch() {
    let Some(mock) = MockLlm::start_with("he01", &tool_turns(7, 5), &["thinking-binding"]) else { return };
    let home = TempHome::new("he01");
    let mut c = ctx_with(&home, claude(60_000), Box::new(NoSummary));
    let client = Client::new(models::lookup("anthropic", "claude-opus-5-5").unwrap(), mock.transport());
    c.boundary_append(owner("Run the steps.")).unwrap();
    for _ in 0..4 {
        let (_, r) = send(&mut c, &client);
        answer(&mut c, &r.unwrap(), 20_000, None);
    }
    c.request_mask();
    let (body, r) = send(&mut c, &client);
    let msgs = messages(&body);
    assert_eq!(thinking_blocks(&msgs), 0, "no thinking after the epoch");
    assert!(msgs.iter().any(|m| m["content"].to_string().contains("[init:masked]")), "an output was masked");
    let ai = msgs.iter().rposition(|m| m["role"] == "assistant").unwrap();
    let open = &msgs[ai];
    assert!(open["content"][0]["text"].as_str().unwrap().contains("[called bash"), "{open}");
    assert!(open["content"].as_array().unwrap().iter().all(|b| b["type"] == "text"), "no tool_use left open");
    let tail = &msgs[ai + 1..];
    assert!(tail.iter().all(|m| m["role"] == "user" || m["role"] == "system"), "the request ends on the user side");
    assert!(tail[0].to_string().contains("[result of bash ("), "{tail:#?}");
    assert!(!tail[0].to_string().contains("tool_result"), "no tool_result answers a tool_use");
    let m = r.expect("the strict mock accepts the round-closed request (HE-01)");
    let epoch = c.log.index.ents().iter().rev().find(|e| e.kind == crate::log::Kind::Mask).unwrap().id;
    match c.log.load(c.log.index.pos(epoch).unwrap()).unwrap().body {
        EventBody::Mask(e) => assert!(e.round_closed.is_some() && e.cause.as_deref() == Some("forced"), "{e:?}"),
        _ => unreachable!(),
    }
    // HE-05: two more requests; the mock checks each continues the previous byte for byte.
    answer(&mut c, &m, 100, None);
    let (b2, r) = send(&mut c, &client);
    answer(&mut c, &r.expect("accepted"), 100, None);
    let (b3, r) = send(&mut c, &client);
    r.expect("accepted");
    for b in [&b2, &b3] {
        let ms = messages(b);
        assert_eq!(ms[..msgs.len()], msgs[..], "the flattened round is replayed verbatim");
    }
    let log = mock.log_n(7);
    assert!(log.iter().all(|l| l["expect_ok"] == true), "{log:#?}");
}

/// HE-02 (negative control): the same epoch without round-close is refused by the strict mock.
#[test]
fn he_02_without_round_close_is_refused() {
    let Some(mock) = MockLlm::start_with("he02", &tool_turns(7, 99), &["thinking-binding"]) else { return };
    let home = TempHome::new("he02");
    let mut t = claude(60_000);
    t.edit_rule = EditRule::Free; // the epoch strips thinking but leaves the round open
    let mut c = ctx_with(&home, t, Box::new(NoSummary));
    let client = Client::new(models::lookup("anthropic", "claude-opus-5-5").unwrap(), mock.transport());
    c.boundary_append(owner("Run the steps.")).unwrap();
    for _ in 0..4 {
        let (_, r) = send(&mut c, &client);
        answer(&mut c, &r.unwrap(), 20_000, None);
    }
    c.request_mask();
    let req = c.next_request(&mut Sig, c.target.max_tokens).unwrap();
    let msgs = messages(&req.body);
    let ai = msgs.iter().rposition(|m| m["role"] == "assistant").unwrap();
    assert!(msgs[ai]["content"].as_array().unwrap().iter().any(|b| b["type"] == "tool_use"), "the round is still open");
    assert_eq!(thinking_blocks(&msgs[ai..ai + 1]), 0, "and its block is gone");
    // The mock checks the open round only when the request ends with its results (DIA's mock does not
    // look past a trailing mid-conversation system note, which Claude's API would), so the note goes.
    let mut v: Value = serde_json::from_slice(&req.body).unwrap();
    let list = v["messages"].as_array_mut().unwrap();
    while list.last().is_some_and(|m| m["role"] == "system") {
        list.pop();
    }
    let body = crate::log::icj::to_vec(&v).unwrap();
    let a = Abort::new(|_| {});
    let evs: Vec<StreamEvent> = client
        .send_body(body, cx(crate::log::testutil::SID, Purpose::Turn, Some("in-1"), None), &a)
        .collect();
    let e = format!("{:?}", evs.last());
    assert!(e.contains("cannot be modified") || e.contains("bound to a different conversation"), "{e}");
}

/// HE-03: on a `free` codec (DeepSeek, strict mock) a mask epoch inside an open round keeps
/// `reasoning_content` on every retained assistant message and closes nothing.
#[test]
fn he_03_free_codec_keeps_reasoning() {
    let mut lines = vec![r#"{"v":1,"kind":"meta","provider":"deepseek","model":"deepseek-flash","name":"he03","chunk":9}"#.to_string()];
    for i in 0..6 {
        lines.push(format!(r#"{{"v":1,"kind":"turn","reply":{{"think":"step {i}","text":"","calls":[{{"name":"bash","input":{{"command":"echo {i}"}}}}],"stop":"tool_use"}}}}"#));
    }
    let Some(mock) = MockLlm::start_with("he03", &lines.join("\n"), &["deepseek"]) else { return };
    let home = TempHome::new("he03");
    let mut t = models::target(models::lookup("deepseek", "deepseek-flash").unwrap(), None);
    (t.context_window, t.profile.model_window, t.max_tokens, t.profile.max_output) = (60_000, 60_000, 4_096, 4_096);
    let mut c = ctx_with(&home, t, Box::new(NoSummary));
    let client = Client::new(models::lookup("deepseek", "deepseek-flash").unwrap(), mock.transport());
    c.boundary_append(owner("Run the steps.")).unwrap();
    for _ in 0..4 {
        let (_, r) = send(&mut c, &client);
        answer(&mut c, &r.unwrap(), 20_000, None);
    }
    c.request_mask();
    let (body, r) = send(&mut c, &client);
    r.expect("the strict DeepSeek mock accepts it");
    let msgs = messages(&body);
    let assistants: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "assistant").collect();
    assert_eq!(assistants.len(), 4);
    for a in &assistants {
        assert!(a["reasoning_content"].as_str().is_some_and(|r| r.starts_with("step")), "{a}");
        assert!(a.get("tool_calls").is_some(), "nothing flattened on a free codec");
    }
    assert!(msgs.iter().any(|m| m["content"].to_string().contains("[init:masked]")));
}

struct Capture(std::rc::Rc<std::cell::RefCell<Vec<Vec<u8>>>>);
impl Summarizer for Capture {
    fn summarize(&mut self, req: &ForkRequest) -> Result<SummaryReply, String> {
        self.0.borrow_mut().push(req.body.to_vec());
        Ok(SummaryReply {
            text: "<summary>\n## Intent\n- [I1] Run the steps\n## Constraints and preferences\n- none\n## Progress\n### Done\n- [P1] steps\n### In progress\n- none\n### Blocked\n- none\n## Decisions\n- none\n## Open errors\n- none\n## Next steps\n- [N1] continue\n## Critical details\n- none\nRetired:\n</summary>".into(),
            thinking: None,
            tool_use: false,
            model: "claude-opus-5-5".into(),
            usage: None,
        })
    }
}

/// HE-04: the compaction fork inside an open round on a `closed_round` codec edits nothing (every
/// earlier message is byte-identical to the current request, and the last one only gains the
/// summary prompt after its results); the request after the compaction event closes the round.
#[test]
fn he_04_compaction_fork_edits_nothing_then_round_close() {
    let Some(mock) = MockLlm::start_with("he04", &tool_turns(4, 99), &["thinking-binding"]) else { return };
    let home = TempHome::new("he04");
    let forks = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut c = ctx_with(&home, claude(60_000), Box::new(Capture(forks.clone())));
    let client = Client::new(models::lookup("anthropic", "claude-opus-5-5").unwrap(), mock.transport());
    c.boundary_append(owner("Run the steps.")).unwrap();
    for _ in 0..3 {
        let (_, r) = send(&mut c, &client);
        answer(&mut c, &r.unwrap(), 20_000, Some(30_000));
    }
    let projected = c.project();
    let current = c.render_uncached(&projected, 4_096).unwrap();
    c.request_compaction(None);
    let (after, r) = send(&mut c, &client);
    let fork = forks.borrow()[0].clone();
    let (cur, frk) = (messages(&current), messages(&fork));
    let n = cur.len();
    assert!(frk.len() == n || frk.len() == n + 1, "the prompt is appended");
    assert_eq!(frk[..n - 1], cur[..n - 1], "the fork edits nothing before its prompt");
    if frk[n - 1] != cur[n - 1] {
        let (cl, fl) = (cur[n - 1]["content"].as_array().unwrap(), frk[n - 1]["content"].as_array().unwrap());
        assert_eq!(fl[..cl.len()], cl[..], "the fork's last message only extends the current one");
    }
    assert!(thinking_blocks(&frk) > 0 && thinking_blocks(&frk) == thinking_blocks(&cur), "the fork keeps every block");
    let msgs = messages(&after);
    assert_eq!(thinking_blocks(&msgs), 0);
    assert!(msgs.iter().any(|m| m["role"] == "user" && m.to_string().contains("[result of bash (")), "round closed after the compaction");
    r.expect("the strict mock accepts the request after the compaction");
}

/// HE-06: a model switch into an open round on a `closed_round` codec: the previous model's
/// reasoning is gone and its round is closed (an epoch with `cause: "handoff"`); the strict mock
/// accepts the first request of the new model.
#[test]
fn he_06_handoff_into_an_open_round() {
    let Some(mock) = MockLlm::start_with("he06", &tool_turns(2, 99), &["thinking-binding"]) else { return };
    let home = TempHome::new("he06");
    {
        let mut c = ctx_with(&home, models::target(models::lookup("deepseek", "deepseek-flash").unwrap(), None), Box::new(NoSummary));
        c.boundary_append(owner("Run the steps.")).unwrap();
        let ds = AssistantMessage {
            content: vec![
                ContentBlock::Thinking(crate::model::Thinking { provider: "deepseek".into(), model: "deepseek-flash".into(), text: "plan".into(), native: None }),
                ContentBlock::ToolCall(crate::model::ToolCall { id: "call_00_x".into(), name: "bash".into(), input: crate::model::ToolCall::parse_input("{\"command\":\"ls\"}"), raw_arguments: Some("{\"command\": \"ls\"}".into()) }),
            ],
            stop: crate::model::StopReason::ToolUse,
            usage: Default::default(),
            origin: crate::model::Origin { provider: "deepseek".into(), api: crate::model::Api::ChatCompletions, model: "deepseek-flash".into(), response_id: None },
        };
        answer(&mut c, &ds, 50, None);
    }
    let mut c = ctx_with(&home, claude(1_000_000), Box::new(NoSummary));
    let epoch = c.log.index.ents().iter().rev().find(|e| e.kind == crate::log::Kind::Mask).map(|e| e.id).expect("a handoff epoch");
    match c.log.load(c.log.index.pos(epoch).unwrap()).unwrap().body {
        EventBody::Mask(e) => assert_eq!((e.cause.as_deref(), e.masked.len(), e.round_closed.is_some()), (Some("handoff"), 0, true)),
        _ => unreachable!(),
    }
    let client = Client::new(models::lookup("anthropic", "claude-opus-5-5").unwrap(), mock.transport());
    let (body, r) = send(&mut c, &client);
    let msgs = messages(&body);
    assert_eq!(thinking_blocks(&msgs), 0);
    let text = String::from_utf8(body.clone()).unwrap();
    assert!(!text.contains("\"plan\"") && !text.contains("\"tool_use\""), "no foreign reasoning, no open call");
    assert!(msgs.iter().any(|m| m.to_string().contains("[called bash {\\\"command\\\": \\\"ls\\\"}]")), "{msgs:#?}");
    r.expect("the strict mock accepts the closed round");
}

/// A2 for Responses: three requests of a tool loop through the mock with `prefix: "same"`.
#[test]
fn a2_responses_prefix_is_stable() {
    let script = [
        r#"{"v":1,"kind":"meta","provider":"openai","model":"gpt-6.1-sol","name":"a2","chunk":9}"#,
        r#"{"v":1,"kind":"turn","reply":{"think":"plan","text":"","calls":[{"name":"bash","input":{"command":"ls"}}],"stop":"tool_use"}}"#,
        r#"{"v":1,"kind":"turn","expect":{"prefix":"same"},"reply":{"think":"more","text":"","calls":[{"name":"bash","input":{"command":"pwd"}}],"stop":"tool_use"}}"#,
        r#"{"v":1,"kind":"turn","expect":{"prefix":"same"},"reply":{"think":"done","text":"Done.","stop":"end_turn"}}"#,
    ]
    .join("\n");
    let Some(mock) = MockLlm::start_with("a2r", &script, &[]) else { return };
    let home = TempHome::new("a2r");
    let mut c = ctx_with(&home, models::target(models::lookup("openai", "gpt-6.1-sol").unwrap(), None), Box::new(NoSummary));
    let client = Client::new(models::lookup("openai", "gpt-6.1-sol").unwrap(), mock.transport());
    c.boundary_append(owner("List and locate.")).unwrap();
    for _ in 0..2 {
        let (_, r) = send(&mut c, &client);
        answer(&mut c, &r.unwrap(), 200, None);
    }
    let (_, r) = send(&mut c, &client);
    r.unwrap();
    let log = mock.log_n(3);
    assert!(log.iter().all(|l| l["expect_ok"] != false), "{log:#?}");
    assert_eq!(log.iter().filter(|l| l["expect_ok"] == true).count(), 2, "{log:#?}");
}

/// A model of the fixture catalog view, findable by `lookup` (as golden_tests::view_target).
fn view_info(provider: &str, model: &str) -> &'static crate::model::ModelInfo {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/provider/testdata/catalog/view-v1.json");
    let view = crate::provider::catalog::read_at(&p).unwrap().unwrap();
    models::test_models::register(view.model_info(provider, model).unwrap().unwrap())
}

/// CDX-38: the ChatGPT plan's requests pass the mock's `--strict siwc` (D-facts W-D-06's rules), and
/// Claude on Vertex (model in the URL, version in the body) passes `--strict thinking-binding`, over
/// a tool loop with the reasoning replayed.
#[test]
fn cdx_38_siwc_and_vertex_through_the_strict_mock() {
    for (provider, model, strict, meta) in [
        ("openai-chatgpt", "gpt-6.1-sol", "siwc", r#"{"v":1,"kind":"meta","provider":"openai","model":"gpt-6.1-sol","name":"siwc","chunk":9}"#),
        ("vertex", "claude-opus-5-5", "thinking-binding", r#"{"v":1,"kind":"meta","provider":"anthropic","model":"claude-opus-5-5","name":"vertex","chunk":9}"#),
    ] {
        let script = [
            meta,
            r#"{"v":1,"kind":"turn","reply":{"think":"plan","text":"","calls":[{"name":"bash","input":{"command":"ls"}}],"stop":"tool_use"}}"#,
            r#"{"v":1,"kind":"turn","expect":{"prefix":"same"},"reply":{"think":"done","text":"Done.","stop":"end_turn"}}"#,
        ]
        .join("\n");
        let Some(mock) = MockLlm::start_with(&format!("cdx38-{strict}"), &script, &[strict]) else { return };
        let home = TempHome::new(&format!("cdx38-{strict}"));
        let info = view_info(provider, model);
        let mut c = ctx_with(&home, models::target(info, None), Box::new(NoSummary));
        let client = Client::new(info, mock.transport());
        c.boundary_append(owner("List the files.")).unwrap();
        let (_, r) = send(&mut c, &client);
        answer(&mut c, &r.unwrap_or_else(|e| panic!("{provider}: {e}")), 200, None);
        let (_, r) = send(&mut c, &client);
        r.unwrap_or_else(|e| panic!("{provider}: {e}"));
        let log = mock.log_n(2);
        assert_eq!(log.iter().filter(|l| l["status"] == 200).count(), 2, "{provider}: {log:#?}");
        assert!(log.iter().all(|l| l["expect_ok"] != false), "{provider}: {log:#?}");
    }
}

/// A head reload inside an open round on a `closed_round` codec is an epoch (the old blocks are bound
/// to the old `system`): the reload records `round_closed`, and the next request strips the thinking
/// and closes the round. On DeepSeek (`free`) the same reload is no epoch: reasoning stays.
#[test]
fn reload_inside_an_open_round() {
    for (target, closes) in [
        (claude(1_000_000), true),
        (models::target(models::lookup("deepseek", "deepseek-flash").unwrap(), None), false),
    ] {
        let home = TempHome::new(&format!("reload-{}", target.provider));
        let mut c = ctx_with(&home, target.clone(), Box::new(NoSummary));
        c.boundary_append(owner("Run it.")).unwrap();
        let native = (target.api == crate::model::Api::Messages)
            .then(|| serde_json::json!({"signature": "sig-1", "thinking": "", "type": "thinking"}));
        let m = AssistantMessage {
            content: vec![
                ContentBlock::Thinking(crate::model::Thinking { provider: target.provider.clone(), model: target.model.clone(), text: "plan".into(), native }),
                ContentBlock::ToolCall(crate::model::ToolCall { id: "toolu_1".into(), name: "bash".into(), input: crate::model::ToolCall::parse_input("{\"command\":\"ls\"}"), raw_arguments: Some("{\"command\":\"ls\"}".into()) }),
            ],
            stop: crate::model::StopReason::ToolUse,
            usage: Default::default(),
            origin: crate::model::Origin { provider: target.provider.clone(), api: target.api, model: target.model.clone(), response_id: None },
        };
        answer(&mut c, &m, 50, None);
        let mut new_head = super::golden_tests::head();
        new_head.self_.push_str("\n- a new skill line\n");
        let out = c
            .boundary_append(BoundaryIn {
                reload: vec![crate::context::ReloadIn { tier: "T0".into(), ok: true, components: vec!["SELF.md".into()], head: Some(new_head), error: None, text: "[init:reload] T0".into() }],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(out.reload_prefix_changed, vec![true]);
        let reload = c.log.index.ents().iter().rev().find(|e| e.kind == crate::log::Kind::Reload).unwrap().id;
        let rc = match c.log.load(c.log.index.pos(reload).unwrap()).unwrap().body {
            EventBody::Reload(r) => r.round_closed,
            _ => unreachable!(),
        };
        assert_eq!(rc.is_some(), closes, "{}", target.provider);
        let req = c.next_request(&mut Sig, 4_096).unwrap();
        let text = String::from_utf8(req.body).unwrap();
        assert_eq!(text.contains("[called bash "), closes, "{}: {text}", target.provider);
        if closes {
            assert!(!text.contains("sig-1"), "no thinking bound to the old head");
        } else {
            assert!(text.contains("\"reasoning_content\":\"plan\""), "DeepSeek keeps its reasoning");
        }
    }
}

/// `force_mask_at` (INIT_TEST_FORCE_EPOCH): the epoch comes at exactly that request, inside the open
/// round, and closes it.
#[test]
fn forced_epoch_at_the_nth_request() {
    let home = TempHome::new("force-at");
    let mut c = ctx_with(&home, claude(1_000_000), Box::new(NoSummary));
    c.force_mask_at(2);
    c.boundary_append(owner("Run it.")).unwrap();
    let r1 = c.next_request(&mut Sig, 4_096).unwrap();
    assert!(r1.rebuilt.is_none());
    let m = AssistantMessage {
        content: vec![ContentBlock::ToolCall(crate::model::ToolCall { id: "toolu_1".into(), name: "bash".into(), input: crate::model::ToolCall::parse_input("{}"), raw_arguments: Some("{}".into()) })],
        stop: crate::model::StopReason::ToolUse,
        usage: Default::default(),
        origin: crate::model::Origin { provider: "anthropic".into(), api: crate::model::Api::Messages, model: "claude-opus-5-5".into(), response_id: None },
    };
    answer(&mut c, &m, 50, None);
    let r2 = c.next_request(&mut Sig, 4_096).unwrap();
    assert_eq!(r2.rebuilt, Some("mask"));
    assert!(String::from_utf8(r2.body).unwrap().contains("[called bash {}]"));
    let mut m2 = m.clone();
    m2.content = vec![ContentBlock::ToolCall(crate::model::ToolCall { id: "toolu_2".into(), name: "bash".into(), input: crate::model::ToolCall::parse_input("{}"), raw_arguments: Some("{}".into()) })];
    answer(&mut c, &m2, 50, None);
    assert!(c.next_request(&mut Sig, 4_096).unwrap().rebuilt.is_none(), "only once");
}

/// CDX-46 (providers-v2 §3.3.5, W-A-01/02): Gemini through the mock's `--strict thinking-binding`,
/// which requires each step's first `functionCall` in the current turn to return its signature. A tool
/// loop replays the native parts; a forced epoch closes the open round and ends the request with a
/// user text message, which starts a new current turn, and is accepted. With `--omit-call-ids` the
/// made-up ids still pair: the responses name their calls and send no id.
#[test]
fn cdx_46_gemini_through_the_strict_mock() {
    for omit in [false, true] {
        let mut lines = vec![r#"{"v":1,"kind":"meta","name":"gem","chunk":9}"#.to_string()];
        for i in 0..5 {
            lines.push(format!(r#"{{"v":1,"kind":"turn","reply":{{"think":"step {i}","text":"","calls":[{{"name":"bash","input":{{"command":"echo {i}"}}}}],"stop":"tool_use"}}}}"#));
        }
        let mut flags = vec!["--strict", "thinking-binding"];
        if omit {
            flags.push("--omit-call-ids");
        }
        let Some(mock) = MockLlm::start_flags(&format!("cdx46-{omit}"), &lines.join("\n"), &flags) else { return };
        let home = TempHome::new(&format!("cdx46-{omit}"));
        let info = view_info("google", "gemini-4-argon");
        let mut c = ctx_with(&home, models::target(info, None), Box::new(NoSummary));
        let client = Client::new(info, mock.transport());
        c.boundary_append(owner("Run the steps.")).unwrap();
        for _ in 0..3 {
            let (_, r) = send(&mut c, &client);
            let m = r.unwrap_or_else(|e| panic!("omit={omit}: {e}"));
            assert_eq!(m.tool_calls().next().unwrap().id.starts_with("gc_"), omit);
            answer(&mut c, &m, 200, None);
        }
        c.request_mask();
        let (body, r) = send(&mut c, &client);
        r.unwrap_or_else(|e| panic!("omit={omit}: the round-closed request: {e}"));
        let v: Value = serde_json::from_slice(&body).unwrap();
        let contents = v["contents"].as_array().unwrap();
        let last = contents.last().unwrap();
        assert_eq!(last["role"], "user");
        assert!(last["parts"].as_array().unwrap().iter().all(|p| p.get("text").is_some()), "user text parts only: {last}");
        assert!(!body.windows(16).any(|w| w == b"thoughtSignature"), "no signature left after the epoch");
        let log = mock.log_n(4);
        assert_eq!(log.iter().filter(|l| l["status"] == 200).count(), 4, "{log:#?}");
    }
}
