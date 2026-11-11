//! The gate track (docs/tui.md §3.10a, TUI-OBSERVE): every self-change shown as what it is. The
//! kernel's notices about a promote carry structured `data` on the owner channel (`gate_start`, one
//! `gate` per stage, `promoted`, `lkg`, `rolled_back`); this module folds them into one live block
//! per change, at most [`MAX_ROWS`] rows with a ticking time on the running step, and collapses the
//! block into one committed line once the change is kept, refused or rolled back.
//!
//! Colour carries the state (palette roles, §3.9a): `Rewrite` only while a step is in flight, `Pass`
//! for passed steps and a kept change, `Harm` for a refusal or a rollback. The kernel performs these
//! rollbacks, so nothing here is in the Root's colour; the Root's own restore is a Root notice.
//!
//! Only kernel-sourced data is read (the caller skips frames the Root stamped `src:"root"`). Times
//! come from the notices' `ts`, so a replay after a reconnect shows the true durations.

use super::{Line, Role, Style, sanitize};
use serde_json::Value;

/// Rows a live block may use, its header included (the block never pushes the input box off).
pub const MAX_ROWS: usize = 7;
/// Changes tracked at once; older ones are dropped (their notices are still in the session log).
const MAX_RUNS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepSt {
    Pending,
    Running,
    Pass,
    Fail,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// `G0`…`G4`, `handoff` (a new body binary) or `live` (a data-only move).
    pub name: String,
    pub st: StepSt,
    /// When it began (ms since the epoch): the end of the step before it.
    pub since_ms: Option<i64>,
    /// When it ended (the notice's `ts`).
    pub end_ms: Option<i64>,
    pub wall_ms: Option<u64>,
    pub cache_permille: Option<u64>,
    pub score: Option<i64>,
    /// A failure's reason, or why a running step runs again (`insufficient`: an escalated re-run).
    pub reason: Option<String>,
    /// v0.5.2, G0 only (the kernel's G0 notice): the export, dependency and body build before G0's
    /// tests (`build_ms`), the dependency part of it (`deps_ms`) and how the dependencies came
    /// (`deps_mode`: `hit` from the cache, `stub` built now, `cold` built with the body).
    pub build_ms: Option<u64>,
    pub deps_ms: Option<u64>,
    pub deps_mode: Option<String>,
}

/// v0.5.2 (user session v0.5.1-new: 17 min 46 s of G0's cold dependency build read as "waited", with
/// no estimate while it ran): the estimate shown under a running dependency build. v0.5.3 (lane F): the
/// measured range, as the kernel's `gate_deps` notice says it. The dependency build alone took 907 s,
/// 17 min 16 s and 21 min 13 s on an M2 at load 10–23 or beside a release job (docs/guide.md "Time":
/// MERGE-T2CACHE, user sessions v0.5.1-new and v0.5.2-new); v0.5.2's "usually 10–20 min" had no receipt.
/// v0.5.4 (the release review): it sits under `deps+G0`, whose timer counts both, so it says it is the dependencies' part.
/// v0.6.0 (the numbers audit): 15–21 min was v0.5.1–v0.5.2 with 2 compiler jobs; v0.6.0 builds with every core, and the
/// second new-user session's first build took 3 min 13 s (load 3.5–25). One range for both, called what it is.
pub const DEPS_ESTIMATE: &str = "the dependencies alone: about 3–21 min (first build; an estimate)";
/// v0.5.4 (user session v0.5.4 A: the range stayed on screen at 32 min): the estimate's upper bound, and what the
/// row says once the step has run longer.
pub const DEPS_UPPER_MS: i64 = 21 * 60_000;
/// v0.5.4 (round 8, user session v0.5.4 A): a pending G4 read as if a sealed test would check the change.
pub const G4_PENDING: &str = "scored only if INIT has sealed tasks (none on a fresh install)";
/// v0.5.4 (lane K, review 7): the merged step's timer runs from G0's start (the export, the dependencies, the body build and
/// G0's tests), while the range is the dependencies' alone; so the row names the time it passed, not "the estimate".
/// Round 2 (review SF2): "still building" first, and the row fits 80 columns (its 4-column indent included), so a cut
/// never takes the words that say nothing is stuck.
pub const DEPS_PAST: &str = "still building · past 21 min (dependencies alone: about 3–21 min)";
/// v0.5.4 (lane K): the restarted kernel ended the change's job (`gate_stopped`, reason `kernel_restart`).
pub const BY_RESTART: &str = "when the agent restarted";

impl Step {
    fn new(name: &str) -> Step {
        Step { name: name.into(), st: StepSt::Pending, since_ms: None, end_ms: None, wall_ms: None, cache_permille: None, score: None, reason: None,
            build_ms: None, deps_ms: None, deps_mode: None }
    }
    fn is_gate(&self) -> bool {
        self.name.starts_with('G')
    }
    /// A step that makes model requests (the boot and self-edit probes, G4's scoring): its spend is the
    /// checks' (v0.5.2: `incl. checks` on a turn only while one of these runs).
    fn spends(&self) -> bool {
        matches!(self.name.as_str(), "G2" | "G3" | "G4")
    }
    /// TUI-FIX (v0.5.1 user session: G0's live timer said 8 min 33 s, its row then 1 min 39 s, and
    /// about 8 minutes of the 17 min 47 s total were on no row): the time between the step before it
    /// (or the gate's start) and its end that is not in its own `wall_ms`: queued, waiting for a build
    /// slot, or kernel work outside the step. Shown from a second up, so the rows add up to the total.
    pub fn waited_ms(&self) -> Option<i64> {
        if !matches!(self.st, StepSt::Pass | StepSt::Fail) {
            return None;
        }
        let w = self.end_ms? - self.since_ms? - self.wall_ms? as i64;
        (w >= 1000).then_some(w)
    }
    /// TUI-FIX (v0.5.1): a G4 that "passed" without scoring anything (no tasks to score against, or
    /// not run on the free path) is not a score: why it did not run, or None for a real G4 result.
    pub fn unscored(&self) -> Option<&'static str> {
        if self.name != "G4" || self.st != StepSt::Pass {
            return None;
        }
        match self.reason.as_deref() {
            Some("no_instrument") => Some("no tasks to score against yet; kept on G0–G3"),
            Some("free") => Some("not run in free mode"),
            Some(_) => None,
            None if self.score.is_none() => Some("no score reported"),
            None => None,
        }
    }
    /// The step's own time: the kernel's `wall_ms`, else the span between the notices.
    fn took_ms(&self, now_ms: i64) -> Option<i64> {
        match self.st {
            StepSt::Running => self.since_ms.map(|s| (now_ms - s).max(0)),
            StepSt::Pending => None,
            _ => self.wall_ms.map(|w| w as i64).or_else(|| Some(self.end_ms? - self.since_ms?)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// It became LKG.
    Kept,
    /// A stage refused it before it went live: nothing changed.
    Refused { stage: String, reason: String },
    /// It went live, then was rolled back (a failed G4, an expiry, `initctl rollback`).
    RolledBack { stage: Option<String>, reason: String, to: String, to_lkg: bool },
    /// v0.5.4 (user session v0.5.4 A: the panel counted on after /panic and /resume): the Root stopped the agent
    /// (`by`: "by /panic", "by a halt"). A panic kills every instance the Root holds, the kernel that ran the checks and
    /// their builds included (root panic.rs `zone.kill_all`; tests/wp21.rs), and the restarted kernel marks the job
    /// `failed`, `kernel_restart` (kernel-serve jobs.rs `JobStore::open`) without a notice: the change never finishes.
    Stopped { by: &'static str },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub sha: String,
    pub gate_id: Option<String>,
    pub scope: Option<String>,
    /// The running version it was gated against.
    pub parent: Option<String>,
    pub steps: Vec<Step>,
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    /// It went live (`promoted`).
    pub live: bool,
    pub handoff_ms: Option<u64>,
    pub outcome: Option<Outcome>,
    /// v0.6.0 (U2): its `gate_start` was seen, so `start_ms` is the true start (a run seen from its middle is not timed).
    from_start: bool,
    /// v0.6.0 (U2): the Root ledger's gate-scope spend today when it started, if this TUI watched the start live, with
    /// the owner day it is of ([`Split`]).
    split_from: Option<Split>,
    /// v0.6.0 (U2b): the kernel's estimate in its `gate_start` (`data.estimate`), when well-formed.
    pub estimate: Option<Estimate>,
    /// GATEWAIT (user session v0.6.0-new: 31 min in G0's row "□ build + tests" while nothing of the change ran): what the
    /// checks wait for before G0, from the kernel's `gate_wait`, while it lasts and after.
    pub wait: Option<Wait>,
    /// GATEWAIT: the kernel's latest figure of what is left of the checks, as of when it was sent (its `gate_start`, the end
    /// of a wait, a passed stage's `eta_left_s`); the panel counts it down and says when it is passed.
    pub left: Option<Left>,
    /// GATEWAIT: the machine's 1-minute load × 100 and its cores, as the kernel last sent them, and when (REV-I I-S2: an
    /// old sample is not shown).
    pub load: Option<(u64, u64, i64)>,
    /// GATEWAIT (REV-I I-S1): the wait for the background dependency build that `gate_start`'s estimate carries
    /// (`wait_s`, `wait_basis`), also when the estimate has no time of its own (a change without G3).
    pub pre_wait: Option<((u64, u64), Option<Basis>)>,
}

/// GATEWAIT: what a change's checks wait for before G0 (the kernel's `gate_wait`).
#[derive(Clone, Debug, PartialEq)]
pub struct Wait {
    /// What held the build slot when this change began to wait (REV-I I-N5: the mutex has no order, so another holder may
    /// take it next; the words never say more than this).
    pub what: WaitFor,
    /// When that holder began (the kernel's `since`), if it said.
    pub since_ms: Option<i64>,
    /// When this change began to wait.
    pub from_ms: i64,
    /// The holder's own whole duration, `(p50_s, p90_s)`: the background dependency build's, from this machine's runs or a
    /// prior; None for another holder.
    pub eta_s: Option<(u64, u64)>,
    /// `eta_s`'s source: `history:N` builds here, or `prior:…` (a rough estimate).
    pub basis: Option<Basis>,
    /// Whether that build makes this change's own dependencies (the kernel's `same_key`; None: not said).
    pub same_key: Option<bool>,
    /// The wait is over: its `done`, or (REV-I I-N4) any stage notice or `gate_deps` of the change.
    pub ended: bool,
    /// How long it was, from its `done`.
    pub waited_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WaitFor {
    /// INIT's background dependency build (L5-3).
    Prewarm,
    /// Something else: fixed words for what, and its sha (hex only).
    Slot { holder: Option<&'static str>, sha: Option<String> },
}

/// GATEWAIT: the kernel's figure of what is left, `p50`–`p90` seconds as of `at_ms`; `raised`: it is more than the figure
/// on screen just before it (REV-I I-N2), and the panel says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Left {
    pub p50: u64,
    pub p90: u64,
    pub at_ms: i64,
    pub raised: bool,
}

/// A p50–p90 band of the kernel's: two numbers from 0 to 2^53, p50 ≤ p90.
fn parse_band(b: &Value) -> Option<(u64, u64)> {
    let n = |k: &str| b[k].as_f64().filter(|x| (0.0..=9_007_199_254_740_992.0).contains(x));
    let (p50, p90) = (n("p50")?, n("p90")?);
    (p50 <= p90).then_some((p50.round() as u64, p90.round() as u64))
}

/// The kernel's `load1_x100` and `cpus` in `v`, both present and within reason (REV-I I-N4: a load up to 100,000, up to
/// 65,536 cores; anything else is not shown, so no figure can overflow).
fn parse_load(v: &Value) -> Option<(u64, u64)> {
    Some((v["load1_x100"].as_u64().filter(|l| *l <= 10_000_000)?, v["cpus"].as_u64().filter(|c| (1..=65_536).contains(c))?))
}

/// `history:N` (N ≥ 1) or `prior:…`; anything else None.
fn parse_basis(v: &Value) -> Option<Basis> {
    v.as_str().and_then(|b| match b.strip_prefix("history:") {
        Some(n) => n.parse::<u32>().ok().filter(|n| *n >= 1).map(Basis::History),
        None => b.starts_with("prior:").then_some(Basis::Prior),
    })
}

/// A sha shown only when it is hex, 12 characters.
fn hex12(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())).map(sha12)
}

impl Wait {
    fn parse(d: &Value, from_ms: i64) -> Wait {
        let what = match d["for"].as_str() {
            Some("deps_prewarm") => WaitFor::Prewarm,
            _ => WaitFor::Slot {
                holder: match d["holder"].as_str() {
                    Some("quick") => Some("a quick check of"),
                    Some("promote") => Some("the checks of self-change"),
                    Some("a3") => Some("the self-edit probe of live change"),
                    Some("screen") => Some("the screening of an improvement proposal"),
                    _ => None,
                },
                sha: hex12(&d["holder_sha"]),
            },
        };
        let prewarm = what == WaitFor::Prewarm;
        Wait {
            eta_s: parse_band(&d["eta_s"]).filter(|_| prewarm),
            basis: parse_basis(&d["basis"]).filter(|_| prewarm),
            same_key: d["same_key"].as_bool().filter(|_| prewarm),
            what,
            since_ms: d["since"].as_str().and_then(crate::time::parse_rfc3339),
            from_ms,
            ended: false,
            waited_ms: None,
        }
    }
    /// The sentence under the rows while it waits: what had the slot when this change began to wait (REV-I I-N5), and for
    /// the background build when it started and what it is for, in words true after a restart, a deleted cache or a new
    /// toolchain too (REV-I I-B2).
    fn words(&self, now_ms: i64) -> String {
        let ago = self.since_ms.map(|s| crate::time::ago(s, now_ms));
        match &self.what {
            WaitFor::Prewarm => {
                let after = match self.same_key {
                    Some(false) => "this change's dependencies differ, so its checks build them next",
                    _ => "once it is done, changes with the same dependencies skip it",
                };
                match ago {
                    Some(a) => format!("waiting for its turn to build: INIT's dependency build was running when this change began to wait (that build started {a}; {after})"),
                    None => format!("waiting for its turn to build: INIT's dependency build was running when this change began to wait ({after})"),
                }
            }
            WaitFor::Slot { holder: Some(h), sha } => {
                let verb = if h.starts_with("the checks") { "were" } else { "was" };
                format!("waiting for its turn to build: {h}{} {verb} running when this change began to wait", sha.as_ref().map(|s| format!(" {s}")).unwrap_or_default())
            }
            WaitFor::Slot { holder: None, .. } => "waiting for its turn to build (another check was running when this change began to wait)".into(),
        }
    }
}

/// `(p50, p90)` seconds left of `l` at `now_ms`, each at least 0.
fn left_at(l: &Left, now_ms: i64) -> (u64, u64) {
    let el = ((now_ms - l.at_ms).max(0) / 1000) as u64;
    (l.p50.saturating_sub(el), l.p90.saturating_sub(el))
}

/// To the nearest minute from a minute up, as the announcement rounds.
fn mins(s: u64) -> String {
    crate::time::span(if s >= 60 { (s + 30) / 60 * 60 } else { s })
}

/// How old a load sample may be to be shown (REV-I I-S2).
const LOAD_FRESH_MS: i64 = 120_000;

/// GATEWAIT: what the machine's load says, only when the kernel sent it less than two minutes ago and, rounded, it is
/// above the cores: `the machine is busy (load 58 on 8 cores)`. Nothing is said about why the checks are slow.
fn busy(load: Option<(u64, u64, i64)>, now_ms: i64) -> Option<String> {
    let (l, c, at) = load?;
    let rounded = (l + 50) / 100;
    let cores = if c == 1 { "core" } else { "cores" };
    (rounded > c && now_ms - at <= LOAD_FRESH_MS).then(|| format!("the machine is busy (load {rounded} on {c} {cores})"))
}

/// Where the background build's time comes from, in plain words (REV-I I-N10: a prior is called what it is).
fn build_source(basis: Option<Basis>) -> &'static str {
    match basis {
        Some(Basis::History(_)) => "from this machine's earlier runs of that build",
        _ => "a rough estimate until this machine has timed that build",
    }
}

/// v0.6.0 (U2b): the kernel's estimate of a change's checks, sent in its `gate_start` as `data.estimate` (lane L's
/// contract, build/status/lanes-060/L.md §6): p50–p90 bands of the time and of the spend, and what they come from. The
/// announcement shows it in place of the TUI's own history ([`Last`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Estimate {
    /// `eta_s`: seconds, p50 ≤ p90.
    pub eta_s: (u64, u64),
    /// `cost_musd`: µUSD, p50 ≤ p90; None when the kernel sent no cost.
    pub cost_musd: Option<(u64, u64)>,
    /// `basis`: `history:N` (N ≥ 1) or `prior:…`; anything else None (the line then names no source).
    pub basis: Option<Basis>,
    /// `deps`: `hit` is Some(true), `miss` Some(false), anything else None.
    pub deps: Option<bool>,
    /// GATEWAIT: `wait_s` with `wait_for: deps_prewarm`: how much of `eta_s` is the wait for INIT's background dependency
    /// build, still running at the start. None from an older kernel.
    pub wait_s: Option<(u64, u64)>,
    /// GATEWAIT: where `wait_s` comes from (`wait_basis`).
    pub wait_basis: Option<Basis>,
    /// GATEWAIT: `load1_x100` and `cpus`, when both were sent.
    pub load: Option<(u64, u64)>,
}

/// v0.6.0 (U2b): what the kernel's estimate is made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// `history:N`: N earlier checks on this machine.
    History(u32),
    /// `prior:<platform>`: the release's figures, before anything was timed here.
    Prior,
}

impl Estimate {
    /// None when `v` is absent or malformed: each band two numbers from 0 to 2^53, p50 ≤ p90, and a time band above
    /// zero; a `cost_musd` that is present must be such a band too. Malformed, the announcement falls back to the TUI's
    /// own history. No string of it is shown: `basis` and `deps` are only compared with fixed words.
    pub fn parse(v: &Value) -> Option<Estimate> {
        let band = parse_band;
        let eta_s = band(&v["eta_s"]).filter(|b| b.1 > 0)?;
        let cost_musd = match &v["cost_musd"] {
            Value::Null => None,
            c => Some(band(c)?),
        };
        let basis = parse_basis(&v["basis"]);
        let deps = match v["deps"].as_str() {
            Some("hit") => Some(true),
            Some("miss") => Some(false),
            _ => None,
        };
        let wait_s = band(&v["wait_s"]).filter(|w| v["wait_for"] == "deps_prewarm" && w.0 <= eta_s.0 && w.1 <= eta_s.1);
        Some(Estimate { eta_s, cost_musd, basis, deps, wait_s, wait_basis: parse_basis(&v["wait_basis"]), load: parse_load(v) })
    }

    /// `about 6–9 min (the kernel's estimate from 4 earlier checks here; dependencies cached); $0.036 last time here`. The
    /// numbers audit (v0.6.0): the kernel's `cost_musd` is its own window-priced measurement (gate.md §3.13), about half of
    /// what the Root bills for the same checks, so it is never shown; the spend is the Root ledger's figure for the last
    /// change of this scope kept here (`ledger_musd`, as [`Last`] keeps it), when there is one.
    fn words(&self, ledger_musd: Option<i64>) -> String {
        // to the nearest minute from a minute up (`time::span` alone would cut 520 s to 8 min)
        let t = |s: u64| crate::time::span(if s >= 60 { (s + 30) / 60 * 60 } else { s });
        let mut w = format!("about {}", band(t(self.eta_s.0), t(self.eta_s.1)));
        // GATEWAIT: the part of it that is the wait for the background dependency build (REV-I I-B1: then the deps clause
        // is not said, and the wait's own source is named apart from the checks')
        match self.wait_s {
            Some((0, 0)) => w.push_str(" in all, that build already taking longer than estimated"),
            Some((0, hi)) => w.push_str(&format!(" in all, of which up to {} is the wait for that build", t(hi))),
            Some((lo, hi)) => w.push_str(&format!(" in all, of which about {} is the wait for that build", band(t(lo), t(hi)))),
            None => {}
        }
        w.push_str(" (the kernel's estimate");
        if self.wait_s.is_some() {
            w.push_str(" of the checks");
        }
        match self.basis {
            // the numbers audit: the priors are runs of the v0.5.6 bundle on a loaded M2 (build/status/lanes-060/L.md)
            Some(Basis::Prior) => w.push_str(" from times measured on v0.5.6 on a busy M2, before any check ran here"),
            Some(Basis::History(1)) => w.push_str(" from 1 earlier check here"),
            Some(Basis::History(n)) => w.push_str(&format!(" from {n} earlier checks here")),
            None => {}
        }
        match (self.wait_s, self.deps) {
            (Some(_), _) => w.push_str(&format!("; the wait: {}", build_source(self.wait_basis))),
            (None, Some(true)) => w.push_str("; dependencies cached"),
            (None, Some(false)) => w.push_str("; dependencies not cached yet"),
            (None, None) => {}
        }
        w.push(')');
        if let Some(m) = ledger_musd {
            w.push_str(&format!("; {} last time here", super::usd(m)));
        }
        w
    }
}

/// v0.6.0 (U2b): a p50–p90 band, its unit once where both ends share it: `6–9 min`, `40–55 s`, `$0.021–$0.038`,
/// `1 h 5 min–1 h 30 min`; one value when both read the same.
fn band(lo: String, hi: String) -> String {
    if lo == hi {
        return lo;
    }
    for unit in [" min", " s"] {
        if let (Some(a), Some(b)) = (lo.strip_suffix(unit), hi.strip_suffix(unit))
            && !a.contains(' ')
            && !b.contains(' ')
        {
            return format!("{a}–{b}{unit}");
        }
    }
    format!("{lo}–{hi}")
}

/// v0.6.0 (U2; user sessions v0.5.5-new and v0.5.6-new, finding 1: a 24-minute T1 gate that spent 76 % of the session's
/// money, announced nowhere): the last kept self-change of one scope, as this TUI saw it, for the next one's announcement.
#[derive(Clone, Debug, PartialEq)]
pub struct Last {
    pub scope: String,
    /// From its `gate_start` to its `lkg`: the `✓ kept` line's time.
    pub took_ms: i64,
    /// The Root ledger's gate-scope spend while it ran (`money.day_spent_by_scope_musd.gate`, /usage's self-changes); None
    /// when this TUI did not watch it from its start (a replay), or the Root does not split spend.
    pub musd: Option<i64>,
}

/// v0.6.0 (U2): the announcement's fallback when no change of the scope was kept here yet: the measured range already on
/// screen (`DEPS_ESTIMATE`, docs/guide.md "Time"), which a first change on a fresh install pays once.
pub const NO_HISTORY: &str =
    "no earlier one timed here; if the dependencies are not cached yet, they alone take about 3–21 min (first build)";
/// v0.6.0 (U2): the checks' money. The charter's dollar values are references, never caps (root/egress.md: `money.enforced`
/// is false), and the kernel's per-gate budget applies only under an enforcing Root, so no figure bounds the spend.
/// GATEWAIT (REV-I I-B1): the announcement of a change whose checks wait for the background dependency build.
pub const AFTER_BUILD: &str = "◇ this self-change's checks start after INIT's dependency build, which runs now:";
pub const METERED: &str = "Their model requests are metered, not capped; /usage shows the spend.";
pub const NO_SPEND: &str = "They make no model requests.";

fn sha12(s: &str) -> String {
    s.chars().take(12).collect()
}

fn reason_of(v: &Value) -> Option<String> {
    let r = v.as_str()?;
    Some(r.strip_prefix("gate.").and_then(|x| x.split_once('.').map(|(_, b)| b)).unwrap_or(r).to_string())
}

impl Run {
    /// GATEWAIT: the kernel's new figure of what is left, as of `ts`; `raised` when its top is more than a minute above
    /// what the panel showed at that moment (REV-I I-N2).
    fn set_left(&mut self, p50: u64, p90: u64, ts: i64) {
        let shown = self.left.as_ref().map(|l| left_at(l, ts).1);
        self.left = Some(Left { p50, p90, at_ms: ts, raised: shown.is_some_and(|hi| p90 > hi + 60) });
    }
    fn new(sha: &str, start_ms: i64) -> Run {
        Run { sha: sha.into(), gate_id: None, scope: None, parent: None, steps: Vec::new(), start_ms, end_ms: None, live: false, handoff_ms: None, outcome: None,
            from_start: false, split_from: None, estimate: None, wait: None, left: None, load: None, pre_wait: None }
    }
    fn step_mut(&mut self, name: &str) -> &mut Step {
        if let Some(i) = self.steps.iter().position(|s| s.name == name) {
            return &mut self.steps[i];
        }
        // a step the plan did not name (a run seen from its middle): in G order, before hand-off
        let at = self.steps.iter().position(|s| !s.is_gate() || s.name.as_str() > name).unwrap_or(self.steps.len());
        self.steps.insert(at, Step::new(name));
        &mut self.steps[at]
    }
    /// The step after `name` starts at `ts`, if it is still pending.
    fn start_next(&mut self, name: &str, ts: i64) {
        if let Some(i) = self.steps.iter().position(|s| s.name == name)
            && let Some(n) = self.steps.get_mut(i + 1)
            && n.st == StepSt::Pending
        {
            n.st = StepSt::Running;
            n.since_ms = Some(ts);
        }
    }
    /// v0.5.2: the dependency build as a step of its own, before G0: it takes over G0's start (the
    /// build runs in G0's slot), and G0 waits for it.
    fn deps_step(&mut self, ts: i64) -> usize {
        if let Some(i) = self.steps.iter().position(|s| s.name == "deps") {
            return i;
        }
        let at = self.steps.iter().position(|s| s.name == "G0").unwrap_or(0);
        let mut d = Step::new("deps");
        d.st = StepSt::Running;
        d.since_ms = Some(ts);
        if let Some(g0) = self.steps.get_mut(at).filter(|s| s.name == "G0" && s.st == StepSt::Running) {
            d.since_ms = g0.since_ms.or(Some(ts));
            g0.st = StepSt::Pending;
            g0.since_ms = None;
        }
        self.steps.insert(at, d);
        at
    }

    /// v0.5.2: G0 ended (its notice at `ts`). The kernel's G0 time is its tests and clippy only; the
    /// export and builds before them (`build_ms`) are G0's too, and a dependency build within them
    /// (`deps_ms`, built now: `stub`) is the `deps` step. So the rows add up to the job's G0 time. An
    /// older kernel sends neither: G0 stays as it was (the rest shows as `waited`).
    fn split_g0(&mut self, ts: i64) {
        let Some(gi) = self.steps.iter().position(|s| s.name == "G0") else { return };
        let g = self.steps[gi].clone();
        let (Some(build), Some(tests)) = (g.build_ms, g.wall_ms) else {
            // v0.5.4 (the release review): a G0 that failed at the body build sends no build_ms, only deps_ms; a
            // dependency build it finished (`stub`) ends with its own time instead of being left "·"
            if let (Some(deps), Some("stub")) = (g.deps_ms, g.deps_mode.as_deref())
                && let Some(d) = self.steps.iter_mut().find(|s| s.name == "deps" && s.st == StepSt::Running)
            {
                let end = d.since_ms.map_or(ts, |s| (s + deps as i64).min(ts));
                (d.st, d.wall_ms, d.end_ms, d.deps_mode) = (StepSt::Pass, Some(deps), Some(end), g.deps_mode.clone());
                self.steps[gi].since_ms = Some(end);
            }
            return;
        };
        let deps = g.deps_ms.unwrap_or(0).min(build);
        let built_now = self.steps.iter().any(|s| s.name == "deps") || (matches!(g.deps_mode.as_deref(), Some("stub" | "cold")) && deps >= 1000);
        if !built_now {
            self.steps[gi].wall_ms = Some(build + tests);
            return;
        }
        let since = g.since_ms;
        let di = self.deps_step(ts);
        let gi = di + 1;
        let own = (build - deps + tests) as i64;
        let d = &mut self.steps[di];
        let start = d.since_ms.or(since).unwrap_or(ts);
        let end = (ts - own).max(start);
        d.st = StepSt::Pass;
        d.wall_ms = Some(deps);
        d.end_ms = Some(end);
        d.deps_mode = g.deps_mode.clone();
        let g0 = &mut self.steps[gi];
        g0.since_ms = Some(end);
        g0.wall_ms = Some(own as u64);
    }

    fn finish(&mut self, o: Outcome, ts: i64) {
        // a step still running when the change ends: kept means it passed (LKG follows the last
        // gate); otherwise it never finished
        let st = if o == Outcome::Kept { StepSt::Pass } else { StepSt::Pending };
        for s in self.steps.iter_mut().filter(|s| s.st == StepSt::Running) {
            s.st = st;
            s.end_ms.get_or_insert(ts);
        }
        self.outcome = Some(o);
        self.end_ms = Some(ts);
    }
    /// `passed/planned` gates (`4/4`); a G4 that scored nothing counts as neither.
    pub fn gate_count(&self) -> (usize, usize) {
        let g: Vec<&Step> = self.steps.iter().filter(|s| s.is_gate() && s.unscored().is_none()).collect();
        (g.iter().filter(|s| s.st == StepSt::Pass).count(), g.len())
    }
    fn failed(&self) -> Option<&Step> {
        self.steps.iter().find(|s| s.st == StepSt::Fail)
    }
}

/// The changes in flight, oldest first. The newest one without an outcome is drawn.
#[derive(Debug, Default)]
pub struct Track {
    pub runs: Vec<Run>,
    /// The shas of the changes that ended, newest last (at most [`MAX_RUNS`]): a `gate_stopped` for one of them is taken
    /// without a second line (a panic ended it here, then the restarted kernel says so too).
    ended: Vec<String>,
    /// v0.6.0 (U2): the last kept change of each scope ([`Last`]).
    pub last: Vec<Last>,
    /// v0.6.0 (U2): the notices being folded now are a replay (the app sets it with the transcript's): no spend is measured.
    pub replaying: bool,
    /// v0.6.0 (U2): the Root ledger's gate-scope spend today in its last answer ([`Track::on_ledger`]).
    split: Option<Split>,
    /// v0.6.0 (U2): kept changes whose spend the next ledger answer closes: (scope, split at their start).
    closing: Vec<(String, Split)>,
}

/// The Root ledger's gate-scope spend today and the owner day it is of (`egress.stats`'s `money.day_starts_at`; None from
/// a Root that does not send it).
pub type Split = (i64, Option<String>);

impl Track {
    fn run_mut(&mut self, sha: &str) -> Option<&mut Run> {
        self.runs.iter_mut().rev().find(|r| r.sha == sha)
    }

    fn take_done(&mut self) -> Vec<Run> {
        let (done, keep): (Vec<Run>, Vec<Run>) = std::mem::take(&mut self.runs).into_iter().partition(|r| r.outcome.is_some());
        self.runs = keep;
        self.ended.extend(done.iter().map(|r| r.sha.clone()));
        let over = self.ended.len().saturating_sub(MAX_RUNS);
        self.ended.drain(..over);
        // v0.6.0 (U2): a change kept here, timed from its start, is the next one's estimate; its spend is closed by the next
        // ledger answer (the app asks for one after every notice the track takes)
        for r in done.iter().filter(|r| r.outcome == Some(Outcome::Kept) && r.from_start) {
            let (Some(scope), Some(end)) = (r.scope.clone(), r.end_ms) else { continue };
            self.last.retain(|l| l.scope != scope);
            self.closing.retain(|c| c.0 != scope);
            if let Some(from) = r.split_from.clone() {
                self.closing.push((scope.clone(), from));
            }
            self.last.push(Last { scope, took_ms: end - r.start_ms, musd: None });
        }
        done
    }

    /// v0.6.0 (U2): an `egress.stats` answer: `split` is the Root ledger's gate-scope spend today
    /// ([`crate::model::Info::gate_day_musd`]). It closes the spend of the changes kept since the last answer.
    pub fn on_ledger(&mut self, split: Option<Split>) {
        if let Some((now, day)) = &split {
            for (scope, (from, from_day)) in std::mem::take(&mut self.closing) {
                // a new owner day between its start and now resets the split: that spend is not known. The §4.3 review
                // (S4): the day is compared too (`money.day_starts_at`), since a reset followed by more spend than the
                // split held at the start passes `now >= from` and under-counts
                let musd = (*now >= from && *day == from_day).then_some(now - from);
                if let Some(l) = self.last.iter_mut().find(|l| l.scope == scope) {
                    l.musd = musd;
                }
            }
        }
        self.split = split;
    }

    /// v0.6.0 (U2): the line a self-change's checks start with (its `gate_start`): roughly how long they take and what they
    /// spend, from the last change of the same scope kept here (an estimate), else the documented range. None for a change
    /// with no check to run (the free path's `t0`). U2b: the kernel's own estimate (lane L), when its `gate_start` has a
    /// well-formed one, comes first.
    pub fn announcement(&self, sha: &str) -> Option<String> {
        let r = self.runs.iter().rev().find(|r| r.sha == sha)?;
        if !r.steps.iter().any(Step::is_gate) {
            return None;
        }
        let spends = r.steps.iter().any(Step::spends);
        let money = if spends { METERED } else { NO_SPEND };
        // GATEWAIT (REV-I I-B1): while INIT's background dependency build has the slot, the checks do not run now: the line
        // says they start after it, and (I-S1) gives that build's time even when the checks have no estimate of their own
        let last = self.last.iter().find(|l| r.scope.as_ref() == Some(&l.scope));
        if let Some(e) = &r.estimate {
            let now = if e.wait_s.is_some() { AFTER_BUILD } else { "◇ this self-change runs its checks now:" };
            return Some(format!("{now} {}. {money}", e.words(last.and_then(|l| l.musd).filter(|_| spends))));
        }
        if let Some(((lo, hi), basis)) = r.pre_wait {
            let t = match (lo, hi) {
                (_, 0) => "that build is already taking longer than estimated".to_string(),
                (0, hi) => format!("up to {} for that build", mins(hi)),
                (lo, hi) => format!("about {} for that build", band(mins(lo), mins(hi))),
            };
            return Some(format!("{AFTER_BUILD} {t} ({}), then the checks. {money}", build_source(basis)));
        }
        let what = match last {
            Some(l) => {
                let spent = l.musd.filter(|_| spends).map(|m| format!(" and {}", super::usd(m))).unwrap_or_default();
                format!("about {}{spent} last time here", crate::time::span((l.took_ms.max(0) / 1000) as u64))
            }
            None => NO_HISTORY.to_string(),
        };
        Some(format!("◇ this self-change runs its checks now: {what} (an estimate). {money}"))
    }

    /// Folds one notice's `data` (sent at `ts_ms`). `None`: not a gate-track notice, so the caller
    /// shows it as a plain notice. `Some(done)`: taken; `done` are the changes that just ended, to
    /// commit as one line each.
    pub fn on_notice(&mut self, d: &Value, ts_ms: i64) -> Option<Vec<Run>> {
        let kind = d["kind"].as_str()?;
        let sha = d["sha"].as_str().unwrap_or("");
        match kind {
            "gate_start" if !sha.is_empty() => {
                let mut r = Run::new(sha, ts_ms);
                (r.from_start, r.split_from) = (true, if self.replaying { None } else { self.split.clone() });
                r.gate_id = d["gate_id"].as_str().map(str::to_string);
                r.scope = d["scope"].as_str().map(str::to_string);
                r.parent = d["parent"].as_str().map(str::to_string);
                r.steps = d["steps"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(Step::new).collect()).unwrap_or_default();
                r.estimate = Estimate::parse(&d["estimate"]);
                r.left = r.estimate.as_ref().map(|e| Left { p50: e.eta_s.0, p90: e.eta_s.1, at_ms: ts_ms, raised: false });
                r.load = parse_load(&d["estimate"]).map(|(l, c)| (l, c, ts_ms));
                let e = &d["estimate"];
                r.pre_wait = parse_band(&e["wait_s"]).filter(|_| e["wait_for"] == "deps_prewarm").map(|w| (w, parse_basis(&e["wait_basis"])));
                if let Some(s) = r.steps.first_mut() {
                    s.st = StepSt::Running;
                    s.since_ms = Some(ts_ms);
                }
                self.runs.retain(|x| x.sha != sha);
                self.runs.push(r);
                if self.runs.len() > MAX_RUNS {
                    self.runs.remove(0);
                }
            }
            "gate" if !sha.is_empty() => {
                // a `gate --quick` check is not a self-change
                if d["gate_kind"].as_str().is_some_and(|k| k != "promote" && k != "g4") {
                    return None;
                }
                let stage = d["stage"].as_str()?.to_string();
                if self.run_mut(sha).is_none() {
                    self.runs.push(Run::new(sha, ts_ms));
                }
                let r = self.run_mut(sha).expect("just made");
                let prev_end = r.steps.iter().filter_map(|s| s.end_ms).max().unwrap_or(r.start_ms);
                let live = r.live;
                let s = r.step_mut(&stage);
                s.since_ms.get_or_insert(prev_end);
                s.wall_ms = d["wall_ms"].as_u64();
                // the notice's `spent_musd` is the kernel's figure, at its own prices: not shown (one price per
                // request, the Root's: root/egress.md §3.4); /usage has the checks' cost from the ledger
                s.cache_permille = d["cache_permille"].as_u64();
                s.score = d["score"].as_i64();
                s.reason = reason_of(&d["reason"]);
                s.build_ms = d["build_ms"].as_u64();
                s.deps_ms = d["deps_ms"].as_u64();
                s.deps_mode = d["deps_mode"].as_str().map(str::to_string);
                // GATEWAIT: the kernel's new figure of what is left after this stage, and the load (an older kernel sends none);
                // a stage's notice also ends a wait whose `done` never came (REV-I I-N4)
                if let Some((p50, p90)) = parse_band(&d["eta_left_s"]) {
                    r.set_left(p50, p90, ts_ms);
                }
                if let Some((l, c)) = parse_load(d) {
                    r.load = Some((l, c, ts_ms));
                }
                if let Some(w) = r.wait.as_mut() {
                    w.ended = true;
                }
                if stage == "G0" && d["pass"].is_boolean() {
                    r.split_g0(ts_ms);
                }
                let s = r.step_mut(&stage);
                match d["pass"].as_bool() {
                    Some(true) => {
                        s.st = StepSt::Pass;
                        s.end_ms = Some(ts_ms);
                        r.start_next(&stage, ts_ms);
                    }
                    Some(false) => {
                        s.st = StepSt::Fail;
                        s.end_ms = Some(ts_ms);
                        if !live {
                            let reason = s.reason.clone().unwrap_or_else(|| "failed".into());
                            r.finish(Outcome::Refused { stage, reason }, ts_ms);
                        }
                        // after going live, the kernel rolls back at the next idle point: `rolled_back` ends it
                    }
                    // inconclusive: a re-run follows; the step keeps running, with the reason shown
                    None => s.st = StepSt::Running,
                }
            }
            // GATEWAIT: the checks wait for the build slot before G0 (`state: waiting`), or the wait ended (`done`, with the
            // kernel's new estimate of the rest). While it waits, G0 has not started: its cell is `·`, its row says so.
            "gate_wait" if self.run_mut(sha).is_some() => {
                let r = self.run_mut(sha).expect("checked");
                if let Some((l, c)) = parse_load(d) {
                    r.load = Some((l, c, ts_ms));
                }
                let g0 = r.steps.iter().position(|s| s.name == "G0");
                if d["state"] == "done" {
                    let w = r.wait.get_or_insert_with(|| Wait::parse(d, ts_ms));
                    // REV-I I2-N4: a wait over a day is not believed (no overflow below)
                    w.waited_ms = Some(d["waited_ms"].as_u64().unwrap_or_else(|| (ts_ms - w.from_ms).max(0) as u64)).filter(|m| *m <= 86_400_000);
                    w.ended = true;
                    // G0 starts now, whether or not its `waiting` came (REV-I I-N4: else the wait counts twice)
                    if let Some(s) = g0.map(|i| &mut r.steps[i]).filter(|s| matches!(s.st, StepSt::Pending | StepSt::Running) && s.end_ms.is_none()) {
                        (s.st, s.since_ms) = (StepSt::Running, Some(ts_ms));
                    }
                    if let Some(e) = Estimate::parse(&d["estimate"]) {
                        r.set_left(e.eta_s.0, e.eta_s.1, ts_ms);
                    }
                } else if r.wait.as_ref().is_none_or(|w| w.ended) {
                    // the change has waited since its checks began (the kernel queues them for the slot at once)
                    r.wait = Some(Wait::parse(d, if r.from_start { r.start_ms.min(ts_ms) } else { ts_ms }));
                    if let Some(s) = g0.map(|i| &mut r.steps[i]).filter(|s| s.st == StepSt::Running) {
                        (s.st, s.since_ms) = (StepSt::Pending, None);
                    }
                }
            }
            // v0.5.2: G0 starts building the dependencies (a cache miss): its own step, with an estimate
            "gate_deps" if self.run_mut(sha).is_some() => {
                let r = self.run_mut(sha).expect("checked");
                if let Some(w) = r.wait.as_mut() {
                    w.ended = true;
                }
                r.deps_step(ts_ms);
            }
            "promoted" if self.run_mut(sha).is_some() => {
                let r = self.run_mut(sha).expect("checked");
                r.live = true;
                r.handoff_ms = d["handoff_ms"].as_u64();
                let name = if d["handoff"] == true { "handoff" } else { "live" };
                if r.steps.iter().any(|s| s.name == name) {
                    let s = r.step_mut(name);
                    s.st = StepSt::Pass;
                    s.end_ms = Some(ts_ms);
                    s.wall_ms = d["handoff_ms"].as_u64();
                    r.start_next(name, ts_ms);
                }
            }
            // v0.5.4 (lane K, user session v0.5.4 A): the kernel's cold start marked the change's job `failed`,
            // `kernel_restart` (kernel-serve `JobStore::open`; a kernel swap's job it reattached sends none). Live, or in
            // the replay of a later attach: the change ends as stopped. One that already ended here (a panic, a halt, a
            // stop) is not ended twice; one this TUI never saw start is a plain notice.
            "gate_stopped" => {
                if d["gate_kind"].as_str().is_some_and(|k| k != "promote" && k != "g4") {
                    return None;
                }
                let gid = d["gate_id"].as_str().filter(|g| !g.is_empty());
                let open = self.runs.iter_mut().rev()
                    .find(|r| r.outcome.is_none() && ((!sha.is_empty() && r.sha == sha) || (gid.is_some() && r.gate_id.as_deref() == gid)));
                match open {
                    // round 2 (review SF1): the restart finished the change's handoff, so it runs (`live`)
                    Some(r) => {
                        r.live |= d["live"] == true;
                        r.finish(Outcome::Stopped { by: BY_RESTART }, ts_ms);
                    }
                    None if !sha.is_empty() && self.ended.iter().any(|e| e == sha) => {}
                    None => return None,
                }
            }
            "provisional" if self.run_mut(sha).is_some() => {}
            "lkg" if self.run_mut(sha).is_some() => {
                let r = self.run_mut(sha).expect("checked");
                r.finish(Outcome::Kept, ts_ms);
            }
            "rolled_back" => {
                let from = d["from_sha"].as_str().unwrap_or("");
                if self.run_mut(from).is_none() {
                    self.runs.push(Run::new(from, ts_ms));
                }
                let r = self.run_mut(from).expect("just made");
                let stage = r.failed().map(|s| s.name.clone());
                let reason = reason_of(&d["reason"]).or_else(|| r.failed().and_then(|s| s.reason.clone())).unwrap_or_else(|| "rollback".into());
                r.live = true;
                let o = Outcome::RolledBack { stage, reason, to: d["to_sha"].as_str().unwrap_or("").into(), to_lkg: d["to_lkg"] == true };
                r.finish(o, ts_ms);
            }
            _ => return None,
        }
        Some(self.take_done())
    }

    /// v0.5.4: the Root stopped the agent (a panic or a halt): every change in flight ends `Stopped`, its timer and its
    /// estimate with it. Returns the changes that ended, to commit as one line each.
    pub fn stop_all(&mut self, by: &'static str, ts_ms: i64) -> Vec<Run> {
        for r in self.runs.iter_mut().filter(|r| r.outcome.is_none()) {
            r.finish(Outcome::Stopped { by }, ts_ms);
        }
        self.take_done()
    }

    /// The change drawn live: the newest without an outcome.
    pub fn current(&self) -> Option<&Run> {
        self.runs.iter().rev().find(|r| r.outcome.is_none())
    }

    /// v0.5.2: is a step that makes model requests (G2, G3, G4) in flight in some change?
    pub fn spending(&self) -> bool {
        self.runs.iter().filter(|r| r.outcome.is_none()).any(|r| r.steps.iter().any(|s| s.st == StepSt::Running && s.spends()))
    }

    /// Is a step ticking (the live region redraws for the timer)?
    pub fn in_flight(&self) -> bool {
        self.current().is_some()
    }

    /// The live block's rows (empty when nothing is in flight), at most `max_rows` (≤ [`MAX_ROWS`]).
    pub fn live_rows(&self, width: usize, now_ms: i64, max_rows: usize) -> Vec<Line> {
        self.current().map(|r| block(r, width, now_ms, max_rows.clamp(1, MAX_ROWS))).unwrap_or_default()
    }

    /// The rows the live region gives the block on a `height`-row terminal: 7, or a third of a small one.
    pub fn rows_for(height: usize) -> usize {
        (height / 3).clamp(1, MAX_ROWS)
    }
}

const LABEL_W: usize = 16;

fn label(name: &str) -> &'static str {
    match name {
        "deps" => "dependencies",
        "G0" => "build + tests",
        "G1" => "self-map",
        "G2" => "boot probe",
        "G3" => "self-edit probe",
        "G4" => "scored vs LKG",
        "handoff" => "",
        "live" => "",
        _ => "",
    }
}

fn step_name(name: &str) -> &str {
    match name {
        "handoff" => "hand-off",
        "live" => "goes live",
        n => n,
    }
}

fn secs(ms: i64) -> String {
    crate::time::elapsed(std::time::Duration::from_millis(ms.max(0) as u64))
}

/// A step's cell (`■` passed, `□` in flight, `✕` failed, `·` to come) and its role.
fn cell(st: StepSt) -> (&'static str, Style) {
    match st {
        StepSt::Pass => ("■", Style::fg(Role::Pass)),
        StepSt::Running => ("□", Style::fg(Role::Rewrite)),
        StepSt::Fail => ("✕", Style::fg(Role::Harm)),
        StepSt::Pending => ("·", Style::fg(Role::Mute)),
    }
}

/// v0.5.4 (user sessions v0.5.2-new and v0.5.3-new, finding 1: "deps □ 15 min 19 s" while G0 had run for
/// 2 min 27 s): the kernel says when the dependency build starts, not when it ends, and G0 follows it in the
/// same slot. So while it runs, the dependency build and G0 are one step in flight, `deps+G0`, and G0's own
/// cell and row are not drawn; G0's notice splits them into their true times ([`Run::split_g0`]).
fn deps_with_g0(s: &Step) -> bool {
    s.name == "deps" && s.st == StepSt::Running
}

/// `G0 ■ G1 ■ G2 □ G3 · hand-off · G4 ·`
fn strip(r: &Run) -> Line {
    let mut l = Line::new();
    let merged = r.steps.iter().any(deps_with_g0);
    for (i, s) in r.steps.iter().enumerate().filter(|(_, s)| !(merged && s.name == "G0")) {
        if i > 0 {
            l.push(" ", Style::PLAIN);
        }
        let n = if deps_with_g0(s) { "deps+G0" } else if s.is_gate() || s.name == "deps" { s.name.as_str() } else { "live" };
        l.push(format!("{n} "), Style::fg(Role::Mute));
        let (g, st) = step_cell(s);
        l.push(g, st);
    }
    l
}

/// The cell of a step: a G4 that scored nothing is `·` (not run), not `■`.
fn step_cell(s: &Step) -> (&'static str, Style) {
    if s.unscored().is_some() { cell(StepSt::Pending) } else { cell(s.st) }
}

fn split(left: Line, right: Line, width: usize) -> Line {
    let rw = right.width();
    if rw + 4 > width {
        return left.truncate(width);
    }
    let mut row = left.truncate(width.saturating_sub(rw + 2));
    let pad = width.saturating_sub(row.width() + rw);
    row.push(" ".repeat(pad.max(1)), Style::PLAIN);
    row.extend(right);
    row.truncate(width)
}

/// One step's row: `    G2  boot probe        □ 2.9 s` (the time ticks while it runs). `open`: the change is still in
/// flight, so a pending step may still run. GATEWAIT: `wait`, G0's only: the change's wait for the build slot, which
/// G0's row shows while it lasts (`· not started · waiting 12 min 3 s`) and after it (`· waited 30 min 54 s for its turn`).
fn step_row(s: &Step, width: usize, now_ms: i64, detail: bool, open: bool, wait: Option<&Wait>) -> Line {
    let mut l = Line::from_span("    ", Style::PLAIN);
    // v0.5.4 (the release review): the merged step's label keeps to the label column (a longer one cut the timer under
    // about 57 columns and shifted the cell)
    let (name, lab) = if deps_with_g0(s) { ("deps+G0", "dependencies") } else { (step_name(&s.name), label(&s.name)) };
    l.push(format!("{name:<3} "), Style::fg(Role::Dim));
    l.push(format!("{:<w$}", lab, w = LABEL_W.saturating_sub(name.chars().count().saturating_sub(3))), Style::fg(Role::Mute));
    let (g, st) = step_cell(s);
    l.push(format!(" {g} "), st);
    let took = s.took_ms(now_ms).map(secs);
    let wait = wait.filter(|_| s.name == "G0");
    // REV-I I-N5: "for its turn", true whoever held the build slot; I-N4: from a second up, as any wait
    // I2-N4: the kernel's own wait, alone (G0's few seconds of slack are not called a wait for its turn)
    let waited = match wait.and_then(|w| w.waited_ms).map(|w| w as i64).filter(|w| *w >= 1000) {
        Some(w) => Some(format!(" · waited {} for its turn", secs(w))),
        None => s.waited_ms().map(|w| format!(" · waited {}", secs(w))),
    };
    match s.st {
        StepSt::Pass if s.unscored().is_some() => {
            l.push("not scored", Style::PLAIN);
            l.push(format!(" · {}", s.unscored().unwrap_or_default()), Style::dim());
        }
        StepSt::Pass => {
            l.push(if s.name == "deps" { "built" } else { "pass" }, Style::fg(Role::Pass));
            if let Some(t) = took {
                l.push(format!(" · {t}"), Style::dim());
            }
            if let Some(w) = waited {
                l.push(w, Style::dim());
            }
            if s.name == "deps" {
                l.push(" · not cached before; later changes reuse it", Style::dim());
            }
        }
        StepSt::Fail => {
            l.extend(sanitize::inline(s.reason.as_deref().unwrap_or("failed"), Style::fg(Role::Harm)));
            if let Some(t) = took {
                l.push(format!(" · {t}"), Style::dim());
            }
            if let Some(w) = waited {
                l.push(w, Style::dim());
            }
        }
        StepSt::Running => {
            l.push(took.unwrap_or_default(), Style::fg(Role::Rewrite));
            if let Some(r) = &s.reason {
                l.push(" · ", Style::dim());
                l.extend(sanitize::inline(r, Style::dim()));
                l.push(": one more run", Style::dim());
            }
        }
        // v0.5.4 (round 8): the kernel plans G4 whether or not sealed tasks exist; it scores only when they do
        // v0.5.4 (lane K, review 7): not on a change that ended (refused, stopped, rolled back): its G4 will not run
        StepSt::Pending if s.name == "G4" && open => l.push(G4_PENDING, Style::dim()),
        // GATEWAIT: nothing of this change runs yet; the time is how long it has waited
        StepSt::Pending if open && wait.is_some_and(|w| !w.ended) => {
            l.push("not started · waiting ", Style::dim());
            l.push(secs(now_ms - wait.map_or(now_ms, |w| w.from_ms)), Style::fg(Role::Rewrite));
        }
        StepSt::Pending => {}
    }
    if detail {
        if let Some(c) = s.cache_permille {
            l.push(format!(" · cache {}.{}%", c / 10, c % 10), Style::dim());
        }
        if let Some(sc) = s.score {
            l.push(format!(" · score {sc}‰"), Style::dim());
        }
    }
    l.truncate(width)
}

/// The live block: a header with the cell strip and the total time, then one row per step (a
/// window around the step in flight when `max_rows` is short).
fn block(r: &Run, width: usize, now_ms: i64, max_rows: usize) -> Vec<Line> {
    let mut left = Line::from_span("◇ ", Style::fg(Role::Rewrite));
    left.push("self-change ", Style::PLAIN);
    left.extend(sanitize::inline(&sha12(&r.sha), Style::dim()));
    if let Some(sc) = &r.scope {
        left.extend(sanitize::inline(&format!(" · {sc}"), Style::dim()));
    }
    left.push("  ", Style::PLAIN);
    left.extend(strip(r));
    let right = Line::from_span(secs(now_ms - r.start_ms), Style::fg(Role::Rewrite));
    let mut rows = vec![split(left, right, width)];
    // a step that failed after going live: the rollback comes at the next idle point
    let waiting = r.live && r.failed().is_some();
    // v0.5.2: a dependency build in flight says what it is and how long it usually takes
    let deps = r.steps.iter().any(|s| s.name == "deps" && s.st == StepSt::Running);
    // GATEWAIT: what is left of the kernel's estimate, then what the checks wait for, at most four rows, one step row
    // kept; a cut ends with "…" (REV-I I-N3)
    let mut notes: Vec<Line> = notes(r, now_ms).into_iter().flat_map(|n| super::wrap::wrap(&Line::from_span(format!("    {n}"), Style::dim()), width, 4)).collect();
    let keep = 4.min(max_rows.saturating_sub(2 + usize::from(waiting) + usize::from(deps)));
    if notes.len() > keep {
        notes.truncate(keep);
        if let Some(last) = notes.pop() {
            let cut = Line::from_span(last.text().trim_end().to_string(), Style::dim()).truncate(width.saturating_sub(1));
            notes.push(Line::from_span(format!("{}…", cut.text().trim_end_matches('…').trim_end()), Style::dim()).truncate(width));
        }
    }
    let room = max_rows.saturating_sub(1 + usize::from(waiting) + usize::from(deps) + notes.len()).max(1);
    let n = r.steps.len();
    let at = r.steps.iter().position(|s| s.st != StepSt::Pass).unwrap_or(n.saturating_sub(1));
    // one step of look-ahead when there is room for it, never past the step in flight (v0.5.4, the release review: a
    // one-row window under 12 terminal rows showed the step after it)
    let skip = (at + 2).saturating_sub(room).min(at).min(n.saturating_sub(room));
    for s in r.steps.iter().filter(|s| !(deps && s.name == "G0")).skip(skip).take(room) {
        rows.push(step_row(s, width, now_ms, false, true, r.wait.as_ref()));
        if s.name == "deps" && s.st == StepSt::Running && rows.len() < max_rows {
            let past = s.took_ms(now_ms).is_some_and(|t| t > DEPS_UPPER_MS);
            rows.push(Line::from_span(format!("    {}", if past { DEPS_PAST } else { DEPS_ESTIMATE }), Style::dim()).truncate(width));
        }
    }
    rows.extend(notes);
    if waiting && rows.len() < max_rows {
        rows.push(Line::from_span("    ↺ rolling back at the next idle point", Style::fg(Role::Harm)).truncate(width));
    }
    rows
}

/// GATEWAIT (user session v0.6.0-new: a 31-minute wait before G0 with nothing on screen saying why, and "about 20–24 min"
/// never changed): the sentences under a change in flight, the time first (REV-I I-N3). The time: the kernel's latest
/// figure of what is left, counted down from when it was sent (`re-estimated` when it went up, I-N2), and once that is
/// passed, that it is, with the machine's load only when a fresh sample is above its cores (I-S2). While the change waits
/// for the background dependency build and no estimate of the whole covers the wait (a change without G3, I-S1), that
/// build's own figure counted from when it started. Nothing is said of the time with no figure (an older kernel), while it
/// waits for a holder whose time is not known, after the change went live (the estimate stops there) or once every check
/// has passed (I-N1). Then what the checks wait for.
fn notes(r: &Run, now_ms: i64) -> Vec<String> {
    let open = r.wait.as_ref().filter(|w| !w.ended);
    let over = |what: &str| match busy(r.load, now_ms) {
        Some(b) => format!("{what} taking longer than estimated; {b}"),
        None => format!("{what} taking longer than estimated"),
    };
    let checks: Vec<&Step> = r.steps.iter().filter(|s| s.is_gate() && s.name != "G4").collect();
    let done = !checks.is_empty() && checks.iter().all(|s| s.st == StepSt::Pass);
    // the background build's own band and start, while the change waits for it
    let build = open.filter(|w| w.what == WaitFor::Prewarm).and_then(|w| Some((w.eta_s?, w.since_ms?, w.basis)));
    let covered = open.is_none() || r.estimate.as_ref().is_some_and(|e| e.wait_s.is_some());
    let mut v = Vec::new();
    if !r.live && !done {
        let left = |(lo, hi): (u64, u64), all: &str, raised: bool| {
            let src = if raised { "re-estimated by the kernel" } else { "the kernel's estimate" };
            match (lo, hi) {
                (0, hi) => format!("up to {} left{all} ({src})", mins(hi)),
                (lo, hi) => format!("about {} left{all} ({src})", band(mins(lo), mins(hi))),
            }
        };
        match (build, r.left.as_ref()) {
            // REV-I I2-N2: the time row names the build (under 12 rows it is the only note), and is never "up to 0 s"
            (Some(((_, p90), since, _)), _) if now_ms - since >= p90 as i64 * 1000 => v.push(over("INIT's dependency build is")),
            (_, Some(l)) if covered => v.push(match left_at(l, now_ms) {
                (_, 0) => over("the checks are"),
                b => left(b, if open.is_some() { " in all" } else { "" }, l.raised),
            }),
            (Some(((p50, p90), since, basis)), _) => {
                let el = ((now_ms - since).max(0) / 1000) as u64;
                let (lo, hi) = (p50.saturating_sub(el), p90.saturating_sub(el));
                let t = if lo == 0 { format!("up to {}", mins(hi)) } else { format!("about {}", band(mins(lo), mins(hi))) };
                v.push(format!("INIT's dependency build: {t} left ({})", build_source(basis)));
            }
            _ => {}
        }
    }
    if let Some(w) = open {
        v.push(w.words(now_ms));
    }
    v
}

/// The committed line of a change that ended, and in the transcript view (`expanded`) its steps.
pub fn committed_rows(r: &Run, width: usize, expanded: bool) -> Vec<Line> {
    let total = r.end_ms.map(|e| secs(e - r.start_ms));
    let mut l = Line::new();
    let dim = |l: &mut Line, s: String| l.extend(sanitize::inline(&s, Style::dim()));
    match &r.outcome {
        Some(Outcome::Kept) | None => {
            l.push("✓ kept ", Style::fg(Role::Pass));
            dim(&mut l, sha12(&r.sha));
            let (p, n) = r.gate_count();
            if n > 0 {
                dim(&mut l, format!(" · {p}/{n} gates"));
            }
            if r.steps.iter().any(|s| s.unscored().is_some()) {
                dim(&mut l, " · G4 not scored".into());
            }
            if let Some(t) = total {
                dim(&mut l, format!(" · {t}"));
            }
            match r.handoff_ms {
                Some(h) => dim(&mut l, format!(" · hand-off {}", secs(h as i64))),
                None if r.steps.iter().any(|s| s.name == "live") => dim(&mut l, " · no restart".into()),
                None => {}
            }
        }
        Some(Outcome::Refused { stage, reason }) => {
            l.push(format!("✕ refused at {stage} "), Style::fg(Role::Harm));
            dim(&mut l, sha12(&r.sha));
            l.push(" · ", Style::dim());
            l.extend(sanitize::inline(reason, Style::PLAIN));
            if let Some(t) = total {
                dim(&mut l, format!(" · {t}"));
            }
            match &r.parent {
                Some(p) => dim(&mut l, format!(" · still on {}", sha12(p))),
                None => dim(&mut l, " · nothing changed".into()),
            }
        }
        Some(Outcome::Stopped { by }) => {
            l.push(format!("■ stopped {by} "), Style::fg(Role::Harm));
            dim(&mut l, sha12(&r.sha));
            let what = if r.live && *by == BY_RESTART {
                // v0.5.4 (lane K): the agent runs again already; no /resume is to come
                " · it had gone live; /root status shows which version runs now"
            } else if r.live {
                // round 9 (review 7): which version runs after /resume depends on how it stopped and on the mode
                " · it had gone live; /root status shows which version runs after /resume"
            } else {
                " · its checks were stopped with the agent, so this change did not go live and will not continue"
            };
            dim(&mut l, what.into());
            if let Some(t) = total {
                dim(&mut l, format!(" · {t}"));
            }
        }
        Some(Outcome::RolledBack { stage, reason, to, to_lkg }) => {
            let at = stage.as_ref().map(|s| format!(" at {s}")).unwrap_or_default();
            l.push(format!("✕ rolled back{at} "), Style::fg(Role::Harm));
            dim(&mut l, sha12(&r.sha));
            l.push(" · ", Style::dim());
            l.extend(sanitize::inline(reason, Style::PLAIN));
            let lkg = if *to_lkg { "LKG " } else { "" };
            dim(&mut l, format!(" · ↺ back on {lkg}{}", sha12(to)));
        }
    }
    let mut rows = vec![l.truncate(width)];
    if expanded {
        let end = r.end_ms.unwrap_or(r.start_ms);
        rows.extend(r.steps.iter().map(|s| step_row(s, width, end, true, r.outcome.is_none(), r.wait.as_ref())));
        let mut ids = format!("    sha {}", r.sha);
        if let Some(p) = &r.parent {
            ids.push_str(&format!(" · from {p}"));
        }
        if let Some(g) = &r.gate_id {
            ids.push_str(&format!(" · gate {g}"));
        }
        ids.push_str(&format!(" · started {}", crate::time::clock(r.start_ms)));
        rows.push(sanitize::inline(&ids, Style::dim()).truncate(width));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::grid;
    use serde_json::json;

    const T0: i64 = 1_792_530_245_000; // 2026-10-20T21:04:05Z

    fn golden(name: &str, got: &str) {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(format!("{name}.txt"));
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::write(&p, got).unwrap();
            return;
        }
        let want = std::fs::read_to_string(&p).unwrap_or_else(|_| panic!("missing golden {} (run with UPDATE_GOLDEN=1)", p.display()));
        for (i, (a, b)) in want.lines().zip(got.lines()).enumerate() {
            assert_eq!(a, b, "golden {name} differs at line {}", i + 1);
        }
        assert_eq!(want.lines().count(), got.lines().count(), "golden {name} differs in length");
    }

    fn start(t: &mut Track, sha: &str, steps: &[&str], at: i64) -> Option<Vec<Run>> {
        t.on_notice(&json!({"kind": "gate_start", "gate_id": "j-7", "gate_kind": "promote", "sha": sha, "parent": "3f9c0a1b2c4d5e6f7a8b", "scope": "t2", "steps": steps}), at)
    }
    fn gate(t: &mut Track, sha: &str, stage: &str, pass: Option<bool>, reason: Option<&str>, wall: u64, at: i64) -> Option<Vec<Run>> {
        // a G4 that ran has a score (an unscored one is tested on its own)
        let score = if stage == "G4" { json!(612) } else { Value::Null };
        t.on_notice(&json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-7", "sha": sha, "stage": stage, "pass": pass, "reason": reason,
            "score": score, "spent_musd": 0, "wall_ms": wall, "cache_permille": null}), at)
    }

    const SHA: &str = "06be87a1234567890abcdef";
    const T2: [&str; 6] = ["G0", "G1", "G2", "G3", "handoff", "G4"];

    fn screen(rows: &[Line], width: usize, title: &str) -> String {
        for r in rows {
            assert!(r.width() <= width, "row wider than {width}: {:?}", r.text());
        }
        format!("-- {title}\n{}", grid(rows, width))
    }

    /// A kept T2 change: live with G2 running (7 rows at most), then G4 running after the hand-off,
    /// then the one committed line; refused at G2; rolled back after G4; at 80 and 50 columns.
    #[test]
    fn gate_track_live_and_collapsed() {
        let mut out = String::new();
        let mut t = Track::default();
        assert_eq!(start(&mut t, SHA, &T2, T0), Some(vec![]));
        assert_eq!(gate(&mut t, SHA, "G0", Some(true), None, 9_100, T0 + 9_300), Some(vec![]));
        gate(&mut t, SHA, "G1", Some(true), None, 400, T0 + 9_800);
        let rows = t.live_rows(80, T0 + 12_700, MAX_ROWS);
        assert!(rows.len() <= MAX_ROWS);
        out.push_str(&screen(&rows, 80, "kept: G2 running (80)"));
        out.push_str(&screen(&t.live_rows(50, T0 + 12_700, MAX_ROWS), 50, "kept: G2 running (50)"));
        let small = t.live_rows(80, T0 + 12_700, Track::rows_for(12));
        assert_eq!(small.len(), 4);
        out.push_str(&screen(&small, 80, "kept: G2 running, a 12-row terminal (4 rows)"));
        gate(&mut t, SHA, "G2", Some(true), None, 3_000, T0 + 12_800);
        gate(&mut t, SHA, "G3", Some(true), None, 24_000, T0 + 36_800);
        assert_eq!(t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": true, "handoff_ms": 4_600}), T0 + 41_200), Some(vec![]));
        out.push_str(&screen(&t.live_rows(80, T0 + 43_000, MAX_ROWS), 80, "kept: G4 running after the hand-off"));
        gate(&mut t, SHA, "G4", Some(true), None, 1_000, T0 + 44_000);
        let done = t.on_notice(&json!({"kind": "lkg", "sha": SHA}), T0 + 44_100).unwrap();
        assert_eq!(done.len(), 1);
        assert!(t.live_rows(80, T0 + 50_000, MAX_ROWS).is_empty() && !t.in_flight());
        out.push_str(&screen(&committed_rows(&done[0], 80, false), 80, "kept: collapsed"));
        out.push_str(&screen(&committed_rows(&done[0], 80, true), 80, "kept: expanded (Ctrl-O)"));
        // refused at G2: never went live
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        gate(&mut t, SHA, "G0", Some(true), None, 9_100, T0 + 9_300);
        gate(&mut t, SHA, "G1", Some(true), None, 400, T0 + 9_800);
        let done = gate(&mut t, SHA, "G2", Some(false), Some("probe_exit"), 3_100, T0 + 12_900).unwrap();
        assert!(matches!(&done[0].outcome, Some(Outcome::Refused { stage, reason }) if stage == "G2" && reason == "probe_exit"));
        out.push_str(&screen(&committed_rows(&done[0], 80, false), 80, "refused at G2: collapsed"));
        out.push_str(&screen(&committed_rows(&done[0], 50, false), 50, "refused at G2: collapsed (50)"));
        // went live, G4 failed: rolling back at idle, then rolled back
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        for (g, at) in [("G0", 9_300), ("G1", 9_800), ("G2", 12_800), ("G3", 36_800)] {
            gate(&mut t, SHA, g, Some(true), None, 1_000, T0 + at);
        }
        t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": true, "handoff_ms": 4_600}), T0 + 41_200);
        assert_eq!(gate(&mut t, SHA, "G4", Some(false), Some("gate.g4.score_inferior"), 60_000, T0 + 101_200), Some(vec![]));
        out.push_str(&screen(&t.live_rows(80, T0 + 102_000, MAX_ROWS), 80, "rolled back: G4 failed, waiting for idle"));
        let done = t.on_notice(&json!({"kind": "rolled_back", "from_sha": SHA, "to_sha": "3f9c0a1b2c4d5e6f7a8b", "reason": "gate.g4.score_inferior", "to_lkg": true}), T0 + 103_000).unwrap();
        out.push_str(&screen(&committed_rows(&done[0], 80, false), 80, "rolled back: collapsed"));
        golden("gates_track", &out);
    }

    /// TUI-FIX (v0.5.1 user session): a T1 change whose G0 waited 6 min 54 s before its 1 min 39 s
    /// of work, and whose G4 had nothing to score. The rows add up to the total, and G4 does not
    /// read as a score that ran.
    #[test]
    fn rows_add_up_and_an_unscored_g4_is_not_a_pass() {
        let mut t = Track::default();
        start(&mut t, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
        gate(&mut t, SHA, "G0", Some(true), None, 99_000, T0 + 513_000); // live timer 8 min 33 s; work 1 min 39 s
        gate(&mut t, SHA, "G1", Some(true), None, 400, T0 + 513_400);
        gate(&mut t, SHA, "G2", Some(true), None, 30_000, T0 + 600_000); // waited 56.6 s
        gate(&mut t, SHA, "G3", Some(true), None, 467_000, T0 + 1_067_000);
        t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": false}), T0 + 1_067_000);
        t.on_notice(&json!({"kind": "gate", "gate_kind": "g4", "sha": SHA, "stage": "G4", "pass": true, "reason": "gate.g4.no_instrument",
            "score": null, "spent_musd": 0, "wall_ms": 0, "cache_permille": null}), T0 + 1_067_000);
        let done = t.on_notice(&json!({"kind": "lkg", "sha": SHA}), T0 + 1_067_000).unwrap();
        let rows: Vec<String> = committed_rows(&done[0], 100, true).iter().map(|l| l.text()).collect();
        assert_eq!(rows[0], "✓ kept 06be87a12345 · 4/4 gates · G4 not scored · 17 min 47 s · no restart", "{rows:#?}");
        assert!(rows[1].contains("G0  build + tests    ■ pass · 1 min 39 s · waited 6 min 54 s"), "{rows:#?}");
        assert!(rows[3].contains("■ pass · 30 s · waited 56 s"), "{rows:#?}");
        assert!(rows[6].contains("G4  scored vs LKG    · not scored · no tasks to score against yet; kept on G0–G3"), "{rows:#?}");
        assert!(!rows[6].contains("pass"), "{rows:#?}");
        // every step's own time plus its wait is the change's total
        let r = &done[0];
        let sum: i64 = r.steps.iter().map(|s| s.took_ms(0).unwrap_or(0) + s.waited_ms().unwrap_or(0)).sum();
        assert!((r.end_ms.unwrap() - r.start_ms - sum).abs() < 1000, "the rows add up: {sum} ms of {} ms", r.end_ms.unwrap() - r.start_ms);
    }

    /// v0.5.2 (user session v0.5.1-new: "G0 build + tests □ 12 min 3 s" with no ETA, then "G0 ■ pass ·
    /// 2 min 32 s · waited 17 min 46 s", while the job record said G0 took 1,219,172 ms, most of it a
    /// cold dependency build): the build is its own step with an estimate while it runs, and the rows
    /// add up to the job's G0 time with no "waited". A warm cache shows no such step.
    #[test]
    fn a_cold_dependency_build_is_its_own_step() {
        let mut t = Track::default();
        start(&mut t, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
        assert_eq!(t.on_notice(&json!({"kind": "gate_deps", "gate_id": "j-7", "sha": SHA}), T0 + 5_000), Some(vec![]));
        let live: Vec<String> = t.live_rows(80, T0 + 723_000, MAX_ROWS).iter().map(|l| l.text()).collect();
        // v0.5.4 (user session v0.5.3-new, finding 1): the kernel does not say when the dependency build ends, and G0
        // follows it: one step in flight, never "deps □" beside a G0 that is said to be waiting
        assert!(live[0].contains("deps+G0 □ G1 · G2 ·") && !live[0].contains("G0 ·"), "{live:#?}");
        assert!(live[1].contains("deps+G0 dependencies □ 12 min 3 s"), "{live:#?}");
        assert_eq!(live[2].trim(), DEPS_ESTIMATE, "{live:#?}");
        assert_eq!(DEPS_ESTIMATE, "the dependencies alone: about 3–21 min (first build; an estimate)", "the range, as a part, called an estimate");
        // v0.5.4 (the release review): the row keeps its columns, so the timer is not cut on a narrow terminal
        let narrow: Vec<String> = t.live_rows(40, T0 + 723_000, MAX_ROWS).iter().map(|l| l.text()).collect();
        assert!(narrow[1].trim_end().ends_with("□ 12 min 3 s"), "{narrow:#?}");
        assert_eq!(narrow[1].find('□'), live[3].find('·'), "the cell lines up with the next row's: {narrow:#?} {live:#?}");
        assert!(live[3].contains("G1  self-map") && !live.iter().any(|l| l.contains("G0  build") || l.contains("waited")), "{live:#?}");
        assert!(live.len() <= MAX_ROWS);
        assert!(!t.spending(), "a build spends nothing");
        // G0 ends: its notice's wall is the tests only; build_ms and deps_ms are the rest of the job's G0
        let g0 = |t: &mut Track, build: u64, deps: u64, mode: &str, at: i64| {
            t.on_notice(&json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-7", "sha": SHA, "stage": "G0", "pass": true, "reason": null,
                "score": null, "spent_musd": 0, "wall_ms": 152_648, "cache_permille": null, "build_ms": build, "deps_ms": deps, "deps_mode": mode}), at)
        };
        g0(&mut t, 1_066_524, 1_036_000, "stub", T0 + 1_219_172);
        // G0's notice splits the step in flight into the dependency build and G0, each with its own cell
        let live: Vec<String> = t.live_rows(80, T0 + 1_220_000, MAX_ROWS).iter().map(|l| l.text()).collect();
        assert!(live[0].contains("deps ■ G0 ■ G1 □") && !live.iter().any(|l| l.contains("deps+G0")), "{live:#?}");
        gate(&mut t, SHA, "G1", Some(true), None, 2_565, T0 + 1_221_737);
        assert!(t.spending(), "G2's probes spend");
        gate(&mut t, SHA, "G2", Some(true), None, 24_179, T0 + 1_245_916);
        gate(&mut t, SHA, "G3", Some(true), None, 721_485, T0 + 1_967_401);
        t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": false}), T0 + 1_967_401);
        t.on_notice(&json!({"kind": "gate", "gate_kind": "g4", "sha": SHA, "stage": "G4", "pass": true, "reason": "gate.g4.no_instrument",
            "score": null, "spent_musd": 0, "wall_ms": 0, "cache_permille": null}), T0 + 1_969_000);
        let done = t.on_notice(&json!({"kind": "lkg", "sha": SHA}), T0 + 1_969_000).unwrap();
        let rows: Vec<String> = committed_rows(&done[0], 100, true).iter().map(|l| l.text()).collect();
        assert!(rows[1].contains("deps dependencies    ■ built · 17 min 16 s · not cached before"), "{rows:#?}");
        assert!(rows[2].contains("G0  build + tests    ■ pass · 3 min 3 s"), "{rows:#?}");
        assert!(!rows.iter().take(3).any(|l| l.contains("waited")), "{rows:#?}");
        let r = &done[0];
        let g0_job: i64 = r.steps.iter().take(2).map(|s| s.took_ms(0).unwrap_or(0) + s.waited_ms().unwrap_or(0)).sum();
        assert!((g0_job - 1_219_172).abs() < 1000, "deps + G0 is the job record's G0: {g0_job} ms");
        let sum: i64 = r.steps.iter().map(|s| s.took_ms(0).unwrap_or(0) + s.waited_ms().unwrap_or(0)).sum();
        assert!((r.end_ms.unwrap() - r.start_ms - sum).abs() < 1000, "the rows add up: {sum} ms");
        // a warm cache: no dependency step; G0's row is its build and tests
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        g0(&mut t, 32_000, 2_000, "hit", T0 + 190_000);
        let r = t.current().unwrap();
        assert_eq!((r.steps[0].name.as_str(), r.steps[0].took_ms(0), r.steps[0].waited_ms()), ("G0", Some(184_648), Some(5_352)));
        assert!(!r.steps.iter().any(|s| s.name == "deps"));
    }

    /// v0.5.4 (round 8): the kernel plans G4 whether or not sealed tasks exist, so a pending G4 says it scores only when
    /// they do, instead of reading as if a sealed test will check the change.
    #[test]
    fn a_pending_g4_says_when_it_scores() {
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        let rows: Vec<String> = t.live_rows(120, T0 + 1_000, MAX_ROWS).iter().map(|l| l.text()).collect();
        let g4 = rows.iter().find(|l| l.contains("G4  scored vs LKG")).expect("the G4 row");
        assert!(g4.contains(G4_PENDING), "{g4}");
        assert!(rows.iter().filter(|l| l.contains(G4_PENDING)).count() == 1, "only G4: {rows:#?}");
        // v0.5.4 (lane K, review 7): a change that ended before G4 (refused, stopped) never runs it: no note on its G4 row
        let refused = gate(&mut t, SHA, "G0", Some(false), Some("gate.g0.test"), 1_000, T0 + 60_000).unwrap();
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        let stopped = t.stop_all("by /panic", T0 + 60_000);
        for r in refused.iter().chain(&stopped) {
            let rows: Vec<String> = committed_rows(r, 120, true).iter().map(|l| l.text()).collect();
            let g4 = rows.iter().find(|l| l.contains("G4  scored vs LKG")).expect("the G4 row");
            assert!(!g4.contains(G4_PENDING), "{rows:#?}");
        }
    }

    /// v0.5.4 (user session v0.5.4 A): the dependency build's estimate stayed on screen at 32 min, and after /panic and
    /// /resume the panel kept counting. Past the range the row says so; a panic ends the change in flight, its timer and
    /// its estimate with it.
    #[test]
    fn a_blown_estimate_says_so_and_a_panic_stops_the_change() {
        let mut t = Track::default();
        start(&mut t, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
        t.on_notice(&json!({"kind": "gate_deps", "gate_id": "j-7", "sha": SHA}), T0 + 5_000);
        let rows = |t: &Track, at: i64| -> Vec<String> { t.live_rows(100, at, MAX_ROWS).iter().map(|l| l.text()).collect() };
        assert!(rows(&t, T0 + 20 * 60_000).iter().any(|l| l.trim() == DEPS_ESTIMATE), "within the range: the estimate");
        let late = rows(&t, T0 + 32 * 60_000 + 44_000);
        assert!(late.iter().any(|l| l.trim() == DEPS_PAST) && !late.iter().any(|l| l.contains(DEPS_ESTIMATE)), "{late:#?}");
        assert!(DEPS_PAST.starts_with("still building · past 21 min") && DEPS_PAST.contains("dependencies alone: about 3–21 min"));
        // round 2 (review SF2): whole at 80 columns
        let at80: Vec<String> = t.live_rows(80, T0 + 32 * 60_000 + 44_000, MAX_ROWS).iter().map(|l| l.text()).collect();
        assert!(at80.iter().any(|l| l == &format!("    {DEPS_PAST}")), "{at80:#?}");
        // the Root's PANIC notice: the change ends, nothing is drawn live any more
        let done = t.stop_all("by /panic", T0 + 32 * 60_000 + 44_000);
        assert_eq!((done.len(), t.in_flight(), rows(&t, T0 + 34 * 60_000 + 47_000).len()), (1, false, 0));
        let line = committed_rows(&done[0], 200, false)[0].text();
        assert!(line.starts_with("■ stopped by /panic ") && line.contains("did not go live and will not continue") && line.contains("32 min 44 s"),
            "{line}");
        assert!(!line.contains("owner_socket") && !line.contains("held-only"), "{line}");
        assert!(t.stop_all("by /panic", T0 + 40 * 60_000).is_empty(), "nothing left to stop");
        // a change that had gone live says what /resume runs
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": true, "handoff_ms": 900}), T0 + 60_000);
        let done = t.stop_all("by /panic", T0 + 90_000);
        assert!(committed_rows(&done[0], 200, false)[0].text().contains("it had gone live; /root status shows which version runs after /resume"));
    }

    /// v0.5.4 (the release review): a G0 that failed at the body build sends `deps_ms` but no `build_ms`; the
    /// dependency build it finished then ends with its own time, and is not left "·" next to G0's ✕.
    #[test]
    fn a_failed_body_build_still_ends_the_dependency_build() {
        let mut t = Track::default();
        start(&mut t, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
        t.on_notice(&json!({"kind": "gate_deps", "gate_id": "j-7", "sha": SHA}), T0 + 5_000);
        let done = t.on_notice(&json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-7", "sha": SHA, "stage": "G0", "pass": false,
            "reason": "gate.build.failed", "score": null, "spent_musd": 0, "wall_ms": 40_000, "cache_permille": null, "deps_ms": 780_000,
            "deps_mode": "stub"}), T0 + 830_000).unwrap();
        let rows: Vec<String> = committed_rows(&done[0], 100, true).iter().map(|l| l.text()).collect();
        assert!(rows[1].contains("deps dependencies    ■ built · 13 min"), "{rows:#?}");
        assert!(rows[2].contains("G0  build + tests    ✕ failed · 40") && !rows.iter().any(|l| l.contains("deps dependencies    ·")), "{rows:#?}");
    }

    /// v0.5.4 (the release review): on a terminal under 12 rows the block has one step row, and it is the step in
    /// flight, not the one after it.
    #[test]
    fn a_one_row_window_shows_the_step_in_flight() {
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        gate(&mut t, SHA, "G0", Some(true), None, 1_000, T0 + 1_000);
        gate(&mut t, SHA, "G1", Some(true), None, 1_000, T0 + 2_000);
        for h in [6, 8, 11] {
            let rows: Vec<String> = t.live_rows(80, T0 + 5_000, Track::rows_for(h)).iter().map(|l| l.text()).collect();
            assert!(rows.iter().skip(1).any(|l| l.contains("G2  boot probe") && l.contains("□")), "{h} rows: {rows:#?}");
        }
    }

    #[test]
    fn rules() {
        let mut t = Track::default();
        // a quick gate check and an unknown kind are not the track's
        assert_eq!(t.on_notice(&json!({"kind": "gate", "gate_kind": "quick", "sha": SHA, "stage": "G0", "pass": true}), T0), None);
        assert_eq!(t.on_notice(&json!({"kind": "level", "level": 1}), T0), None);
        assert_eq!(t.on_notice(&json!({"kind": "promoted", "sha": "unknown"}), T0), None, "a promote the track never saw stays a plain notice");
        // inconclusive: the step keeps running with its reason
        start(&mut t, SHA, &["G0", "G1", "live", "G4"], T0);
        gate(&mut t, SHA, "G0", Some(true), None, 1, T0 + 1);
        gate(&mut t, SHA, "G1", Some(true), None, 1, T0 + 2);
        t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": false}), T0 + 3);
        gate(&mut t, SHA, "G4", None, Some("gate.g4.insufficient"), 1, T0 + 4);
        let r = t.current().unwrap();
        assert_eq!((r.steps[3].st, r.steps[3].reason.as_deref()), (StepSt::Running, Some("insufficient")));
        let done = t.on_notice(&json!({"kind": "lkg", "sha": SHA}), T0 + 9).unwrap();
        assert_eq!(committed_rows(&done[0], 80, false)[0].text(), format!("✓ kept 06be87a12345 · 3/3 gates · {} · no restart", secs(9)));
        // a rollback of a change the track never saw (`initctl rollback`) is still one line
        let done = t.on_notice(&json!({"kind": "rolled_back", "from_sha": "aaaaaaaaaaaaaaaa", "to_sha": "bbbbbbbbbbbbbbbb", "reason": "initctl", "to_lkg": true}), T0).unwrap();
        assert_eq!(committed_rows(&done[0], 80, false)[0].text(), "✕ rolled back aaaaaaaaaaaa · initctl · ↺ back on LKG bbbbbbbbbbbb");
        // a G4 notice for a change that started before this TUI did: a run of its own
        let mut t = Track::default();
        gate(&mut t, SHA, "G4", Some(true), None, 1_000, T0);
        assert_eq!(t.current().map(|r| r.steps.len()), Some(1));
        // zone text in a reason is inert
        let mut t = Track::default();
        start(&mut t, SHA, &T2, T0);
        let done = gate(&mut t, SHA, "G0", Some(false), Some("x\u{1b}[2Jy"), 1, T0 + 1).unwrap();
        assert!(!committed_rows(&done[0], 80, true).iter().any(|l| l.text().contains('\u{1b}')));
    }

    /// v0.6.0 (U2): only a change kept here and timed from its `gate_start` becomes the next estimate: a refused one (it
    /// stopped early), one seen from its middle (its start is unknown), and a spend across a new owner day are not.
    #[test]
    fn only_a_kept_change_timed_from_its_start_is_the_next_estimate() {
        let mut t = Track::default();
        t.on_ledger(Some((0, None)));
        // refused at G2 after 13 s
        start(&mut t, SHA, &T2, T0);
        gate(&mut t, SHA, "G0", Some(true), None, 9_000, T0 + 9_000);
        gate(&mut t, SHA, "G2", Some(false), Some("probe_exit"), 3_000, T0 + 13_000);
        assert!(t.last.is_empty());
        // seen from its middle: kept, but not timed
        gate(&mut t, "5555", "G3", Some(true), None, 1_000, T0 + 20_000);
        t.on_notice(&json!({"kind": "lkg", "sha": "5555"}), T0 + 21_000);
        assert!(t.last.is_empty());
        assert_eq!(t.announcement("nope"), None, "no such change");
        // kept across midnight of the owner day: the split restarted, so its spend is unknown
        t.on_ledger(Some((40_000, None)));
        start(&mut t, SHA, &T2, T0 + 60_000);
        for (g, at) in [("G0", 70_000), ("G1", 71_000), ("G2", 80_000), ("G3", 120_000)] {
            gate(&mut t, SHA, g, Some(true), None, 1_000, T0 + at);
        }
        t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": true, "handoff_ms": 900}), T0 + 121_000);
        gate(&mut t, SHA, "G4", Some(true), None, 1_000, T0 + 122_000);
        t.on_notice(&json!({"kind": "lkg", "sha": SHA}), T0 + 125_000);
        t.on_ledger(Some((2_000, None)));
        assert_eq!(t.last, vec![Last { scope: "t2".into(), took_ms: 65_000, musd: None }]);
        start(&mut t, "6666", &T2, T0 + 200_000);
        assert_eq!(t.announcement("6666").as_deref(), Some(format!("◇ this self-change runs its checks now: about 1 min last time here (an estimate). {METERED}").as_str()));
        // the §4.3 review (S4): $0.40 at the start (23:50), a new owner day, then $0.50 by the close: `now >= from` holds,
        // so only the day tells the reset (the spend is unknown); within one day, the difference
        for (i, (close_day, want)) in [("2026-11-03T00:00:00+07:00", None), ("2026-11-02T00:00:00+07:00", Some(10_000))].into_iter().enumerate() {
            let sha = format!("7777{i}");
            let at0 = T0 + 300_000 + i as i64 * 100_000;
            t.on_ledger(Some((40_000, Some("2026-11-02T00:00:00+07:00".into()))));
            start(&mut t, &sha, &T2, at0);
            for (k, g) in ["G0", "G1", "G2", "G3", "G4"].into_iter().enumerate() {
                gate(&mut t, &sha, g, Some(true), None, 1_000, at0 + 1_000 * (k as i64 + 1));
            }
            t.on_notice(&json!({"kind": "lkg", "sha": sha}), at0 + 9_000);
            t.on_ledger(Some((50_000, Some(close_day.into()))));
            assert_eq!(t.last.iter().find(|l| l.scope == "t2").map(|l| l.musd), Some(want), "{close_day}");
        }
    }

    /// v0.6.0 (U2b): the kernel's bands read with one unit where both ends share it, rounded to the minute from a minute up.
    #[test]
    fn an_estimate_band_names_its_unit_once() {
        assert_eq!(band("6 min".into(), "9 min".into()), "6–9 min");
        assert_eq!(band("40 s".into(), "55 s".into()), "40–55 s");
        assert_eq!(band("45 s".into(), "2 min".into()), "45 s–2 min");
        assert_eq!(band("1 h 5 min".into(), "1 h 30 min".into()), "1 h 5 min–1 h 30 min");
        assert_eq!(band("$0.021".into(), "$0.038".into()), "$0.021–$0.038");
        assert_eq!(band("6 min".into(), "6 min".into()), "6 min");
        let words = |v: Value, ledger: Option<i64>| Estimate::parse(&v).map(|e| e.words(ledger));
        assert_eq!(words(json!({"eta_s": {"p50": 59, "p90": 89}}), None).as_deref(), Some("about 59 s–1 min (the kernel's estimate)"));
        // the numbers audit (v0.6.0): the kernel's `cost_musd` (its own window prices, about half the Root's bill) is never
        // shown; the Root ledger's figure for the last change of the scope is, when there is one
        assert_eq!(words(json!({"eta_s": {"p50": 330, "p90": 389}, "cost_musd": {"p50": 18_247, "p90": 18_247}}), None).as_deref(),
            Some("about 6 min (the kernel's estimate)"));
        assert_eq!(words(json!({"eta_s": {"p50": 330, "p90": 389}, "cost_musd": {"p50": 18_247, "p90": 18_247}}), Some(36_507)).as_deref(),
            Some("about 6 min (the kernel's estimate); $0.037 last time here"));
        assert_eq!(words(json!({"eta_s": {"p50": 3_900, "p90": 5_400}, "basis": "history:0", "deps": "HIT"}), None).as_deref(),
            Some("about 1 h 5 min–1 h 30 min (the kernel's estimate)"));
        assert_eq!(words(json!({"eta_s": {"p50": 1, "p90": 1}, "cost_musd": null}), None).as_deref(), Some("about 1 s (the kernel's estimate)"));
        // through the announcement: a kept change of the scope here, its ledger spend; never the kernel's figure
        let mut t = Track::default();
        t.last.push(Last { scope: "t1".into(), took_ms: 655_000, musd: Some(36_507) });
        t.on_notice(&json!({"kind": "gate_start", "gate_id": "j-3", "gate_kind": "promote", "sha": SHA, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"],
            "estimate": {"eta_s": {"p50": 655, "p90": 983}, "cost_musd": {"p50": 18_247, "p90": 27_371}, "basis": "history:1", "deps": "hit"}}), T0);
        let a = t.announcement(SHA).unwrap();
        assert!(a.contains("; $0.037 last time here") && !a.contains("$0.018") && !a.contains("$0.027"), "{a}");
    }

    /// GATEWAIT: user session v0.6.0-new's self-change as its kernel would now send it (job j-000001, a T1 change): the
    /// `gate_start` at 12:44:36Z while INIT's background dependency build had run 2 min 24 s, with an estimate that
    /// includes what is left of it; `gate_wait` (waiting, then done after 30 min 54 s with a new estimate); G0 307.9 s,
    /// G1 3.9 s, G2 25.0 s, each with what is left (after G2 as if from a history: 150–400 s); G3 still running at 47 min,
    /// at load 58–61 on 8 cores. Then a wait
    /// for the slot held by a quick check, and a background build past its own estimate.
    fn session_new(t: &mut Track) {
        let since = crate::time::rfc3339_ms(T0 - 144_000);
        t.on_notice(&json!({"kind": "gate_start", "gate_id": "j-000001", "gate_kind": "promote", "sha": SHA, "parent": "3f9c0a1b2c4d5e6f7a8b", "scope": "t1",
            "steps": ["G0", "G1", "G2", "G3", "live", "G4"],
            "estimate": {"eta_s": {"p50": 1_356, "p90": 2_796}, "cost_musd": null, "deps": "hit", "basis": "prior:macos", "load1_x100": 5_800,
                "load1_history_x100": null, "cpus": 8, "wait_s": {"p50": 756, "p90": 1_856}, "wait_for": "deps_prewarm", "wait_basis": "prior:macos"}}), T0);
        t.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-000001", "sha": SHA, "state": "waiting", "for": "deps_prewarm", "first": true, "since": since,
            "same_key": true, "eta_s": {"p50": 900, "p90": 2_000}, "basis": "prior:macos", "load1_x100": 5_800, "cpus": 8}), T0 + 40);
    }
    fn session_new_after_wait(t: &mut Track) {
        let w = 1_854_000;
        t.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-000001", "sha": SHA, "state": "done", "for": "deps_prewarm", "waited_ms": w,
            "estimate": {"eta_s": {"p50": 600, "p90": 940}, "cost_musd": null, "deps": "hit", "basis": "prior:macos", "load1_x100": 6_100,
                "load1_history_x100": null, "cpus": 8, "wait_s": null}}), T0 + 40 + w);
        let mut at = T0 + 40 + w;
        for (stage, wall, left) in [("G0", 307_900u64, (292, 632)), ("G1", 3_900, (288, 628)), ("G2", 25_000, (150, 400))] {
            at += wall as i64;
            let mut d = json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-000001", "sha": SHA, "stage": stage, "pass": true, "reason": null,
                "score": null, "spent_musd": 0, "wall_ms": wall, "cache_permille": null, "eta_left_s": {"p50": left.0, "p90": left.1}, "load1_x100": 6_100, "cpus": 8});
            if stage == "G0" {
                (d["wall_ms"], d["build_ms"], d["deps_ms"], d["deps_mode"]) = (json!(265_900), json!(42_000), json!(9_000), json!("hit"));
            }
            assert_eq!(t.on_notice(&d, at), Some(vec![]));
        }
    }

    /// REV-I I-S1: a t0 change (a skill: G0, G1, live) that starts 2 min 24 s into the background build: the kernel has
    /// no estimate of its checks (no prior without G3) and sends what is left of the build as `wait_s`.
    fn t0_wait(t: &mut Track) {
        t.on_notice(&json!({"kind": "gate_start", "gate_id": "j-000001", "gate_kind": "promote", "sha": SHA, "scope": "t0", "steps": ["G0", "G1", "live"],
            "estimate": {"eta_s": null, "cost_musd": null, "deps": "hit", "basis": "prior:macos", "load1_x100": 300, "cpus": 8,
                "wait_s": {"p50": 756, "p90": 1_856}, "wait_for": "deps_prewarm", "wait_basis": "prior:macos"}}), T0);
        t.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-000001", "sha": SHA, "state": "waiting", "for": "deps_prewarm", "since": crate::time::rfc3339_ms(T0 - 144_000),
            "same_key": true, "eta_s": {"p50": 900, "p90": 2_000}, "basis": "prior:macos", "load1_x100": 300, "cpus": 8}), T0);
    }

    /// REV-I: the words and edges the main screens do not show. The other holders' words (I-N5: what had the slot, never
    /// "holds"), the build sentence without a start and for other dependencies (I-B2, I-N6), "up to N min left", a raised
    /// figure (I-N2), no overrun once every check passed (I-N1), a stage notice or `gate_deps` ending a wait whose `done`
    /// never came, `done` without `waiting`, no `waited 0.0 s` (I-N4), and the load's bounds, rounding and age (I-S2, I-N4).
    #[test]
    fn gatewait_words_and_edges() {
        let note = |d: Value, at: i64| -> Vec<String> {
            let mut t = Track::default();
            start(&mut t, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
            t.on_notice(&d, T0);
            t.live_rows(200, at, MAX_ROWS).iter().map(|l| l.text().trim().to_string()).collect()
        };
        let w = |m: Value| { let mut d = json!({"kind": "gate_wait", "gate_id": "j-7", "sha": SHA, "state": "waiting"}); for (k, v) in m.as_object().unwrap() { d[k] = v.clone(); } d };
        for (holder, words) in [("promote", "the checks of self-change 1a2b3c4d5e6f"), ("a3", "the self-edit probe of live change 1a2b3c4d5e6f"),
                                ("screen", "the screening of an improvement proposal 1a2b3c4d5e6f")] {
            let rows = note(w(json!({"for": "slot", "holder": holder, "holder_sha": "1a2b3c4d5e6f7a8b"})), T0 + 1_000);
            let verb = if holder == "promote" { "were" } else { "was" };
            assert!(rows.contains(&format!("waiting for its turn to build: {words} {verb} running when this change began to wait")), "{rows:#?}");
        }
        let rows = note(w(json!({"for": "deps_prewarm"})), T0 + 1_000);
        assert!(rows.contains(&"waiting for its turn to build: INIT's dependency build was running when this change began to wait (once it is done, changes with the same dependencies skip it)".to_string()), "{rows:#?}");
        let rows = note(w(json!({"for": "deps_prewarm", "same_key": false, "since": crate::time::rfc3339_ms(T0 - 300_000)})), T0 + 1_000);
        assert!(rows.iter().any(|l| l.ends_with("(that build started 5 min ago; this change's dependencies differ, so its checks build them next)")), "{rows:#?}");
        // "up to", and a figure that went up
        let mut t = Track::default();
        t.on_notice(&json!({"kind": "gate_start", "gate_id": "j-7", "gate_kind": "promote", "sha": SHA, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"],
            "estimate": {"eta_s": {"p50": 60, "p90": 300}, "basis": "prior:macos"}}), T0);
        let rows = |t: &Track, at: i64| -> Vec<String> { t.live_rows(200, at, MAX_ROWS).iter().map(|l| l.text().trim().to_string()).collect() };
        assert!(rows(&t, T0 + 120_000).contains(&"up to 3 min left (the kernel's estimate)".to_string()), "{:#?}", rows(&t, T0 + 120_000));
        let g = |t: &mut Track, stage: &str, left: Value, at: i64| t.on_notice(&json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-7", "sha": SHA,
            "stage": stage, "pass": true, "reason": null, "score": null, "spent_musd": 0, "wall_ms": 1_000, "cache_permille": null, "eta_left_s": left}), at);
        g(&mut t, "G0", json!({"p50": 300, "p90": 420}), T0 + 120_000);
        assert!(rows(&t, T0 + 121_000).contains(&"about 5–7 min left (re-estimated by the kernel)".to_string()), "{:#?}", rows(&t, T0 + 121_000));
        g(&mut t, "G1", json!({"p50": 200, "p90": 300}), T0 + 130_000);
        assert!(rows(&t, T0 + 131_000).contains(&"about 3–5 min left (the kernel's estimate)".to_string()));
        // every check passed: no overrun while it goes live
        g(&mut t, "G2", json!({"p50": 1, "p90": 2}), T0 + 140_000);
        g(&mut t, "G3", Value::Null, T0 + 150_000);
        assert!(!rows(&t, T0 + 900_000).iter().any(|l| l.contains("longer") || l.contains("left")), "{:#?}", rows(&t, T0 + 900_000));
        // a stage notice ends a wait whose `done` never came
        let mut t = Track::default();
        session_new(&mut t);
        g(&mut t, "G0", Value::Null, T0 + 600_000);
        assert!(!rows(&t, T0 + 601_000).iter().any(|l| l.contains("waiting for its turn")), "{:#?}", rows(&t, T0 + 601_000));
        let mut t = Track::default();
        session_new(&mut t);
        t.on_notice(&json!({"kind": "gate_deps", "gate_id": "j-7", "sha": SHA}), T0 + 600_000);
        assert!(!rows(&t, T0 + 601_000).iter().any(|l| l.contains("waiting for its turn")));
        // `done` without `waiting`: the wait is counted once; a wait under a second is not said
        for (waited, want) in [(1_854_000, " · waited 30 min 54 s for its turn"), (4, "")] {
            let mut t = Track::default();
            start(&mut t, SHA, &["G0", "G1", "live"], T0);
            t.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-7", "sha": SHA, "state": "done", "for": "slot", "waited_ms": waited}), T0 + waited as i64);
            let done = t.on_notice(&json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-7", "sha": SHA, "stage": "G0", "pass": false, "reason": "gate.g0.test",
                "score": null, "spent_musd": 0, "wall_ms": 60_000, "cache_permille": null}), T0 + waited as i64 + 60_000).unwrap();
            let g0 = committed_rows(&done[0], 120, true)[1].text();
            assert!(g0.ends_with(&format!("test · 1 min 0 s{want}")), "{g0}");
        }
        // the load: bounded, rounded, and only while fresh
        assert_eq!(parse_load(&json!({"load1_x100": u64::MAX, "cpus": 8})), None);
        assert_eq!(parse_load(&json!({"load1_x100": 100, "cpus": u64::MAX})), None);
        assert_eq!(parse_load(&json!({"load1_x100": 100, "cpus": 0})), None);
        assert_eq!(busy(Some((1_601, 16, T0)), T0), None, "16.01 on 16 cores is not above them");
        assert_eq!(busy(Some((1_651, 16, T0)), T0).as_deref(), Some("the machine is busy (load 17 on 16 cores)"));
        assert_eq!(busy(Some((5_800, 8, T0)), T0 + LOAD_FRESH_MS).as_deref(), Some("the machine is busy (load 58 on 8 cores)"));
        assert_eq!(busy(Some((5_800, 8, T0)), T0 + LOAD_FRESH_MS + 1), None, "an old sample is not said");
        assert_eq!(busy(Some((300, 1, T0)), T0).as_deref(), Some("the machine is busy (load 3 on 1 core)"), "REV-I I2-N4: singular");
        assert_eq!(parse_load(&json!({"load1_x100": 300, "cpus": null})), None, "no cores sent: nothing is said about them");
        // REV-I I2-N4: a kernel wait of 0 ms with G0's own seconds of slack is not "for its turn"; an absurd wait is not believed
        for (waited, want) in [(0u64, " · waited 3.0 s"), (172_800_000, " · waited 3.0 s"), (u64::MAX, " · waited 3.0 s")] {
            let mut t = Track::default();
            start(&mut t, SHA, &["G0", "G1", "live"], T0);
            t.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-7", "sha": SHA, "state": "done", "for": "slot", "waited_ms": waited}), T0);
            let done = t.on_notice(&json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-7", "sha": SHA, "stage": "G0", "pass": false, "reason": "gate.g0.test",
                "score": null, "spent_musd": 0, "wall_ms": 60_000, "cache_permille": null}), T0 + 63_000).unwrap();
            let g0 = committed_rows(&done[0], 120, true)[1].text();
            assert!(g0.ends_with(&format!("test · 1 min 0 s{want}")), "{waited}: {g0}");
        }
        // REV-I I2-N2: at the build's p90 exactly, never "up to 0 s left"
        let mut t = Track::default();
        t0_wait(&mut t);
        let at = T0 - 144_000 + 2_000_000;
        let rows: Vec<String> = t.live_rows(200, at, MAX_ROWS).iter().map(|l| l.text().trim().to_string()).collect();
        assert!(rows.iter().any(|l| l == "INIT's dependency build is taking longer than estimated") && !rows.iter().any(|l| l.contains("0 s left")), "{rows:#?}");
    }

    /// GATEWAIT: the three screens of the wait (while it waits, after G0 starts, past the estimate), a busy slot, a
    /// background build past its own estimate, and the transcript's rows after /panic, at 80 columns; the 50-column
    /// panel keeps its rows within the width.
    #[test]
    fn gatewait_the_panel_says_what_it_waits_for() {
        let mut out = String::new();
        let mut t = Track::default();
        session_new(&mut t);
        let r = t.current().unwrap();
        assert_eq!((r.steps[0].st, r.wait.as_ref().map(|w| &w.what)), (StepSt::Pending, Some(&WaitFor::Prewarm)), "G0 has not started");
        let at12 = T0 + 12 * 60_000;
        let rows = t.live_rows(80, at12, MAX_ROWS);
        let text: Vec<String> = rows.iter().map(|l| l.text()).collect();
        assert!(text[0].contains("G0 ·") && !text.iter().any(|l| l.contains("build + tests    □")), "G0 does not read as running: {text:#?}");
        assert!(text.iter().any(|l| l.contains("not started · waiting 12 min")), "{text:#?}");
        out.push_str(&screen(&rows, 80, "waiting for the background dependency build, 12 min in"));
        out.push_str(&screen(&t.live_rows(50, at12, MAX_ROWS), 50, "the same (50)"));
        out.push_str(&screen(&t.live_rows(80, at12, Track::rows_for(12)), 80, "the same, a 12-row terminal (4 rows)"));
        session_new_after_wait(&mut t);
        // G0 started when the wait ended: its own time, not the wait's
        let mut g = Track::default();
        session_new(&mut g);
        g.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-000001", "sha": SHA, "state": "done", "for": "deps_prewarm", "waited_ms": 1_854_000,
            "estimate": {"eta_s": {"p50": 600, "p90": 940}, "deps": "hit", "basis": "prior:macos", "load1_x100": 6_100, "cpus": 8}}), T0 + 1_854_040);
        let g0 = g.live_rows(80, T0 + 1_854_040 + 36_000, MAX_ROWS);
        assert!(g0.iter().any(|l| l.text().contains("G0  build + tests    □ 36 s")), "{:#?}", g0.iter().map(|l| l.text()).collect::<Vec<_>>());
        out.push_str(&screen(&g0, 80, "after the wait: G0 runs (31 min 30 s in)"));
        // a minute after G2: the kernel's figure after G2 (150–400 s), not the one at the wait's end (600–940 s) less the time since
        let g2 = T0 + 40 + 1_854_000 + 307_900 + 3_900 + 25_000;
        let after = t.live_rows(80, g2 + 60_000, MAX_ROWS);
        assert!(after.iter().any(|l| l.text().trim() == "about 2–6 min left (the kernel's estimate)"), "{:#?}", after.iter().map(|l| l.text()).collect::<Vec<_>>());
        out.push_str(&screen(&after, 80, "a minute after G2 passed"));
        let at47 = T0 + 47 * 60_000;
        let late: Vec<String> = t.live_rows(80, at47, MAX_ROWS).iter().map(|l| l.text().trim().to_string()).collect();
        // REV-I I-S2: G2's load sample is 10 min old by then: no load is said
        assert!(late.iter().any(|l| l == "the checks are taking longer than estimated"), "{late:#?}");
        out.push_str(&screen(&t.live_rows(80, at47, MAX_ROWS), 80, "past the estimate: G3 at 47 min"));
        let done = t.stop_all("by /panic", at47);
        let rows = committed_rows(&done[0], 80, true);
        assert!(rows[1].text().ends_with("pass · 5 min 7 s · waited 30 min 54 s for its turn"), "{:?}", rows[1].text());
        out.push_str(&screen(&rows, 80, "stopped by /panic: expanded (Ctrl-O)"));
        // the slot held by a quick check
        let mut t = Track::default();
        start(&mut t, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
        t.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-7", "sha": SHA, "state": "waiting", "for": "slot", "holder": "quick",
            "holder_sha": "1a2b3c4d5e6f7a8b9c0d", "since": crate::time::rfc3339_ms(T0 - 60_000), "load1_x100": 300, "cpus": 8}), T0);
        out.push_str(&screen(&t.live_rows(80, T0 + 90_000, MAX_ROWS), 80, "waiting for its turn: a quick check was running"));
        // the estimate leaves that wait out: no time is said while it lasts
        let mut q = Track::default();
        q.on_notice(&json!({"kind": "gate_start", "gate_id": "j-7", "gate_kind": "promote", "sha": SHA, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"],
            "estimate": {"eta_s": {"p50": 600, "p90": 940}, "deps": "hit", "basis": "prior:macos", "wait_s": null, "cpus": 8}}), T0);
        q.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-7", "sha": SHA, "state": "waiting", "for": "slot", "holder": "quick"}), T0);
        assert!(!q.live_rows(80, T0 + 20 * 60_000, MAX_ROWS).iter().any(|l| l.text().contains("left") || l.text().contains("longer")));
        // once live, G4 runs outside the estimate: no countdown, no overrun
        let mut v = Track::default();
        v.on_notice(&json!({"kind": "gate_start", "gate_id": "j-7", "gate_kind": "promote", "sha": SHA, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"],
            "estimate": {"eta_s": {"p50": 60, "p90": 90}, "deps": "hit", "basis": "prior:macos"}}), T0);
        v.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": false}), T0 + 50_000);
        assert!(!v.live_rows(80, T0 + 20 * 60_000, MAX_ROWS).iter().any(|l| l.text().contains("longer")));
        // a holder word or sha the TUI does not know is not shown
        let mut u = Track::default();
        start(&mut u, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
        u.on_notice(&json!({"kind": "gate_wait", "gate_id": "j-7", "sha": SHA, "state": "waiting", "for": "slot", "holder": "\u{1b}[2J", "holder_sha": "zz"}), T0);
        let rows: Vec<String> = u.live_rows(80, T0 + 1_000, MAX_ROWS).iter().map(|l| l.text().trim().to_string()).collect();
        assert!(rows.join(" ").ends_with("waiting for its turn to build (another check was running when this change began to wait)"), "{rows:#?}");
        // the background build past its own p90 (2,000 s since it began), the change still waiting
        let mut t = Track::default();
        session_new(&mut t);
        let rows: Vec<String> = t.live_rows(80, T0 + 35 * 60_000, MAX_ROWS).iter().map(|l| l.text().trim().to_string()).collect();
        assert!(rows[3..].join(" ").starts_with("INIT's dependency build is taking longer than estimated waiting for its turn to build: INIT's dependency build was running"), "{rows:#?}");
        assert!(!rows.iter().any(|l| l.contains("right after install") || l.contains("load")), "{rows:#?}");
        out.push_str(&screen(&t.live_rows(80, T0 + 35 * 60_000, MAX_ROWS), 80, "waiting, the background build past its estimate"));
        // REV-I I-S1: a t0 change (G0 and G1: no estimate of its own) waits: the build's own figure, counted from its start
        let mut t = Track::default();
        t0_wait(&mut t);
        assert_eq!(t.announcement(SHA).as_deref(), Some("◇ this self-change's checks start after INIT's dependency build, which runs now: about 13–31 min \
            for that build (a rough estimate until this machine has timed that build), then the checks. They make no model requests."));
        let rows: Vec<String> = t.live_rows(80, T0 + 12 * 60_000, MAX_ROWS).iter().map(|l| l.text().trim().to_string()).collect();
        assert_eq!(rows[3..5].join(" "), "INIT's dependency build: about 36 s–19 min left (a rough estimate until this machine has timed that build)", "{rows:#?}");
        out.push_str(&screen(&t.live_rows(80, T0 + 12 * 60_000, MAX_ROWS), 80, "a t0 change waiting, 12 min in"));
        out.push_str(&screen(&t.live_rows(80, T0 + 34 * 60_000, MAX_ROWS), 80, "a t0 change waiting, past that build's estimate"));
        let mut t = Track::default();
        session_new(&mut t);
        out.push_str(&screen(&t.live_rows(50, T0 + 12 * 60_000, Track::rows_for(12)), 50, "50 columns, a 12-row terminal: the time first, a cut ends with …"));
        golden("gates_wait", &out);
    }

    /// GATEWAIT: an older kernel's frames (v0.6.0's first candidate: an estimate in `gate_start` without `wait_s` or
    /// `cpus`, no `gate_wait`, no `eta_left_s`): the panel counts the estimate down and says when it is passed, and says
    /// nothing of load it was not sent; a kernel before v0.6.0 sends no estimate, and no time is said at all.
    #[test]
    fn gatewait_an_older_kernels_frames() {
        let mut out = String::new();
        let mut t = Track::default();
        t.on_notice(&json!({"kind": "gate_start", "gate_id": "j-000001", "gate_kind": "promote", "sha": SHA, "parent": "3f9c0a1b2c4d5e6f7a8b", "scope": "t1",
            "steps": ["G0", "G1", "G2", "G3", "live", "G4"],
            "estimate": {"eta_s": {"p50": 1_210, "p90": 1_430}, "cost_musd": null, "deps": "miss", "basis": "prior:macos", "load1_x100": 5_800, "load1_history_x100": null}}), T0);
        let r = t.current().unwrap();
        assert_eq!((r.wait.is_none(), r.estimate.as_ref().map(|e| e.wait_s), r.load, r.pre_wait), (true, Some(None), None, None));
        out.push_str(&screen(&t.live_rows(80, T0 + 12 * 60_000, MAX_ROWS), 80, "an older kernel: 12 min in"));
        let late: Vec<String> = t.live_rows(80, T0 + 31 * 60_000, MAX_ROWS).iter().map(|l| l.text()).collect();
        assert!(late.iter().any(|l| l.trim() == "the checks are taking longer than estimated"), "no load claimed: {late:#?}");
        out.push_str(&screen(&t.live_rows(80, T0 + 31 * 60_000, MAX_ROWS), 80, "an older kernel: 31 min in, past its estimate"));
        // before v0.6.0: no estimate, no note
        let mut t = Track::default();
        start(&mut t, SHA, &["G0", "G1", "G2", "G3", "live", "G4"], T0);
        let rows = t.live_rows(80, T0 + 31 * 60_000, MAX_ROWS);
        assert_eq!(rows.len(), 7, "the header and six steps, no note");
        out.push_str(&screen(&rows, 80, "a kernel before v0.6.0: 31 min in"));
        golden("gates_wait_older_kernel", &out);
    }

    /// GATEWAIT: the announcement says how much of the estimate is the wait for the background build; a `wait_s` without
    /// `wait_for: deps_prewarm`, or larger than the whole, is not read.
    #[test]
    fn gatewait_the_announcement_names_the_wait() {
        let words = |v: Value| Estimate::parse(&v).map(|e| e.words(None));
        let e = json!({"eta_s": {"p50": 1_356, "p90": 2_796}, "deps": "hit", "basis": "prior:macos", "wait_s": {"p50": 756, "p90": 1_856}, "wait_for": "deps_prewarm",
            "wait_basis": "prior:macos"});
        // REV-I I-B1: no "dependencies cached" while they are built; the wait's source apart from the checks'
        assert_eq!(words(e.clone()).as_deref(), Some("about 23–47 min in all, of which about 13–31 min is the wait for that build (the kernel's estimate \
            of the checks from times measured on v0.5.6 on a busy M2, before any check ran here; the wait: a rough estimate until this machine has timed that build)"));
        let mut t = Track::default();
        t.on_notice(&json!({"kind": "gate_start", "gate_id": "j-1", "gate_kind": "promote", "sha": SHA, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"],
            "estimate": e}), T0);
        let a = t.announcement(SHA).unwrap();
        assert!(a.starts_with("◇ this self-change's checks start after INIT's dependency build, which runs now: about 23–47 min in all")
            && !a.contains("runs its checks now") && !a.contains("cached"), "{a}");
        let mut x = e.clone();
        (x["basis"], x["wait_basis"]) = (json!("history:4"), json!("history:2"));
        assert!(words(x).unwrap().ends_with("(the kernel's estimate of the checks from 4 earlier checks here; the wait: from this machine's earlier runs of that build)"));
        let mut x = e.clone();
        x["wait_s"] = json!({"p50": 0, "p90": 300});
        assert!(words(x).unwrap().contains(" in all, of which up to 5 min is the wait for that build"));
        let mut x = e.clone();
        x["wait_s"] = json!({"p50": 0, "p90": 0});
        assert!(words(x).unwrap().contains(" in all, that build already taking longer than estimated"));
        for bad in [json!({"wait_for": "slot"}), json!({"wait_s": {"p50": 2_000, "p90": 3_000}})] {
            let mut x = e.clone();
            for (k, v) in bad.as_object().unwrap() {
                x[k] = v.clone();
            }
            assert!(!words(x).unwrap().contains("that build"), "{bad}");
        }
    }

    /// v0.5.3 (the release review): a self-change's expanded steps showed each step's `spent_musd`, the kernel's
    /// figure at its own prices (DeepSeek's off-peak window included), beside the Root's ledger figure in /usage:
    /// the two prices for one request that root/egress.md §3.4 removes. No step shows a dollar figure now.
    #[test]
    fn steps_show_no_kernel_price() {
        let mut t = Track::default();
        start(&mut t, SHA, &["G0", "G1", "G2", "live"], T0);
        for (i, stage) in ["G0", "G1", "G2"].iter().enumerate() {
            t.on_notice(&json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-7", "sha": SHA, "stage": stage, "pass": true, "reason": null,
                "score": null, "spent_musd": 18_049, "wall_ms": 1_000, "cache_permille": 990}), T0 + 1_000 * (i as i64 + 1));
        }
        let live: Vec<String> = t.live_rows(120, T0 + 3_500, 7).iter().map(|l| l.text()).collect();
        t.on_notice(&json!({"kind": "promoted", "sha": SHA, "handoff": false}), T0 + 4_000);
        let done = t.on_notice(&json!({"kind": "lkg", "sha": SHA}), T0 + 4_000).unwrap();
        let rows: Vec<String> = committed_rows(&done[0], 120, true).iter().map(|l| l.text()).collect();
        assert!(rows[3].contains("■ pass · 1.0 s · cache 99.0%"), "{rows:#?}");
        for r in live.iter().chain(&rows) {
            assert!(!r.contains('$'), "a kernel price: {r}");
        }
    }
}
