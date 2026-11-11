//! v0.6.0 (GATEWAIT, user session v0.6.0-new: a first self-change sat 31 min before G0 with nothing on screen saying
//! why): who holds the build slot, so a gate that must wait for it can say what it waits for, and how long that
//! usually takes when the kernel knows (L5-3's background dependency build, from this machine's own runs or a prior).
//!
//! The build slot ([`super::Env::slot_lock`]) is taken by a gate's G0–G3 (`promote`, `gate --quick`), by A3's G3 on the
//! free path, by the evolution screener's E0 and by the background dependency build. [`take`] and [`try_take`] lock it
//! and name the holder for its home until the guard drops; [`holder`] reads the name. Nothing here decides anything:
//! the lock is the same mutex, taken in the same places; only its holder is now known. The mutex promises no order, so
//! a waiter's holder is what held the slot when it began to wait, and the owner is told it in those words.

use super::Env;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};

/// What holds the build slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Use {
    /// L5-3's background dependency build of the running body's key. `first`: the dependency cache had no entry at all
    /// when it began (an empty cache: a fresh install, a deleted cache, or a first build that never finished).
    Prewarm { key: String, first: bool },
    /// A gate's G0–G3: `kind` is the record's `gate_kind` (`promote`, `quick`).
    Gate { kind: String, sha: String },
    /// A3's G3 of a change that went live on the free path (ADR-011).
    A3 { sha: String },
    /// The evolution screener's E0 (a proposal's variant built and G0-checked).
    Screen,
}

impl Use {
    /// The wire's `for` and `holder`: `deps_prewarm`, or `slot` with a fixed holder word (the TUI maps words, it shows
    /// no kernel string but a hex sha).
    pub fn wire(&self) -> Value {
        match self {
            Use::Prewarm { first, .. } => json!({"for": "deps_prewarm", "first": first}),
            Use::Gate { kind, sha } => json!({"for": "slot", "holder": if kind == "quick" { "quick" } else { "promote" }, "holder_sha": sha}),
            Use::A3 { sha } => json!({"for": "slot", "holder": "a3", "holder_sha": sha}),
            Use::Screen => json!({"for": "slot", "holder": "screen"}),
        }
    }
}

/// The slot's holder and since when (ms since the epoch).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub what: Use,
    pub since_ms: i64,
}

static HOLDERS: Mutex<Vec<(PathBuf, Holder)>> = Mutex::new(Vec::new());

fn holders() -> MutexGuard<'static, Vec<(PathBuf, Holder)>> {
    HOLDERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The build slot, held: its holder is named until this drops (the name goes first, then the lock; a waiter that reads
/// no name in between tries the slot once more, see the pipeline).
pub struct SlotGuard<'a> {
    home: PathBuf,
    _lock: MutexGuard<'a, ()>,
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        holders().retain(|(h, _)| h != &self.home);
    }
}

/// Name `what` as the holder of `home`'s slot, held by `lock`.
pub fn name<'a>(home: &Path, lock: MutexGuard<'a, ()>, what: Use) -> SlotGuard<'a> {
    let mut h = holders();
    h.retain(|(x, _)| x != home);
    h.push((home.to_path_buf(), Holder { what, since_ms: crate::clock::now_ms() }));
    SlotGuard { home: home.to_path_buf(), _lock: lock }
}

/// The slot's lock if it is free, not named yet (a poisoned lock is taken: it is poisoned only after a holder panicked,
/// and every holder resets the slot before it builds).
pub fn try_lock(lock: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match lock.try_lock() {
        Ok(g) => Some(g),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Take the build slot (waits for it), as `what`.
pub fn take<'a>(env: &'a Env, what: Use) -> SlotGuard<'a> {
    let g = env.slot_lock.lock().unwrap_or_else(|e| e.into_inner());
    name(&env.home, g, what)
}

/// Take the build slot if it is free, as `what`.
pub fn try_take<'a>(env: &'a Env, what: Use) -> Option<SlotGuard<'a>> {
    try_lock(&env.slot_lock).map(|g| name(&env.home, g, what))
}

/// Who holds this home's build slot now, if a named holder does.
pub fn holder(env: &Env) -> Option<Holder> {
    holder_of(&env.home)
}

fn holder_of(home: &Path) -> Option<Holder> {
    holders().iter().find(|(h, _)| h == home).map(|(_, x)| x.clone())
}

// ---- the background dependency build's own times ------------------------------------------------------------------

/// How many finished background builds [`PREWARM_LOG`] keeps.
pub const PREWARM_KEEP: usize = 5;
/// This machine's background dependency builds that finished (`state/kernel/gate/prewarm.json`, newest last).
pub const PREWARM_LOG: &str = "state/kernel/gate/prewarm.json";
/// The times a run may have to be kept or believed, ms (REV-I I-N8): a second to six hours. A 2-job build of the
/// vendored dependencies takes about 10 min on a quiet M2 and 33 min at load 50–67 (a test fixture's, seconds); a zero, or
/// more than six hours, is a damaged entry.
pub const PREWARM_MS: (u64, u64) = (1_000, 6 * 3600 * 1000);

/// `platform` → `(p50_s, p90_s)` of the whole background build before this machine has finished one: a rough estimate.
/// The build is the same stub build as a gate's miss, with 2 jobs: about 1,000–1,200 CPU-seconds (build/status/lanes-060
/// /L.md §4, L5-3), so at least 500–600 s on two cores of a quiet machine. The one measured run took about 1,998 s at
/// load 50–67 on an M2 (user session v0.6.0-new: the gate waited 2 min 24 s + 30 min 54 s after it began), which is the
/// p90; the p50 is not measured. Linux: the macOS figures × 1.38, the ratio of the gate's miss priors with G3
/// (1,665 / 1,210).
pub const PREWARM_PRIORS: [(&str, u64, u64); 2] = [("macos", 900, 2000), ("linux", 1250, 2750)];

/// One kept run, rebuilt from validated values only (REV-I I-N8: one damaged entry must not stop the file from being
/// written, since the write is ICJ): `ms` within [`PREWARM_MS`], `finished` a short string, `load1_x100` an integer.
fn valid_run(r: &Value) -> Option<Value> {
    let ms = r["ms"].as_u64().filter(|m| (PREWARM_MS.0..=PREWARM_MS.1).contains(m))?;
    let finished = r["finished"].as_str().filter(|s| s.len() <= 40).unwrap_or("");
    let load = r["load1_x100"].as_u64().filter(|l| *l <= 10_000_000);
    Some(json!({"ms": ms, "finished": finished, "load1_x100": load, "jobs": 2}))
}

/// Record one finished background build (`ms`, at `load1_x100`); a time outside [`PREWARM_MS`] is not kept.
pub fn record_prewarm(home: &Path, ms: u64, load1_x100: Option<u64>) {
    let Some(new) = valid_run(&json!({"ms": ms, "finished": crate::clock::now_rfc3339(), "load1_x100": load1_x100})) else { return };
    let p = home.join(PREWARM_LOG);
    let mut runs = prewarm_runs(home);
    runs.push(new);
    let over = runs.len().saturating_sub(PREWARM_KEEP);
    runs.drain(..over);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = crate::fsx::write_json(&p, &json!({"v": 1, "runs": runs}));
}

/// The kept runs, each rebuilt by [`valid_run`] (a damaged one is dropped).
fn prewarm_runs(home: &Path) -> Vec<Value> {
    crate::fsx::read_nofollow(&home.join(PREWARM_LOG), 64 << 10, false)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["runs"].as_array().map(|a| a.iter().filter_map(valid_run).collect()))
        .unwrap_or_default()
}

/// The background build's whole duration, `(p50_s, p90_s, basis)`: from this machine's finished runs the median, and
/// the slowest (1.5 × the median, at least the slowest, with fewer than 3), else the platform's prior.
pub fn prewarm_band(home: &Path, platform: &str) -> Option<(u64, u64, String)> {
    let xs: Vec<f64> = prewarm_runs(home).iter().filter_map(|r| r["ms"].as_u64()).map(|ms| ms as f64 / 1000.0).collect();
    if xs.is_empty() {
        return PREWARM_PRIORS.iter().find(|p| p.0 == platform).map(|p| (p.1, p.2, format!("prior:{platform}")));
    }
    let (p50, p90) = super::estimate::band(&xs);
    Some((p50, p90, format!("history:{}", xs.len())))
}

/// What is left of a wait for `h`, `(p50_s, p90_s, basis)` from `now_ms`: for the background build its band minus the
/// time it has run, each end at least 0 (both 0: it runs longer than estimated). None for any other holder.
pub fn left_of(home: &Path, platform: &str, h: &Holder, now_ms: i64) -> Option<(u64, u64, String)> {
    let Use::Prewarm { .. } = h.what else { return None };
    let (p50, p90, basis) = prewarm_band(home, platform)?;
    let el = ((now_ms - h.since_ms).max(0) / 1000) as u64;
    Some((p50.saturating_sub(el), p90.saturating_sub(el), basis))
}

/// The owner event `gate_wait` while a gate waits for the slot (`state: waiting`): what held it when the gate began to
/// wait and since when, the holder's own estimate (the background build's whole duration; null for another holder),
/// whether that build's key is the candidate's (`same_key`, when known), and the machine's load and cores now.
pub fn waiting_event(env: &Env, gate_id: &str, sha: &str, h: Option<&Holder>, same_key: Option<bool>) -> Value {
    let platform = super::estimate::platform();
    let mut d = json!({"gate_id": gate_id, "sha": sha, "state": "waiting", "for": "slot",
                       "load1_x100": crate::sys::load1().map(|l| (l * 100.0).round() as u64), "cpus": crate::sys::cpus()});
    if let Some(h) = h {
        if let Some(o) = h.what.wire().as_object() {
            for (k, v) in o {
                d[k] = v.clone();
            }
        }
        d["since"] = json!(crate::clock::format_ms(h.since_ms));
        if matches!(h.what, Use::Prewarm { .. }) {
            d["same_key"] = json!(same_key);
            if let Some((a, b, basis)) = prewarm_band(&env.home, platform) {
                d["eta_s"] = json!({"p50": a, "p90": b});
                d["basis"] = json!(basis);
            }
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(n: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("gatewait-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        home
    }

    #[test]
    fn the_background_build_band_is_history_or_the_prior() {
        let home = home("band");
        assert_eq!(prewarm_band(&home, "macos"), Some((900, 2000, "prior:macos".into())));
        record_prewarm(&home, 1_200_000, Some(4_000));
        assert_eq!(prewarm_band(&home, "macos"), Some((1200, 1800, "history:1".into())), "1.5 × the median with fewer than 3");
        for ms in [600_000, 900_000, 1_000_000, 800_000, 700_000] {
            record_prewarm(&home, ms, None);
        }
        assert_eq!(prewarm_runs(&home).len(), PREWARM_KEEP, "the newest five");
        assert_eq!(prewarm_band(&home, "macos"), Some((800, 1000, "history:5".into())));
        // REV-I I-N8: a time out of bounds is not kept, nor believed
        record_prewarm(&home, 999, None);
        record_prewarm(&home, 30 * 3600 * 1000, None);
        assert_eq!(prewarm_band(&home, "macos"), Some((800, 1000, "history:5".into())));
        let h = Holder { what: Use::Prewarm { key: "k".into(), first: true }, since_ms: 1_000_000 };
        assert_eq!(left_of(&home, "macos", &h, 1_000_000 + 300_000), Some((500, 700, "history:5".into())));
        assert_eq!(left_of(&home, "macos", &h, 1_000_000 + 5_000_000), Some((0, 0, "history:5".into())), "past its estimate");
        assert_eq!(left_of(&home, "macos", &Holder { what: Use::Screen, since_ms: 0 }, 9), None);
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// REV-I I-N8: a damaged entry (a float, a string, an absurd time) is dropped when read and when the file is
    /// rewritten, so the next run is still recorded.
    #[test]
    fn a_damaged_prewarm_file_does_not_freeze_it() {
        let home = home("damaged");
        std::fs::create_dir_all(home.join("state/kernel/gate")).unwrap();
        std::fs::write(home.join(PREWARM_LOG), r#"{"v":1,"runs":[{"ms":1.5},{"ms":"x"},{"ms":0},{"ms":700000,"finished":3,"load1_x100":-4}]}"#).unwrap();
        assert_eq!(prewarm_band(&home, "macos"), Some((700, 1050, "history:1".into())));
        record_prewarm(&home, 900_000, None);
        let v: Value = serde_json::from_slice(&std::fs::read(home.join(PREWARM_LOG)).unwrap()).unwrap();
        assert_eq!(v["runs"], json!([{"ms": 700000, "finished": "", "load1_x100": null, "jobs": 2}, {"ms": 900000, "finished": v["runs"][1]["finished"], "load1_x100": null, "jobs": 2}]));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_holder_words_are_fixed() {
        assert_eq!(Use::Prewarm { key: "k".into(), first: true }.wire(), json!({"for": "deps_prewarm", "first": true}));
        assert_eq!(Use::Gate { kind: "quick".into(), sha: "ab".into() }.wire(), json!({"for": "slot", "holder": "quick", "holder_sha": "ab"}));
        assert_eq!(Use::Gate { kind: "promote".into(), sha: "ab".into() }.wire()["holder"], "promote");
        assert_eq!(Use::A3 { sha: "cd".into() }.wire()["holder"], "a3");
        assert_eq!(Use::Screen.wire(), json!({"for": "slot", "holder": "screen"}));
    }

    /// REV-I I-N9: a poisoned slot (a holder panicked) is taken, and named; a held one is not.
    #[test]
    fn a_poisoned_slot_is_taken_and_named() {
        let home = home("poison");
        let lock = std::sync::Arc::new(Mutex::new(()));
        let l2 = lock.clone();
        let _ = std::thread::spawn(move || {
            let _g = l2.lock().unwrap();
            panic!("a holder panics");
        })
        .join();
        assert!(lock.is_poisoned());
        let g = try_lock(&lock).expect("a poisoned slot is taken");
        assert!(try_lock(&lock).is_none(), "a held slot is not");
        let s = name(&home, g, Use::Screen);
        assert_eq!(holder_of(&home).map(|h| h.what), Some(Use::Screen));
        drop(s);
        assert_eq!(holder_of(&home), None, "the name goes with the guard");
        assert!(try_lock(&lock).is_some(), "and the lock");
    }
}
