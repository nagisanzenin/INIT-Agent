//! Providers v2 §3.7 (KP-05): the owner-selected default model. The Root publishes `INIT_HOME/root/model.json`; the
//! kernel boots the body on it over `[model]`, restarts the body at its next idle point when it changes
//! (`boot.json.cause.kind = "model_change"`, the same version and session), and goes back to the previous model when
//! the body exits 78 on the new one before it is ready (alert `model_rejected`), without trying that file again.
//! The fake Root is in-test (tests/common); the body is `sv-testbody`.

mod common;

use common::*;
use init_proto::root_link::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const T: Duration = Duration::from_secs(30);
const WD: Duration = Duration::from_secs(90);

fn home(name: &str) -> PathBuf {
    let r = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-homes/kp05");
    std::fs::create_dir_all(&r).unwrap();
    let h = std::fs::canonicalize(r).unwrap().join(format!("{name}-{}", kernel_supervise::sys::random_hex(3)));
    for d in ["bin", "kernel", "state/kernel", "state/run", "state/sessions", "work", "vault", "cache", "run", "root", "lineage"] {
        std::fs::create_dir_all(h.join(d)).unwrap();
    }
    std::fs::copy(testbody(), h.join("bin/init-body")).unwrap();
    std::fs::hard_link(h.join("bin/init-body"), h.join("bin/init-body.lkg")).unwrap();
    let cfg = "[proxy]\ntest_mode = true\n[model]\nprovider = \"mock\"\nid = \"m1\"\n\n[supervise]\ngit = \"/usr/bin/git\"\nready_timeout_s = 10\nsettle_s = 1\nbackoff_initial_ms = 50\nbackoff_max_ms = 400\nexit_grace_s = 3\n";
    std::fs::write(h.join("kernel/config.toml"), cfg).unwrap();
    // The body exits 78 (a configuration error) when it boots on `bad`.
    std::fs::write(h.join("work/testbody-plan.json"), r#"{"*": {"exit_on_model": {"bad": 78}}}"#).unwrap();
    h
}

fn select(home: &Path, provider: &str, model: &str, effort: &str) {
    let v = json!({"effort": effort, "model": model, "provider": provider, "selected_at": "2026-11-03T00:00:00Z", "v": 1});
    let tmp = home.join("root/model.json.tmp");
    std::fs::write(&tmp, format!("{v}\n")).unwrap();
    std::fs::rename(&tmp, home.join("root/model.json")).unwrap();
}

fn boot_model(home: &Path) -> (String, String, Option<String>, Option<String>) {
    let b: Value = serde_json::from_slice(&std::fs::read(home.join("state/kernel/boot.json")).unwrap()).unwrap();
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    (s(&b["model"]["provider"]), s(&b["model"]["model"]), b["model"]["effort"].as_str().map(str::to_string), b["cause"]["kind"].as_str().map(str::to_string))
}

fn readies(s: &Seen) -> usize {
    s.events.iter().filter(|e| e.data["frame"]["text"].as_str().is_some_and(|t| t.starts_with("ready"))).count()
}

#[test]
fn kp05_model_json_selects_restarts_and_reverts() {
    let _wd = init_testkit::watchdog::arm("kp05_model_json_selects_restarts_and_reverts", WD);
    let home = home("select");
    // At start, model.json wins over [model].
    select(&home, "mock", "m2", "low");
    let fr = FakeRoot::new(&home, Opts::default());
    let (_h, code) = fr.start_in_process();
    fr.wait_for("ready", T, |s| s.ready.then_some(()));
    fr.wait_for("body ready", T, |s| (readies(s) >= 1).then_some(()));
    assert_eq!(boot_model(&home).1, "m2", "model.json over [model] at the first boot");
    assert_eq!(boot_model(&home).2.as_deref(), Some("low"));
    let session = fr.seen.0.lock().unwrap().spawns[0].env["INIT_SESSION"].clone();

    // A new selection restarts the body at its idle point: a handoff boot on the same session.
    select(&home, "mock", "m3", "high");
    let b = fr.wait_for("the restart spawn", T, |s| s.spawns.get(1).cloned());
    assert_eq!(b.env["INIT_BOOT_REASON"], "handoff");
    assert_eq!(b.env["INIT_SESSION"], session, "the same session continues");
    let (p, m, e, cause) = boot_model(&home);
    assert_eq!((p.as_str(), m.as_str(), e.as_deref(), cause.as_deref()), ("mock", "m3", Some("high"), Some("model_change")));
    fr.wait_for("ready on m3", T, |s| (readies(s) >= 2).then_some(()));

    // A model the body cannot boot (exit 78 before ready): the kernel goes back to m3 and alerts model_rejected.
    select(&home, "mock", "bad", "high");
    fr.wait_for("the alert", T, |s| s.alerts.iter().any(|a| a.code == "model_rejected").then_some(()));
    fr.wait_for("ready on m3 again", T, |s| (readies(s) >= 3).then_some(()));
    assert_eq!(boot_model(&home).1, "m3", "back on the previous model");
    let alert = fr.seen.0.lock().unwrap().alerts.iter().find(|a| a.code == "model_rejected").cloned().unwrap();
    assert!(alert.message.contains("mock/bad") && alert.message.contains("mock/m3"), "{}", alert.message);
    let spawns = fr.seen.0.lock().unwrap().spawns.len();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(fr.seen.0.lock().unwrap().spawns.len(), spawns, "the rejected model.json is not tried again");

    // A file that does not parse changes nothing; removing the file goes back to [model].
    std::fs::write(home.join("root/model.json"), b"{\"v\":2}").unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(fr.seen.0.lock().unwrap().spawns.len(), spawns, "an unreadable selection is ignored");
    std::fs::remove_file(home.join("root/model.json")).unwrap();
    fr.wait_for("the restart to [model]", T, |s| s.spawns.get(spawns).cloned());
    assert_eq!(boot_model(&home).1, "m1");
    let snap = _h.snapshot().unwrap();
    assert_eq!(snap.counters.crashes_total, 0, "neither a restart nor a rejected model is a crash");
    fr.request(&RootRequest::Stop(StopArgs { reason: "t".into(), grace_ms: 2000 }), T).unwrap();
    assert_eq!(code.recv_timeout(T).unwrap(), 0);
    let _ = std::fs::remove_dir_all(&home);
}
