//! Providers v2 PV-09 (docs/providers-v2.md §3.6): the kernel proxy with the Root's published view.
//!
//! KP-00 is the golden of today's DeepSeek path (an install's kernel config: the preset routes, the config's prices),
//! blessed from the code before PV-09 and run again with the Root's real view present: what reaches the egress, what
//! the body gets back, the trace records and the measured cost stay byte-identical. KP-01…08 follow it.

mod common;

use common::*;
use init_testkit::mockllm::MockRequest;
use init_testkit::mockllm::client::request_unix;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

const WD: Duration = Duration::from_secs(60);

/// An install's DeepSeek kernel config (scripts/install.sh), with a schedule whose peak covers the whole week so the
/// recorded reservations and costs do not depend on the clock (P-07 covers the windows themselves).
pub const DEEPSEEK: &str = r#"
[model]
provider = "deepseek"
id = "deepseek-flash"

[proxy]
root_poll_s = 1

[budget]
day_usd = "5.00"
task_usd = "0.50"
request_max_usd = "1.00"

[providers.deepseek.schedule]
tz      = "+00:00"
default = "offpeak"
windows = [
  { days = "mon-sun", from = "00:00", to = "24:00", use = "peak" },
]
default_dates_tz = "+08:00"
default_dates    = []

[providers.deepseek.models."deepseek-flash"]
max_output            = 393216
reserve_output_tokens = 65536
reference_window      = "peak"
prices.peak    = { input = "0.30", cache_read = "0.006", output = "1.20" }
prices.offpeak = { input = "0.15", cache_read = "0.003", output = "0.60" }
"#;

fn hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Compare with (or, under `UPDATE_GOLDEN=1`, write) `tests/golden/<name>`.
fn golden(name: &str, text: &str) {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
    }
    let want = std::fs::read_to_string(&p).unwrap_or_default();
    if want != text {
        let w: Vec<&str> = want.lines().collect();
        let first = text.lines().enumerate().find(|(i, l)| w.get(*i) != Some(l)).map(|(i, _)| i).unwrap_or(w.len());
        panic!(
            "{name} differs at line {}:\n  want: {:?}\n  have: {:?}",
            first + 1,
            w.get(first),
            text.lines().nth(first)
        );
    }
}

fn send(sock: &Path, method: &str, path: &str, body: Option<&Value>, headers: &[(&str, &str)]) -> init_testkit::mockllm::client::HttpResponse {
    let mut req = match body {
        Some(b) => MockRequest::post(path, headers, serde_json::to_vec(b).unwrap()),
        None => MockRequest::get(path),
    };
    req.method = method.into();
    if body.is_some() {
        req.headers.push(("content-type".into(), "application/json".into()));
    }
    request_unix(sock, &req).unwrap()
}

/// Drop the fields that depend on the clock or the run (times, request ids, which hold the clock, and the month in a
/// trace segment's name); keep everything else in key order.
fn norm_record(mut v: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    match (k.as_str(), &*x) {
                        ("ts" | "queue_ms" | "ttfb_ms" | "ttft_ms" | "ttfc_ms" | "gen_ms" | "tps" | "duration_ms" | "gap_ms" | "day_starts_at" | "resets_at", _) => *x = json!("<t>"),
                        ("req_id" | "base", Value::String(_)) => *x = json!("<req>"),
                        ("p", Value::String(s)) if s.len() > 7 && s.as_bytes()[6] == b'/' => *x = json!(format!("<month>{}", &s[6..])),
                        _ => walk(x),
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut v);
    v
}

/// One exchange as text: the request, the response the body got, what the egress saw, the trace records.
fn record(out: &mut String, rig: &Rig, label: &str, method: &str, path: &str, body: Option<&Value>, headers: &[(&str, &str)]) {
    let before = rig.eg().seen.lock().unwrap().len();
    let r = send(&rig.sock, method, path, body, headers);
    out.push_str(&format!("## {label}\nrequest: {method} {path}\n"));
    let mut hs: Vec<String> = r
        .headers
        .iter()
        .filter(|(k, _)| k.starts_with("x-init-") || k == "content-type" || k.starts_with("x-egress-"))
        .map(|(k, v)| if k == "x-init-req-id" { format!("{k}=<req>") } else { format!("{k}={v}") })
        .collect();
    hs.sort();
    out.push_str(&format!("response: {} complete={}\n", r.status, r.complete));
    for h in hs {
        out.push_str(&format!("  {h}\n"));
    }
    if r.status >= 400 || r.header("content-type").is_some_and(|c| c.starts_with("application/json")) {
        out.push_str(&format!("  body: {}\n", String::from_utf8_lossy(&r.body)));
    } else {
        out.push_str(&format!("  body: {} bytes sha256 {}\n", r.body.len(), hex(&r.body)));
    }
    rig.proxy.quiesce(Duration::from_secs(5));
    let seen: Vec<Seen> = rig.eg().seen.lock().unwrap()[before..].to_vec();
    for e in &seen {
        out.push_str(&format!("egress: {} {}\n", e.method, e.path));
        let mut hs: Vec<String> = e
            .headers
            .iter()
            .map(|(k, v)| match k.as_str() {
                "x-egress-reservation" => format!("{k}=<req>"),
                "user-agent" if v.starts_with("init-kernel/") => format!("{k}=init-kernel/<v>"),
                _ => format!("{k}={v}"),
            })
            .collect();
        hs.sort();
        for h in hs {
            out.push_str(&format!("  {h}\n"));
        }
        out.push_str(&format!("  body: {} bytes sha256 {}\n", e.body.len(), hex(&e.body)));
    }
    if let Some(id) = r.header("x-init-req-id") {
        rig.proxy.flush_traces();
        let (start, end) = kernel_proxy::trace::records(&rig.proxy.traces_root(), id).unwrap();
        out.push_str(&format!("start: {}\n", norm_record(start)));
        out.push_str(&format!("end: {}\n", end.map(norm_record).unwrap_or(Value::Null)));
    }
}

fn chat_body(stream: bool) -> Value {
    json!({"model": "deepseek-flash", "stream": stream, "max_tokens": 1000, "stream_options": {"include_usage": true},
           "messages": [{"role": "system", "content": "S"}, {"role": "user", "content": "list files"}],
           "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object"}}}]})
}

/// The DeepSeek exchanges of KP-00, as one text.
fn deepseek_session(name: &str, view: Option<&str>) -> String {
    let s = [
        r#"{"v":1,"kind":"meta","provider":"deepseek","model":"deepseek-flash","name":"kp00","chunk":8}"#,
        r#"{"v":1,"kind":"turn","reply":{"think":"Plan.","calls":[{"name":"bash","input":{"command":"ls"}}],"stop":"tool_use","usage":{"input":1000,"cache_read":800,"output":50}}}"#,
        r#"{"v":1,"kind":"turn","reply":{"think":"Done.","text":"Listed.","stop":"end_turn","usage":{"input":1100,"cache_read":1000,"output":10}}}"#,
        r#"{"v":1,"kind":"turn","reply":{"text":"Beta.","stop":"end_turn","usage":{"input":10,"output":2}}}"#,
    ]
    .join("\n");
    let rig = Rig::with_view(
        name,
        RigOpts { script: &s, config: DEEPSEEK, models: vec![("deepseek", "deepseek-flash", 0, 300_000, 1_200_000)], label_model: "deepseek-flash", ..RigOpts::default() },
        view.map(fixture).as_deref(),
    );
    let mut out = String::new();
    let h = [("x-init-session", "20261103-010203-abcdef"), ("x-init-purpose", "turn"), ("x-init-task", "t-1")];
    record(&mut out, &rig, "stream with a tool call", "POST", "/deepseek/chat/completions", Some(&chat_body(true)), &h);
    record(&mut out, &rig, "non-streaming", "POST", "/deepseek/chat/completions", Some(&chat_body(false)), &h);
    record(&mut out, &rig, "beta path", "POST", "/deepseek/beta/chat/completions", Some(&chat_body(false)), &h);
    record(&mut out, &rig, "models (free)", "GET", "/deepseek/models", None, &[]);
    record(&mut out, &rig, "balance (free)", "GET", "/deepseek/user/balance", None, &[]);
    record(&mut out, &rig, "a query on a free route", "GET", "/deepseek/models?x=1", None, &[]);
    for (label, method, path) in [
        ("not a route", "POST", "/deepseek/v1/files"),
        ("a query on a POST", "POST", "/deepseek/chat/completions?x=1"),
        ("wrong method", "GET", "/deepseek/chat/completions"),
        ("unknown provider", "POST", "/nope/chat/completions"),
        ("no path", "POST", "/deepseek"),
        ("traversal", "POST", "/deepseek/a//b"),
        ("encoded dot", "POST", "/deepseek/%2e%2e/x"),
    ] {
        record(&mut out, &rig, label, method, path, Some(&chat_body(false)), &h);
    }
    let routed = json!({"model": "deepseek-v4-pro", "messages": [{"role": "user", "content": "x"}]});
    record(&mut out, &rig, "another model at L0", "POST", "/deepseek/chat/completions", Some(&routed), &h);
    let tier = json!({"model": "deepseek-flash", "service_tier": "priority", "messages": [{"role": "user", "content": "x"}]});
    record(&mut out, &rig, "an unpriced tier", "POST", "/deepseek/chat/completions", Some(&tier), &h);
    let st = get_json(&rig.sock, "/_init/stats");
    out.push_str(&format!("stats.spend: {}\n", norm_record(st["spend"].clone())));
    out.push_str(&format!("stats.routing: {}\n", st["routing"]));
    out
}

/// KP-00: today's DeepSeek path, without a view (the golden, blessed before PV-09) and with the Root's real view of
/// its built-in catalog, with and without the charter template's owner prices.
#[test]
fn kp00_deepseek_path_is_byte_identical() {
    let _wd = init_testkit::watchdog::arm("kp00_deepseek_path_is_byte_identical", WD);
    let text = deepseek_session("kp00-none", None);
    golden("kp00-deepseek.txt", &text);
    // With a view, every start record names the catalog it was measured under; nothing else changes.
    let version = kernel_proxy::view::parse(&std::fs::read(fixture("view/catalog-embedded.json")).unwrap()).unwrap().catalog_version;
    let field = format!(",\"catalog_version\":\"{version}\"");
    for (name, view) in [("kp00e", "view/catalog-embedded.json"), ("kp00t", "view/catalog-template.json")] {
        let with = deepseek_session(name, Some(view));
        let starts = with.lines().filter(|l| l.starts_with("start: ")).count();
        assert!(starts == 3 && with.lines().filter(|l| l.starts_with("start: ")).all(|l| l.contains(&field)), "{view}: {starts} starts");
        assert_eq!(with.replace(&field, ""), text, "with {view}");
    }
}

// ---------------------------------------------------------------------------------------------- KP-01…08

/// A charter-schema-2 kernel config: no `[providers]` at all, the model and its prices from the Root's view.
fn schema3(provider: &str, model: &str) -> String {
    format!("[model]\nprovider = \"{provider}\"\nid = \"{model}\"\n[proxy]\nroot_poll_s = 1\n")
}

fn view_rig(name: &str, config: &str, models: Vec<RootModelRow>, label: &str, level: u64) -> Rig {
    let s = r#"{"v":1,"kind":"meta","provider":"deepseek","model":"gemini-4-argon","name":"kp","chunk":8}
{"v":1,"kind":"turn","reply":{"think":"Hm.","calls":[{"name":"bash","input":{"command":"ls"}}],"stop":"tool_use","usage":{"input":1000,"cache_read":400,"output":30}}}
{"v":1,"kind":"turn","reply":{"text":"Done.","stop":"end_turn","usage":{"input":1200,"cache_read":1000,"output":8}}}
{"v":1,"kind":"turn","reply":{"text":"Again.","stop":"end_turn","usage":{"input":10,"output":2}}}
{"v":1,"kind":"turn","reply":{"text":"More.","stop":"end_turn","usage":{"input":10,"output":2}}}
"#;
    let config: &'static str = Box::leak(config.to_string().into_boxed_str());
    let label: &'static str = Box::leak(label.to_string().into_boxed_str());
    let s: &'static str = Box::leak(s.to_string().into_boxed_str());
    Rig::with_view(name, RigOpts { script: s, config, models, label_model: label, level, ..RigOpts::default() }, Some(&fixture("view/catalog-embedded.json")))
}

fn gemini_body() -> Value {
    json!({"contents": [{"role": "user", "parts": [{"text": "list files"}]}],
           "systemInstruction": {"parts": [{"text": "S"}]},
           "tools": [{"functionDeclarations": [{"name": "bash", "parametersJsonSchema": {"type": "object"}}]}],
           "generationConfig": {"maxOutputTokens": 1000, "thinkingConfig": {"thinkingLevel": "high"}}})
}

fn code(r: &init_testkit::mockllm::client::HttpResponse) -> (u16, Option<String>) {
    (r.status, r.header("x-init-error").map(str::to_string))
}

/// KP-01 (routes from the view) and KP-02 (the model from a `{model}` path): a provider only the view describes routes
/// without a config block, with its fixed query; the Root's forwarding still decides; a config `routes` list narrows.
#[test]
fn kp01_kp02_view_routes_templates_and_queries() {
    let _wd = init_testkit::watchdog::arm("kp01_kp02_view_routes_templates_and_queries", WD);
    let rig = view_rig("kp01", &schema3("google", "gemini-4-argon"), vec![("google", "gemini-4-argon", 0, 2_000_000, 12_000_000)], "gemini-4-argon", 0);
    let stream = "/google/v1beta/models/gemini-4-argon:streamGenerateContent";
    let b = gemini_body();
    let r = send(&rig.sock, "POST", &format!("{stream}?alt=sse"), Some(&b), &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("x-init-routed"), Some("0"));
    let seen = rig.eg().seen_posts();
    assert_eq!(seen.last().unwrap().path, format!("{stream}?alt=sse"), "the path and its fixed query reach the egress as sent");
    // The fixed query is the only one: absent or another is refused before the egress.
    for q in ["", "?alt=json", "?alt=sse&x=1"] {
        let r = send(&rig.sock, "POST", &format!("{stream}{q}"), Some(&b), &[]);
        assert_eq!(code(&r), (400, Some("route.query_not_allowed".into())), "{q:?}");
    }
    // generateContent has no query; countTokens is free (unmetered, no model check); GET models is free.
    let r = send(&rig.sock, "POST", "/google/v1beta/models/gemini-4-argon:generateContent", Some(&b), &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    let n = rig.eg().seen.lock().unwrap().len();
    let r = send(&rig.sock, "POST", "/google/v1beta/models/anything:countTokens", Some(&b), &[]);
    assert_ne!(r.header("x-init-error"), Some("route.not_allowed"));
    assert_eq!(rig.eg().seen.lock().unwrap().len(), n + 1, "a free route is forwarded");
    // The model segment's grammar: `%3A` decodes to `:`; any other escape, an empty or an extra segment is no route.
    for p in ["v1beta/models/gemini%2D4:generateContent", "v1beta/models/:generateContent", "v1beta/models/a/b:generateContent", "v1beta/models/gemini-4-argon:other"] {
        let r = send(&rig.sock, "POST", &format!("/google/{p}"), Some(&b), &[]);
        assert_eq!(code(&r), (403, Some("route.not_allowed".into())), "{p}");
    }
    // KP-02: a templated route's model is the path's; a body that names another is refused.
    let r = send(&rig.sock, "POST", "/google/v1beta/models/gemini-3.8-flash:generateContent", Some(&b), &[]);
    assert_eq!(code(&r), (400, Some("request.model_not_routed".into())), "the path's model is the request's model (L0: not the default)");
    let mut other = b.clone();
    other["model"] = json!("gemini-3.8-flash");
    let r = send(&rig.sock, "POST", "/google/v1beta/models/gemini-4-argon:generateContent", Some(&other), &[]);
    assert_eq!(code(&r), (400, Some("request.model_mismatch".into())));
    let r = send(&rig.sock, "POST", "/google/v1beta/models/gemini%3A4-argon:generateContent", Some(&b), &[]);
    assert_eq!(code(&r), (400, Some("request.model_not_routed".into())), "%3A is decoded: the model is gemini:4-argon");
    // A provider the view lists but the Root does not forward is disabled; one neither lists is unknown.
    let r = send(&rig.sock, "POST", "/anthropic/v1/messages", Some(&json!({"model": "claude-sonnet-5-5", "messages": []})), &[]);
    assert_eq!(code(&r), (503, Some("provider.disabled".into())));
    let r = send(&rig.sock, "POST", "/nope/v1/x", Some(&b), &[]);
    assert_eq!(code(&r), (404, Some("route.unknown_provider".into())));
    let st = get_json(&rig.sock, "/_init/stats");
    assert_eq!(st["routing"]["default"], "google/gemini-4-argon");
    drop(rig);

    // A config `routes` list narrows the view's table; a route the view lacks is dropped with one alert.
    let narrow = format!(
        "{}[providers.deepseek]\nroutes = [{{ method = \"POST\", path = \"chat/completions\", family = \"openai-chat\", metered = true }},\n  {{ method = \"POST\", path = \"v9/extra\", family = \"openai-chat\", metered = true }}]\n",
        schema3("deepseek", "deepseek-flash")
    );
    let rig = view_rig("kp01-narrow", &narrow, vec![("deepseek", "deepseek-flash", 0, 300_000, 1_200_000)], "deepseek-flash", 0);
    let chat = chat_body(false);
    assert_eq!(send(&rig.sock, "POST", "/deepseek/chat/completions", Some(&chat), &[]).status, 200);
    for p in ["/deepseek/beta/chat/completions", "/deepseek/v9/extra"] {
        assert_eq!(code(&send(&rig.sock, "POST", p, Some(&chat), &[])), (403, Some("route.not_allowed".into())), "{p}");
    }
    let alerts: Vec<String> = rig.alerts.lock().unwrap().iter().filter(|a| a.code == "catalog_view_notes").map(|a| a.message.clone()).collect();
    assert!(alerts.len() == 1 && alerts[0].contains("v9/extra") && alerts[0].contains("dropped"), "{alerts:?}");
}

fn end_record(rig: &Rig, r: &init_testkit::mockllm::client::HttpResponse) -> (Value, Value) {
    let id = r.header("x-init-req-id").expect("a request id").to_string();
    rig.proxy.quiesce(Duration::from_secs(5));
    rig.proxy.flush_traces();
    let (s, e) = kernel_proxy::trace::records(&rig.proxy.traces_root(), &id).unwrap();
    (s, e.expect("an end record"))
}

/// KP-03: the Gemini families through the running proxy: usage, finish and calls from init-mockllm's generateContent
/// and Interactions renderings, measured at the view's prices (gemini-4-argon: $2.00 in, $0.10 cached, $10.00 out per
/// MTok until its dated change, which doubles them from 2026-12-01).
#[test]
fn kp03_gemini_families_measured_from_the_view() {
    let _wd = init_testkit::watchdog::arm("kp03_gemini_families_measured_from_the_view", WD);
    let rig = view_rig("kp03", &schema3("google", "gemini-4-argon"), vec![("google", "gemini-4-argon", 0, 2_000_000, 12_000_000)], "gemini-4-argon", 0);
    let r = send(&rig.sock, "POST", "/google/v1beta/models/gemini-4-argon:streamGenerateContent?alt=sse", Some(&gemini_body()), &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    let (start, end) = end_record(&rig, &r);
    assert_eq!((start["family"].as_str(), start["stream"].as_bool(), start["model"].as_str()), (Some("gemini"), Some(true), Some("gemini-4-argon")));
    assert_eq!(start["route"], "POST v1beta/models/{model}:streamGenerateContent");
    assert_eq!(start["catalog_version"], "2026.11.10.1");
    let usage = &end["usage"];
    assert_eq!((usage["input_uncached"].as_u64(), usage["input_cache_read"].as_u64(), usage["output"].as_u64()), (Some(600), Some(400), Some(30)), "{end}");
    assert_eq!(end["finish"], "tool_use");
    assert_eq!(end["tool_calls"][0]["name"], "bash");
    assert!(end["ttft_ms"].is_u64(), "first token seen");
    // The era in force: before the change's first instant on Earth (2026-11-30T10:00Z), the base prices; after its last
    // (2026-12-02T12:00Z), the new; in between, the dearer (here the new).
    let (old, new) = (600 * 2_000_000 + 400 * 100_000 + 30 * 10_000_000u64, 2 * (600 * 2_000_000 + 400 * 100_000 + 30 * 10_000_000u64));
    let want = if now_ms() < 1_796_032_800_000 { old } else { new };
    assert_eq!(end["cost_pusd"].as_u64(), Some(want));
    assert_eq!(end["cost_ref_pusd"].as_u64(), Some(want), "one window: the reference is the price");
    // Interactions: the model is the body's; usage from interaction.completed.
    let body = json!({"model": "gemini-4-argon", "stream": true, "store": false, "input": [{"content": [{"text": "hi", "type": "text"}], "type": "user_input"}]});
    let r = send(&rig.sock, "POST", "/google/v1beta/interactions", Some(&body), &[]);
    assert_eq!(r.status, 200, "{}", r.text());
    let (start, end) = end_record(&rig, &r);
    assert_eq!(start["family"], "gemini-interactions");
    assert_eq!(end["finish"], "stop", "{end}");
    assert_eq!((end["usage"]["input_uncached"].as_u64(), end["usage"]["input_cache_read"].as_u64()), (Some(200), Some(1000)));
}

/// KP-04: a `config.toml` price that differs from a catalog-priced row is measured (the config wins, for
/// measurement only) and said once, in one alert; a config equal to the catalog, or an owner-priced row (charter
/// schema 1), says nothing.
#[test]
fn kp04_config_prices_override_and_differences_are_said() {
    let _wd = init_testkit::watchdog::arm("kp04_config_prices_override_and_differences_are_said", WD);
    let notes = |rig: &Rig| -> Vec<String> { rig.alerts.lock().unwrap().iter().filter(|a| a.code == "catalog_view_notes").map(|a| a.message.clone()).collect() };
    let models = vec![("deepseek", "deepseek-flash", 0, 300_000, 1_200_000)];
    let differs = DEEPSEEK.replace("prices.peak    = { input = \"0.30\"", "prices.peak    = { input = \"0.31\"");
    let rig = view_rig("kp04d", &differs, models.clone(), "deepseek-flash", 0);
    let n = notes(&rig);
    assert!(n.len() == 1 && n[0].contains("deepseek-flash") && n[0].contains("differ"), "{n:?}");
    // The config's price measures: 1,000 uncached input tokens at $0.31.
    let body = json!({"model": "deepseek-flash", "max_tokens": 10, "messages": [{"role": "user", "content": "x"}]});
    let r = send(&rig.sock, "POST", "/deepseek/chat/completions", Some(&body), &[]);
    let (_, end) = end_record(&rig, &r);
    let u = &end["usage"];
    let want = u["input_uncached"].as_u64().unwrap() * 310_000 + u["input_cache_read"].as_u64().unwrap() * 6_000 + u["output"].as_u64().unwrap() * 1_200_000;
    assert_eq!(end["cost_pusd"].as_u64(), Some(want), "{end}");
    drop(rig);
    // The install's own prices equal the catalog's: no note. The schema-1 view (owner prices): no comparison at all.
    let rig = view_rig("kp04-same", DEEPSEEK, models.clone(), "deepseek-flash", 0);
    assert!(notes(&rig).is_empty(), "{:?}", notes(&rig));
    drop(rig);
    let rig = Rig::with_view("kp04-owner", RigOpts { config: Box::leak(differs.into_boxed_str()), models, label_model: "deepseek-flash", ..RigOpts::default() }, Some(&fixture("view/catalog-template.json")));
    assert!(notes(&rig).is_empty(), "{:?}", notes(&rig));
}

/// KP-06: a gate is measured under the catalog it opened with, while the live lane follows a catalog update.
#[test]
fn kp06_a_gate_keeps_the_catalog_it_opened_with() {
    let _wd = init_testkit::watchdog::arm("kp06_a_gate_keeps_the_catalog_it_opened_with", WD);
    let rig = view_rig("kp06", &schema3("google", "gemini-4-argon"), vec![("google", "gemini-4-argon", 0, 2_000_000, 12_000_000)], "gemini-4-argon", 0);
    rig.proxy.open_gate("j-000001", kernel_proxy::GateKind::Promote, 3_000_000).unwrap();
    assert_eq!(rig.proxy.gate_catalog("j-000001").as_deref(), Some("2026.11.10.1"));
    // A short probe id: `wp5/kp06/probe/<12 hex>/run/proxy.sock` is 105 bytes in a 37-byte checkout path (limit 103).
    let probe = rig.home.join("probe/p/run/proxy.sock");
    rig.proxy
        .open_scope(kernel_proxy::OpenScope {
            scope_id: "j-000001/probe/a".into(),
            kind: kernel_proxy::ScopeKind::Probe,
            job_id: Some("j-000001".into()),
            visibility: kernel_proxy::Visibility::Kernel,
            cap_musd: 250_000,
            label: kernel_proxy::Label { sha: "c".into(), boot_reason: "gate".into(), model: "gemini-4-argon".into(), level: kernel_proxy::Level::L0 },
            socket: probe.clone(),
        })
        .unwrap();
    // The Root updates its catalog: a new version that prices the model ten times higher.
    let mut v: Value = serde_json::from_slice(&std::fs::read(fixture("view/catalog-embedded.json")).unwrap()).unwrap();
    v["catalog_version"] = json!("2026.11.11.0");
    for m in v["models"].as_array_mut().unwrap() {
        if m["key"] == "google/gemini-4-argon" {
            m["price"]["windows"]["standard"]["input"] = json!(20_000_000);
            m["price"]["changes"] = json!([]);
        }
    }
    let tmp = rig.home.join("root/catalog.json.tmp");
    std::fs::write(&tmp, format!("{v}\n")).unwrap();
    std::fs::rename(&tmp, rig.home.join("root/catalog.json")).unwrap();
    rig.proxy.reload(kernel_proxy::Reload::RootState).unwrap();
    let b = gemini_body();
    let path = "/google/v1beta/models/gemini-4-argon:generateContent";
    let (gs, ge) = end_record(&rig, &send(&probe, "POST", path, Some(&b), &[]));
    let (ls, le) = end_record(&rig, &send(&rig.sock, "POST", path, Some(&b), &[]));
    assert_eq!((gs["catalog_version"].as_str(), ls["catalog_version"].as_str()), (Some("2026.11.10.1"), Some("2026.11.11.0")));
    let unc = |e: &Value| e["usage"]["input_uncached"].as_u64().unwrap();
    assert!(unc(&ge) > 0 && unc(&le) > 0);
    let input_price = |e: &Value| {
        (e["cost_pusd"].as_u64().unwrap() - e["usage"]["input_cache_read"].as_u64().unwrap() * 100_000 - e["usage"]["output"].as_u64().unwrap() * 10_000_000) / unc(e)
    };
    if now_ms() < 1_796_032_800_000 {
        assert_eq!((input_price(&ge), input_price(&le)), (2_000_000, 20_000_000), "the gate at the old catalog, the live lane at the new");
    }
    let spend = rig.proxy.close_gate("j-000001").unwrap();
    assert_eq!(spend.catalog_version.as_deref(), Some("2026.11.10.1"));
    assert!(rig.proxy.gate_catalog("j-000001").is_none());
}

/// KP-07: the Root's new refusals reach the body as the kernel's codes, none retried (one egress request each).
#[test]
fn kp07_root_refusals_map_to_kernel_codes() {
    let _wd = init_testkit::watchdog::arm("kp07_root_refusals_map_to_kernel_codes", WD);
    let rig = view_rig("kp07", DEEPSEEK, vec![("deepseek", "deepseek-flash", 0, 300_000, 1_200_000)], "deepseek-flash", 0);
    let body = json!({"model": "deepseek-flash", "max_tokens": 10, "messages": [{"role": "user", "content": "x"}]});
    for (status, root, kernel_status, kernel) in [
        (403, "class.unpriced", 403, "egress.unpriced"),
        (403, "class.remote_fetch", 403, "egress.remote_fetch"),
        (403, "class.header", 403, "egress.header"),
        (403, "class.gateway", 403, "egress.gateway"),
        (403, "class.policy", 403, "egress.policy"),
        (429, "plan.exhausted", 429, "plan.exhausted"),
        (403, "plan.consent", 403, "plan.consent"),
    ] {
        rig.eg().refusals.lock().unwrap().push_back((status, root.into()));
        let before = rig.eg().seen.lock().unwrap().len();
        let r = send(&rig.sock, "POST", "/deepseek/chat/completions", Some(&body), &[]);
        assert_eq!(code(&r), (kernel_status, Some(kernel.to_string())), "{root}");
        assert_eq!(json_of(&r)["init"]["retryable"], false, "{root}");
        assert_eq!(rig.eg().seen.lock().unwrap().len(), before + 1, "{root}: not retried");
    }
}

/// KP-08: a schema-2 kernel config keeps loading and keeps its tables: a provider tied to a preset keeps the preset's
/// routes (a gateway alias that shares a catalog id is not re-routed by the view), and without a view nothing changes
/// (KP-00).
#[test]
fn kp08_schema_2_presets_stay_their_own() {
    let _wd = init_testkit::watchdog::arm("kp08_schema_2_presets_stay_their_own", WD);
    let cfg = "[model]\nprovider = \"openrouter\"\nid = \"m\"\n[proxy]\nroot_poll_s = 1\n[providers.openrouter]\npreset = \"deepseek\"\n[providers.openrouter.models.\"m\"]\nprices.standard = { input = \"1.00\", output = \"2.00\" }\n";
    let rig = view_rig("kp08", cfg, vec![("openrouter", "m", 0, 1_000_000, 2_000_000)], "m", 0);
    let body = json!({"model": "m", "messages": [{"role": "user", "content": "x"}]});
    assert_eq!(send(&rig.sock, "POST", "/openrouter/chat/completions", Some(&body), &[]).status, 200, "the preset's route");
    assert_eq!(code(&send(&rig.sock, "POST", "/openrouter/api/v1/chat/completions", Some(&body), &[])), (403, Some("route.not_allowed".into())), "not the view's");
}

/// Lane AUTH §5.3: a plan route is forwarded only on the body process's own connections. This test process is the
/// body (its pid is registered); `curl`, a child of it, is refused `plan.tool` and reaches nothing.
#[test]
fn plan_routes_are_the_body_process_s_own() {
    let _wd = init_testkit::watchdog::arm("plan_routes_are_the_body_process_s_own", WD);
    let rig = view_rig("plan", &schema3("openai-chatgpt", "gpt-6.1-sol"), vec![("openai-chatgpt", "gpt-6.1-sol", 0, 0, 0)], "gpt-6.1-sol", 0);
    let body = json!({"model": "gpt-6.1-sol", "stream": true, "store": false, "input": [{"role": "user", "content": "hi"}]});
    // No body registered: refused, nothing forwarded.
    let r = send(&rig.sock, "POST", "/openai-chatgpt/v1/responses", Some(&body), &[]);
    assert_eq!(code(&r), (403, Some("plan.tool".into())));
    assert!(rig.eg().seen_posts().is_empty());
    rig.proxy.set_body_pid("live", Some(std::process::id() as i32)).unwrap();
    let r = send(&rig.sock, "POST", "/openai-chatgpt/v1/responses", Some(&body), &[]);
    assert_eq!(r.status, 200, "the body itself: {}", r.text());
    assert_eq!(rig.eg().seen_posts().len(), 1);
    let (start, end) = end_record(&rig, &r);
    assert_eq!(start["reserved_pusd"], 0, "a plan row costs nothing");
    assert_eq!(end["cost_pusd"], 0);
    assert!(end["cost_ref_pusd"].as_u64().unwrap() > 0, "cost_ref from the row its shadow_price names (openai/gpt-6.1-sol)");
    // A child process on the same lane socket: refused, on billed and free routes alike.
    for (method, path, data) in [("POST", "/openai-chatgpt/v1/responses", Some(body.to_string())), ("GET", "/openai-chatgpt/v1/models", None)] {
        let mut c = std::process::Command::new("/usr/bin/curl");
        c.args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "--unix-socket"]).arg(&rig.sock).args(["-X", method]);
        if let Some(d) = data {
            c.args(["-H", "content-type: application/json", "--data", &d]);
        }
        let out = c.arg(format!("http://x{path}")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "403", "{method} {path} from a child");
    }
    assert_eq!(rig.eg().seen.lock().unwrap().len(), 1, "nothing a child sent reached the egress");
    drop(rig);
    // A plan-billed model of a provider that is not a plan provider: the model's billing alone guards it.
    let mut v: Value = serde_json::from_slice(&std::fs::read(fixture("view/catalog-embedded.json")).unwrap()).unwrap();
    for p in v["providers"].as_array_mut().unwrap() {
        if p["id"] == "openai-chatgpt" {
            p["kind"] = json!("api");
        }
    }
    let src = home("plan-model-view");
    let alt = src.join("catalog.json");
    std::fs::write(&alt, v.to_string()).unwrap();
    let rig = Rig::with_view("plan-model", RigOpts { config: Box::leak(schema3("openai-chatgpt", "gpt-6.1-sol").into_boxed_str()),
        models: vec![("openai-chatgpt", "gpt-6.1-sol", 0, 0, 0)], label_model: "gpt-6.1-sol", ..RigOpts::default() }, Some(&alt));
    std::fs::remove_dir_all(&src).unwrap();
    assert_eq!(code(&send(&rig.sock, "POST", "/openai-chatgpt/v1/responses", Some(&body), &[])), (403, Some("plan.tool".into())));
    assert_eq!(send(&rig.sock, "GET", "/openai-chatgpt/v1/models", None, &[]).status, 404, "a free route of a non-plan provider is not the plan's (the mock has no models route)");
}

/// KP-05 (the proxy's half; kernel-supervise tests/model_json.rs has the body's): the running body's model is the
/// default when it is priced, so the L0 rule follows `model.json`; an unpriced selection keeps `[model]` and says so.
#[test]
fn kp05_the_default_follows_the_running_body() {
    let _wd = init_testkit::watchdog::arm("kp05_the_default_follows_the_running_body", WD);
    let models = vec![("deepseek", "deepseek-flash", 0, 300_000, 1_200_000), ("anthropic", "claude-sonnet-5-5", 0, 3_000_000, 15_000_000)];
    let rig = view_rig("kp05", DEEPSEEK, models, "claude-sonnet-5-5", 0);
    let msg = json!({"model": "claude-sonnet-5-5", "max_tokens": 10, "messages": [{"role": "user", "content": "x"}]});
    // [model] is deepseek-flash: Claude is routed, refused at L0.
    assert_eq!(code(&send(&rig.sock, "POST", "/anthropic/v1/messages", Some(&msg), &[])), (400, Some("request.model_not_routed".into())));
    rig.proxy.set_default_model("anthropic", "claude-sonnet-5-5");
    assert_eq!(get_json(&rig.sock, "/_init/stats")["routing"]["default"], "anthropic/claude-sonnet-5-5");
    let r = send(&rig.sock, "POST", "/anthropic/v1/messages", Some(&msg), &[]);
    assert_ne!(r.header("x-init-error"), Some("request.model_not_routed"), "{}", r.text());
    assert_eq!(rig.eg().seen_posts().last().unwrap().path, "/anthropic/v1/messages", "Claude from the view, without a config block");
    // An unpriced selection: the default stays [model], with a note.
    rig.proxy.set_default_model("nope", "x");
    assert_eq!(get_json(&rig.sock, "/_init/stats")["routing"]["default"], "deepseek/deepseek-flash");
    assert!(rig.alerts.lock().unwrap().iter().any(|a| a.code == "catalog_view_notes" && a.message.contains("nope/x is not priced")));
}
