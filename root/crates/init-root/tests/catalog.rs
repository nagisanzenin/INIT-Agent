//! Providers v2 PV-01 (docs/root/catalog.md §4): `init-root catalog status|check|diff|update|rollback` through the
//! binary, on its own Root files and through a running Root's owner socket. CAT-T09's version rules (a newer catalog
//! applies; an older one only with `--allow-downgrade`, and never one older than the built-in catalog) and the files,
//! the lineage record and the published view an update leaves. Signatures come from throwaway keys made at run time,
//! given to this test build through `INIT_TEST_RELEASE_KEYS` (a release build pins its key in the binary). Every home
//! is under `root/target/test-homes/cat/`.
//!
//! Run with `cargo test --offline -p init-root --features test-fixtures --test catalog`.
#![cfg(feature = "test-fixtures")]

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_init-root");
const SEED: &str = include_str!("../../../catalog/models.toml");

struct Home {
    dir: PathBuf,
    rh: PathBuf,
    ih: PathBuf,
    keys: String,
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

fn home(name: &str, keys: &str) -> Home {
    let base = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")).unwrap().join("test-homes/cat");
    let dir = base.join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap(); // exact path, from an earlier run of this test
    }
    fs::create_dir_all(&dir).unwrap();
    let h = Home { rh: dir.join("rh"), ih: dir.join("ih"), dir, keys: keys.to_string() };
    let ch = h.dir.join("charter.toml");
    fs::write(&ch, "schema_version = 1\n[purpose]\ntext = \"Catalog test home.\"\n[autonomy]\nmax_level = 4\n[quotas]\ndisk_min_free_gib = 0\n\
        [root]\ntest_mode = true\n").unwrap();
    let o = h.run(&["install", "--charter", ch.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "install: {}", String::from_utf8_lossy(&o.stderr));
    h
}

impl Home {
    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear().env("HOME", &self.dir).env("INIT_ROOT_HOME", &self.rh).env("INIT_HOME", &self.ih).env("PATH", "/usr/bin:/bin")
            .env("INIT_TEST_RELEASE_KEYS", &self.keys).env("INIT_TEST_EGRESS_PEER", "parent"); // PEER: the egress serves this test too
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).stdin(Stdio::null()).output().unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let o = self.run(args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&o.stdout)))
    }
    fn last(&self) -> Value {
        let s = fs::read_to_string(self.rh.join("lineage/lineage.jsonl")).unwrap();
        serde_json::from_str(s.lines().last().unwrap()).unwrap()
    }
    fn view(&self) -> Value {
        serde_json::from_slice(&fs::read(self.ih.join("root/catalog.json")).unwrap()).unwrap()
    }
    /// `catalog-<version>.toml` (the built-in catalog under another version) and its `.sig` in a fresh folder.
    fn offer(&self, name: &str, version: &str, sign: impl Fn(&[u8]) -> String) -> String {
        let d = self.dir.join(name);
        fs::create_dir_all(&d).unwrap();
        let text = with_version(version);
        fs::write(d.join(format!("catalog-{version}.toml")), &text).unwrap();
        fs::write(d.join(format!("catalog-{version}.toml.sig")), sign(text.as_bytes())).unwrap();
        d.to_str().unwrap().to_string()
    }
}

fn with_version(v: &str) -> String {
    SEED.lines().map(|l| if l.starts_with("version = ") { format!("version = \"{v}\"") } else { l.to_string() }).collect::<Vec<_>>().join("\n") + "\n"
}

fn built_in() -> String {
    SEED.lines().find_map(|l| l.strip_prefix("version = \"")).and_then(|l| l.strip_suffix('"')).unwrap().to_string()
}

fn wire(f: &[&[u8]]) -> Vec<u8> {
    f.iter().flat_map(|x| (x.len() as u32).to_be_bytes().into_iter().chain(x.iter().copied())).collect()
}

fn key() -> (SigningKey, String) {
    let mut seed = [0u8; 32];
    fs::File::open("/dev/urandom").unwrap().read_exact(&mut seed).unwrap();
    let sk = SigningKey::from_bytes(&seed);
    let line = format!("ssh-ed25519 {} INIT TEST KEY", STANDARD.encode(wire(&[b"ssh-ed25519", sk.verifying_key().as_bytes()])));
    (sk, line)
}

/// `ssh-keygen -Y sign -n <ns>`'s armored SSHSIG of `msg`.
fn sign(sk: &SigningKey, msg: &[u8], ns: &str) -> String {
    let signed = [b"SSHSIG".as_slice(), &wire(&[ns.as_bytes(), b"", b"sha512", &Sha512::digest(msg)])].concat();
    let pk = wire(&[b"ssh-ed25519", sk.verifying_key().as_bytes()]);
    let sig = wire(&[b"ssh-ed25519", &sk.sign(&signed).to_bytes()]);
    let blob = [b"SSHSIG".as_slice(), &[0, 0, 0, 1], &wire(&[&pk, ns.as_bytes(), b"", b"sha512", &sig])].concat();
    let b64 = STANDARD.encode(blob);
    let lines: Vec<&str> = b64.as_bytes().chunks(70).map(|c| std::str::from_utf8(c).unwrap()).collect();
    format!("-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n", lines.join("\n"))
}

fn code_err(o: &Output) -> (Option<i32>, String) {
    (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
}

#[test]
fn a_signed_newer_catalog_applies_and_every_other_offer_is_refused() {
    let ((sk, line), (other, _)) = (key(), key());
    let h = home("upd", &line);
    let st = h.json(&["catalog", "status", "--json"]);
    assert_eq!((st["source"].as_str(), st["version"].as_str().map(String::from)), (Some("embedded"), Some(built_in())));
    // check: the built-in file is valid; a broken one is reported with its key path, exit 1
    let bad = h.dir.join("bad.toml");
    fs::write(&bad, SEED.replacen("tos = \"allowed\"", "tos = \"gray\"", 1)).unwrap();
    let (c, err) = code_err(&h.run(&["catalog", "check", bad.to_str().unwrap()]));
    assert_eq!(c, Some(1));
    assert!(err.contains(".tos: CAT-16"), "{err}");
    let ok = h.dir.join("ok.toml");
    fs::write(&ok, SEED).unwrap();
    assert_eq!(h.run(&["catalog", "check", ok.to_str().unwrap()]).status.code(), Some(0));
    // a tampered file, another key, a release signature, a missing --yes: refused, nothing written
    let flipped = h.offer("flip", "2099.01.01.0", |b| sign(&sk, b, "init-catalog"));
    let f = Path::new(&flipped).join("catalog-2099.01.01.0.toml");
    fs::write(&f, fs::read_to_string(&f).unwrap().replacen("schema = 1", "schema = 1 ", 1)).unwrap();
    for (dir, why) in [(flipped, "changed after it was signed"), (h.offer("other", "2099.01.01.0", |b| sign(&other, b, "init-catalog")), "does not trust"),
        (h.offer("rel", "2099.01.01.0", |b| sign(&sk, b, "init-release")), "not for \"init-catalog\"")] {
        let (c, err) = code_err(&h.run(&["catalog", "update", "--from", &dir, "--yes"]));
        assert!(c == Some(1) && err.contains(why), "{why}: {c:?} {err}");
    }
    let good = h.offer("good", "2099.01.01.0", |b| sign(&sk, b, "init-catalog"));
    assert_eq!(code_err(&h.run(&["catalog", "update", "--from", &good])).0, Some(2), "not a TTY: --yes");
    assert!(!h.rh.join("catalog/active.toml").exists());
    // the signed, newer file applies: files, lineage, view, status
    let r = h.json(&["catalog", "update", "--from", &good, "--yes", "--json"]);
    assert_eq!((r["version"].as_str(), r["source"].as_str(), r["from"].as_str().map(String::from)), (Some("2099.01.01.0"), Some("update"), Some(built_in())));
    assert_eq!((r["added"].as_u64(), r["removed"].as_u64(), r["repriced"].as_u64()), (Some(0), Some(0), Some(0)), "only the version changed");
    let rec = h.last();
    assert_eq!((rec["kind"].as_str(), rec["by"].as_str(), rec["data"]["version"].as_str()), (Some("catalog"), Some("root"), Some("2099.01.01.0")));
    assert_eq!(fs::metadata(h.rh.join("catalog/active.toml")).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!((h.view()["catalog_version"].as_str(), h.view()["source"].as_str()), (Some("2099.01.01.0"), Some("active")));
    assert_eq!(h.json(&["catalog", "status", "--json"])["source"], "active");
    // not newer: refused (2); --allow-downgrade applies it, but never below the built-in catalog
    let older = h.offer("older", "2098.01.01.0", |b| sign(&sk, b, "init-catalog"));
    let (c, err) = code_err(&h.run(&["catalog", "update", "--from", &older, "--yes"]));
    assert!(c == Some(2) && err.contains("--allow-downgrade"), "{c:?} {err}");
    assert_eq!(h.json(&["catalog", "update", "--from", &older, "--yes", "--allow-downgrade", "--json"])["version"], "2098.01.01.0");
    assert!(h.rh.join("catalog/prev/2099.01.01.0.toml").is_file(), "the replaced catalog is kept for --rollback");
    let ancient = h.offer("ancient", "2001.01.01.0", |b| sign(&sk, b, "init-catalog"));
    let (c, err) = code_err(&h.run(&["catalog", "update", "--from", &ancient, "--yes", "--allow-downgrade"]));
    assert!(c == Some(2) && err.contains("built into this Root"), "{c:?} {err}");
    // rollback: the newest replaced catalog, then the built-in one, then nothing left
    let r = h.json(&["catalog", "update", "--rollback", "--yes", "--json"]);
    assert_eq!((r["version"].as_str(), r["source"].as_str()), (Some("2099.01.01.0"), Some("rollback")));
    assert!(!h.rh.join("catalog/prev/2099.01.01.0.toml").exists());
    assert_eq!(h.json(&["catalog", "update", "--rollback", "--yes", "--json"])["version"].as_str().map(String::from), Some(built_in()));
    assert!(!h.rh.join("catalog/active.toml").exists());
    assert_eq!(h.view()["source"], "embedded");
    let (c, err) = code_err(&h.run(&["catalog", "update", "--rollback", "--yes"]));
    assert!(c == Some(2) && err.contains("no catalog to roll back"), "{c:?} {err}");
    // diff names every changed price with its delta
    let cheaper = h.dir.join("cheaper.toml");
    fs::write(&cheaper, with_version("2099.02.02.0").replacen("output = \"1.20\"", "output = \"0.60\"", 1)).unwrap();
    let o = h.run(&["catalog", "diff", cheaper.to_str().unwrap()]);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success() && out.contains("1200000 → 600000 (-50.0 %)  decrease") && !out.contains("0 price change(s)"), "{out}");
    // PV-04 (§3.2.6): the update's decreases approved with it; a later `catalog approve` of a row; a row the catalog lacks
    let d = h.dir.join("cheap");
    fs::create_dir_all(&d).unwrap();
    let text = fs::read_to_string(&cheaper).unwrap();
    fs::write(d.join("catalog-2099.02.02.0.toml"), &text).unwrap();
    fs::write(d.join("catalog-2099.02.02.0.toml.sig"), sign(&sk, text.as_bytes(), "init-catalog")).unwrap();
    assert_eq!(h.json(&["catalog", "update", "--from", d.to_str().unwrap(), "--yes", "--approve-decreases", "--json"])["version"], "2099.02.02.0");
    let rec = h.last();
    assert_eq!((rec["kind"].as_str(), rec["data"]["version"].as_str()), (Some("catalog_approve"), Some("2099.02.02.0")));
    let floors: Value = serde_json::from_slice(&fs::read(h.rh.join("catalog/floors.json")).unwrap()).unwrap();
    assert!(floors["approved"].as_object().unwrap().values().all(|v| v == "2099.02.02.0") && !floors["approved"].as_object().unwrap().is_empty(), "{floors}");
    assert_eq!(fs::metadata(h.rh.join("catalog/floors.json")).unwrap().permissions().mode() & 0o777, 0o600);
    let (c, err) = code_err(&h.run(&["catalog", "approve", "nope/none"]));
    assert!(c == Some(2) && err.contains("not a row"), "{c:?} {err}");
    assert_eq!(h.run(&["catalog", "approve"]).status.code(), Some(64), "a row or --all");
    let r = h.json(&["catalog", "approve", "anthropic/claude-sonnet-5-5", "--json"]);
    assert_eq!((r["approved"][0].as_str(), r["version"].as_str()), (Some("anthropic/claude-sonnet-5-5"), Some("2099.02.02.0")));
    assert_eq!(h.last()["kind"], "catalog_approve");
    assert_eq!(h.json(&["catalog", "approve", "--all", "--json"])["approved"], serde_json::json!([]), "nothing metered, nothing pending");
    assert!(h.json(&["catalog", "status", "--json"])["pending_decreases"].as_array().unwrap().is_empty());
}

#[test]
fn a_running_root_applies_an_update_through_its_owner_socket() {
    let (sk, line) = key();
    let h = home("sock", &line);
    let mut c = h.cmd();
    c.arg("start").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let _d = Daemon(c.spawn().unwrap());
    let t = Instant::now();
    while std::os::unix::net::UnixStream::connect(h.rh.join("run/owner.sock")).is_err() {
        assert!(t.elapsed() < Duration::from_secs(10), "the Root did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(h.view()["catalog_version"].as_str().map(String::from), Some(built_in()), "the Root publishes the view at start");
    assert!(!h.view().to_string().contains("api.deepseek.com"), "no host in the view");
    // the Root checks what an owner.sock request brings itself, whatever the client checked: a file the key did not
    // sign, a signature of another file, a broken file
    let (other, _) = key();
    let text = with_version("2099.03.03.0");
    let apply = |toml: &str, sig: &str| {
        let mut s = std::os::unix::net::UnixStream::connect(h.rh.join("run/owner.sock")).unwrap();
        writeln!(s, "{}", serde_json::json!({"args": {"sig": sig, "toml": toml}, "cmd": "catalog.apply", "id": "t", "v": 1})).unwrap();
        let mut l = String::new();
        BufReader::new(&s).read_line(&mut l).unwrap();
        serde_json::from_str::<Value>(&l).unwrap()["error"]["code"].as_str().map(String::from)
    };
    assert_eq!(apply(&text, &sign(&other, text.as_bytes(), "init-catalog")).as_deref(), Some("catalog.signature"));
    assert_eq!(apply(&text, &sign(&sk, b"another file", "init-catalog")).as_deref(), Some("catalog.signature"));
    assert_eq!(apply("schema = 1\n", "").as_deref(), Some("catalog.invalid"));
    assert_eq!(h.json(&["catalog", "status", "--json"])["source"], "embedded", "nothing applied");
    let good = h.offer("good", "2099.03.03.0", |b| sign(&sk, b, "init-catalog"));
    assert_eq!(h.json(&["catalog", "update", "--from", &good, "--yes", "--json"])["version"], "2099.03.03.0");
    let st = h.json(&["catalog", "status", "--json"]);
    assert_eq!((st["source"].as_str(), st["version"].as_str()), (Some("active"), Some("2099.03.03.0")), "the running Root's own state");
    assert_eq!(h.view()["catalog_version"], "2099.03.03.0");
    // the charter's owner prices show their effect: the template prices deepseek-flash at its peak price around the clock
    let ds = h.view()["models"].as_array().unwrap().iter().find(|m| m["key"] == "deepseek/deepseek-flash").cloned().unwrap();
    assert_eq!((ds["price"]["priced_by"].as_str(), ds["price"]["windows"]["standard"]["input"].as_u64()), (Some("owner"), Some(300_000)));
}

/// A loopback upstream answering every request with `reply` (one connection each), after reading the request.
fn upstream(reply: Vec<u8>) -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            let mut r = BufReader::new(c.try_clone().unwrap());
            let (mut line, mut len) = (String::new(), 0usize);
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                line.clear();
            }
            let mut body = vec![0; len];
            let _ = r.read_exact(&mut body);
            let _ = c.write_all(&reply);
        }
    });
    port
}

/// One HTTP/1.1 request on the egress socket; the status and the whole response.
fn egress(rh: &Path, target: &str, body: &str) -> (u16, String) {
    let mut s = std::os::unix::net::UnixStream::connect(rh.join("run/egress.sock")).unwrap();
    write!(s, "POST {target} HTTP/1.1\r\nhost: egress\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    (out.get(9..12).and_then(|c| c.parse().ok()).unwrap_or(0), out)
}

/// PV-04 end to end: a model the charter lists without prices is priced by its catalog row through a running Root's
/// egress. The upstream's `Date` is the clock sample, so on a Saturday the conservative rule grants DeepSeek's off-peak
/// price; the `end` record names the window, its reason, the billing and the catalog version; the floors file records
/// what was metered; a charter tariff beside it bills as before; ceilings.json says where each price comes from.
#[test]
fn the_egress_meters_a_catalog_priced_model_end_to_end() {
    let now = "2026-11-07T12:00:00Z"; // a Saturday, no CN holiday: off-peak all day
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"index\":0}]}\n\n\
        data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\",\"index\":0}],\"usage\":{\"prompt_tokens\":1000,\"prompt_cache_hit_tokens\":400,\
        \"prompt_cache_miss_tokens\":600,\"completion_tokens\":100}}\n\ndata: [DONE]\n\n";
    let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ndate: Sat, 07 Nov 2026 12:00:00 GMT\r\ncontent-length: {}\r\n\
        connection: close\r\n\r\n{sse}", sse.len());
    let port = upstream(reply.into_bytes());
    let h = home("e2e", "");
    let extra = format!("[actions.providers]\ndestinations = [\"127.0.0.1:{port}\"]\npaths = [\"chat/completions\"]\n\
        [actions.providers.providers.deepseek]\nhost = \"127.0.0.1:{port}\"\n\
        [actions.providers.models.\"deepseek-flash\"]\nmin_level = 0\n\
        [actions.providers.models.\"deepseek-v4-pro\"]\nmin_level = 0\ninput_musd_per_mtok = 1320000\ncache_read_musd_per_mtok = 44000\n\
        output_musd_per_mtok = 3960000\n");
    let ch = h.dir.join("charter.toml");
    let base = fs::read_to_string(&ch).unwrap();
    fs::write(h.rh.join("charter.toml"), format!("{base}{extra}")).unwrap();
    assert_eq!(h.run(&["charter", "check", "--apply", "--yes"]).status.code(), Some(0));
    fs::write(h.rh.join("keys/providers/deepseek"), "test-key-cat-0123456789\n").unwrap();
    fs::set_permissions(h.rh.join("keys/providers/deepseek"), fs::Permissions::from_mode(0o600)).unwrap();
    let mut c = h.cmd();
    // review §4.3 S4: the mock stands for DeepSeek's remote host, whose `Date` is a clock sample (a loopback's is not)
    c.arg("start").env("INIT_ROOT_TEST_NOW", now).env("INIT_ROOT_TEST_REMOTE_CLOCK", "1").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let _d = Daemon(c.spawn().unwrap());
    let t = Instant::now();
    while std::os::unix::net::UnixStream::connect(h.rh.join("run/egress.sock")).is_err() {
        assert!(t.elapsed() < Duration::from_secs(10), "the egress did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let view = h.view();
    let price = |m: &str, w: &str, k: &str| view["models"].as_array().unwrap().iter().find(|x| x["key"] == m).unwrap()["price"]["windows"][w][k].as_u64().unwrap();
    // the first request: no clock sample before it, so its own answer's `Date` comes first, then the settlement trusts it
    let body = r#"{"model":"deepseek-flash","max_tokens":100,"stream":true}"#;
    let (code, out) = egress(&h.rh, "/deepseek/chat/completions", body);
    assert_eq!(code, 200, "{out}");
    let ledger = |n: usize| -> Vec<Value> {
        let d = h.rh.join("egress/usage");
        let v: Vec<Value> = fs::read_dir(&d).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
            .flat_map(|e| fs::read_to_string(e.path()).unwrap().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>())
            .filter(|r| r["t"] == "end").collect(); // one day's file, in the order written
        assert_eq!(v.len(), n);
        v
    };
    let end = ledger(1).remove(0);
    let off = |k: &str| price("deepseek/deepseek-flash", "offpeak", k);
    let want = (600 * off("input") + 400 * off("cached_input") + 100 * off("output")).div_ceil(1_000_000);
    assert_eq!((end["window"].as_str(), end["window_reason"].as_str(), end["billing"].as_str()), (Some("offpeak"), Some("cheap"), Some("tokens")), "{end}");
    assert_eq!((end["cost_musd"].as_u64(), end["catalog_version"].as_str().map(String::from)), (Some(want), Some(built_in())), "{end}");
    let floors: Value = serde_json::from_slice(&fs::read(h.rh.join("catalog/floors.json")).unwrap()).unwrap();
    assert_eq!(floors["rows"]["deepseek/deepseek-flash"]["offpeak/base/input"].as_u64(), Some(off("input")), "{floors}");
    // the charter tariff: v0.5.6's bill (peak around the clock), no window but `standard`
    let (code, _) = egress(&h.rh, "/deepseek/chat/completions", &body.replace("deepseek-flash", "deepseek-v4-pro"));
    assert_eq!(code, 200);
    let end = ledger(2).remove(1);
    assert_eq!((end["window"].as_str(), end["cost_musd"].as_u64()), (Some("standard"), Some((600 * 1_320_000u64 + 400 * 44_000 + 100 * 3_960_000).div_ceil(1_000_000))));
    // ceilings.json: the catalog's model in its window now, the charter's at its tariff
    let ceil: Value = serde_json::from_slice(&fs::read(h.ih.join("root/ceilings.json")).unwrap()).unwrap();
    let m = |id: &str| ceil["models"].as_array().unwrap().iter().find(|x| x["model"] == id).cloned().unwrap();
    assert_eq!((m("deepseek-flash")["priced_by"].as_str(), m("deepseek-v4-pro")["priced_by"].as_str()), (Some("catalog"), Some("owner")));
    assert_eq!(m("deepseek-v4-pro")["input_musd_per_mtok"], 1_320_000);
}

/// Review §4.3 S4: a loopback server's `Date` comes from this machine's own clock, which condition 4 checks, so it is no
/// clock sample. The same request as above, from a mock that is the loopback server it is: the clock stays in doubt and
/// DeepSeek's peak price is billed on a Saturday (`clock_doubt`). Before, the mock's `Date` made the clock trusted.
#[test]
fn a_loopback_answer_is_no_clock_sample() {
    let now = "2026-11-07T12:00:00Z";
    let sse = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\",\"index\":0}],\"usage\":{\"prompt_tokens\":1000,\"prompt_cache_hit_tokens\":400,\
        \"prompt_cache_miss_tokens\":600,\"completion_tokens\":100}}\n\ndata: [DONE]\n\n";
    let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ndate: Sat, 07 Nov 2026 12:00:00 GMT\r\ncontent-length: {}\r\n\
        connection: close\r\n\r\n{sse}", sse.len());
    let port = upstream(reply.into_bytes());
    let h = home("lb", "");
    let extra = format!("[actions.providers]\ndestinations = [\"127.0.0.1:{port}\"]\npaths = [\"chat/completions\"]\n\
        [actions.providers.providers.deepseek]\nhost = \"127.0.0.1:{port}\"\n[actions.providers.models.\"deepseek-flash\"]\nmin_level = 0\n");
    let base = fs::read_to_string(h.dir.join("charter.toml")).unwrap();
    fs::write(h.rh.join("charter.toml"), format!("{base}{extra}")).unwrap();
    assert_eq!(h.run(&["charter", "check", "--apply", "--yes"]).status.code(), Some(0));
    fs::write(h.rh.join("keys/providers/deepseek"), "test-key-cat-0123456789\n").unwrap();
    fs::set_permissions(h.rh.join("keys/providers/deepseek"), fs::Permissions::from_mode(0o600)).unwrap();
    let mut c = h.cmd();
    c.arg("start").env("INIT_ROOT_TEST_NOW", now).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let _d = Daemon(c.spawn().unwrap());
    let t = Instant::now();
    while std::os::unix::net::UnixStream::connect(h.rh.join("run/egress.sock")).is_err() {
        assert!(t.elapsed() < Duration::from_secs(10), "the egress did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let view = h.view();
    let peak = |k: &str| view["models"].as_array().unwrap().iter().find(|x| x["key"] == "deepseek/deepseek-flash").unwrap()["price"]["windows"]["peak"][k]
        .as_u64().unwrap();
    for _ in 0..2 { // the second request comes after the first answer's `Date`, which a trusted clock would have taken
        let (code, out) = egress(&h.rh, "/deepseek/chat/completions", r#"{"model":"deepseek-flash","max_tokens":100,"stream":true}"#);
        assert_eq!(code, 200, "{out}");
    }
    let d = h.rh.join("egress/usage");
    let ends: Vec<Value> = fs::read_dir(&d).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .flat_map(|e| fs::read_to_string(e.path()).unwrap().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>())
        .filter(|r| r["t"] == "end").collect();
    assert_eq!(ends.len(), 2);
    let want = (600 * peak("input") + 400 * peak("cached_input") + 100 * peak("output")).div_ceil(1_000_000);
    for end in ends {
        assert_eq!((end["window"].as_str(), end["window_reason"].as_str(), end["cost_musd"].as_u64()), (Some("peak"), Some("clock_doubt"), Some(want)), "{end}");
    }
}
