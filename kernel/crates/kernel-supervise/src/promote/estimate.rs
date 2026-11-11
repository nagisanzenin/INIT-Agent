//! v0.6.0: what a self-change's gate is expected to take, in time and money, announced before it runs
//! (gate.md §3.13 "The estimate"; build/status/lanes-060/L.md §6; lane U shows it in the TUI).
//!
//! What decides the time is known at promote time: whether the candidate's dependency set is cached (the
//! deps key and one lookup, no verify), which stages run, and how fast this machine was. The time comes from
//! this machine's own gate records (`vault/gate/jobs/*/result.json`, kept 30 days): the median and the
//! slowest of the last [`WINDOW`] gates with the same dependency mode and stages. With fewer than one such
//! record it falls back to a prior per platform ([`PRIORS`]), measured at release. The cost is the
//! kernel proxy's measurement of those gates (`spent_musd`, at the kernel's window prices: the Root's ledger
//! charge for the gate is not visible to the kernel); with no history it is `null`.

use super::stages::rustc_vv;
use super::Env;
use crate::build::{deps_key, DepsCache};
use serde_json::{json, Value};

/// How many recent matching gates the estimate reads.
pub const WINDOW: usize = 5;

/// `(platform, deps mode, with G3)` → `(p50_s, p90_s)` when this machine has no matching gate yet.
/// From build/status/lanes-060/L.md (M2 under load; replaced by the release's quiet-machine receipt).
pub const PRIORS: [(&str, &str, bool, u64, u64); 4] = [
    ("macos", "hit", true, 600, 940),
    ("macos", "miss", true, 1210, 1430),
    ("linux", "hit", true, 900, 1200),
    ("linux", "miss", true, 1665, 2000),
];

/// One past gate, as the estimate reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Past {
    pub finished: String,
    pub mode: String,
    pub with_g3: bool,
    /// From its start to its end, less the time it waited for the build slot (`wait_ms`, GATEWAIT): the gate's own work.
    pub total_s: f64,
    pub spent_musd: u64,
    pub load1: Option<f64>,
    /// GATEWAIT: each stage's own time in order (G0: its export, build and checks), for what is left after a stage.
    pub stage_s: Vec<(String, f64)>,
}

/// The stages whose own times [`Past::stage_s`] reads, in order.
const TIMED: [&str; 4] = ["G0", "G1", "G2", "G3"];

/// The gates on record (promote and quick gates whose stages all passed), newest first.
pub fn history(env: &Env) -> Vec<Past> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir(env.home.join("vault/gate/jobs")) else { return v };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with("-g3") {
            continue;
        }
        let Some(r) = crate::fsx::read_nofollow(&e.path().join("result.json"), 1 << 20, false).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        if let Some(p) = past(&r) {
            v.push(p);
        }
    }
    v.sort_by(|a, b| b.finished.cmp(&a.finished));
    v
}

/// One record → [`Past`], when it is a promote or quick gate that passed every stage it ran.
pub fn past(r: &Value) -> Option<Past> {
    if !matches!(r["gate_kind"].as_str(), Some("promote" | "quick")) || r["verdict"] != "accept" {
        return None;
    }
    let st = r["stages"].as_object()?;
    if st.values().any(|s| s["pass"] == json!(false)) {
        return None;
    }
    let mode = match r["stages"]["G0"]["deps"]["mode"].as_str()? {
        "hit" => "hit",
        _ => "miss",
    };
    let t = |k: &str| crate::clock::parse_rfc3339(r[k].as_str()?);
    // REV-I I-N8: a wait of more than a day is not a wait (and an i64 cast of 2^63 or more would turn negative)
    let wait = r["wait_ms"].as_u64().unwrap_or(0).min(86_400_000) as i64;
    let total_s = (t("finished")? - t("started")? - wait).max(0) as f64 / 1000.0;
    let ms = |s: &Value, k: &str| s[k].as_u64().unwrap_or(0) as f64 / 1000.0;
    // G0's `build_ms` already counts the export (stages.rs: it is timed from before the export), so `export_ms` is not
    // added again (REV-I I-N1)
    let stage_s = TIMED.iter().filter_map(|k| st.get(*k).map(|s| (k.to_string(), ms(s, "build_ms") + ms(s, "wall_ms")))).collect();
    Some(Past {
        finished: r["finished"].as_str().unwrap_or("").to_string(),
        mode: mode.into(),
        with_g3: st.contains_key("G3"),
        total_s,
        spent_musd: r["spent_musd"].as_u64().unwrap_or(0),
        load1: r["load1_x100"].as_u64().map(|l| l as f64 / 100.0),
        stage_s,
    })
}

fn median(mut x: Vec<f64>) -> f64 {
    x.sort_by(|a, b| a.total_cmp(b));
    let n = x.len();
    if n % 2 == 1 { x[n / 2] } else { (x[n / 2 - 1] + x[n / 2]) / 2.0 }
}

/// `(p50, p90)` of `xs` (not empty): the median, and the slowest (1.5 × the median, at least the slowest, with fewer
/// than 3).
pub fn band(xs: &[f64]) -> (u64, u64) {
    let p50 = median(xs.to_vec());
    let max = xs.iter().copied().fold(0.0, f64::max);
    let p90 = if xs.len() >= 3 { max } else { (p50 * 1.5).max(max) };
    (p50.round() as u64, p90.round() as u64)
}

/// `macos` or `linux`: the priors' platform.
pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") { "macos" } else { "linux" }
}

/// The estimate for a gate of `sha` running `stages`, from `hist` (newest first) and the current load.
pub fn from_history(platform: &str, mode: &str, stages: &[&str], hist: &[Past], load1: Option<f64>) -> Value {
    let with_g3 = stages.contains(&"G3");
    let same: Vec<&Past> = hist.iter().filter(|p| p.mode == mode && p.with_g3 == with_g3).take(WINDOW).collect();
    let band = |xs: Vec<f64>| band(&xs);
    let (eta, cost, basis) = if same.is_empty() {
        let prior = PRIORS.iter().find(|p| p.0 == platform && p.1 == mode && p.2 == with_g3).map(|p| (p.3, p.4));
        (prior.map(|(a, b)| json!({"p50": a, "p90": b})).unwrap_or(Value::Null), Value::Null, format!("prior:{platform}"))
    } else {
        let (a, b) = band(same.iter().map(|p| p.total_s).collect());
        let (c, d) = band(same.iter().map(|p| p.spent_musd as f64).collect());
        (json!({"p50": a, "p90": b}), json!({"p50": c, "p90": d}), format!("history:{}", same.len()))
    };
    let loads: Vec<f64> = same.iter().filter_map(|p| p.load1).collect();
    let x100 = |l: f64| json!((l * 100.0).round() as u64);
    json!({"eta_s": eta, "cost_musd": cost, "deps": mode, "basis": basis, "load1_x100": load1.map(x100),
           "load1_history_x100": if loads.is_empty() { Value::Null } else { x100(median(loads)) }})
}

/// GATEWAIT: [`from_history`] for a gate that first waits `wait` (`(p50_s, p90_s, basis)` left of the background
/// dependency build that holds the build slot): `eta_s` then includes it, `wait_s` says how much of it is the wait
/// (null: no wait known), `wait_for` what it waits for and `wait_basis` where that part comes from (`history:N` of
/// that build's runs here, or `prior:<platform>`, a rough estimate), and `cpus` is this machine's logical cores (with
/// `load1_x100`, what the panel may say about load). An older TUI ignores these fields.
pub fn with_wait(mut e: Value, wait: Option<(u64, u64, String)>, cpus: Option<u32>) -> Value {
    e["cpus"] = json!(cpus);
    e["wait_s"] = Value::Null;
    if let Some((a, b, basis)) = wait {
        e["wait_s"] = json!({"p50": a, "p90": b});
        e["wait_for"] = json!("deps_prewarm");
        e["wait_basis"] = json!(basis);
        if let (Some(p50), Some(p90)) = (e["eta_s"]["p50"].as_u64(), e["eta_s"]["p90"].as_u64()) {
            e["eta_s"] = json!({"p50": p50 + a, "p90": p90 + b});
        }
    }
    e
}

/// The estimate for promoting `sha` with these stages, on this machine now. The deps mode is `hit` when
/// the cache holds the candidate's key (looked up, not verified), else `miss`. GATEWAIT: with the build slot held by
/// the background dependency build of the same key, `hit` (the gate waits for it, then clones it), and the time includes
/// what is left of that build ([`super::wait::left_of`]).
pub fn estimate(env: &Env, sha: &str, stages: &[&str]) -> Value {
    estimate_at(env, sha, stages, super::wait::holder(env).as_ref(), &history(env))
}

/// The candidate's dependency key (`deps_key` of `sha` with this toolchain), if it can be computed.
pub fn candidate_key(env: &Env, sha: &str) -> Option<String> {
    let (vv, host) = rustc_vv(env);
    deps_key(&env.git(), sha, &vv, &host).ok()
}

/// The dependency mode a gate of the candidate with `key` will find: `hit` when the background build that holds the
/// slot builds that very key (the gate waits for it, then clones it) or the cache holds it, else `miss`.
pub fn mode_for(key: Option<&str>, holder: Option<&super::wait::Holder>, cached: impl Fn(&str) -> bool) -> &'static str {
    let prewarm_same = matches!(holder.map(|h| &h.what), Some(super::wait::Use::Prewarm { key: k, .. }) if Some(k.as_str()) == key);
    match key {
        _ if prewarm_same => "hit",
        Some(k) if cached(k) => "hit",
        _ => "miss",
    }
}

/// GATEWAIT `same_key`: whether the background build of `prewarm_key` makes the candidate's dependencies (`cand`); None
/// when that is not known or does not matter: the candidate's key is unknown, or already cached (REV-I I2-N1: then its
/// checks build nothing after the wait, whatever the background build makes).
pub fn same_key(cand: Option<&str>, prewarm_key: &str, cached: impl Fn(&str) -> bool) -> Option<bool> {
    cand.filter(|k| !cached(k)).map(|k| k == prewarm_key)
}

/// [`estimate`] with the slot's holder given (None: no wait) and the gate history read once by the caller.
pub fn estimate_at(env: &Env, sha: &str, stages: &[&str], holder: Option<&super::wait::Holder>, hist: &[Past]) -> Value {
    let key = candidate_key(env, sha);
    let cache = DepsCache::new(&env.home);
    let mode = mode_for(key.as_deref(), holder, |k| cache.lookup(k).is_some());
    let platform = platform();
    let wait = holder.and_then(|h| super::wait::left_of(&env.home, platform, h, crate::clock::now_ms()));
    with_wait(from_history(platform, mode, stages, hist, crate::sys::load1()), wait, crate::sys::cpus())
}

/// GATEWAIT: what is left of a gate after `stage` passed, `(p50_s, p90_s)`, when it has done `worked_s` of its own work
/// (its wait for the slot not counted). From this machine's matching gates (the same deps mode and G3 or not): each
/// one's own time less its stages up to `stage`, and None when that leaves nothing (REV-I I-N1: 0–0 from history is
/// "nothing left", not an overrun); else the prior less `worked_s`, each end at least 0, both 0 meaning the gate runs
/// past the estimate. None when there is neither (no prior for these stages).
pub fn left_after(platform: &str, mode: &str, with_g3: bool, stage: &str, worked_s: u64, hist: &[Past]) -> Option<(u64, u64)> {
    let upto = TIMED.iter().position(|s| *s == stage)?;
    let xs: Vec<f64> = hist
        .iter()
        .filter(|p| p.mode == mode && p.with_g3 == with_g3)
        .filter_map(|p| {
            let done: Option<f64> = TIMED[..=upto].iter().filter(|s| with_g3 || **s != "G3").map(|s| p.stage_s.iter().find(|x| x.0 == *s).map(|x| x.1)).sum();
            done.map(|d| (p.total_s - d).max(0.0))
        })
        .take(WINDOW)
        .collect();
    if !xs.is_empty() {
        return Some(band(&xs)).filter(|b| b.1 > 0);
    }
    let prior = PRIORS.iter().find(|p| p.0 == platform && p.1 == mode && p.2 == with_g3)?;
    Some((prior.3.saturating_sub(worked_s), prior.4.saturating_sub(worked_s)))
}

/// [`left_after`] for the gate history `hist` (read once, before the gate's candidate code ran: REV-I I-N7) and the G0
/// record `g0` of the running gate (its deps mode).
pub fn left_now(g0: &Value, with_g3: bool, stage: &str, worked_s: u64, hist: &[Past]) -> Option<(u64, u64)> {
    let mode = if g0["deps"]["mode"] == "hit" { "hit" } else { "miss" };
    left_after(platform(), mode, with_g3, stage, worked_s, hist)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(finished: &str, mode: &str, total_s: f64, spent: u64) -> Past {
        Past { finished: finished.into(), mode: mode.into(), with_g3: true, total_s, spent_musd: spent, load1: Some(8.0), stage_s: vec![] }
    }

    #[test]
    fn history_band_or_prior() {
        let st = ["G0", "G1", "G2", "G3"];
        let e = from_history("macos", "hit", &st, &[], Some(3.0));
        assert_eq!((e["eta_s"]["p50"].as_u64(), e["basis"].as_str(), &e["cost_musd"]), (Some(600), Some("prior:macos"), &Value::Null));
        let h = vec![p("5", "hit", 400.0, 20_000), p("4", "miss", 1300.0, 30_000), p("3", "hit", 500.0, 22_000), p("2", "hit", 450.0, 21_000)];
        let e = from_history("macos", "hit", &st, &h, Some(3.0));
        assert_eq!((e["eta_s"]["p50"].as_u64(), e["eta_s"]["p90"].as_u64()), (Some(450), Some(500)), "{e}");
        assert_eq!((e["cost_musd"]["p50"].as_u64(), e["basis"].as_str(), e["load1_history_x100"].as_u64()), (Some(21_000), Some("history:3"), Some(800)));
        let e = from_history("macos", "miss", &st, &h, None);
        assert_eq!((e["eta_s"]["p50"].as_u64(), e["eta_s"]["p90"].as_u64(), e["basis"].as_str()), (Some(1300), Some(1950), Some("history:1")));
        // Only the newest WINDOW matching gates count.
        let many: Vec<Past> = (0..9).map(|i| p(&format!("{}", 9 - i), "hit", if i < 5 { 100.0 } else { 900.0 }, 1)).collect();
        assert_eq!(from_history("macos", "hit", &st, &many, None)["eta_s"]["p90"].as_u64(), Some(100));
    }

    /// Lane U: the owner channel drops a notice's whole data object when it is not ICJ (a float, for one), which
    /// would blank `gate_start` on the TUI. A real `gate_start` with an estimate from history and from a prior
    /// keeps its data through `owner_notice_view` and the ICJ check `owner_notice_data` applies.
    #[test]
    fn a_gate_start_with_its_estimate_is_icj() {
        let h = vec![p("3", "hit", 412.7, 20_500), p("2", "hit", 455.2, 21_100), p("1", "hit", 690.9, 23_000)];
        for e in [from_history("macos", "hit", &["G0", "G1", "G2", "G3"], &h, Some(9.87)), from_history("linux", "miss", &["G0", "G1"], &[], None)] {
            let d = json!({"gate_id": "j-000007", "gate_kind": "promote", "sha": "06be87a1234567890abc", "parent": "9aa7d39624ce", "scope": "t1",
                           "steps": ["G0", "G1", "G2", "G3", "live", "G4"], "estimate": e});
            let (_, _, owner) = crate::supervisor::owner_notice_view("gate_start", &d, &Value::Null);
            assert!(init_proto::icj::to_line(&owner).is_ok(), "the notice's data must survive the owner channel: {owner}");
            assert_eq!(owner["estimate"], d["estimate"], "{owner}");
        }
        let mut bad = from_history("macos", "hit", &["G0"], &h, None);
        bad["load1"] = json!(9.8);
        assert!(init_proto::icj::to_line(&bad).is_err(), "the check is real: a float is refused");
    }

    /// GATEWAIT (user session v0.6.0-new: "about 20–24 min" at the start, never changed, while the gate waited 31 min for
    /// the background dependency build): a known wait is part of `eta_s` and said apart in `wait_s`; with none, `wait_s`
    /// is null and `eta_s` is unchanged; `cpus` is always there.
    #[test]
    fn a_known_wait_is_in_the_estimate() {
        let e = from_history("macos", "hit", &["G0", "G1", "G2", "G3"], &[], Some(58.0));
        let w = with_wait(e.clone(), Some((420, 1520, "prior:macos".into())), Some(8));
        assert_eq!((&w["eta_s"], &w["wait_s"], &w["cpus"]), (&json!({"p50": 1020, "p90": 2460}), &json!({"p50": 420, "p90": 1520}), &json!(8)), "{w}");
        assert_eq!((w["wait_for"].as_str(), w["wait_basis"].as_str()), (Some("deps_prewarm"), Some("prior:macos")));
        let n = with_wait(e.clone(), None, None);
        assert_eq!((&n["eta_s"], &n["wait_s"], n.get("wait_for"), &n["cpus"]), (&e["eta_s"], &Value::Null, None, &Value::Null), "no cores known: null");
        assert!(init_proto::icj::to_line(&w).is_ok() && init_proto::icj::to_line(&n).is_ok(), "integers and null only");
    }

    /// GATEWAIT: what is left after a stage, from the matching gates' own stage times, else the prior less the work done
    /// so far; a gate's wait for the slot is not part of its history time.
    #[test]
    fn what_is_left_after_a_stage() {
        let st = |g0: f64, g1: f64, g2: f64, g3: f64| vec![("G0".to_string(), g0), ("G1".into(), g1), ("G2".into(), g2), ("G3".into(), g3)];
        let mut a = p("3", "hit", 700.0, 1);
        a.stage_s = st(300.0, 4.0, 25.0, 340.0);
        let mut b = p("2", "hit", 600.0, 1);
        b.stage_s = st(200.0, 4.0, 30.0, 330.0);
        let h = [a, b];
        assert_eq!(left_after("macos", "hit", true, "G0", 9_999, &h), Some((400, 600)), "700-300 and 600-200: median 400, 1.5×");
        assert_eq!(left_after("macos", "hit", true, "G2", 0, &h), Some((369, 553)), "371 and 366");
        assert_eq!(left_after("macos", "miss", true, "G0", 100, &h), Some((1110, 1330)), "no matching gate: the prior less the work done");
        assert_eq!(left_after("macos", "hit", true, "G0", 5_000, &[]), Some((0, 0)), "past the prior: both 0");
        assert_eq!(left_after("macos", "hit", false, "G1", 0, &[]), None, "no prior without G3");
        // REV-I I-N1: from history, nothing left is null, not the overrun's 0–0
        let mut c = p("1", "hit", 600.0, 1);
        c.stage_s = st(300.0, 4.0, 25.0, 271.0);
        assert_eq!(left_after("macos", "hit", true, "G3", 0, &[c]), None);
        // `build_ms` already counts the export: G0's time is `build_ms` + `wall_ms` (REV-I I-N1); the wait is not the gate's
        let r = json!({"gate_kind": "promote", "verdict": "accept", "started": "2026-11-10T12:44:36.000Z", "finished": "2026-11-10T13:30:36.000Z",
                       "wait_ms": 1_855_000, "stages": {"G0": {"pass": true, "export_ms": 2_000, "build_ms": 42_000, "wall_ms": 265_900, "deps": {"mode": "hit"}},
                       "G1": {"pass": true, "wall_ms": 3_900}}});
        let x = past(&r).unwrap();
        assert_eq!((x.total_s, x.stage_s[0].1, x.stage_s[1].1), (905.0, 307.9, 3.9), "46 min less the 30 min 55 s wait");
        // REV-I I-N8: an absurd `wait_ms` is clamped, never a negative wait
        let mut r2 = r.clone();
        r2["wait_ms"] = json!(u64::MAX);
        assert_eq!(past(&r2).unwrap().total_s, 0.0);
    }

    /// REV-I I-N9: the background build counts as the candidate's cache only when it builds the candidate's key.
    #[test]
    fn a_waited_for_build_counts_only_for_its_own_key() {
        use super::super::wait::{Holder, Use};
        let pw = |k: &str| Holder { what: Use::Prewarm { key: k.into(), first: true }, since_ms: 0 };
        let none = |_: &str| false;
        assert_eq!(mode_for(Some("k1"), Some(&pw("k1")), none), "hit");
        assert_eq!(mode_for(Some("k1"), Some(&pw("k2")), none), "miss", "another key: the gate builds its own");
        assert_eq!(mode_for(None, Some(&pw("k1")), none), "miss");
        assert_eq!(mode_for(Some("k1"), Some(&Holder { what: Use::Screen, since_ms: 0 }), none), "miss");
        assert_eq!(mode_for(Some("k1"), None, |k| k == "k1"), "hit");
        // REV-I I2-N1: `same_key` is null when the candidate's own key is already cached
        assert_eq!(same_key(Some("k1"), "k1", none), Some(true));
        assert_eq!(same_key(Some("k2"), "k1", none), Some(false));
        assert_eq!(same_key(Some("k2"), "k1", |k| k == "k2"), None, "cached: nothing to build after the wait");
        assert_eq!(same_key(None, "k1", none), None);
    }

    #[test]
    fn past_reads_passed_promote_and_quick_gates_only() {
        let r = |kind: &str, verdict: &str, mode: &str, g2: bool| {
            json!({"gate_kind": kind, "verdict": verdict, "started": "2026-11-03T10:00:00.000Z", "finished": "2026-11-03T10:10:30.500Z", "spent_musd": 12,
                   "load1_x100": 450, "stages": {"G0": {"pass": true, "deps": {"mode": mode}}, "G1": {"pass": true}, "G2": {"pass": g2}, "G3": {"pass": true}}})
        };
        let x = past(&r("promote", "accept", "stub", true)).unwrap();
        assert_eq!((x.mode.as_str(), x.total_s, x.with_g3, x.load1), ("miss", 630.5, true, Some(4.5)));
        assert_eq!(past(&r("quick", "accept", "hit", true)).unwrap().mode, "hit");
        assert!(past(&r("promote", "reject", "hit", false)).is_none());
        assert!(past(&r("g4", "accept", "hit", true)).is_none());
    }
}
