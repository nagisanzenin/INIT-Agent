//! Request-byte goldens over whole sessions (providers v2 §3.9 S5, PV-10): the bytes the running body
//! sends, rendered by `context::Context` exactly as the loop renders them, with each request's head
//! hash, proxy path and headers. DeepSeek's bytes and cached prefix are money (its cache hit rate),
//! and OpenAI's gpt-6.1-sol shape was qualified live, so these files must not change unless the
//! change is intended and stated. `INIT_PV10_BLESS=1` rewrites them.
//!
//! Each session covers what a request can carry: two tool calls with pretty raw arguments, an error
//! result, an image result whose blob is missing, a steer, a notice, a final answer, a second owner
//! message, foreign thinking (another provider's signed block) and an `Opaque` block of another api
//! (Gemini's, which this body did not know when the goldens were blessed: dropped on replay).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::context::compact::{ForkRequest, Summarizer, SummaryReply};
use crate::context::{
    AssistantIn, BoundaryIn, CallStart, Context, NoticeIn, OwnerIn, ResultIn, SignalSource,
    Target, Thresholds, build_head,
};
use crate::log::event::{Block, SignalEv, UsageEv};
use crate::log::testutil::{SHA, SID, TempHome, boot_ev, obj, open};
use crate::model::Effort;
use crate::provider::models;

pub(super) struct NoSummary;
impl Summarizer for NoSummary {
    fn summarize(&mut self, _: &ForkRequest) -> Result<SummaryReply, String> {
        Err("no summaries in the golden sessions".into())
    }
}

pub(super) struct Sig;
impl SignalSource for Sig {
    fn signal(&mut self, t: u64, p: u64, _: &Thresholds) -> SignalEv {
        SignalEv {
            ctx_tokens: t,
            ctx_permille: p,
            text: format!("[init:signals] L0 · context {}% · up 1m", p / 10),
            extra: obj(json!({"uptime_s": 60})),
        }
    }
}

fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

pub(super) fn head() -> crate::context::Head {
    let d = testdata().join("context/testdata/head");
    let tools: Vec<Value> =
        serde_json::from_str(include_str!("../context/testdata/tools.json")).unwrap();
    build_head(&d, &d.join("CONSTITUTION.md"), tools).unwrap()
}

fn ctx(home: &TempHome, target: Target) -> Context {
    let (log, rep) = open(&home.path, SID);
    let mut c = Context::new(log, head(), target, Box::new(NoSummary), &rep, SHA).unwrap();
    if c.log.index.is_empty() {
        c.append_boot(boot_ev("[init:boot] Cold start. New session."), &rep)
            .unwrap();
    }
    c
}

/// A boot of `target` on the session in `home`, as the body boots (a boot event every time).
pub(super) fn ctx_with(home: &TempHome, target: Target, summ: Box<dyn Summarizer>) -> Context {
    let (log, rep) = open(&home.path, SID);
    let mut c = Context::new(log, head(), target, summ, &rep, SHA).unwrap();
    c.append_boot(boot_ev("[init:boot] Boot."), &rep).unwrap();
    c
}

fn owner(id: &str, text: &str) -> BoundaryIn {
    BoundaryIn {
        owner: vec![OwnerIn {
            input_id: id.into(),
            text: text.into(),
            channel: None,
        }],
        ..Default::default()
    }
}

fn result(call_id: &str, name: &str, output: Vec<Block>, is_error: bool) -> ResultIn {
    ResultIn {
        call_id: call_id.into(),
        name: name.into(),
        output,
        is_error,
        spill_path: None,
        exit_code: Some(if is_error { 1 } else { 0 }),
        signal: None,
        wall_ms: Some(5),
    }
}

/// The target's own reasoning block, in the shape its decoder stores (native for signed or
/// encrypted carriers, text only for DeepSeek's `reasoning_content`).
fn own_thinking(t: &Target, n: usize) -> Block {
    let native = match t.api {
        crate::context::Api::Messages => Some(
            json!({"signature": format!("sig-{n}"), "thinking": format!("plan {n}"), "type": "thinking"}),
        ),
        crate::context::Api::Responses => Some(
            json!({"encrypted_content": format!("enc-{n}"), "id": format!("rs_{n}"), "summary": [], "type": "reasoning"}),
        ),
        // OpenRouter keeps its `reasoning_details` whole (PV-11).
        _ if t.dialect.chat().is_some_and(|d| d.reasoning_in == crate::provider::dialect::ReasoningField::Details) => Some(
            json!([{"format": "unknown", "index": 0, "text": format!("plan {n}"), "type": "reasoning.text"},
                   {"format": "unknown", "index": 0, "signature": format!("sig-{n}"), "text": "", "type": "reasoning.text"}]),
        ),
        _ => None,
    };
    Block::Thinking {
        provider: t.provider.clone(),
        model: t.model.clone(),
        text: format!("plan {n}"),
        native,
    }
}

/// One model response: thinking, optional text, calls with pretty raw arguments, and `extra` blocks.
fn respond(c: &mut Context, n: usize, text: &str, calls: &[(&str, &str, Value)], extra: Vec<Block>) {
    let t = c.target.clone();
    let mut content = vec![own_thinking(&t, n)];
    content.extend(extra);
    if !text.is_empty() {
        content.push(Block::text(text));
    }
    let mut started = Vec::new();
    for (id, name, input) in calls {
        content.push(Block::ToolUse {
            call_id: (*id).into(),
            name: (*name).into(),
            input: input.as_object().unwrap().clone(),
            raw_arguments: Some(serde_json::to_string_pretty(input).unwrap()),
        });
        started.push(CallStart {
            call_id: (*id).into(),
            name: (*name).into(),
            idempotency_key: None,
        });
    }
    c.on_response(
        AssistantIn {
            content,
            provider: t.provider.clone(),
            api: t.api.as_str().into(),
            model: t.model.clone(),
            response_id: Some(format!("resp-{n}")),
            stop_reason: if calls.is_empty() { "end_turn" } else { "tool_use" }.into(),
            stop_details: None,
            usage: UsageEv {
                input_tokens: 100,
                cache_read_tokens: 900,
                cache_write_tokens: 0,
                output_tokens: 20,
                reasoning_tokens: None,
                native: None,
            },
            wall_ms: Some(900),
            ttft_ms: Some(200),
        },
        &started,
    )
    .unwrap();
}

/// The body with the head (system text and tools, about 17 KB here) elided, so a failing line shows
/// what moved; the line's SHA-256 still pins every byte.
fn elided(body: &[u8]) -> String {
    let mut v: Value = serde_json::from_slice(body).unwrap();
    v["tools"] = json!("<tools>");
    for key in ["system", "systemInstruction"] {
        if v.get(key).is_some() {
            v[key] = json!("<system>");
        }
    }
    for key in ["messages", "input"] {
        if let Some(first) = v.get_mut(key).and_then(|m| m.get_mut(0))
            && matches!(first["role"].as_str(), Some("system" | "developer"))
        {
            first["content"] = json!("<head>");
        }
    }
    crate::log::icj::to_string(&v).unwrap()
}

/// One line per request: head hash, proxy path, headers, SHA-256 and length of the body, and the body
/// with its head elided.
fn record(c: &mut Context, out: &mut Vec<u8>) -> Vec<u8> {
    let req = c.next_request(&mut Sig, c.target.max_tokens).unwrap();
    let info = models::lookup(&c.target.provider, &c.target.model)
        .filter(|i| i.api == c.target.api)
        .map(|i| crate::provider::for_model(i).wire(req.body.clone()));
    let (path, headers) = match &info {
        Some(w) => (w.path.clone(), format!("{:?}", w.headers)),
        None => ("-".into(), "-".into()),
    };
    let line = format!(
        "{}\t{path}\t{headers}\t{}\t{}\t{}\n",
        req.head_hash,
        crate::sha256::tagged(&req.body),
        req.body.len(),
        elided(&req.body)
    );
    out.extend_from_slice(line.as_bytes());
    req.body
}

/// The scripted session; every request is recorded, and returned.
fn session(c: &mut Context, out: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    c.boundary_append(owner("in-1", "Fix the failing test in work/demo."))
        .unwrap();
    bodies.push(record(c, out));
    let foreign = Block::Thinking {
        provider: "anthropic".into(),
        model: "claude-opus-5-5".into(),
        text: "foreign".into(),
        native: Some(json!({"signature": "foreign-sig", "thinking": "foreign", "type": "thinking"})),
    };
    // Another api's opaque block (Gemini's when this was blessed, before PV-13 built it): dropped on
    // every other api's replay.
    let unknown_api = Block::Opaque {
        api: "gemini_generate".into(),
        raw: json!({"thoughtSignature": "Ck8B", "text": ""}),
    };
    respond(
        c,
        1,
        "",
        &[
            ("call_00_a", "bash", json!({"command": "cd work/demo && cargo test 2>&1 | tail -20"})),
            ("call_01_b", "read", json!({"offset": 3, "path": "src/lib.rs"})),
        ],
        vec![foreign, unknown_api],
    );
    let image = Block::Image {
        media_type: "image/png".into(),
        blob: "sha256:0000000000000000000000000000000000000000000000000000000000000000".into(),
        path: None,
        tokens_est: 1600,
    };
    c.boundary_append(BoundaryIn {
        results: vec![
            result("call_00_a", "bash", vec![Block::text("test add ... FAILED"), image], false),
            result("call_01_b", "read", vec![Block::text("no such file")], true),
        ],
        ..Default::default()
    })
    .unwrap();
    bodies.push(record(c, out));
    respond(c, 2, "Fixing the sign.", &[("call_02_c", "edit", json!({"new": "a + b", "old": "a - b", "path": "src/lib.rs"}))], vec![]);
    c.boundary_append(BoundaryIn {
        results: vec![result("call_02_c", "edit", vec![Block::text("ok")], false)],
        steers: vec![OwnerIn {
            input_id: "in-2".into(),
            text: "also run clippy".into(),
            channel: None,
        }],
        notices: vec![NoticeIn {
            id: "n-1".into(),
            kind: "lkg".into(),
            data: json!({}),
            text: "[init:notice] You are LKG.".into(),
        }],
        ..Default::default()
    })
    .unwrap();
    bodies.push(record(c, out));
    respond(c, 3, "Fixed; tests and clippy pass.", &[], vec![]);
    c.boundary_append(owner("in-3", "Thanks. Now explain the fix."))
        .unwrap();
    bodies.push(record(c, out));
    bodies
}

fn check(name: &str, bytes: &[u8]) {
    let p = testdata().join(format!("provider/testdata/golden/session-{name}.txt"));
    if std::env::var("INIT_PV10_BLESS").as_deref() == Ok("1") {
        std::fs::write(&p, bytes).unwrap();
    }
    let want = std::fs::read(&p).unwrap_or_default();
    if want != bytes {
        for (i, (a, b)) in String::from_utf8_lossy(&want)
            .lines()
            .zip(String::from_utf8_lossy(bytes).lines())
            .enumerate()
        {
            assert_eq!(a, b, "{name}: request {} differs (bless with INIT_PV10_BLESS=1)", i + 1);
        }
        panic!("{name}: {} request lines, golden has {}", bytes.split(|b| *b == b'\n').count(), want.split(|b| *b == b'\n').count());
    }
}

fn target(provider: &str, model: &str, effort: Option<Effort>) -> Target {
    models::target(models::lookup(provider, model).unwrap(), effort)
}

/// Every seed model's session bytes (the running path: Context → render → wire).
#[test]
fn session_request_bytes_golden() {
    let cases: [(&str, Target); 7] = [
        ("deepseek-flash", target("deepseek", "deepseek-flash", None)),
        ("deepseek-flash-max", target("deepseek", "deepseek-flash", Some(Effort::Max))),
        ("deepseek-v4-pro", target("deepseek", "deepseek-v4-pro", None)),
        ("mock-frontier-1", target("mock", "mock-frontier-1", None)),
        ("gpt-6.1-sol", target("openai", "gpt-6.1-sol", None)),
        ("gpt-6-astra-high", target("openai", "gpt-6-astra", Some(Effort::High))),
        ("claude-opus-5-5", target("anthropic", "claude-opus-5-5", None)),
    ];
    for (name, t) in cases {
        let home = TempHome::new(&format!("pv10-{name}"));
        let mut c = ctx(&home, t);
        let mut out = Vec::new();
        session(&mut c, &mut out);
        check(name, &out);
    }
}

/// Handoffs (body/provider.md §3.10): the same log continued by another model of the same provider
/// (foreign thinking dropped, `reasoning_content: ""`), and by another api.
#[test]
fn handoff_request_bytes_golden() {
    for (name, from, to) in [
        ("handoff-v4-pro-to-flash", ("deepseek", "deepseek-v4-pro"), ("deepseek", "deepseek-flash")),
        ("handoff-flash-to-gpt-6.1-sol", ("deepseek", "deepseek-flash"), ("openai", "gpt-6.1-sol")),
    ] {
        let home = TempHome::new(&format!("pv10-{name}"));
        let mut out = Vec::new();
        let mut c = ctx(&home, target(from.0, from.1, None));
        session(&mut c, &mut out);
        respond(&mut c, 4, "", &[("call_03_d", "bash", json!({"command": "git diff"}))], vec![]);
        c.boundary_append(BoundaryIn {
            results: vec![result("call_03_d", "bash", vec![Block::text("-a - b\n+a + b")], false)],
            ..Default::default()
        })
        .unwrap();
        drop(c);
        let mut c = ctx(&home, target(to.0, to.1, None));
        record(&mut c, &mut out);
        check(name, &out);
    }
}

/// A Chat Completions server that is not DeepSeek (a gateway or a local server; provider.md
/// §3.8.1 "generic"): no DeepSeek thinking fields, no `reasoning_content`.
#[test]
fn generic_chat_request_bytes_golden() {
    let home = TempHome::new("pv10-generic");
    let mut t = target("mock", "mock-frontier-1", None);
    t.provider = "local".into();
    t.model = "org/custom-model".into();
    t.dialect = crate::provider::dialect::Dialect::Chat(&crate::provider::dialect::GENERIC);
    let mut c = ctx(&home, t);
    let mut out = Vec::new();
    session(&mut c, &mut out);
    check("generic-chat", &out);
}

/// CDX-10…24's byte goldens (PV-11): the scripted session through the running path for every Chat
/// dialect row besides `deepseek` and `generic` (above), each as a model of its own provider.
/// `session-chat-<dialect>.txt`. gpt-oss also checks its byte cache against a full render after the
/// final answer moved (`drop_after_final` cuts the cache there).
#[test]
fn dialect_session_request_bytes_golden() {
    use crate::model::Replay;
    use crate::provider::chat::dialects::ROWS;
    for d in ROWS.iter().filter(|d| !matches!(d.id, "deepseek" | "generic")) {
        let home = TempHome::new(&format!("pv11-{}", d.id));
        let mut t = target("mock", "mock-frontier-1", None);
        t.provider = d.id.into();
        t.model = format!("model-{}", d.id);
        t.dialect = crate::provider::dialect::Dialect::Chat(d);
        t.replay = match d.id {
            "deepseek-host" | "deepseek-together" | "kimi" => Replay::MandatoryWithTools,
            "qwen" | "glm" | "minimax" | "mistral" => Replay::Recommended,
            "gpt-oss" => Replay::DropAfterFinal,
            "openrouter" => Replay::Mandatory,
            _ => Replay::None,
        };
        let mut c = ctx(&home, t);
        let mut out = Vec::new();
        session(&mut c, &mut out);
        check(&format!("chat-{}", d.id), &out);
        if d.id == "gpt-oss" {
            let req = c.next_request(&mut Sig, c.target.max_tokens).unwrap();
            assert_eq!(req.body, c.render_uncached(&req.messages, c.target.max_tokens).unwrap());
        }
    }
}

/// A model of the fixture catalog view (testdata/catalog/view-v1.json), findable by `lookup`.
fn view_target(provider: &str, model: &str) -> Target {
    let p = testdata().join("provider/testdata/catalog/view-v1.json");
    let view = crate::provider::catalog::read_at(&p).unwrap().unwrap();
    let info = models::test_models::register(view.model_info(provider, model).unwrap().unwrap());
    models::target(info, None)
}

/// CDX-32…36 (providers-v2 §3.3.3–3.3.5): one session per host dialect, built from the catalog view
/// as the running body builds it. The `anthropic` and `openai` rows are the seed goldens above.
#[test]
fn host_dialect_request_bytes_golden() {
    for (name, provider, model) in [
        ("messages-bedrock-mantle", "bedrock", "anthropic.claude-opus-5-5"),
        ("messages-vertex", "vertex", "claude-opus-5-5"),
        ("messages-foundry", "foundry", "claude-opus-5-5"),
        ("messages-compat", "minimax", "MiniMax-M3"),
        ("responses-azure", "azure", "gpt-6.1-sol"),
        ("responses-bedrock-openai", "bedrock", "openai.gpt-6.1-sol"),
        ("responses-xai", "xai", "grok-4.7"),
        ("responses-siwc", "openai-chatgpt", "gpt-6.1-sol"),
        ("responses-compat", "zai", "glm-5.3"),
        ("gemini-ai-studio", "google", "gemini-4-argon"),
        ("gemini-vertex", "vertex", "gemini-4-argon"),
    ] {
        let home = TempHome::new(&format!("pv12-{name}"));
        let mut c = ctx(&home, view_target(provider, model));
        let mut out = Vec::new();
        session(&mut c, &mut out);
        check(name, &out);
    }
}

/// CDX-37/38 and the dialect rows' fields, on each dialect's first and third requests (the third
/// has a steer and a notice after tool results).
#[test]
fn host_dialect_fields() {
    let first_and_third = |provider: &str, model: &str| -> (Value, Value, crate::provider::HttpRequest) {
        let home = TempHome::new(&format!("pv12f-{provider}"));
        let t = view_target(provider, model);
        let mut c = ctx(&home, t.clone());
        let bodies = session(&mut c, &mut Vec::new());
        let body = |i: usize| -> Value { serde_json::from_slice(&bodies[i]).unwrap() };
        let info = models::lookup(provider, model).unwrap();
        let wire = crate::provider::for_model(info).wire(b"{}".to_vec());
        (body(0), body(2), wire)
    };
    let headers = |w: &crate::provider::HttpRequest| -> Vec<(String, String)> {
        w.headers.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    };
    let beta = ("anthropic-beta".to_string(), "thinking-binding-controls-2026-08-01".to_string());
    let version = ("anthropic-version".to_string(), "2023-06-01".to_string());

    let (v, _, w) = first_and_third("vertex", "claude-opus-5-5");
    assert!(v.get("model").is_none(), "Vertex: the model is in the URL");
    assert_eq!(v["anthropic_version"], "vertex-2023-10-16");
    assert_eq!(w.path, "/vertex/models/claude-opus-5-5:streamRawPredict");
    assert_eq!(headers(&w), vec![beta.clone()], "no anthropic-version header; one beta header");
    assert!(v["thinking"]["block_binding"].is_object());

    let (v, _, w) = first_and_third("bedrock", "anthropic.claude-opus-5-5");
    assert_eq!(v["model"], "anthropic.claude-opus-5-5");
    assert_eq!(v["thinking"], json!({"type": "adaptive"}), "Bedrock Mantle: no block_binding");
    assert_eq!(headers(&w), vec![version.clone()], "no binding beta");
    assert_eq!(w.path, "/bedrock/anthropic/v1/messages");

    let (v, _, w) = first_and_third("foundry", "claude-opus-5-5");
    assert!(v["thinking"]["block_binding"].is_object());
    assert_eq!(headers(&w), vec![version.clone(), beta.clone()]);

    let (v, third, w) = first_and_third("minimax", "MiniMax-M3");
    for k in ["thinking", "output_config", "cache_control"] {
        assert!(v.get(k).is_none(), "compat: {k}");
    }
    assert_eq!(headers(&w), vec![version.clone()]);
    let msgs = third["messages"].as_array().unwrap();
    assert!(msgs.iter().all(|m| m["role"] != "system"), "compat: no mid-conversation system message");
    let last = msgs.last().unwrap();
    assert_eq!(last["role"], "user");
    let texts: Vec<&str> = last["content"].as_array().unwrap().iter().filter_map(|b| b["text"].as_str()).collect();
    assert!(texts.iter().any(|t| t.contains("[init:notice]")), "the note follows the results as user text: {last}");

    let (v, _, w) = first_and_third("azure", "gpt-6.1-sol");
    assert_eq!(w.path, "/azure/openai/v1/responses");
    for k in ["include", "prompt_cache_key", "max_output_tokens", "reasoning"] {
        assert!(v.get(k).is_some(), "azure: {k}");
    }

    let (v, _, _) = first_and_third("bedrock", "openai.gpt-6.1-sol");
    assert!(v.get("prompt_cache_key").is_none(), "bedrock-openai: no prompt_cache_key");
    assert!(v["input"][0]["content"][1].get("prompt_cache_breakpoint").is_some());

    let (v, _, _) = first_and_third("xai", "grok-4.7");
    for k in ["include", "prompt_cache_key"] {
        assert!(v.get(k).is_none(), "xai: {k}");
    }
    assert!(v["input"][0]["content"][1].get("prompt_cache_breakpoint").is_none());
    assert_eq!(v["reasoning"]["effort"], "high");

    // CDX-37: the ChatGPT plan's request (W-D-06).
    let (v, third, w) = first_and_third("openai-chatgpt", "gpt-6.1-sol");
    assert_eq!(w.path, "/openai-chatgpt/v1/responses");
    assert_eq!((v["store"].clone(), v["stream"].clone()), (json!(false), json!(true)));
    for k in ["max_output_tokens", "prompt_cache_key", "temperature", "metadata", "user", "top_p", "truncation", "previous_response_id"] {
        assert!(v.get(k).is_none(), "siwc: {k}");
    }
    assert!(v.get("reasoning").is_some() && v.get("include").is_some());
    assert!(third["input"].as_array().unwrap().iter().all(|i| i["role"] != "system"), "siwc: no system items");

    let (v, _, _) = first_and_third("zai", "glm-5.3");
    for k in ["include", "reasoning", "prompt_cache_key"] {
        assert!(v.get(k).is_none(), "responses-compat: {k}");
    }
    assert!(v.get("max_output_tokens").is_some());
}

/// CDX-51/52 (providers-v2 §8; PV-15a, build/status/lanes-060/BEDROCK.md): Amazon Bedrock's rows as the Root
/// publishes them (`testdata/catalog/view-bedrock.json` is the Root's own view of its built-in catalog, a charter
/// pricing one model per provider; the Root's `the_seed_s_bedrock_view_is_this_root_s_view` keeps it so). Claude on
/// Bedrock Mantle and OpenAI's model on bedrock-runtime boot with their dialects and routes, a row the charter does not
/// price is refused with the catalog's reason, each first request carries what its dialect says, and the recorded
/// Bedrock streams (`testdata/bedrock/`, init-testkit's, sources in its fixtures/SOURCES.toml) decode, tool call and
/// usage included.
#[test]
fn cdx_51_52_bedrock_rows_of_the_root_view() {
    let p = testdata().join("provider/testdata/catalog/view-bedrock.json");
    let view = crate::provider::catalog::read_at(&p).unwrap().unwrap();
    let e = view.model_info("bedrock-mantle", "anthropic.claude-haiku-5-5").unwrap_err();
    assert!(e.contains("is disabled in the Root's catalog (no official Amazon Bedrock price was read"), "{e}");
    let fixture = crate::provider::testutil::fixture;
    for (provider, model, path, sse) in [
        ("bedrock-mantle", "anthropic.claude-opus-5-5", "/bedrock-mantle/anthropic/v1/messages", "bedrock/mantle-messages-tool.sse"),
        ("bedrock", "global.openai.gpt-6.1-sol", "/bedrock/openai/v1/responses", "bedrock/runtime-responses-tool.sse"),
    ] {
        let info = models::test_models::register(view.model_info(provider, model).unwrap().unwrap());
        assert_eq!((info.route, info.dialect.id()), (path, if provider == "bedrock" { "bedrock-openai" } else { "bedrock-mantle" }));
        let home = TempHome::new(&format!("pv15-{provider}"));
        let mut c = ctx(&home, models::target(info, None));
        let bodies = session(&mut c, &mut Vec::new());
        let v: Value = serde_json::from_slice(&bodies[0]).unwrap();
        let w = crate::provider::for_model(info).wire(b"{}".to_vec());
        let headers: Vec<(String, String)> = w.headers.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        assert_eq!((w.path.as_str(), v["model"].as_str(), v["stream"].as_bool()), (path, Some(model), Some(true)));
        if provider == "bedrock-mantle" {
            assert_eq!(headers, [("anthropic-version".to_string(), "2023-06-01".to_string())], "no binding beta on Bedrock (W-A-29)");
            assert_eq!(v["thinking"], json!({"type": "adaptive"}), "no block_binding");
            assert!(v.get("cache_control").is_some() && v.get("fallbacks").is_none());
        } else {
            assert!(headers.is_empty(), "{headers:?}");
            assert_eq!(v["store"], json!(false), "Bedrock stores 30 days unless told not to");
            assert!(v.get("prompt_cache_key").is_none() && v.get("background").is_none() && v.get("max_output_tokens").is_some());
            assert!(v["input"][0]["content"][1].get("prompt_cache_breakpoint").is_some(), "GPT-5.6+ explicit caching on Bedrock");
        }
        let (_, m) = crate::provider::testutil::decode(crate::provider::for_model(info).decoder(), &fixture(sse));
        let m = m.unwrap_or_else(|e| panic!("{sse}: {e:?}"));
        let call = m.tool_calls().next().unwrap();
        assert_eq!(m.stop, crate::model::StopReason::ToolUse, "{sse}");
        if provider == "bedrock-mantle" {
            assert_eq!(m.text(), "Okay, let's check the weather for San Francisco, CA:");
            assert_eq!((call.id.as_str(), call.name.as_str(), call.input["location"].as_str()), ("toolu_01T1x1fJ34qAmk2tNTrN7Up6", "get_weather", Some("San Francisco, CA")));
            assert_eq!((m.usage.input, m.usage.cache_read, m.usage.output), (472, 0, 89));
        } else {
            assert_eq!(m.text(), "I'll look that up in the knowledge base.");
            assert_eq!((call.id.as_str(), call.name.as_str(), call.input["query"].as_str()), ("call_abc123", "search_docs", Some("configure SSO")));
            assert_eq!((m.usage.input, m.usage.cache_read, m.usage.cache_write, m.usage.output), (2_048, 1_920, 0, 256), "AWS's usage example");
        }
    }
}

/// v0.6.0 (lane U; an upgrade never changes how an install runs): the six models v0.5.6 shipped, with no `effort`
/// line, as the running body boots them (its `ModelInfo` from the Root's published view: `testdata/catalog/view-v1.json`
/// is the Root's view for these rows, which the Root's `the_v056_presets_keep_their_v056_default_effort` checks), send
/// v0.5.6's bytes: the session goldens blessed before the refactor, and for the two that have no golden at their
/// default, what v0.5.6's own table (the fallback table, unchanged) renders. The defaults are v0.5.6's: DeepSeek, Opus
/// and Sonnet 5.5 high, the OpenAI models medium; each request's effort field is checked on its own too, so a stated
/// golden change elsewhere in a request (PV-12's `reasoning.context` for gpt-6.1-sol) cannot hide an effort change.
#[test]
fn the_v056_presets_send_their_v056_bytes_with_no_effort_line() {
    let view = crate::provider::catalog::read_at(&testdata().join("provider/testdata/catalog/view-v1.json"))
        .unwrap()
        .unwrap();
    for (provider, model, default, golden) in [
        ("deepseek", "deepseek-flash", Effort::High, Some("deepseek-flash")),
        ("deepseek", "deepseek-v4-pro", Effort::High, Some("deepseek-v4-pro")),
        ("anthropic", "claude-opus-5-5", Effort::High, Some("claude-opus-5-5")),
        ("anthropic", "claude-sonnet-5-5", Effort::High, None),
        ("openai", "gpt-6.1-sol", Effort::Medium, Some("gpt-6.1-sol")),
        ("openai", "gpt-6-astra", Effort::Medium, None),
    ] {
        let info = view.model_info(provider, model).unwrap().unwrap();
        let table = models::lookup(provider, model).unwrap();
        assert_eq!((info.default_effort, table.default_effort), (default, default), "{model}");
        let render = |t: Target, tag: &str| {
            let home = TempHome::new(&format!("v056-{tag}-{model}"));
            let mut c = ctx(&home, t);
            let mut out = Vec::new();
            session(&mut c, &mut out);
            out
        };
        let out = render(models::target(&info, None), "view");
        let wire = match default {
            Effort::High => "high",
            _ => "medium",
        };
        let mut n = 0;
        for line in String::from_utf8_lossy(&out).lines().filter(|l| !l.is_empty()) {
            let body: Value = serde_json::from_str(line.rsplit('\t').next().unwrap()).unwrap();
            let sent = match provider {
                "deepseek" => &body["reasoning_effort"],
                "anthropic" => &body["output_config"]["effort"],
                _ => &body["reasoning"]["effort"],
            };
            assert_eq!(sent, wire, "{model}: request {} sends v0.5.6's effort", n + 1);
            n += 1;
        }
        assert!(n >= 4, "{model}: {n} requests");
        match golden {
            Some(g) => check(g, &out),
            None => assert!(out == render(models::target(table, None), "table"), "{model}: the view's bytes are the table's"),
        }
    }
}
