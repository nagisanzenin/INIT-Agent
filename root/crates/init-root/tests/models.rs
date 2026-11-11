//! Providers v2 PV-17 (UX-01, UX-02, UX-08; docs/providers-v2.md §3.7, §4.4): `models.list` and `model.select` over a
//! running Root's owner.sock, and the Root's own lines (`/model`, `/providers`, `/key`). A test-mode home without a
//! kernel: the charter routes DeepSeek's two models, `deepseek-v4-pro` from L1.

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_init-root");

struct Home {
    dir: PathBuf,
    rh: PathBuf,
    ih: PathBuf,
}

impl Drop for Home {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.dir); // exact path, made by home()
        }
    }
}

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A fresh home `/private/tmp/ktm-<name>-<pid>` (as tests/loc.rs does). ROOTFIX4: this file runs in the default build,
/// whose ROOT_HOME bound is the product's 64 bytes (install.rs MAX_HOME), so a home under `root/target/test-homes/` is too
/// long in a checkout at `/Users/<you>/Documents/INIT Agent` (79 bytes); this one is about 32 in either build.
fn home(name: &str) -> Home {
    let base = if Path::new("/private/tmp").is_dir() { PathBuf::from("/private/tmp") } else { fs::canonicalize(std::env::temp_dir()).unwrap() };
    let dir = base.join(format!("ktm-{name}-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap(); // exact path, from an earlier run of this test
    }
    fs::create_dir_all(&dir).unwrap();
    let h = Home { rh: dir.join("rh"), ih: dir.join("ih"), dir };
    let ch = h.dir.join("charter.toml");
    fs::write(&ch, "schema_version = 1\n[purpose]\ntext = \"PV-17 test home.\"\n[autonomy]\nmax_level = 4\n[quotas]\ndisk_min_free_gib = 0\n\
        [root]\ntest_mode = true\n[actions.providers]\ndestinations = [\"api.deepseek.com:443\"]\npaths = [\"chat/completions\", \"models\"]\n\
        [actions.providers.models.\"deepseek-flash\"]\nmin_level = 0\ninput_musd_per_mtok = 300000\ncache_read_musd_per_mtok = 6000\noutput_musd_per_mtok = 1200000\n\
        [actions.providers.models.\"deepseek-v4-pro\"]\nmin_level = 1\ninput_musd_per_mtok = 1320000\noutput_musd_per_mtok = 3960000\n\
        [actions.providers.providers.deepseek]\nhost = \"api.deepseek.com:443\"\n").unwrap();
    let o = h.run(&["install", "--charter", ch.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "install: {}", String::from_utf8_lossy(&o.stderr));
    h
}

impl Home {
    fn run(&self, args: &[&str]) -> Output {
        let mut c = Command::new(BIN);
        c.env_clear().env("HOME", &self.dir).env("INIT_ROOT_HOME", &self.rh).env("INIT_HOME", &self.ih).env("PATH", "/usr/bin:/bin");
        c.args(args).stdin(Stdio::null()).output().unwrap()
    }
    fn start(&self) -> Daemon {
        let mut c = Command::new(BIN);
        c.env_clear().env("HOME", &self.dir).env("INIT_ROOT_HOME", &self.rh).env("INIT_HOME", &self.ih).env("PATH", "/usr/bin:/bin");
        let d = Daemon(c.arg("start").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let t = Instant::now();
        while UnixStream::connect(self.rh.join("run/owner.sock")).is_err() {
            assert!(t.elapsed() < Duration::from_secs(10), "the Root did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        d
    }
    fn req(&self, cmd: &str, args: Value) -> Value {
        let mut s = UnixStream::connect(self.rh.join("run/owner.sock")).unwrap();
        writeln!(s, "{}", json!({"args": args, "cmd": cmd, "id": "t", "v": 1})).unwrap();
        let mut l = String::new();
        BufReader::new(&s).read_line(&mut l).unwrap();
        serde_json::from_str(&l).unwrap()
    }
    fn key(&self) {
        let kp = self.rh.join("keys/providers/deepseek");
        fs::create_dir_all(kp.parent().unwrap()).unwrap();
        fs::write(&kp, "test-kt-0123456789abcdef0123456789\n").unwrap();
        fs::set_permissions(&kp, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn row<'a>(l: &'a Value, model: &str) -> &'a Value {
    l["result"]["models"].as_array().unwrap().iter().find(|m| m["model"] == model).unwrap_or_else(|| panic!("no {model}: {l}"))
}

fn code(v: &Value) -> Option<&str> {
    v["error"]["code"].as_str()
}

/// UX-01, UX-02: the rows, their reasons, the selection at L0, the files and the record.
#[test]
fn ux01_ux02_models_list_and_select() {
    let h = home("select");
    let _d = h.start();
    // No key yet: nothing is selectable, and each row says why.
    let l = h.req("models.list", json!({}));
    assert_eq!(l["ok"], true, "{l}");
    let r = &l["result"];
    assert_eq!((r["level"].as_u64(), r["catalog_version"].is_string()), (Some(0), true));
    assert_eq!((r["default"]["provider"].as_str(), r["default"]["model"].as_str()), (Some("deepseek"), Some("deepseek-flash")));
    let flash = row(&l, "deepseek-flash");
    assert_eq!((flash["selectable"].as_bool(), flash["ready"].as_bool(), flash["why_not"].as_str()), (Some(false), Some(false), Some("no key (missing)")));
    // The charter prices it itself (schema 1): the owner's price around the clock.
    assert_eq!(flash["price"], json!({"cached_musd": 6000, "input_musd": 300000, "output_musd": 1200000, "window": "standard"}));
    assert_eq!((flash["context"].as_u64(), flash["wire_verified"].as_str(), flash["billing"].as_str()), (Some(1_000_000), Some("live"), Some("tokens")));
    assert_eq!(flash["effort"], json!(["low", "medium", "high", "xhigh", "max"]));
    assert_eq!(row(&l, "deepseek-v4-pro")["why_not"], "level 1", "a model from L1 is never the L0 default");
    assert_eq!(code(&h.req("model.select", json!({"provider": "deepseek", "model": "deepseek-flash"}))), Some("model.not_ready"));
    // With the key.
    h.key();
    let l = h.req("models.list", json!({}));
    assert_eq!((row(&l, "deepseek-flash")["selectable"].as_bool(), row(&l, "deepseek-flash")["ready"].as_bool()), (Some(true), Some(true)));
    assert_eq!(code(&h.req("model.select", json!({"provider": "deepseek", "model": "deepseek-v4-pro"}))), Some("model.level"));
    assert_eq!(code(&h.req("model.select", json!({"provider": "deepseek", "model": "nope"}))), Some("model.unknown"));
    assert_eq!(code(&h.req("model.select", json!({"provider": "deepseek", "model": "deepseek-flash", "effort": "turbo"}))), Some("root.args"));
    assert!(!h.rh.join("state/model.json").exists(), "a refused selection writes nothing");
    let s = h.req("model.select", json!({"provider": "deepseek", "model": "deepseek-flash", "effort": "max"}));
    assert_eq!(s["result"], json!({"applies": "next_idle", "default": {"effort": "max", "model": "deepseek-flash", "provider": "deepseek"}}), "{s}");
    let (state, view) = (fs::read(h.rh.join("state/model.json")).unwrap(), fs::read(h.ih.join("root/model.json")).unwrap());
    assert_eq!(state, view, "the published copy is the Root's own");
    let v: Value = serde_json::from_slice(&view).unwrap();
    assert_eq!((v["v"].as_u64(), v["provider"].as_str(), v["model"].as_str(), v["effort"].as_str()), (Some(1), Some("deepseek"), Some("deepseek-flash"), Some("max")));
    assert!(v["selected_at"].is_string());
    assert_eq!(fs::metadata(h.rh.join("state/model.json")).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(h.ih.join("root/model.json")).unwrap().permissions().mode() & 0o777, 0o644);
    let lin = fs::read_to_string(h.rh.join("lineage/lineage.jsonl")).unwrap();
    let last: Value = serde_json::from_str(lin.lines().last().unwrap()).unwrap();
    assert_eq!((last["kind"].as_str(), last["data"].clone()), (Some("model_select"), json!({"effort": "max", "model": "deepseek-flash", "provider": "deepseek"})));
    assert_eq!(h.req("models.list", json!({}))["result"]["default"], json!({"effort": "max", "model": "deepseek-flash", "provider": "deepseek"}));
    // Without an effort: the model's default.
    let s = h.req("model.select", json!({"provider": "deepseek", "model": "deepseek-flash"}));
    assert_eq!(s["result"]["default"]["effort"], "high");
    // v0.5's `model.use` (it edits `[model]`) clears the selection: the newest choice is the one that runs.
    let u = h.req("model.use", json!({"provider": "deepseek", "model": "deepseek-flash", "effort": "low"}));
    assert_eq!(u["ok"], true, "{u}");
    assert!(!h.rh.join("state/model.json").exists() && !h.ih.join("root/model.json").exists(), "{u}");
    assert_eq!(h.req("models.list", json!({}))["result"]["default"]["effort"], "low");
}

/// UX-08 and the Root's lines: `/key` never travels (refused, not queued for the agent); `/model` lists, `/model
/// <p>/<m>` selects; `/providers` lists.
#[test]
fn ux08_root_lines() {
    let h = home("lines");
    let _d = h.start();
    h.key();
    let mut w = UnixStream::connect(h.rh.join("run/owner.sock")).unwrap();
    writeln!(w, "{}", json!({"client": "kt", "replay": false, "t": "attach"})).unwrap();
    let (tx, rx) = mpsc::channel::<Value>();
    let r = w.try_clone().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(r).lines().map_while(Result::ok) {
            let _ = tx.send(serde_json::from_str(&l).unwrap_or(Value::Null));
        }
    });
    let until = |needle: &str| -> Value {
        let t = Instant::now();
        loop {
            let f = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("no frame with {needle:?}"));
            if f["text"].as_str().is_some_and(|s| s.contains(needle)) {
                return f;
            }
            assert!(t.elapsed() < Duration::from_secs(10));
        }
    };
    until("attached");
    let mut line = |t: &str| writeln!(w, "{}", json!({"t": "line", "text": t})).unwrap();
    line("/key deepseek"); // the line guard's (link.rs `held_back`), before any dispatcher
    let f = until("a key never travels in a line");
    assert_eq!(f["level"], "warn");
    line("/model");
    let f = until("[root] models");
    let text = f["text"].as_str().unwrap();
    assert!(text.contains("* deepseek/deepseek-flash") && text.contains("- deepseek/deepseek-v4-pro") && text.contains("level 1"), "{text}");
    line("/model deepseek/deepseek-flash low");
    until("[root] model: deepseek/deepseek-flash (effort low)");
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(h.ih.join("root/model.json")).unwrap()).unwrap()["effort"], "low");
    line("/model deepseek/deepseek-v4-pro");
    until("cannot be the default: level 1");
    line("/providers");
    until("[root] providers:");
    // Nothing above reached the agent's queue.
    let st = h.req("status", json!({}));
    assert_eq!(st["result"]["queued"].as_u64().unwrap_or(0), 0, "{st}");
}
