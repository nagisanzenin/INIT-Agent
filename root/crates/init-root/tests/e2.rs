//! Lane E2 round 2 (v0.6.0), end to end with the real supervisor: the owner's gated `/rollback` survives a Root that
//! ends before its restart (the next Root start is that restart); `Halted{no_tuple}` and `Halted{panic_hold}` stand
//! across a Root restart and an owner stop until the owner's /resume, which retries the rollback; after /panic a crash
//! loop halts instead of rolling forward to the tuple the owner panicked from (the coordinator's decision).
//! Run with `cargo test --offline -p init-root --features test-fixtures --test e2`.
//!
//! Live-system safety (CONVENTIONS §1), as tests/x3.rs: the kernel is `init-root-fakekernel` (tests/support), its body
//! `/bin/cat`. Every process is this test's Root daemon or one that Root spawned and holds; the test signals only its
//! own children, by handle. Homes live under `root/target/test-homes/e2/`, with `HOME` there. $0: no model, no network.
#![cfg(feature = "test-fixtures")]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_init-root");
const FK: &str = env!("CARGO_BIN_EXE_init-root-fakekernel");
const CHARTER: &str = "schema_version = 1\n[purpose]\ntext = \"E2 test home.\"\n[autonomy]\nmax_level = 0\n[quotas]\ndisk_min_free_gib = 0\n\
    [sandbox]\ndisk_floor_gib = 0\n[extend]\nmode = \"gated\"\n[root]\ntest_mode = true\nhb_interval_s = 1\nhb_stale_s = 3\nkernel_hello_timeout_s = 20\n\
    backoff_initial_ms = 50\nbackoff_max_ms = 200\nstop_grace_s = 5\n";
const NOW: &str = "2030-01-02T00:00:00Z";

struct Home {
    dir: PathBuf,
    rh: PathBuf,
    ih: PathBuf,
}

/// A passing test removes its home (about 40 MB); a failing one keeps it for the post-mortem, and the next run removes it.
impl Drop for Home {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.dir); // exact path, made by `home`
        }
    }
}

/// A fresh home `root/target/test-homes/e2/<name>` (short: ROOT_HOME must stay ≤ 80 bytes).
fn home(name: &str) -> Home {
    let base = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")).unwrap().join("test-homes/e2");
    let dir = base.join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap(); // exact path, created by an earlier run of this test
    }
    fs::create_dir_all(dir.join("rel")).unwrap();
    fs::create_dir_all(dir.join("tc/bin")).unwrap();
    fs::copy(FK, dir.join("rel/init-kernel")).unwrap();
    Home { rh: dir.join("rh"), ih: dir.join("ih"), dir }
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
        let other = self.dir.join("init-root"); // another Root binary, which only RD-S1's test puts there
        let mut c = Command::new(if other.exists() { other } else { PathBuf::from(BIN) });
        c.env_clear().env("HOME", &self.dir).env("INIT_ROOT_HOME", &self.rh).env("INIT_HOME", &self.ih).env("PATH", "/usr/bin:/bin");
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).stdin(Stdio::null()).output().unwrap()
    }
    fn ok(&self, args: &[&str]) -> Value {
        let o = self.run(args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap_or(Value::Null)
    }
    /// `install` on the gated path at L0, where a kept change is LKG at once (x3.rs `install_mode("gated")`).
    fn install(&self) {
        self.install_with(CHARTER);
    }
    fn install_with(&self, charter: &str) {
        self.install_tc(charter, self.dir.join("tc").to_str().unwrap());
    }
    /// `--toolchain none`: a T0-only install (install.json records no toolchain).
    fn install_tc(&self, charter: &str, tc: &str) {
        fs::create_dir_all(&self.rh).unwrap();
        fs::write(self.rh.join("charter.toml"), charter).unwrap();
        let spec = self.dir.join("spec.json");
        fs::write(&spec, json!({"start_at": "2030-01-01T00:00:00Z", "start_level": 0, "records": []}).to_string()).unwrap();
        self.ok(&["test", "ledger", "--spec", spec.to_str().unwrap()]);
        let rel = self.dir.join("rel");
        let o = self.run(&["install", "--release", rel.to_str().unwrap(), "--toolchain", tc]);
        assert_eq!(o.status.code(), Some(0), "install: {}", String::from_utf8_lossy(&o.stderr));
    }
    fn records(&self) -> Vec<Value> {
        let s = fs::read_to_string(self.rh.join("lineage/lineage.jsonl")).unwrap_or_default();
        s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect() // a line being appended may be torn
    }
    fn of(&self, kind: &str) -> Vec<Value> {
        self.records().into_iter().filter(|r| r["kind"] == kind).collect()
    }
    fn status(&self) -> Value {
        self.ok(&["status", "--json"])
    }
    fn ptr(&self, name: &str) -> String {
        self.status()["tuples"][name].as_str().unwrap_or_default().to_string()
    }
    fn fk(&self, ev: &str) -> Vec<Value> {
        let s = fs::read_to_string(self.ih.join("state/kernel/fk.jsonl")).unwrap_or_default();
        s.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v["ev"] == ev).collect()
    }
    /// An owner line on `owner.sock`, as the TUI sends it.
    fn say(&self, text: &str) {
        let mut s = UnixStream::connect(self.rh.join("run/owner.sock")).unwrap();
        writeln!(s, "{}", json!({"t": "line", "text": text})).unwrap();
        s.flush().unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
    /// The Root daemon, with `INIT_TEST_FK` `modes` and more environment; it is up once `owner.sock` answers.
    fn daemon(&self, modes: &str, env: &[(&str, &str)]) -> Daemon {
        let info: Value = serde_json::from_str(&fs::read_to_string(self.rh.join("install.json")).unwrap()).unwrap();
        let s = |k: &str| info[k].as_str().unwrap_or("").to_string();
        let mut c = self.cmd();
        c.arg("start").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).env("INIT_TEST_FK", modes)
            .env("INIT_TEST_TOOLCHAIN", s("toolchain")).env("INIT_TEST_DEVDIR", s("devdir")).env("INIT_TEST_HOME_REAL", &self.dir)
            .env("INIT_ROOT_TEST_NOW", NOW);
        for (k, v) in env {
            c.env(k, v);
        }
        let d = Daemon(Some(c.spawn().unwrap()), self.rh.clone());
        wait(10, "owner.sock", || UnixStream::connect(self.rh.join("run/owner.sock")).is_ok());
        d
    }
    fn slot_is(&self, secs: u64, slot: &str) -> Value {
        let mut st = Value::Null;
        wait(secs, &format!("slot {slot}"), || {
            st = self.status();
            st["slot"] == slot
        });
        st
    }
    /// genesis, and the gated kept change of a `promote` kernel: current and LKG (audited-good stays genesis).
    fn kept(&self) -> (String, String) {
        wait(30, "the zone running", || self.status()["slot"] == "running");
        let genesis = self.of("tuple")[0]["data"]["id"].as_str().unwrap().to_string();
        wait(20, "the kept change", || !self.ptr("lkg").is_empty() && self.ptr("lkg") != genesis);
        let kept = self.ptr("lkg");
        assert_eq!((self.ptr("current"), self.ptr("audited")), (kept.clone(), genesis.clone()));
        (genesis, kept)
    }
}

/// The Root daemon this test spawned. On drop: an orderly `stop` (the Root stops the kernel, which stops its body),
/// then the daemon itself by its own handle. `kill` ends it with no record (a crash, a power cut).
struct Daemon(Option<Child>, PathBuf);
impl Daemon {
    fn kill(mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill(); // our own child, by its handle
            let _ = c.wait();
        }
    }
    /// The daemon's exit code once it has ended on its own, within `secs`.
    fn exited(&mut self, secs: u64) -> Option<i32> {
        let c = self.0.as_mut().unwrap();
        let mut code = None;
        wait(secs, "the Root ended", || c.try_wait().unwrap().inspect(|s| code = s.code()).is_some());
        self.0 = None;
        code
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        let Some(mut c) = self.0.take() else { return };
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
        if c.try_wait().is_ok_and(|s| s.is_none()) { // still running and not reaped: the pid is ours
            let _ = unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(15) && c.try_wait().is_ok_and(|s| s.is_none()) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Item 1. The owner's gated `/rollback` of the newest kept change records `lkg{owner_rollback}` (LKG back on the tuple it
/// replaced), then queues the zone's restart there. A Root that ended in between (`INIT_FAULT` ends it right after the
/// record) left LKG on the target, and the next Root's `root_start` ended the wait, so the zone started again on the
/// undone change. v0.6.0: the record is the owner's intent, and the next Root's first start is that restart (sup.rs
/// `replayed`), before any kernel runs the undone change.
#[test]
fn the_owners_rollback_survives_a_root_that_ends_before_its_restart() {
    let h = home("ur");
    h.install();
    let mut d = h.daemon("body,promote", &[("INIT_FAULT", "root.undo_kept.after_lkg:exit70")]);
    let (genesis, kept) = h.kept();
    let eofs = h.fk("eof").len();
    h.say("/rollback");
    assert_eq!(d.exited(10), Some(70), "the Root ended after the owner's record");
    wait(10, "the kernel saw its link close and exited", || h.fk("eof").len() > eofs);
    let undo: Vec<Value> = h.of("lkg").into_iter().filter(|r| !r["data"]["undo"].is_null()).collect();
    assert_eq!(undo.len(), 1, "{undo:?}");
    assert_eq!(undo[0]["data"], json!({"reason": "owner_rollback", "tuple": genesis, "undo": kept}));
    assert!(h.of("rollback").is_empty(), "the Root ended before the restart");
    let boots = h.fk("boot").len();
    let _d = h.daemon("body", &[]);
    wait(30, "the zone running", || h.status()["slot"] == "running");
    let rb = h.of("rollback");
    assert_eq!(rb.len(), 1, "{rb:?}");
    let rb = &rb[0]["data"];
    assert_eq!((rb["to"].as_str(), rb["from"].as_str(), rb["target"].as_str(), rb["reason"].as_str()),
        (Some(genesis.as_str()), Some(kept.as_str()), Some("parent"), Some("rollback_system")), "{rb}");
    assert_eq!((h.ptr("current"), h.ptr("lkg")), (genesis.clone(), genesis.clone()), "the zone runs the owner's target");
    let boot = &h.fk("boot")[boots]["result"]["boot"];
    assert_eq!((boot["reason"].as_str(), boot["tuple"]["current"].as_str()), (Some("rollback_system"), Some(genesis.as_str())),
        "the first kernel of the new Root runs the target, never the undone change: {boot}");
    drop(_d);
    h.ok(&["audit", "verify", "--full"]);
}

/// Review §4.3 S2: the replay ran only at a Root's first start from `Stopped`. A Root that ends after the owner's record
/// while the zone is in Backoff (a crash under the crash-loop limit) leaves the next Root in that Backoff (the crash state
/// carries over, WP21 D10), whose end started the current tuple, the undone change, and V10 then refused every promotion
/// and `lkg` move for good. v0.6.0: every start on the current tuple is the owner's restart while it waits.
#[test]
fn the_owners_rollback_survives_a_root_that_ends_in_a_backoff() {
    let h = home("ub");
    h.install_with(&CHARTER.replace("backoff_initial_ms = 50\nbackoff_max_ms = 200", "backoff_initial_ms = 6000\nbackoff_max_ms = 6000"));
    let (genesis, kept) = {
        let _d = h.daemon("body,promote", &[]);
        h.kept()
    };
    // the kept change crashes once after `ready`: a 6 s Backoff (one crash, under the limit of 3)
    fs::create_dir_all(h.ih.join("work")).unwrap();
    fs::write(h.ih.join("work/fk-crash-after-ready"), b"").unwrap();
    let mut d = h.daemon("body", &[("INIT_FAULT", "root.undo_kept.after_lkg:exit70")]);
    h.slot_is(20, "backoff");
    fs::remove_file(h.ih.join("work/fk-crash-after-ready")).unwrap();
    h.say("/rollback");
    assert_eq!(d.exited(10), Some(70), "the Root ended after the owner's record");
    assert!(h.of("rollback").is_empty(), "the Root ended before the restart");
    let boots = h.fk("boot").len();
    let _d = h.daemon("body", &[]);
    h.slot_is(5, "backoff"); // the next Root restores the Backoff (WP21 D10)
    wait(30, "the zone running", || h.status()["slot"] == "running");
    let rb = h.of("rollback");
    assert_eq!(rb.len(), 1, "{rb:?}");
    assert_eq!((rb[0]["data"]["to"].as_str(), rb[0]["data"]["from"].as_str(), rb[0]["data"]["target"].as_str()),
        (Some(genesis.as_str()), Some(kept.as_str()), Some("parent")), "{rb:?}");
    let boot = &h.fk("boot")[boots]["result"]["boot"];
    assert_eq!((boot["reason"].as_str(), boot["tuple"]["current"].as_str()), (Some("rollback_system"), Some(genesis.as_str())),
        "the Backoff's end runs the owner's target, never the undone change: {boot}");
    assert_eq!((h.ptr("current"), h.ptr("lkg")), (genesis.clone(), genesis));
    drop(_d);
    h.ok(&["audit", "verify", "--full"]);
}

/// Item 2. `Halted{no_tuple}`: a rollback found no tuple whose blobs verify. It was an integrity halt that /resume refused
/// and a Root restart forgot (the next start tried again). v0.6.0: its `halt` record carries the rollback (`plan`); it
/// stands across the owner's stop and a Root restart (no start is tried, no kernel runs), and the owner's /resume retries
/// the rollback, which lands once the store is whole again.
#[test]
fn a_no_tuple_halt_stands_across_a_root_restart_until_the_owners_resume() {
    let h = home("nt");
    h.install();
    let d = h.daemon("body,promote", &[]);
    let (_, kept) = h.kept();
    let (store, aside) = (h.rh.join("store/blobs"), h.dir.join("blobs-aside"));
    fs::create_dir_all(&aside).unwrap();
    let blobs: Vec<String> = fs::read_dir(&store).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    for b in &blobs {
        fs::rename(store.join(b), aside.join(b)).unwrap(); // exact paths: every blob of this test's store, so no tuple verifies
    }
    h.say("/rollback lkg");
    let st = h.slot_is(20, "halted");
    assert_eq!(st["halted"], "no_tuple", "{st}");
    let halt = h.of("halt").pop().unwrap();
    assert_eq!(halt["data"], json!({"on": true, "plan": {"target": "parent", "to": kept}, "reason": "no_tuple", "retry_at": null}));
    // E2FLAKE: the halt's alert comes just after the slot (sup.rs `halt_on`: the record, the slot, then the alert), so it is
    // awaited before the kill below; a Root killed in between leaves the record, and the restart's alert tells the owner
    wait(10, "the halt's alert", || fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap_or_default().contains("[root] Halted{no_tuple}: "));
    h.ok(&["stop"]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(h.status()["halted"], "no_tuple", "an owner stop leaves it standing");
    d.kill();
    let (halts, boots) = (h.of("halt").len(), h.fk("boot").len());
    let d = h.daemon("body", &[]);
    std::thread::sleep(Duration::from_millis(1500));
    let st = h.status();
    assert_eq!((st["slot"].as_str(), st["halted"].as_str()), (Some("halted"), Some("no_tuple")), "{st}");
    assert_eq!((h.of("halt").len(), h.fk("boot").len()), (halts, boots), "standing: no start was tried, no kernel ran");
    // REV-F-ROOT RF-N7: the halt's alert and the restart's give the ways out that exist, not /resume alone
    let alerts = fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap();
    assert!(alerts.contains("still Halted{no_tuple} after the Root restart") && alerts.matches("ROOT_HOME/store/blobs").count() >= 2, "{alerts}");
    // /resume with the store still broken: the retry halts again, on the record
    h.ok(&["resume"]);
    wait(10, "the retry", || h.of("halt").len() == halts + 2);
    let r = h.of("halt");
    assert_eq!((r[halts]["data"]["on"].as_bool(), r[halts + 1]["data"]["on"].as_bool()), (Some(false), Some(true)), "{r:?}");
    assert_eq!(h.status()["halted"], "no_tuple");
    // the store whole again: /resume lands the rollback the halt recorded
    for b in &blobs {
        fs::rename(aside.join(b), store.join(b)).unwrap();
    }
    h.ok(&["resume"]);
    let st = h.slot_is(30, "running");
    assert_eq!(st["tuples"]["current"], kept.as_str(), "{st}");
    let rb = h.of("rollback").pop().unwrap();
    assert_eq!((rb["data"]["to"].as_str(), rb["data"]["target"].as_str(), rb["data"]["reason"].as_str()),
        (Some(kept.as_str()), Some("parent"), Some("owner_resume")), "{rb}");
    drop(d);
    h.ok(&["audit", "verify", "--full"]);
}

/// Item 3. After /panic and /resume the zone runs audited-good, older than the LKG the owner panicked from (the panic
/// moves no LKG). A crash loop there rolled forward to LKG, the very tuple the owner stopped. v0.6.0 (the coordinator's
/// decision): it halts, `Halted{panic_hold}`, which stands across a Root restart; the owner's /resume goes there as the
/// owner's choice (and `/rollback lkg` while running still does: x3.rs `after_a_panic_resume_rollback_lkg_…`).
#[test]
fn after_a_panic_a_crash_loop_halts_instead_of_rolling_forward() {
    let h = home("ph");
    h.install();
    let (genesis, kept) = {
        let _d = h.daemon("body,promote", &[]);
        h.kept()
    };
    let d = h.daemon("body", &[]); // a kernel that does not promote again (the fake's `promote` mode promotes at every start)
    wait(30, "the zone running", || h.status()["slot"] == "running");
    assert_eq!(h.ptr("current"), kept);
    h.say("/panic");
    h.slot_is(10, "panicked");
    // audited-good, where the resume goes, crash-loops (the fake kernel reads the flag at its start, after `ready`)
    fs::create_dir_all(h.ih.join("work")).unwrap();
    fs::write(h.ih.join("work/fk-crash-after-ready"), b"").unwrap();
    let since = h.records().len();
    h.say("/resume");
    let st = h.slot_is(30, "halted");
    assert_eq!(st["halted"], "panic_hold", "{st}");
    assert_eq!((st["tuples"]["current"].as_str(), st["tuples"]["lkg"].as_str()), (Some(genesis.as_str()), Some(kept.as_str())),
        "no rollback forward to the tuple the owner panicked from, and the panic moved no LKG: {st}");
    let after = h.records()[since..].to_vec();
    let rb: Vec<&Value> = after.iter().filter(|r| r["kind"] == "rollback").collect();
    assert_eq!(rb.len(), 1, "only the resume's rollback: {rb:?}");
    assert_eq!((rb[0]["data"]["to"].as_str(), rb[0]["data"]["reason"].as_str()), (Some(genesis.as_str()), Some("panic")));
    assert!(after.iter().any(|r| r["kind"] == "crash_loop" && r["data"]["action"] == "rollback_lkg"), "the crash loop's rollback was tried");
    assert!(after.iter().filter(|r| r["kind"] == "zone_exit" && r["data"]["class"] == "crash").count() > 3, "a crash loop on audited-good");
    let halt = h.of("halt").pop().unwrap();
    assert_eq!(halt["data"], json!({"on": true, "plan": {"target": "lkg", "to": null}, "reason": "panic_hold", "retry_at": null}));
    let said = format!("Halted{{panic_hold}}: the LKG tuple {kept} is the one the owner panicked from");
    wait(5, "the halt's alert", || fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap_or_default().contains(&said)); // just after the slot
    // it stands across a Root restart: nothing starts, not even audited-good, which crash-loops
    d.kill();
    let boots = h.fk("boot").len();
    let d = h.daemon("body", &[]);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!((h.status()["halted"].as_str(), h.fk("boot").len()), (Some("panic_hold"), boots));
    // the owner's /resume is the owner's choice: the rollback goes to the tuple the owner panicked from
    fs::remove_file(h.ih.join("work/fk-crash-after-ready")).unwrap();
    h.ok(&["resume"]);
    let st = h.slot_is(30, "running");
    assert_eq!(st["tuples"]["current"], kept.as_str(), "{st}");
    let rb = h.of("rollback").pop().unwrap();
    assert_eq!((rb["data"]["to"].as_str(), rb["data"]["target"].as_str(), rb["data"]["reason"].as_str()),
        (Some(kept.as_str()), Some("lkg"), Some("owner_resume")), "{rb}");
    drop(d);
    h.ok(&["audit", "verify", "--full"]);
}

/// Review §4.3 S1. The hold was the newest panic's only: a second /panic, typed while the first one's hold halted the
/// zone on audited-good, replaced it, its /resume (onto audited-good again) ended it, and the next crash loop there rolled
/// forward to the LKG tuple the owner first panicked from, with no owner choice. v0.6.0: each panic holds its own tuple
/// (ptr.rs `panic_from`, a set), so the second crash loop halts `panic_hold` too.
#[test]
fn a_second_panic_keeps_the_hold_on_the_first() {
    let h = home("p2");
    h.install();
    let (genesis, kept) = {
        let _d = h.daemon("body,promote", &[]);
        h.kept()
    };
    let _d = h.daemon("body", &[]);
    wait(30, "the zone running", || h.status()["slot"] == "running");
    h.say("/panic");
    h.slot_is(10, "panicked");
    fs::create_dir_all(h.ih.join("work")).unwrap();
    fs::write(h.ih.join("work/fk-crash-after-ready"), b"").unwrap(); // audited-good crash-loops
    h.say("/resume");
    assert_eq!(h.slot_is(30, "halted")["halted"], "panic_hold");
    // the second panic, from audited-good, and its resume, onto audited-good again
    h.say("/panic");
    h.slot_is(10, "panicked");
    let since = h.records().len();
    h.say("/resume");
    wait(30, "the second crash loop's halt", || h.records()[since..].iter().any(|r| r["kind"] == "halt" && r["data"]["on"] == true));
    let st = h.slot_is(10, "halted");
    assert_eq!(st["halted"], "panic_hold", "{st}");
    assert_eq!((st["tuples"]["current"].as_str(), st["tuples"]["lkg"].as_str()), (Some(genesis.as_str()), Some(kept.as_str())), "{st}");
    let after = h.records()[since..].to_vec();
    let rb: Vec<&Value> = after.iter().filter(|r| r["kind"] == "rollback").collect();
    assert_eq!(rb.len(), 1, "only the resume's rollback, none forward to {kept}: {rb:?}");
    assert_eq!((rb[0]["data"]["to"].as_str(), rb[0]["data"]["reason"].as_str()), (Some(genesis.as_str()), Some("panic")));
    assert!(after.iter().any(|r| r["kind"] == "crash_loop" && r["data"]["action"] == "rollback_lkg"), "the crash loop's rollback was tried");
    drop(_d);
    h.ok(&["audit", "verify", "--full"]);
}

/// REV-D-ROOT RD-S1. Review N5's fix resumed a newer halt into the older halt's rollback; for `panic_hold` that rollback is
/// the owner's override of the hold. The owner who restarts the Root on another binary (`Halted{boundary}`, whose alert
/// asks only to accept the binary) and types /resume answered that question alone: the hold stands again, nothing starts
/// and nothing rolls forward to the tuple the owner panicked from; a second /resume is the owner's choice, as before.
#[test]
fn a_boundary_resume_over_a_panic_hold_starts_nothing() {
    let h = home("pb");
    h.install();
    let (genesis, kept) = {
        let _d = h.daemon("body,promote", &[]);
        h.kept()
    };
    let d = h.daemon("body", &[]);
    wait(30, "the zone running", || h.status()["slot"] == "running");
    h.say("/panic");
    h.slot_is(10, "panicked");
    fs::create_dir_all(h.ih.join("work")).unwrap();
    fs::write(h.ih.join("work/fk-crash-after-ready"), b"").unwrap(); // audited-good crash-loops
    h.say("/resume");
    assert_eq!(h.slot_is(30, "halted")["halted"], "panic_hold");
    d.kill();
    // the owner puts another Root binary in place and starts it
    let mut bin = fs::read(BIN).unwrap();
    bin.extend_from_slice(b"\n# RD-S1: another Root binary\n");
    fs::write(h.dir.join("init-root"), bin).unwrap();
    fs::set_permissions(h.dir.join("init-root"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    fs::remove_file(h.ih.join("work/fk-crash-after-ready")).unwrap(); // a start would now run, and be seen
    let (boots, since) = (h.fk("boot").len(), h.records().len());
    let d = h.daemon("body", &[]);
    assert_eq!(h.slot_is(10, "halted")["halted"], "boundary");
    // REV-E-ROOT RE-N1 (b): the owner's stop leaves the boundary halt standing, as the records fold it, and so the hold under
    // it (a stop used to make the slot `Stopped`, whose /resume then started current with no `halt{on:false}`)
    h.ok(&["stop"]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((h.status()["halted"].as_str(), h.fk("boot").len()), (Some("boundary"), boots), "a stop leaves it standing");
    h.ok(&["resume"]); // accepts the binary
    wait(10, "the hold standing again", || h.status()["halted"] == "panic_hold");
    std::thread::sleep(Duration::from_millis(1500));
    let st = h.status();
    assert_eq!((st["slot"].as_str(), st["halted"].as_str(), st["tuples"]["current"].as_str()), (Some("halted"), Some("panic_hold"), Some(genesis.as_str())), "{st}");
    assert_eq!(h.fk("boot").len(), boots, "no kernel ran");
    let after = h.records()[since..].to_vec();
    assert!(!after.iter().any(|r| r["kind"] == "rollback"), "no rollback to {kept}: {after:?}");
    // E2FLAKE: the alert comes just after the slot (sup.rs `Ev::Start` over a boundary halt: the slot, then the alert)
    wait(10, "the hold's alert", || fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap_or_default().contains("boundary accepted; still Halted{panic_hold}"));
    // a /resume of the hold itself is the owner's choice: the rollback goes to the tuple the owner panicked from
    h.ok(&["resume"]);
    let st = h.slot_is(30, "running");
    assert_eq!(st["tuples"]["current"], kept.as_str(), "{st}");
    let rb = h.of("rollback").pop().unwrap();
    assert_eq!((rb["data"]["to"].as_str(), rb["data"]["target"].as_str(), rb["data"]["reason"].as_str()),
        (Some(kept.as_str()), Some("lkg"), Some("owner_resume")), "{rb}");
    drop(d);
    h.ok(&["audit", "verify", "--full"]);
}

/// REV-E-ROOT RE-S1. `/resume` after a panic removed the latch first and only then rolled back (hashing the tuple's blobs,
/// seconds) and wrote its records: a Root that died in between started its successor with no latch and no halt, on the
/// tuple the owner panicked from. v0.6.0: the latch goes only after the rollback's record, so a Root that dies first
/// starts `Panicked` again and the owner's next /resume repeats the step; one that dies after it restarts on the rollback's
/// tuple, the owner's choice. `INIT_FAULT` ends the Root at each point.
#[test]
fn a_root_that_dies_inside_the_panic_resume_never_starts_the_panicked_tuple() {
    let h = home("pr");
    h.install();
    let (genesis, kept) = {
        let _d = h.daemon("body,promote", &[]);
        h.kept()
    };
    // where the latch used to go: before the rollback
    let mut d = h.daemon("body", &[("INIT_FAULT", "root.resume.rollback:exit70")]);
    wait(30, "the zone running", || h.status()["slot"] == "running");
    assert_eq!(h.ptr("current"), kept);
    h.say("/panic");
    h.slot_is(10, "panicked");
    let (boots, since) = (h.fk("boot").len(), h.records().len());
    h.say("/resume");
    assert_eq!(d.exited(10), Some(70), "the Root ended inside /resume, before the rollback");
    let mut d = h.daemon("body", &[("INIT_FAULT", "root.resume.after_latch:exit70")]);
    std::thread::sleep(Duration::from_millis(1500));
    let st = h.status();
    assert_eq!((st["slot"].as_str(), st["tuples"]["current"].as_str()), (Some("panicked"), Some(kept.as_str())), "{st}");
    assert_eq!(h.fk("boot").len(), boots, "no kernel ran");
    let after = h.records()[since..].to_vec();
    assert!(!after.iter().any(|r| matches!(r["kind"].as_str(), Some("rollback" | "resume" | "zone_start" | "panic"))), "{after:?}");
    // the owner's second /resume repeats it; this Root ends after the rollback's record and the latch, before `resume`
    h.say("/resume");
    assert_eq!(d.exited(10), Some(70), "the Root ended inside /resume, after the latch");
    let d = h.daemon("body", &[]);
    wait(30, "the zone running", || h.status()["slot"] == "running");
    assert_eq!(h.ptr("current"), genesis, "the rollback the owner's /resume chose: audited-good");
    let after = h.records()[since..].to_vec();
    let rb: Vec<&Value> = after.iter().filter(|r| r["kind"] == "rollback").collect();
    assert_eq!(rb.len(), 1, "{rb:?}");
    assert_eq!((rb[0]["data"]["to"].as_str(), rb[0]["data"]["reason"].as_str()), (Some(genesis.as_str()), Some("panic")));
    let starts: Vec<&Value> = after.iter().filter(|r| r["kind"] == "zone_start").collect();
    assert!(!starts.is_empty() && starts.iter().all(|r| r["data"]["tuple"] == genesis.as_str()), "never the panicked tuple: {starts:?}");
    let boot = &h.fk("boot")[boots]["result"]["boot"];
    assert_eq!(boot["tuple"]["current"].as_str(), Some(genesis.as_str()), "{boot}");
    // REV-F-ROOT RF-S1: that Root wrote the cut-off `resume` at its start (the rollback landed: it names current), so a
    // later panic latched while the Root is down is a new panic at the next start: its own record and demotion
    let resumed: Vec<Value> = h.records()[since..].iter().filter(|r| r["kind"] == "resume").cloned().collect();
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!((resumed[0]["data"]["recovered"].as_bool(), resumed[0]["data"]["tuple"].as_str()), (Some(true), Some(genesis.as_str())));
    drop(d);
    let o = h.run(&["panic"]); // the Root is down: the CLI's latch fallback
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let d = h.daemon("body", &[]);
    h.slot_is(10, "panicked");
    let after = h.records()[since..].to_vec();
    let panics: Vec<&Value> = after.iter().filter(|r| r["kind"] == "panic").collect();
    assert_eq!(panics.len(), 1, "the latch found at the start is recorded as a panic: {after:?}");
    assert_eq!(panics[0]["data"]["channel"], "cli_fallback");
    assert!(after.iter().any(|r| r["kind"] == "ladder" && r["data"]["trigger"]["seq"] == panics[0]["seq"]), "its demotion");
    assert_eq!(h.fk("boot").len(), boots + 1, "nothing started after it");
    drop(d);
    h.ok(&["audit", "verify", "--full"]);
}

/// REV-E-ROOT RE-S1 and RE-N1 (a). A panic's /resume that finds no tuple whose blobs verify halts `no_tuple`, on the
/// record, before the latch goes; a Root that dies just after its `resume` record finds the halt standing, not a start on
/// the tuple the owner panicked from. The owner's `start` does not clear the halt (it would run current, that tuple): it
/// says to type /resume, which retries the panic's rollback once the store is whole.
#[test]
fn a_panic_resume_with_no_tuple_halts_and_start_does_not_clear_it() {
    let h = home("pn");
    h.install();
    let (genesis, kept) = {
        let _d = h.daemon("body,promote", &[]);
        h.kept()
    };
    let mut d = h.daemon("body", &[("INIT_FAULT", "root.resume.after_resume:exit70")]);
    wait(30, "the zone running", || h.status()["slot"] == "running");
    h.say("/panic");
    h.slot_is(10, "panicked");
    let (store, aside) = (h.rh.join("store/blobs"), h.dir.join("blobs-aside"));
    fs::create_dir_all(&aside).unwrap();
    let blobs: Vec<String> = fs::read_dir(&store).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    for b in &blobs {
        fs::rename(store.join(b), aside.join(b)).unwrap(); // exact paths: every blob of this test's store, so no tuple verifies
    }
    let (boots, since) = (h.fk("boot").len(), h.records().len());
    h.say("/resume");
    assert_eq!(d.exited(10), Some(70), "the Root ended after the resume's records");
    let d = h.daemon("body", &[]);
    std::thread::sleep(Duration::from_millis(1500));
    let st = h.status();
    assert_eq!((st["slot"].as_str(), st["halted"].as_str(), st["tuples"]["current"].as_str()), (Some("halted"), Some("no_tuple"), Some(kept.as_str())), "{st}");
    assert_eq!(h.fk("boot").len(), boots, "no kernel ran");
    let after = h.records()[since..].to_vec();
    let halt = after.iter().find(|r| r["kind"] == "halt").unwrap();
    assert_eq!(halt["data"], json!({"on": true, "plan": {"target": "audited", "to": null}, "reason": "no_tuple", "retry_at": null}));
    assert_eq!(after.iter().find(|r| r["kind"] == "resume").unwrap()["data"]["tuple"], Value::Null);
    // RE-N1 (a): the owner's `start` does not clear it, and says what does
    let halts = h.of("halt").len();
    let o = h.run(&["start"]);
    let out = String::from_utf8_lossy(&o.stdout);
    // REV-F-ROOT RF-N7: and gives the only ways out that exist
    assert!(o.status.code() == Some(0) && out.contains("Halted{no_tuple}, which start does not clear") && out.contains("ROOT_HOME/store/blobs")
        && out.contains("uninstall INIT") && out.contains("no command for that choice"), "{out}");
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!((h.status()["halted"].as_str(), h.of("halt").len(), h.fk("boot").len()), (Some("no_tuple"), halts, boots), "start changed nothing");
    // RF-N7: /rollback lkg with nothing that verifies says that nothing moved, and moves nothing
    let rollbacks = h.of("rollback").len();
    h.say("/rollback lkg");
    wait(10, "the /rollback's answer", || fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap_or_default().contains("/rollback: nothing moved: no usable tuple"));
    assert_eq!((h.of("rollback").len(), h.status()["halted"].as_str()), (rollbacks, Some("no_tuple")));
    // the store whole again: /resume retries the panic's rollback, as the owner's choice
    for b in &blobs {
        fs::rename(aside.join(b), store.join(b)).unwrap();
    }
    h.ok(&["resume"]);
    let st = h.slot_is(30, "running");
    assert_eq!(st["tuples"]["current"], genesis.as_str(), "{st}");
    let rb = h.of("rollback").pop().unwrap();
    assert_eq!((rb["data"]["to"].as_str(), rb["data"]["target"].as_str(), rb["data"]["reason"].as_str()),
        (Some(genesis.as_str()), Some("audited"), Some("owner_resume")), "{rb}");
    let after = h.records()[since..].to_vec();
    assert!(after.iter().filter(|r| r["kind"] == "zone_start").all(|r| r["data"]["tuple"] == genesis.as_str()), "never {kept}");
    drop(d);
    h.ok(&["audit", "verify", "--full"]);
}

/// ROOTFIX5. A fresh install, never a kept change: genesis is current, LKG and audited-good, so the tuple the owner
/// panicked from is also the panic's rollback target. /resume rolls back onto it (the owner's choice: the hold on it ends)
/// and the zone runs it again; no halt, and a Root restart after it starts it too. The same with no toolchain (T0 only:
/// nothing in the panic, the resume or the rollback reads the toolchain).
#[test]
fn after_a_panic_a_fresh_install_resumes_on_its_one_tuple() {
    for (name, t0) in [("fr", false), ("f0", true)] {
        let h = home(name);
        if t0 {
            h.install_tc(CHARTER, "none");
            let info: Value = serde_json::from_str(&fs::read_to_string(h.rh.join("install.json")).unwrap()).unwrap();
            assert_eq!(info["toolchain"], Value::Null, "a T0-only install records no toolchain");
        } else {
            h.install();
        }
        let d = h.daemon("body", &[]);
        let st = h.slot_is(30, "running");
        let genesis = h.of("tuple")[0]["data"]["id"].as_str().unwrap().to_string();
        assert_eq!((st["tuples"]["current"].as_str(), st["tuples"]["lkg"].as_str(), st["tuples"]["audited"].as_str()),
            (Some(genesis.as_str()), Some(genesis.as_str()), Some(genesis.as_str())), "{name}: {st}");
        h.say("/panic");
        h.slot_is(10, "panicked");
        let (boots, since) = (h.fk("boot").len(), h.records().len());
        h.say("/resume");
        let st = h.slot_is(30, "running");
        assert_eq!(st["tuples"]["current"], genesis.as_str(), "{name}: {st}");
        let after = h.records()[since..].to_vec();
        assert!(!after.iter().any(|r| r["kind"] == "halt"), "{name}: {after:?}");
        let rb: Vec<&Value> = after.iter().filter(|r| r["kind"] == "rollback").collect();
        assert_eq!(rb.len(), 1, "{name}: {rb:?}");
        assert_eq!(rb[0]["data"], json!({"from": genesis, "reason": "panic", "target": "audited", "to": genesis}), "{name}");
        assert_eq!(after.iter().find(|r| r["kind"] == "resume").unwrap()["data"]["tuple"], genesis.as_str(), "{name}");
        wait(10, "the resumed kernel's boot", || h.fk("boot").len() > boots);
        assert_eq!(h.fk("boot")[boots]["result"]["boot"]["reason"], "panic_resume", "{name}");
        // E2FLAKE: the resume's alert is written after its start is sent (panic.rs `resume`), so it can land after the slot
        let said = format!("the zone restarts on the audited-good tuple {genesis}");
        wait(10, &format!("{name}: the resume's alert"), || fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap_or_default().contains(&said));
        let alerts = fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap();
        assert!(!alerts.contains("Halted"), "{name}: {alerts}");
        // the hold on it ended: a Root restart starts it (no `panic_hold`)
        d.kill();
        let d = h.daemon("body", &[]);
        let st = h.slot_is(30, "running");
        assert_eq!(st["tuples"]["current"], genesis.as_str(), "{name}: {st}");
        drop(d);
        h.ok(&["audit", "verify", "--full"]);
    }
}

/// ROOTFIX5 (REV-H-LATCH, the gate failure of wp21 RT-P6 on 824e74bc): a `status` never reports a panic that a Root death
/// could still lose. Two test-build delays widen the race: every `status` waits 1.5 s after it has read the lineage head
/// (`root.status.after_head@0`), and the panic waits 3 s after setting the slot, before its latch (`root.panic.before_latch`).
/// A `status` already past the head when the panic started used to read the slot afterwards and report `panicked` with no
/// latch on disk yet; a Root killed then came back running, the panic lost. Now a `status` reports the slot it read with
/// the head: `panicked` only once the latch and the record are written, and the Root restarted after a kill is `Panicked`.
#[test]
fn a_status_never_reports_a_panic_its_latch_does_not_hold_yet() {
    let h = home("pl");
    h.install();
    let d = h.daemon("body", &[("INIT_FAULT", "root.status.after_head@0:sleep1500,root.panic.before_latch:sleep3000")]);
    wait(40, "the zone running", || h.status()["slot"] == "running");
    let panics = h.of("panic").len();
    let st = std::thread::scope(|s| {
        let t = s.spawn(|| h.status()); // parked after the head, before the panic starts
        std::thread::sleep(Duration::from_millis(700));
        h.say("/panic");
        t.join().unwrap()
    });
    assert!(st["slot"] != "panicked" || h.rh.join("run/panic").exists(), "a status said panicked before the latch existed: {st}");
    // as wp21 RT-P6: once a status says panicked, a kill -9 and a restart keep it
    let st = h.slot_is(15, "panicked");
    assert!(h.rh.join("run/panic").exists(), "{st}");
    d.kill();
    let d = h.daemon("body", &[]);
    std::thread::sleep(Duration::from_millis(1500));
    let st = h.status();
    assert_eq!((st["slot"].as_str(), st["kernel"].is_null()), (Some("panicked"), true), "{st}");
    assert_eq!(h.of("panic").len(), panics + 1, "the panic is recorded once");
    drop(d);
}

/// ROOTFIX5. A panic before any tuple was formed (a home installed without a seed, which forms genesis at its first start;
/// the CLI's latch with the Root down, so the first start found the latch and formed nothing). Nothing ran, so nothing is
/// held and no blob is missing: /resume is not `Halted{no_tuple}` (ROOTFIX3 halted here, with an alert that told the owner
/// to restore missing blobs or uninstall) but a first start, as in v0.5.6: genesis is formed and runs.
#[test]
fn a_panic_before_any_tuple_resumes_into_a_first_start() {
    let h = home("p0");
    h.install();
    let o = h.run(&["panic"]); // the Root is down: the CLI's latch fallback
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let d = h.daemon("body", &[]);
    std::thread::sleep(Duration::from_millis(1500));
    let st = h.status();
    assert_eq!((st["slot"].as_str(), st["tuples"]["current"].as_str()), (Some("panicked"), None), "{st}");
    assert!(h.of("tuple").is_empty() && h.fk("boot").is_empty(), "no tuple formed, no kernel ran");
    let since = h.records().len();
    h.say("/resume");
    let st = h.slot_is(30, "running");
    let genesis = h.of("tuple")[0]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(st["tuples"]["current"], genesis.as_str(), "{st}");
    let after = h.records()[since..].to_vec();
    assert!(!after.iter().any(|r| matches!(r["kind"].as_str(), Some("halt" | "rollback"))), "{after:?}");
    assert_eq!(after.iter().find(|r| r["kind"] == "resume").unwrap()["data"]["tuple"], Value::Null, "it resumed on no tuple");
    assert_eq!(h.fk("boot")[0]["result"]["boot"]["reason"], "panic_resume");
    // E2FLAKE: the resume's alert is written after its start is sent (panic.rs `resume`), so it can land after the slot
    let said = "[root] resumed after panic at level L0; no tuple has been formed yet, so the zone starts as a first start does";
    wait(10, "the resume's alert", || fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap_or_default().contains(said));
    let alerts = fs::read_to_string(h.rh.join("alerts.jsonl")).unwrap();
    assert!(!alerts.contains("Halted"), "{alerts}");
    drop(d);
    h.ok(&["audit", "verify", "--full"]);
}
