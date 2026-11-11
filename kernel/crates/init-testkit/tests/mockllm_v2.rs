//! PV-18's fixture corpus and the `init-mockllm` binary's new modes:
//! - `fixtures/conformance/<target>.jsonl`: the conformance request set (docs/providers-v2.md §3.3.6) run
//!   against the mock for every api and Chat Completions dialect, every strict mode on, byte for byte
//!   (bless with `INIT_TESTKIT_BLESS=1`, then review the diff). `fixtures/conformance/SOURCES.toml` is
//!   generated with them from the dialect table.
//! - `fixtures/local/<kind>/*.json`: the `--server` fakes' default answers, byte for byte.
//! - every fixture under `fixtures/` has a source record (an official URL or "synthetic").
//! - the binary: `--server` + the `conformance` subcommand over TCP (pass, and fail with
//!   `--conformance-fail`), `--oauth` discovery.

use init_testkit::mockllm::client::{self, HttpResponse};
use init_testkit::mockllm::conformance::{self, Api, Run};
use init_testkit::mockllm::dialect::{self, DIALECTS};
use init_testkit::mockllm::local::{LocalConfig, LocalServer, ServerKind};
use init_testkit::mockllm::{Mock, MockConfig, MockRequest, Mode, Script, canon};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const WD: Duration = Duration::from_secs(60);

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn bless() -> bool {
    std::env::var_os("INIT_TESTKIT_BLESS").is_some()
}

fn check_or_bless(rel: &str, got: &[u8]) {
    let path = fixtures().join(rel);
    if bless() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with INIT_TESTKIT_BLESS=1)", path.display()));
    assert!(
        want == got,
        "{rel} differs from the fixture.\n--- want\n{}\n--- got\n{}",
        String::from_utf8_lossy(&want),
        String::from_utf8_lossy(got)
    );
}

/// Every api and dialect, with the base path the runner uses against an upstream-mode mock.
fn targets() -> Vec<(Api, String)> {
    let mut t = vec![(Api::Chat("deepseek".into()), String::new())];
    t.extend(
        DIALECTS
            .iter()
            .map(|d| (Api::Chat(d.id.into()), format!("/_dialect/{}/v1", d.id))),
    );
    t.push((Api::Messages, "/v1".into()));
    t.push((Api::Responses, "/v1".into()));
    t.push((Api::Gemini, "/v1beta".into()));
    t.push((Api::Interactions, "/v1beta".into()));
    t
}

fn in_process(m: &Mock) -> impl FnMut(&MockRequest) -> std::io::Result<HttpResponse> + '_ {
    |req| {
        let r = m.respond(req);
        Ok(HttpResponse {
            status: r.status,
            headers: r.headers.clone(),
            body: r.body_bytes(),
            complete: !r.is_cut(),
        })
    }
}

/// The source record of a conformance transcript.
fn conformance_source(api: &Api) -> String {
    let (source, unverified): (&str, Vec<&str>) = match api {
        Api::Chat(d) if d == "deepseek" => {
            ("https://api-docs.deepseek.com/guides/thinking_mode", vec![])
        }
        Api::Chat(d) => {
            let row = dialect::lookup(d).unwrap();
            (row.source, row.unverified.to_vec())
        }
        Api::Messages => (
            "https://platform.claude.com/docs/en/build-with-claude/preserved-thinking",
            vec!["the mock's signature format and 400 texts after their documented prefixes"],
        ),
        Api::Responses => (
            "https://platform.openai.com/docs/api-reference/responses-streaming",
            vec![],
        ),
        Api::Gemini => (
            "https://ai.google.dev/api/generate-content",
            vec!["usageMetadata on every chunk (earlier chunks carry the prompt count only)"],
        ),
        Api::Interactions => ("https://ai.google.dev/api/interactions-api", vec![]),
    };
    let mut s = format!(
        "[\"{}.jsonl\"]\nsource = {}\nstatus = \"doc-derived\"\n",
        api.target_name(),
        canon::str_lit(source)
    );
    let list: Vec<String> = unverified.iter().map(|u| canon::str_lit(u)).collect();
    s.push_str(&format!("unverified = [{}]\n", list.join(", ")));
    s
}

#[test]
fn conformance_corpus_is_byte_exact() {
    let mut sources = String::from(
        "# The conformance transcripts (PV-18), generated with them by tests/mockllm_v2.rs from the dialect table\n\
         # (src/mockllm/dialect.rs). \"doc-derived\": the wire shape follows `source` (and lane D's\n\
         # build/status/lanes-060/D-facts.md); ids, text and numbers are the mock's own (synthetic).\n",
    );
    for (api, base) in targets() {
        // 64-character deltas keep the corpus small; the self-tests split at every size.
        let meta = r#"{"v":1,"kind":"meta","name":"conformance","chunk":64}"#;
        let mut c = MockConfig::new(Mode::Upstream, Script::parse(meta, Path::new(".")).unwrap());
        c.conformance_responder = true;
        c.strict_deepseek = true;
        c.strict_dialect = true;
        c.strict_binding = true;
        let m = Mock::new(c).unwrap();
        let run = Run {
            api: api.clone(),
            model: "conf-model".into(),
            base,
            headers: vec![],
            overflow: true,
        };
        let reports = conformance::run(&run, &mut in_process(&m));
        let mut text = String::new();
        for r in &reports {
            assert!(r.pass, "{api:?} {}: {}", r.case.name(), r.detail);
            for e in &r.exchanges {
                text.push_str(&e.to_line());
                text.push('\n');
            }
        }
        check_or_bless(
            &format!("conformance/{}.jsonl", api.target_name()),
            text.as_bytes(),
        );
        sources.push('\n');
        sources.push_str(&conformance_source(&api));
    }
    check_or_bless("conformance/SOURCES.toml", sources.as_bytes());
}

/// The fakes' default answers.
fn local_fixtures() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for kind in [
        ServerKind::Ollama,
        ServerKind::LlamaServer,
        ServerKind::Vllm,
    ] {
        let s = LocalServer::new(LocalConfig::new(kind));
        let mut add = |name: &str, req: MockRequest| {
            let (r, _) = s.handle(&req).unwrap();
            out.push((format!("local/{}/{name}", kind.as_str()), r.body_bytes()));
        };
        add("v1-models.json", MockRequest::get("/v1/models"));
        match kind {
            ServerKind::Ollama => {
                let m = s.models()[0].clone();
                add(
                    "api-show.json",
                    MockRequest::post("/api/show", &[], format!("{{\"model\":\"{m}\"}}")),
                );
                add("api-tags.json", MockRequest::get("/api/tags"));
            }
            ServerKind::LlamaServer => add("props.json", MockRequest::get("/props")),
            ServerKind::Vllm => {}
        }
    }
    out
}

#[test]
fn local_fixtures_are_byte_exact() {
    for (rel, bytes) in local_fixtures() {
        check_or_bless(&rel, &bytes);
    }
}

/// Every wire fixture (`*.sse`, `*.json`, `*.jsonl`) under `fixtures/` has a record in the nearest
/// `SOURCES.toml` (the file's own directory, else its parent's) with a source and a status.
#[test]
fn every_fixture_has_a_source() {
    if bless() {
        return; // the blessing tests write the generated records first
    }
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if matches!(
                p.extension().and_then(|x| x.to_str()),
                Some("sse" | "json" | "jsonl")
            ) {
                out.push(p);
            }
        }
    }
    let root = fixtures();
    let mut files = Vec::new();
    for sub in ["deepseek", "anthropic", "openai", "bedrock", "conformance", "local"] {
        walk(&root.join(sub), &mut files);
    }
    assert!(files.len() > 40, "{}", files.len());
    for f in files {
        let mut dir = f.parent().unwrap().to_path_buf();
        let table = loop {
            let s = dir.join("SOURCES.toml");
            if s.exists() {
                break toml::from_str::<toml::Table>(&std::fs::read_to_string(&s).unwrap())
                    .unwrap_or_else(|e| panic!("{}: {e}", s.display()));
            }
            assert!(
                dir != root && dir.pop(),
                "no SOURCES.toml above {}",
                f.display()
            );
        };
        let key = f.strip_prefix(&dir).unwrap().to_str().unwrap().to_string();
        let rec = table
            .get(&key)
            .and_then(|v| v.as_table())
            .unwrap_or_else(|| panic!("{} has no record in {}/SOURCES.toml", key, dir.display()));
        let status = rec.get("status").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            ["official-example", "doc-derived", "synthetic", "hand-made"].contains(&status),
            "{key}: status {status:?}"
        );
        let source = rec.get("source").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            source.starts_with("https://") || status == "synthetic",
            "{key}: source {source:?}"
        );
    }
}

struct Spawned(Child);
impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn test_home(name: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-homes/pv18");
    std::fs::create_dir_all(&base).unwrap();
    let d = base.canonicalize().unwrap().join(name);
    if d.exists() {
        std::fs::remove_dir_all(&d).unwrap(); // exact path, owned by this test
    }
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Start the binary with `args` on a free loopback port; its address.
fn start(home: &Path, args: &[&str]) -> (Spawned, String) {
    let pf = home.join("mock.port");
    let child = init_testkit::watchdog::spawn(
        Command::new(env!("CARGO_BIN_EXE_init-mockllm"))
            .args([
                "--mode",
                "upstream",
                "--listen",
                "127.0.0.1:0",
                "--port-file",
            ])
            .arg(&pf)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .unwrap();
    let guard = Spawned(child);
    let t = Instant::now();
    while !pf.exists() {
        assert!(t.elapsed() < Duration::from_secs(20), "no port file");
        std::thread::sleep(Duration::from_millis(20));
    }
    let port = std::fs::read_to_string(&pf).unwrap().trim().to_string();
    (guard, format!("127.0.0.1:{port}"))
}

fn conformance_cli(addr: &str, api: &str, record: &Path) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_init-mockllm"))
        .args([
            "conformance",
            "--url",
            &format!("http://{addr}"),
            "--api",
            api,
            "--model",
            "qwen3.6:35b-a3b",
            "--record",
        ])
        .arg(record)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn binary_local_server_and_conformance_cli() {
    let _wd = init_testkit::watchdog::arm("binary_local_server_and_conformance_cli", WD);
    let home = test_home("cli");
    let (guard, addr) = start(&home, &["--server", "ollama", "--server-context", "65536"]);
    let models = client::request_tcp(&addr, &MockRequest::get("/v1/models")).unwrap();
    let v: Value = serde_json::from_slice(&models.body).unwrap();
    assert_eq!(v["data"][0]["owned_by"], "library");
    let rec = home.join("probe.jsonl");
    let (code, out) = conformance_cli(&addr, "chat_completions:ollama", &rec);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(
        out.lines().filter(|l| l.starts_with("PASS ")).count(),
        6,
        "{out}"
    );
    let lines = std::fs::read_to_string(&rec).unwrap();
    assert!(
        lines
            .lines()
            .all(|l| serde_json::from_str::<Value>(l).is_ok())
    );
    drop(guard);
    let (guard, addr) = start(&home, &["--server", "ollama", "--conformance-fail"]);
    let (code, out) = conformance_cli(&addr, "chat_completions:ollama", &rec);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("FAIL parallel"), "{out}");
    drop(guard);
    let bad = Command::new(env!("CARGO_BIN_EXE_init-mockllm"))
        .args(["conformance", "--url", "http://127.0.0.1:1"])
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(bad.code(), Some(64));
}

#[test]
fn binary_oauth_mode() {
    let _wd = init_testkit::watchdog::arm("binary_oauth_mode", WD);
    let home = test_home("oauth");
    let (_guard, addr) = start(
        &home,
        &[
            "--oauth",
            "--oauth-issuer",
            "http://127.0.0.1:9",
            "--oauth-require-bearer",
        ],
    );
    let d = client::request_tcp(
        &addr,
        &MockRequest::get("/.well-known/openid-configuration"),
    )
    .unwrap();
    let v: Value = serde_json::from_slice(&d.body).unwrap();
    assert_eq!(v["jwks_uri"], "http://127.0.0.1:9/.well-known/jwks.json");
    let body =
        r#"{"input":[{"content":"go","role":"user"}],"model":"m","store":false,"stream":true}"#;
    let r = client::request_tcp(&addr, &MockRequest::post("/v1/responses", &[], body)).unwrap();
    assert_eq!(r.status, 401, "--oauth-require-bearer");
}
