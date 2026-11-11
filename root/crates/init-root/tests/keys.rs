//! PV-06 (providers v2 §3.4.2–§3.4.3, §8 KS-01, KS-05, KS-06, KS-07): the credential store against the real Root
//! daemon in test mode, with the fake kernel (`init-root-fakekernel`, `/bin/cat` as its body) and a loopback stand-in
//! for the provider's free `GET /models` route. Run with `cargo test --offline -p init-root --features test-fixtures`.
//!
//! Live-system safety (CONVENTIONS §1): test mode, so the store is `file` only and no keychain is ever opened. Every
//! process is this test's Root daemon or one that Root spawned and holds; the test signals only its own children, by
//! handle. Homes live under `root/target/test-homes/ks/`, with `HOME` there. Every key is a `test-` value.
#![cfg(feature = "test-fixtures")]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_init-root");
const FK: &str = env!("CARGO_BIN_EXE_init-root-fakekernel");
const GOOD: &str = "test-good-key-0123456789";
const BAD: &str = "test-bad-key-0123456789";
const OTHER: &str = "test-other-key-0123456789";
const V05: &str = "test-v05-key-0123456789";

struct Home {
    dir: PathBuf,
    rh: PathBuf,
    ih: PathBuf,
}

/// Removed by its exact path when the test passes (after the daemon, declared later and so dropped first).
impl Drop for Home {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

fn home(name: &str) -> Home {
    let base = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")).unwrap().join("test-homes/ks");
    let dir = base.join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap(); // exact path, created by an earlier run of this test
    }
    fs::create_dir_all(dir.join("rel")).unwrap();
    fs::create_dir_all(dir.join("tc/bin")).unwrap();
    fs::copy(FK, dir.join("rel/init-kernel")).unwrap();
    Home { rh: dir.join("rh"), ih: dir.join("ih"), dir }
}

/// A test-mode charter whose `providers` class points DeepSeek at the loopback stand-in on `port`.
fn charter(port: u16) -> String {
    format!("schema_version = 1\n[purpose]\ntext = \"PV-06 test home.\"\n[autonomy]\nmax_level = 4\n[quotas]\ndisk_min_free_gib = 0\n\
        [sealed]\nreserve_usd = \"0.00\"\naudit_usd = \"0.00\"\n[root]\ntest_mode = true\nhb_interval_s = 1\nhb_stale_s = 3\n\
        kernel_hello_timeout_s = 20\nbackoff_initial_ms = 50\nbackoff_max_ms = 200\nstop_grace_s = 5\nreplay_frames = 100\n\
        [keys]\nstore = \"keychain\"\n\
        [actions.providers]\ndestinations = [\"127.0.0.1:{port}\"]\npaths = [\"chat/completions\", \"models\"]\n\
        [actions.providers.models.\"deepseek-flash\"]\nmin_level = 0\ninput_musd_per_mtok = 300000\noutput_musd_per_mtok = 1200000\n\
        [actions.providers.providers.deepseek]\nhost = \"127.0.0.1:{port}\"\n")
}

fn wait(secs: u64, what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(secs), "not within {secs} s: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Home {
    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear().env("HOME", &self.dir).env("INIT_ROOT_HOME", &self.rh).env("INIT_HOME", &self.ih).env("PATH", "/usr/bin:/bin");
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).stdin(Stdio::null()).output().unwrap()
    }
    fn install(&self, port: u16, kernel: bool) {
        fs::create_dir_all(&self.rh).unwrap();
        fs::write(self.rh.join("charter.toml"), charter(port)).unwrap();
        let (rel, tc) = (self.dir.join("rel"), self.dir.join("tc"));
        let o = if kernel { self.run(&["install", "--release", rel.to_str().unwrap(), "--toolchain", tc.to_str().unwrap()]) } else { self.run(&["install"]) };
        assert_eq!(o.status.code(), Some(0), "install: {}", String::from_utf8_lossy(&o.stderr));
    }
    /// One owner-socket request: `(ok, result or error)`.
    fn owner(&self, cmd: &str, args: Value) -> (bool, Value) {
        let mut s = UnixStream::connect(self.rh.join("run/owner.sock")).unwrap();
        writeln!(s, "{}", json!({"args": args, "cmd": cmd, "id": "t-1", "v": 1})).unwrap();
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        (v["ok"] == true, if v["ok"] == true { v["result"].clone() } else { v["error"].clone() })
    }
    fn daemon(&self) -> Daemon {
        let info: Value = serde_json::from_str(&fs::read_to_string(self.rh.join("install.json")).unwrap()).unwrap();
        let s = |k: &str| info[k].as_str().unwrap_or("").to_string();
        let c = self.cmd().arg("start").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).env("INIT_TEST_FK", "body")
            .env("INIT_TEST_TOOLCHAIN", s("toolchain")).env("INIT_TEST_DEVDIR", s("devdir")).env("INIT_TEST_HOME_REAL", &self.dir).spawn().unwrap();
        let d = Daemon(c, self.rh.clone());
        wait(10, "owner.sock", || UnixStream::connect(self.rh.join("run/owner.sock")).is_ok());
        d
    }
    fn records(&self) -> Vec<Value> {
        let s = fs::read_to_string(self.rh.join("lineage/lineage.jsonl")).unwrap_or_default();
        s.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
    /// Every regular file under both homes that holds `needle`, relative to the test dir.
    fn holders(&self, needle: &str) -> Vec<String> {
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            for e in fs::read_dir(d).into_iter().flatten().flatten() {
                let t = e.file_type().unwrap();
                if t.is_dir() { walk(&e.path(), out) } else if t.is_file() { out.push(e.path()) }
            }
        }
        let mut files = Vec::new();
        walk(&self.rh, &mut files);
        walk(&self.ih, &mut files);
        let n = needle.as_bytes();
        files.into_iter().filter(|f| fs::read(f).is_ok_and(|b| b.windows(n.len()).any(|w| w == n)))
            .map(|f| f.strip_prefix(&self.dir).unwrap().display().to_string()).collect()
    }
}

/// The Root daemon this test spawned. On drop: an orderly `stop`, then the daemon by its own handle.
struct Daemon(Child, PathBuf);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = Command::new(BIN).env_clear().env("HOME", "/nonexistent").env("INIT_ROOT_HOME", &self.1).args(["stop"]).output();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8) {
            let o = Command::new(BIN).env_clear().env("HOME", "/nonexistent").env("INIT_ROOT_HOME", &self.1).args(["status", "--json"]).output();
            let v: Value = o.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
            if v["instances"].as_array().is_none_or(Vec::is_empty) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // ROOTFIX2: SIGTERM, the Root's orderly exit (sup.rs `leave`: it ends holding the lineage lock, so no record is left
        // half-written), then a hard kill only if it has not ended within 15 s
        if self.0.try_wait().is_ok_and(|s| s.is_none()) { // still running and not reaped: the pid is ours
            let _ = unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(15) && self.0.try_wait().is_ok_and(|s| s.is_none()) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Each request the stand-in saw: `(path, authorization)`.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// The provider's free route on loopback: `GET /models` answers 200 for `GOOD`, 401 for anything else; each request's
/// `(path, authorization)` is kept.
fn upstream() -> (u16, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut r = BufReader::new(c.try_clone().unwrap());
            let (mut first, mut auth) = (String::new(), String::new());
            let _ = r.read_line(&mut first);
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("authorization:") {
                    auth = h[h.len() - v.len()..].trim().to_string();
                }
            }
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let ok = auth == format!("Bearer {GOOD}") && path == "/models";
            s.lock().unwrap().push((path, auth));
            let body = if ok { "{\"data\":[]}" } else { "{\"error\":\"no\"}" };
            let _ = (&c).write_all(format!("HTTP/1.1 {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                if ok { "200 OK" } else { "401 Unauthorized" }, body.len()).as_bytes());
        }
    });
    (port, seen)
}

/// An attach connection: the replay up to `replay_end`, then live frames on a thread.
struct Conn {
    w: UnixStream,
    replay: Vec<Value>,
    rx: mpsc::Receiver<Value>,
}

impl Conn {
    fn attach(h: &Home) -> Conn {
        let mut w = UnixStream::connect(h.rh.join("run/owner.sock")).unwrap();
        writeln!(w, "{}", json!({"t": "attach", "replay": true})).unwrap();
        let (tx, rx) = mpsc::channel();
        let r = w.try_clone().unwrap();
        std::thread::spawn(move || {
            for l in BufReader::new(r).lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str(&l).unwrap_or(Value::Null));
            }
        });
        let mut replay = Vec::new();
        loop {
            let f = rx.recv_timeout(Duration::from_secs(10)).expect("replay_end");
            if f["t"] == "replay_end" {
                break;
            }
            replay.push(f);
        }
        rx.recv_timeout(Duration::from_secs(10)).expect("greeting");
        Conn { w, replay, rx }
    }
    fn line(&mut self, text: &str) {
        writeln!(self.w, "{}", json!({"t": "line", "text": text})).unwrap();
    }
    /// The next notice whose text contains `needle` (live frames in between are returned too).
    fn until(&mut self, needle: &str) -> Vec<Value> {
        let mut got = Vec::new();
        loop {
            let f = self.rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no frame with {needle:?}: {got:?}"));
            let hit = f["text"].as_str().is_some_and(|s| s.contains(needle));
            got.push(f);
            if hit {
                return got;
            }
        }
    }
}

/// KS-01 (upgrade), KS-07, KS-05, KS-06 on one running Root: a v0.5 key file is loaded without re-entry; `keys.set`
/// verifies at the free route (200 stored, 401 refused and nothing stored, a provider outside the charter stored as
/// `skipped`); the frame and the keys reach no log, ring, queue, lineage, alert or kernel; the `credential` records
/// carry no secret; the line guard keeps credential lines from the kernel and the queue, and lets the rest through.
#[test]
fn keys_on_a_running_root() {
    let (port, seen) = upstream();
    let h = home("run");
    h.install(port, true);
    // a v0.5 install: the key as a hand-written 0600 file, no index
    let kp = h.rh.join("keys/providers/deepseek");
    fs::write(&kp, format!("{V05}\n")).unwrap();
    fs::set_permissions(&kp, fs::Permissions::from_mode(0o600)).unwrap();
    let _d = h.daemon();
    let (ok, r) = h.owner("keys.reload", json!({}));
    assert!(ok && r["keys"]["deepseek"] == "present", "KS-01: the v0.5 file loads under keys.store = \"keychain\" (test mode: file): {r}");
    let check = String::from_utf8(h.run(&["keys", "check"]).stdout).unwrap();
    assert!(check.contains("providers/deepseek: present") && !check.contains("test-v05"), "{check}");
    assert!(h.records().iter().all(|r| r["kind"] != "credential"), "the existing key was not just set");
    // KS-07: a rejected key is not stored
    let (ok, e) = h.owner("keys.set", json!({"provider": "deepseek", "secret": BAD}));
    assert!(!ok && e["code"] == "keys.rejected", "{e}");
    assert_eq!(fs::read_to_string(&kp).unwrap(), format!("{V05}\n"), "the old key stays");
    // the v0.6 frame, verified at $0
    let (ok, r) = h.owner("keys.set", json!({"provider": "deepseek", "kind": "api_key", "fields": {"key": GOOD}}));
    assert!(ok, "{r}");
    assert_eq!((r["verified"].as_str(), r["stored_in"].as_str(), r["key"].as_str(), r["tested"].as_bool()), (Some("ok"), Some("file"), Some("present"), Some(true)));
    assert_eq!(fs::read_to_string(&kp).unwrap(), GOOD);
    // a provider this charter does not list: stored, not verified (the first-run setup sends the key before the provider)
    let (ok, r) = h.owner("keys.set", json!({"provider": "gateway", "secret": OTHER}));
    assert!(ok && r["verified"] == "skipped", "{r}");
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls, vec![("/models".to_string(), format!("Bearer {BAD}")), ("/models".to_string(), format!("Bearer {GOOD}"))], "one GET per verified key");
    let (ok, e) = h.owner("keys.set", json!({"provider": "deepseek", "kind": "aws", "fields": {"access_key_id": "AKID"}}));
    assert!(!ok && e["code"] == "keys.format", "{e}");
    // lineage: `credential{set}` for both, with no secret
    let creds: Vec<Value> = h.records().into_iter().filter(|r| r["kind"] == "credential").map(|r| r["data"].clone()).collect();
    assert_eq!(creds, vec![json!({"action": "set", "backend": "file", "kind": "api_key", "provider": "deepseek"}),
        json!({"action": "set", "backend": "file", "kind": "api_key", "provider": "gateway"})]);
    // KS-06: the line guard, with the kernel running
    wait(30, "the fake kernel's first owner.in slot", || h.run(&["status", "--json"]).stdout.windows(9).any(|w| w == b"\"running\""));
    let mut c = Conn::attach(&h);
    let shaped = format!("sk-{}", "A1b2C3d4E5f6G7h8I9j0K1");
    let near = format!("sk-{}", "A1b2C3d4E5f6G7h8I9j");
    for (line, why) in [(format!("please use {GOOD} for this"), "looked like a credential"), (format!("my key: {shaped}"), "looked like a credential"),
        (format!("/key {shaped}"), "a key never travels in a line")] {
        c.line(&line);
        let got = c.until(why);
        assert!(got.iter().all(|f| f["text"].as_str().is_none_or(|t| !t.contains("A1b2") && !t.contains(GOOD))), "the notice quotes nothing: {got:?}");
    }
    c.line(&format!("ordinary words and {near}"));
    let fk = h.ih.join("state/kernel/fk.jsonl");
    wait(20, "the ordinary line reaches the kernel", || fs::read_to_string(&fk).is_ok_and(|s| s.contains("ordinary words")));
    // KS-05 and KS-06: the keys only in their own files; nothing of a guarded line anywhere
    assert_eq!(h.holders(GOOD), ["rh/keys/providers/deepseek"]);
    assert_eq!(h.holders(OTHER), ["rh/keys/providers/gateway"]);
    for s in [BAD, V05, "A1b2C3d4E5f6G7h8I9j0K1", "please use"] {
        assert!(h.holders(s).is_empty(), "{s} in {:?}", h.holders(s));
    }
    let again = Conn::attach(&h);
    let ring = serde_json::to_string(&again.replay).unwrap();
    assert!(!ring.contains(GOOD) && !ring.contains(BAD) && !ring.contains("A1b2C3d4E5f6G7h8I9j0K1") && !ring.is_empty());
    drop((c, again));
    // keys delete through the CLI; the daemon's reload records it
    assert!(String::from_utf8(h.run(&["keys", "delete", "gateway"]).stdout).unwrap().contains("deleted the key for gateway"));
    assert!(!h.rh.join("keys/providers/gateway").exists());
    let last = h.records().into_iter().rfind(|r| r["kind"] == "credential").unwrap();
    assert_eq!(last["data"], json!({"action": "delete", "backend": "file", "kind": "api_key", "provider": "gateway"}));
}

/// The CLI with no daemon: `keys set --kind aws` through a pseudo-terminal (three hidden prompts, an empty session
/// token), a service-account file in test mode (only `.invalid` addresses), `keys check --json`, `keys move` in test
/// mode (no keychain: refused), `keys delete`, and the usage errors. No secret is echoed.
#[test]
fn keys_cli_kinds_check_move_delete() {
    let h = home("cli");
    h.install(1, false);
    let o = h.run(&["keys", "set", "awsp", "--kind", "aws"]);
    assert_eq!(o.status.code(), Some(2), "a pipe is not a TTY");
    assert_eq!(h.run(&["keys", "set", "gsa", "--kind", "google-sa"]).status.code(), Some(2), "needs --from-file");
    assert_eq!(h.run(&["keys", "set", "x", "--kind", "ssh"]).status.code(), Some(2));
    let mut c = Command::new("/usr/bin/script");
    #[cfg(target_os = "macos")]
    c.args(["-q", "/dev/null", BIN, "keys", "set", "awsp", "--kind", "aws"]);
    #[cfg(not(target_os = "macos"))]
    c.args(["-q", "-e", "-c", &format!("'{BIN}' keys set awsp --kind aws"), "/dev/null"]);
    c.env_clear().env("HOME", &h.dir).env("INIT_ROOT_HOME", &h.rh).env("PATH", "/usr/bin:/bin");
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let mut out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n) = out.read(&mut b) {
            if n == 0 || tx.send(String::from_utf8_lossy(&b[..n]).into_owned()).is_err() {
                return;
            }
        }
    });
    let mut seen = String::new();
    for (prompt, answer) in [("access_key_id for awsp", "AKIDTEST\n"), ("secret_access_key for awsp", "test-aws-secret-0123\n"), ("session_token for awsp", "\n")] {
        wait(10, prompt, || { seen.push_str(&rx.try_recv().unwrap_or_default()); seen.contains(prompt) });
        stdin.write_all(answer.as_bytes()).unwrap();
    }
    let status = child.wait().unwrap();
    drop(stdin);
    seen.extend(rx.try_iter());
    assert!(status.success() && seen.contains("verified: skipped"), "{seen}");
    assert!(!seen.contains("test-aws-secret"), "echoed: {seen}");
    assert_eq!(fs::read_to_string(h.rh.join("keys/providers/awsp")).unwrap(), r#"{"access_key_id":"AKIDTEST","secret_access_key":"test-aws-secret-0123"}"#);
    // a service-account file: only its three fields are kept, and the owner is told the file is still there
    let sa = h.dir.join("sa.json");
    fs::write(&sa, json!({"type": "service_account", "client_email": "sa@p.invalid", "private_key": "test-pem", "private_key_id": "k",
        "token_uri": "https://oauth2.googleapis.com/token"}).to_string()).unwrap();
    let o = h.run(&["keys", "set", "gsa", "--kind", "google-sa", "--from-file", sa.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("is still on disk"));
    let stored: Value = serde_json::from_str(&fs::read_to_string(h.rh.join("keys/providers/gsa")).unwrap()).unwrap();
    assert_eq!(stored.as_object().unwrap().keys().collect::<Vec<_>>(), ["client_email", "private_key", "token_uri"]);
    let real = h.dir.join("real.json");
    fs::write(&real, json!({"client_email": "sa@p.iam.gserviceaccount.com", "private_key": "k", "token_uri": "https://oauth2.googleapis.com/token"}).to_string()).unwrap();
    assert_eq!(h.run(&["keys", "set", "gsr", "--kind", "google-sa", "--from-file", real.to_str().unwrap()]).status.code(), Some(2), "test mode");
    let v: Value = serde_json::from_slice(&h.run(&["keys", "check", "--json"]).stdout).unwrap();
    let row = |item: &str| v.as_array().unwrap().iter().find(|r| r["item"] == item).cloned().unwrap_or_default();
    assert_eq!((row("providers/awsp")["state"].as_str(), row("providers/gsa")["state"].as_str()), (Some("present"), Some("present")), "{v}");
    assert_eq!((row("providers/deepseek")["state"].as_str(), row("providers/awsp")["stored_in"].as_str()), (Some("missing"), Some("file")));
    assert!(!serde_json::to_string(&v).unwrap().contains("test-aws"));
    // test mode has no keychain: a move there is refused and changes nothing; a move to file has nothing to do
    let o = h.run(&["keys", "move", "--to", "keychain"]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stdout));
    assert!(h.rh.join("keys/providers/awsp").exists());
    assert!(String::from_utf8_lossy(&h.run(&["keys", "move", "--to", "file"]).stdout).contains("moved 0 item(s)"));
    assert_eq!(h.run(&["keys", "move", "--to", "vault"]).status.code(), Some(64));
    assert!(String::from_utf8_lossy(&h.run(&["keys", "delete", "awsp"]).stdout).contains("deleted the key for awsp"));
    assert!(String::from_utf8_lossy(&h.run(&["keys", "delete", "awsp"]).stdout).contains("no key was stored for awsp"));
    assert_eq!(h.run(&["keys", "delete", "Bad/Id"]).status.code(), Some(64));
}
