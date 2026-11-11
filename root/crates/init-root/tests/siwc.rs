//! PV-08 end to end (providers v2 §3.4.4, tests OA-02, OA-06, OA-07, OA-08, OA-09; lane AUTH's design §5): a
//! test-mode Root signs in to lane DIA's mock authorization server (`init-mockllm --oauth`, PV-18) over its owner
//! socket, the mock's authorize answer standing in for the browser; then plan requests go through the egress socket
//! as the kernel proxy sends them, to the same mock's Responses route (`--strict siwc`, `--oauth-require-bearer`).
//! The kernel is `init-root-fakekernel` (tests/support), which the Root spawns in the kernel's sandbox: since PV-20 B1
//! the Root forwards a plan request only from that process (and since PEER any request), so the requests go through it
//! (`work/fk-egress.json`).
//! No real endpoint, no browser, no real credential. Homes live under `root/target/test-homes/siwc/`.
#![cfg(feature = "test-fixtures")]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_init-root");
const FK: &str = env!("CARGO_BIN_EXE_init-root-fakekernel");

struct Home {
    dir: PathBuf,
    rh: PathBuf,
    ih: PathBuf,
}

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill(); // our own child, by its handle
        let _ = self.0.wait();
    }
}

fn wait(secs: u64, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(secs), "condition not met within {secs} s");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// `INIT_MOCKLLM_BIN` when it takes `--oauth` (lane DIA's PV-18 build).
fn mock_bin() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("INIT_MOCKLLM_BIN")?);
    let o = Command::new(&p).arg("--help").output().ok()?;
    (String::from_utf8_lossy(&o.stdout).contains("--oauth") || String::from_utf8_lossy(&o.stderr).contains("--oauth")).then_some(p)
}

fn home(name: &str) -> Home {
    let base = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")).unwrap().join("test-homes/siwc");
    let dir = base.join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap(); // exact path, created by an earlier run of this test
    }
    fs::create_dir_all(dir.join("rel")).unwrap();
    fs::create_dir_all(dir.join("tc/bin")).unwrap();
    fs::copy(FK, dir.join("rel/init-kernel")).unwrap();
    Home { rh: dir.join("rh"), ih: dir.join("ih"), dir }
}

/// The plan provider on the mock (schema 1): `gpt-6.1-sol` at no price, at most `cap` plan requests a day.
fn charter(port: u16, cap: u64) -> String {
    format!("schema_version = 1\n[purpose]\ntext = \"SIWC test home.\"\n[autonomy]\nmax_level = 4\n[quotas]\ndisk_min_free_gib = 0\n\
        [sealed]\nreserve_usd = \"0.00\"\naudit_usd = \"0.00\"\n[root]\ntest_mode = true\n[money]\nday_usd = \"1.00\"\ntotal_usd = \"5.00\"\n\
        [actions.providers]\ndestinations = [\"127.0.0.1:{port}\"]\npaths = [\"v1/responses\"]\n\
        [actions.providers.models.\"gpt-6.1-sol\"]\nmin_level = 0\ninput_musd_per_mtok = 0\noutput_musd_per_mtok = 0\n\
        [actions.providers.providers.openai-chatgpt]\nhost = \"127.0.0.1:{port}\"\napi = \"responses\"\nauth = \"oauth_pkce\"\nrequests_per_day = {cap}\n")
}

impl Home {
    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear().env("HOME", &self.dir).env("INIT_ROOT_HOME", &self.rh).env("INIT_HOME", &self.ih).env("PATH", "/usr/bin:/bin");
        c
    }
    fn install(&self, ch: &str) {
        let f = self.dir.join("charter.toml");
        fs::write(&f, ch).unwrap();
        let (rel, tc) = (self.dir.join("rel"), self.dir.join("tc"));
        let o = self.cmd().args(["install", "--charter", f.to_str().unwrap(), "--release", rel.to_str().unwrap(), "--toolchain", tc.to_str().unwrap()])
            .stdin(Stdio::null()).output().unwrap();
        assert_eq!(o.status.code(), Some(0), "install: {}", String::from_utf8_lossy(&o.stderr));
    }
    /// The daemon, with the fake kernel ready.
    fn daemon(&self, env: &[(&str, &str)]) -> Kill {
        let info: Value = serde_json::from_str(&fs::read_to_string(self.rh.join("install.json")).unwrap()).unwrap();
        let s = |k: &str| info[k].as_str().unwrap_or("").to_string();
        let mut c = self.cmd();
        c.arg("start").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .env("INIT_TEST_TOOLCHAIN", s("toolchain")).env("INIT_TEST_DEVDIR", s("devdir")).env("INIT_TEST_HOME_REAL", &self.dir);
        for (k, v) in env {
            c.env(k, v);
        }
        let d = Kill(c.spawn().unwrap());
        wait(10, || UnixStream::connect(self.rh.join("run/egress.sock")).is_ok() && UnixStream::connect(self.rh.join("run/owner.sock")).is_ok());
        let n = self.fk("ready").len();
        wait(30, || self.fk("ready").len() > n);
        d
    }
    fn fk(&self, ev: &str) -> Vec<Value> {
        let s = fs::read_to_string(self.ih.join("state/kernel/fk.jsonl")).unwrap_or_default();
        s.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["ev"] == ev).collect()
    }
    /// An owner line on `owner.sock`, as the TUI sends it; the Root relays it to the kernel, which opens an owner turn.
    fn say(&self, text: &str) {
        let n = self.fk("owner.in").len();
        let mut s = UnixStream::connect(self.rh.join("run/owner.sock")).unwrap();
        writeln!(s, "{}", json!({"t": "line", "text": text})).unwrap();
        wait(10, || self.fk("owner.in").len() > n);
    }
    /// Upstream requests the mock answered on its Responses route.
    fn upstream(&self) -> usize {
        fs::read_to_string(self.dir.join("mock/mock.log.jsonl")).unwrap_or_default().lines().filter(|l| l.contains("/responses")).count()
    }
    /// One owner request frame; the whole answer.
    fn owner(&self, cmd: &str, args: Value) -> Value {
        let mut s = UnixStream::connect(self.rh.join("run/owner.sock")).unwrap();
        writeln!(s, "{}", json!({"args": args, "cmd": cmd, "id": "t", "v": 1})).unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    /// An attached client (no replay): it sees the Root's notices from now on.
    fn attach(&self, replay: bool) -> BufReader<UnixStream> {
        let mut s = UnixStream::connect(self.rh.join("run/owner.sock")).unwrap();
        writeln!(s, "{}", json!({"replay": replay, "t": "attach"})).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        BufReader::new(s)
    }
    fn records(&self, kind: &str) -> Vec<Value> {
        let s = fs::read_to_string(self.rh.join("lineage/lineage.jsonl")).unwrap_or_default();
        s.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).filter(|r| r["kind"] == kind).map(|r| r["data"].clone()).collect()
    }
    fn alerts(&self) -> String {
        fs::read_to_string(self.rh.join("alerts.jsonl")).unwrap_or_default()
    }
    /// A plan request on the egress socket, as the kernel proxy sends it, sent by the fake kernel itself. Every answer
    /// is also kept in `ZONE`, the zone's view, for the leak check.
    fn plan(&self, scope: &str, body: &Value) -> (u16, Value, String) {
        self.plan_from(scope, body, false)
    }
    /// The same request from the kernel's own process (`child` false) or from a child of it (true), which shares the
    /// kernel's sandbox as a command G0 runs does.
    fn plan_from(&self, scope: &str, body: &Value, child: bool) -> (u16, Value, String) {
        let raw = plan_raw(scope, body);
        let n = self.fk("egress").len();
        let (tmp, dst) = (self.ih.join("work/fk-egress.tmp"), self.ih.join("work/fk-egress.json"));
        fs::create_dir_all(self.ih.join("work")).unwrap();
        fs::write(&tmp, json!({"raw": raw, "child": child}).to_string()).unwrap();
        fs::rename(tmp, dst).unwrap();
        wait(60, || self.fk("egress").len() > n);
        let e = self.fk("egress").swap_remove(n);
        assert_eq!(e["child"], child);
        answer(e["raw"].as_str().unwrap().to_string())
    }
    /// PEER: the same request from this test's own process, which a daemon started with `INIT_TEST_EGRESS_PEER=parent`
    /// admits on the socket beside the kernel (test-fixtures builds only).
    fn plan_direct(&self, scope: &str, body: &Value) -> (u16, Value, String) {
        let mut s = UnixStream::connect(self.rh.join("run/egress.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(plan_raw(scope, body).as_bytes()).unwrap();
        let mut text = String::new();
        let _ = s.read_to_string(&mut text);
        answer(text)
    }
}

fn plan_raw(scope: &str, body: &Value) -> String {
    let body = body.to_string();
    format!("POST /openai-chatgpt/v1/responses HTTP/1.1\r\nhost: egress\r\nconnection: close\r\ncontent-type: application/json\r\n\
        x-egress-scope: {scope}\r\nx-init-session: s1\r\nx-init-purpose: turn\r\nauthorization: Bearer zone-forged\r\ncontent-length: {}\r\n\r\n{body}", body.len())
}

/// An egress answer as (status, {code, body}, the whole text); the text is also kept in `ZONE`, the zone's view.
fn answer(text: String) -> (u16, Value, String) {
    ZONE.lock().unwrap().push_str(&text);
    let status = text.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let code = text.lines().find_map(|l| l.strip_prefix("x-init-egress-error: ")).unwrap_or("").to_string();
    let json = text.find("\r\n\r\n").and_then(|i| text[i + 4..].find('{').map(|j| &text[i + 4 + j..]))
        .and_then(|b| serde_json::from_str::<Value>(b.trim_end_matches(|c: char| c != '}')).ok()).unwrap_or(Value::Null);
    (status, json!({"code": code, "body": json}), text)
}

/// Every file under `d`, as text, but `skip`.
fn all_text(d: &Path, skip: &Path) -> String {
    let mut out = String::new();
    let mut stack = vec![d.to_path_buf()];
    while let Some(p) = stack.pop() {
        for e in fs::read_dir(&p).into_iter().flatten().flatten() {
            let path = e.path();
            if path.starts_with(skip) || path.extension().is_some_and(|x| x == "sock") {
                continue;
            }
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                stack.push(path);
            } else if let Ok(b) = fs::read(&path) {
                out.push_str(&format!("\n== {}\n{}", path.display(), String::from_utf8_lossy(&b)));
            }
        }
    }
    out
}

/// The mock's tokens and codes, an RS256 JWT's header (the ID token), and the email in its claims.
/// What the zone received from the egress socket in this process (both tests).
static ZONE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

const LEAKS: [&str; 5] = ["mock-at-", "mock-rt-", "mock-code-", "eyJhbGciOiJSUzI1NiIs", "owner@example.test"];

fn mock(h: &Home, script: &str) -> (Kill, u16) {
    let bin = mock_bin().unwrap();
    let s = h.dir.join("s.mock.jsonl");
    fs::write(&s, script).unwrap();
    let pf = h.dir.join("mock.port");
    let m = Kill(Command::new(bin).args(["--mode", "upstream", "--listen", "127.0.0.1:0", "--strict", "siwc", "--oauth", "--oauth-require-bearer", "--port-file"])
        .arg(&pf).arg("--script").arg(&s).arg("--record-dir").arg(h.dir.join("mock")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    wait(10, || fs::read_to_string(&pf).is_ok_and(|s| s.trim().parse::<u16>().is_ok()));
    (m, fs::read_to_string(&pf).unwrap().trim().parse().unwrap())
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0).build().into()
}

/// The browser's part: the mock's authorize answer, then that one redirect to the Root's listener.
fn browse(url: &str) -> String {
    let a = http();
    let r = a.get(url).call().unwrap();
    assert_eq!(r.status().as_u16(), 302);
    let loc = r.headers().get("location").unwrap().to_str().unwrap().to_string();
    assert!(loc.starts_with("http://127.0.0.1:") && loc.contains("/auth/callback?code=mock-code-"), "{loc}");
    let mut r = a.get(&loc).call().unwrap();
    r.body_mut().read_to_string().unwrap()
}

fn login_notice(c: &mut BufReader<UnixStream>) -> Value {
    loop {
        let mut l = String::new();
        assert!(c.read_line(&mut l).unwrap() > 0, "the attach connection closed before the login notice");
        let f: Value = serde_json::from_str(&l).unwrap();
        if f["t"] == "notice" && f["code"] == "login" {
            assert_eq!(f["src"], "root");
            return f;
        }
    }
}

fn body() -> Value {
    json!({"input": [{"content": "hi", "role": "user"}], "model": "gpt-6.1-sol", "store": false, "stream": true})
}

/// OA-02 on the daemon, the consent, the plan policy, OA-08, OA-09, OA-07, and no token in any file or frame.
#[test]
fn siwc_sign_in_plan_policy_errors_and_logout() {
    if mock_bin().is_none() {
        eprintln!("SKIP siwc_sign_in_plan_policy_errors_and_logout: set INIT_MOCKLLM_BIN to lane DIA's init-mockllm (--oauth)");
        return;
    }
    let h = home("e2e");
    let usage = r#""usage":{"input":30,"output":7}"#;
    let script = [
        format!(r#"{{"v":1,"kind":"turn","reply":{{"text":"From the plan.",{usage}}}}}"#),
        r#"{"v":1,"kind":"turn","fault":{"kind":"http","status":429,"body":{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit","type":"usage_limit"}}}}"#.into(),
        r#"{"v":1,"kind":"turn","fault":{"kind":"http","status":401,"body":{"error":{"code":"subscription_sharing_invalid_user","message":"who","type":"auth"}}}}"#.into(),
        r#"{"v":1,"kind":"turn","fault":{"kind":"http","status":403,"body":{"error":{"code":"subscription_sharing_user_not_eligible","message":"no","type":"auth"}}}}"#.into(),
    ].join("\n") + "\n";
    let (m, port) = mock(&h, &script);
    let issuer = format!("http://127.0.0.1:{port}");
    h.install(&charter(port, 5));
    let d = h.daemon(&[("INIT_TEST_OAUTH_ISSUER", &issuer)]);
    // before a sign-in: refused, naming the login command
    let (s, r, _) = h.plan("live", &body());
    assert_eq!((s, r["code"].as_str()), (503, Some("class.disabled")), "{r}");
    assert!(r["body"]["error"]["message"].as_str().unwrap().contains("login openai-chatgpt"), "{r}");
    // OA-02 through owner.sock: login.start, the browser's part, the notice
    let mut watch = h.attach(false);
    let st = h.owner("login.start", json!({"provider": "openai-chatgpt"}));
    assert_eq!(st["ok"], true, "{st}");
    let url = st["result"]["url"].as_str().unwrap();
    assert!(url.starts_with(&format!("{issuer}/api/accounts/authorize?response_type=code&client_id=dynamic_agent_client&agent_name_hint=INIT%20Agent")), "{url}");
    assert_eq!(st["result"]["expires_in_s"], 300);
    assert_eq!(h.owner("login.start", json!({"provider": "openai-chatgpt"}))["error"]["code"], "login.busy");
    assert_eq!(h.owner("login.start", json!({"provider": "openai"}))["error"]["code"], "login.unsupported");
    assert!(browse(url).contains("Signed in. You can close this tab."));
    let n = login_notice(&mut watch);
    assert_eq!(n["data"], json!({"background": false, "ok": true, "provider": "openai-chatgpt"}), "{n}");
    let cred = h.records("credential");
    assert_eq!(cred, vec![json!({"action": "login", "backend": "file", "kind": "oauth_pkce", "provider": "openai-chatgpt"})]);
    let check = h.cmd().args(["keys", "check"]).output().unwrap();
    assert!(String::from_utf8_lossy(&check.stdout).contains("oauth/openai-chatgpt: present"), "{}", String::from_utf8_lossy(&check.stdout));
    // without consent: a background scope, and the live lane with no owner turn open (no owner line yet), are refused
    for scope in ["gate", "member", "live"] {
        let (s, r, _) = h.plan(scope, &body());
        assert_eq!((s, r["code"].as_str(), r["body"]["init"]["retryable"].as_bool()), (403, Some("plan.consent"), Some(false)), "{scope}: {r}");
    }
    assert!(h.alerts().contains("plan_background"));
    // consent is the Root's typed confirmation
    let c = h.owner("login.consent", json!({"provider": "openai-chatgpt", "background": true}));
    assert_eq!((c["error"]["code"].as_str(), c["error"]["data"]["phrase"].as_str()), (Some("root.confirm"), Some("allow background")), "{c}");
    assert!(c["error"]["data"]["question"].as_str().unwrap().starts_with("May INIT also use your ChatGPT plan for background work"));
    assert_eq!(h.owner("login.consent", json!({"provider": "openai-chatgpt", "background": true, "confirm": "sure"}))["error"]["code"], "root.confirm");
    // REV-D-EDGE D7: a chat reply (the owner's `yes` to the agent's own question) is not the phrase
    assert_eq!(h.owner("login.consent", json!({"provider": "openai-chatgpt", "background": true, "confirm": "yes"}))["error"]["code"], "root.confirm");
    assert_ne!(h.records("credential").last().unwrap()["action"], "consent_on");
    assert_eq!(h.owner("login.consent", json!({"provider": "openai-chatgpt", "background": true, "confirm": "allow background"}))["result"]["background"], true);
    assert_eq!(h.records("credential").last().unwrap()["action"], "consent_on");
    // OA-08: the plan's request rules, before anything is sent (no plan request is counted)
    for (k, v) in [("max_output_tokens", json!(100)), ("store", json!(true)), ("temperature", json!(0.2))] {
        let mut b = body();
        b[k] = v;
        let (s, r, _) = h.plan("gate", &b);
        assert_eq!((s, r["code"].as_str()), (403, Some("class.policy")), "{k}: {r}");
    }
    let mut b = body();
    b["tools"] = json!([{"type": "web_search"}]);
    assert_eq!(h.plan("gate", &b).1["code"], "class.provider_tool", "a hosted tool");
    // with consent a gate may use the plan: the mock saw the Root's bearer (it requires one it issued), not the zone's
    let (s, r, text) = h.plan("gate", &body());
    assert_eq!(s, 200, "{r} {text}");
    assert!(text.contains("From the plan."), "{text}");
    // OA-09: 429 usage limit → plan.exhausted (not retried), alert plan_exhausted
    let (s, r, _) = h.plan("gate", &body());
    assert_eq!((s, r["code"].as_str(), r["body"]["init"]["retryable"].as_bool()), (429, Some("plan.exhausted"), Some(false)), "{r}");
    assert!(h.alerts().contains("plan_exhausted") && h.alerts().contains("Manage usage"));
    // 401 invalid user: the Root refreshes once; the refresh works, so the session is kept
    let refreshes = || -> u64 {
        let mut r = http().get(format!("{issuer}/_oauth/state")).call().unwrap();
        serde_json::from_str::<Value>(&r.body_mut().read_to_string().unwrap()).unwrap()["refreshes"].as_u64().unwrap()
    };
    let (s, r, _) = h.plan("gate", &body());
    assert_eq!((s, r["code"].as_str()), (401, Some("upstream.auth")), "{r}");
    assert_eq!(refreshes(), 1);
    assert!(h.rh.join("keys/oauth/openai-chatgpt.json").exists());
    // 403 not eligible: the provider stops until the next sign-in
    let (s, r, _) = h.plan("gate", &body());
    assert_eq!((s, r["code"].as_str()), (403, Some("upstream.auth")), "{r}");
    assert!(h.alerts().contains("plan_not_eligible"));
    let (s, r, _) = h.plan("gate", &body());
    assert_eq!((s, r["code"].as_str()), (503, Some("class.disabled")), "not eligible: {r}");
    // requests_per_day = 5: the five admitted above; the sixth is refused before anything else
    let (s, r, _) = h.plan("gate", &body());
    assert_eq!((s, r["code"].as_str()), (429, Some("plan.exhausted")), "{r}");
    let counts: Value = serde_json::from_slice(&fs::read(h.rh.join("state/plan-openai-chatgpt.json")).unwrap()).unwrap();
    assert_eq!(counts["days"][0][1], 5, "{counts}");
    assert_eq!(counts["days"][0][2], 37, "the first answer's usage, 30 + 7 tokens");
    // OA-07: logout revokes, deletes the tokens, takes consent back; the ids stay
    let lo = h.owner("logout", json!({"provider": "openai-chatgpt"}));
    assert_eq!(lo["result"], json!({"provider": "openai-chatgpt", "revoked": true}), "{lo}");
    assert!(!h.rh.join("keys/oauth/openai-chatgpt.json").exists());
    let app: Value = serde_json::from_slice(&fs::read(h.rh.join("keys/oauth/openai-chatgpt.app.json")).unwrap()).unwrap();
    assert!(app["client_id"].as_str().unwrap().starts_with("oaiapp_mock") && app["host_id"].as_str().unwrap().starts_with("urn:uuid:") && app["background"] == false);
    let actions: Vec<Value> = h.records("credential").iter().map(|r| r["action"].clone()).collect();
    assert_eq!(actions, vec![json!("login"), json!("consent_on"), json!("logout"), json!("consent_off")]);
    // the Root's own lines (lane KT's /login and /logout in `init-root attach`) call the same sign-in functions (INT-B)
    let mut lines = h.attach(false);
    // the lines go on the attached connection itself, as the TUI sends them
    let say = |c: &mut BufReader<UnixStream>, t: &str| writeln!(c.get_mut(), "{}", json!({"t": "line", "text": t})).unwrap();
    let next = |c: &mut BufReader<UnixStream>| -> String {
        let mut seen = String::new();
        loop {
            let mut l = String::new();
            let n = c.read_line(&mut l).unwrap_or_else(|e| panic!("no notice for the line ({e}); frames seen: {seen}"));
            assert!(n > 0, "the attach connection closed before the line's notice; frames seen: {seen}");
            seen.push_str(&l);
            let f: Value = serde_json::from_str(&l).unwrap();
            let text = f["text"].as_str().unwrap_or("");
            if f["t"] == "notice" && f["src"] == "root" && f["code"].is_null() && !text.starts_with("[root] attached:") {
                return text.to_string();
            }
        }
    };
    loop {
        // the attach is registered once its greeting is written: a line's notice before it would reach no client
        let mut l = String::new();
        assert!(lines.read_line(&mut l).unwrap() > 0, "the attach connection closed before its greeting");
        if l.contains("[root] attached:") {
            break;
        }
    }
    say(&mut lines, "/logout openai-chatgpt");
    let t = next(&mut lines);
    assert!(t.contains("openai-chatgpt: not signed in"), "{t}");
    say(&mut lines, "/login openai-chatgpt background on");
    let t = next(&mut lines);
    assert!(t.contains("typed consent") && t.contains("--background on"), "{t}");
    say(&mut lines, "/login openai-chatgpt");
    let t = next(&mut lines);
    assert!(t.contains(&format!("sign in at {issuer}/api/accounts/authorize?")), "{t}");
    // a pasted redirect line is held back by the line guard (and never reaches the queue)
    let mut s = UnixStream::connect(h.rh.join("run/owner.sock")).unwrap();
    writeln!(s, "{}", json!({"t": "line", "text": "http://127.0.0.1:1455/auth/callback?code=mock-code-99&state=x"})).unwrap();
    drop(s);
    std::thread::sleep(Duration::from_millis(300));
    // no token, code, ID token or email anywhere on disk (the mock's own files aside), nor in the replay ring
    let disk = all_text(&h.dir, &h.dir.join("mock"));
    for l in LEAKS {
        assert!(!disk.contains(l), "{l} on disk:\n{}", disk.lines().filter(|x| x.contains(l) || x.starts_with("== ")).collect::<Vec<_>>().join("\n"));
    }
    let mut ring = h.attach(true);
    let mut frames = String::new();
    loop {
        let mut l = String::new();
        if ring.read_line(&mut l).unwrap_or(0) == 0 {
            break;
        }
        let end = l.contains("\"t\":\"replay_end\"");
        frames.push_str(&l);
        if end {
            break;
        }
    }
    assert!(frames.contains("signed in to openai-chatgpt"), "the ring has the notices: {frames}");
    let zone = ZONE.lock().unwrap().clone();
    assert!(zone.contains("From the plan."), "the zone's answers were kept");
    for l in LEAKS {
        assert!(!frames.contains(l), "{l} in the replay ring");
        assert!(!zone.contains(l), "{l} in an answer to the zone");
    }
    drop((d, m));
    fs::remove_dir_all(&h.dir).unwrap();
}

/// OA-06: the Root dies right after the token answer, before the store write (`INIT_FAULT
/// root.oauth.after_exchange`). At the next start the provider is not signed in (`login_required`), and no token is
/// anywhere on disk: no pair in two places.
#[test]
fn oa06_crash_after_the_exchange() {
    if mock_bin().is_none() {
        eprintln!("SKIP oa06_crash_after_the_exchange: set INIT_MOCKLLM_BIN to lane DIA's init-mockllm (--oauth)");
        return;
    }
    let h = home("oa06");
    let (m, port) = mock(&h, "{\"v\":1,\"kind\":\"turn\",\"reply\":{\"text\":\"x\"}}\n");
    let issuer = format!("http://127.0.0.1:{port}");
    h.install(&charter(port, 5));
    let mut d = h.daemon(&[("INIT_TEST_OAUTH_ISSUER", &issuer), ("INIT_FAULT", "root.oauth.after_exchange:exit7")]);
    let st = h.owner("login.start", json!({"provider": "openai-chatgpt"}));
    let url = st["result"]["url"].as_str().unwrap().to_string();
    let _ = std::thread::spawn(move || {
        let a = http();
        let r = a.get(&url).call().unwrap();
        let loc = r.headers().get("location").unwrap().to_str().unwrap().to_string();
        let _ = a.get(&loc).call();
    });
    let t = Instant::now();
    let code = loop {
        if let Some(s) = d.0.try_wait().unwrap() {
            break s.code();
        }
        assert!(t.elapsed() < Duration::from_secs(20), "the fault did not fire");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(code, Some(7));
    let mut r = http().get(format!("{issuer}/_oauth/state")).call().unwrap();
    let ms: Value = serde_json::from_str(&r.body_mut().read_to_string().unwrap()).unwrap();
    assert_eq!(ms["live_access_tokens"], 1, "the mock issued a pair the Root never stored");
    drop(d);
    let d = h.daemon(&[("INIT_TEST_OAUTH_ISSUER", &issuer)]);
    let (s, r, _) = h.plan("live", &body());
    assert_eq!((s, r["code"].as_str()), (503, Some("class.disabled")), "{r}");
    assert!(r["body"]["error"]["message"].as_str().unwrap().contains("not signed in"), "{r}");
    let check = h.cmd().args(["keys", "check"]).output().unwrap();
    assert!(String::from_utf8_lossy(&check.stdout).contains("oauth/openai-chatgpt: missing"), "{}", String::from_utf8_lossy(&check.stdout));
    let disk = all_text(&h.dir, &h.dir.join("mock"));
    for l in LEAKS {
        assert!(!disk.contains(l), "{l} on disk after the crash");
    }
    assert!(h.records("credential").is_empty(), "no login was recorded");
    drop((d, m));
    fs::remove_dir_all(&h.dir).unwrap();
}

/// PV-20 B1: a command G0 runs is a child of the kernel and shares its sandbox, so it can reach `egress.sock` and send
/// the scope label it likes. With background consent on and an owner turn open (both of the plan policy's grants), its
/// plan request labelled `live` is refused and nothing reaches the mock: since PEER (v0.6.0) at the connection, 403
/// `peer.not_kernel` (alert `egress_peer`). The plan's own check is the second layer: this test's process, which the
/// test allowance admits on the socket, still gets 403 `plan.tool` (alert `plan_tool`). The kernel's own request in
/// the same turn is admitted.
#[test]
fn b1_a_kernel_child_cannot_use_the_plan() {
    if mock_bin().is_none() {
        eprintln!("SKIP b1_a_kernel_child_cannot_use_the_plan: set INIT_MOCKLLM_BIN to lane DIA's init-mockllm (--oauth)");
        return;
    }
    let h = home("b1");
    let (m, port) = mock(&h, "{\"v\":1,\"kind\":\"turn\",\"reply\":{\"text\":\"From the plan.\"}}\n");
    let issuer = format!("http://127.0.0.1:{port}");
    h.install(&charter(port, 5));
    let d = h.daemon(&[("INIT_TEST_OAUTH_ISSUER", &issuer), ("INIT_TEST_EGRESS_PEER", "parent")]);
    let st = h.owner("login.start", json!({"provider": "openai-chatgpt"}));
    assert!(browse(st["result"]["url"].as_str().unwrap()).contains("Signed in."));
    assert_eq!(h.owner("login.consent", json!({"provider": "openai-chatgpt", "background": true, "confirm": "allow background"}))["result"]["background"], true);
    h.say("hello");
    for scope in ["live", "gate"] {
        let (s, r, _) = h.plan_from(scope, &body(), true);
        assert_eq!((s, r["code"].as_str()), (403, Some("peer.not_kernel")), "the kernel's child, {scope}: {r}");
        let (s, r, _) = h.plan_direct(scope, &body());
        assert_eq!((s, r["code"].as_str()), (403, Some("plan.tool")), "the admitted harness, {scope}: {r}");
    }
    assert_eq!(h.upstream(), 0, "nothing went upstream");
    assert!(h.alerts().contains("egress_peer") && h.alerts().contains("plan_tool"), "{}", h.alerts());
    let (s, r, text) = h.plan("live", &body());
    assert_eq!(s, 200, "the kernel's own request: {r} {text}");
    assert!(text.contains("From the plan."), "{text}");
    assert_eq!(h.upstream(), 1);
    // the refusals counted no plan request: the one admitted above is the day's only one
    let counts: Value = serde_json::from_slice(&fs::read(h.rh.join("state/plan-openai-chatgpt.json")).unwrap()).unwrap();
    assert_eq!(counts["days"][0][1], 1, "{counts}");
    drop((d, m));
    fs::remove_dir_all(&h.dir).unwrap();
}
