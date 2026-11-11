//! INV-8 (docs/foundations.md §5) on the real ledger. A random stream of Root records (owner days, change groups and
//! their outcomes, quarantines, twin reports, the demotion triggers of both paths, panics and resumes, charters, zone
//! starts, the clock), each folded as `Root::append_locked` folds it; then what `Root::after` does, `ledger::tick`
//! and the supervisor's `demote`: one `Level::step(now, cap(max_level))` and the `ladder` record it implies. A charter
//! below the level appends its `cap` ladder (link.rs, the charter apply), a panic its own demotion (panic.rs).
//!
//! (i) ℓ′ ≤ ℓ + 1 at every record. (iii) 0 ≤ ℓ ≤ min(charter max, `SUPPORTED_MAX_LEVEL`) at every record.
//! (ii) Every demotion trigger demotes. With incident coalescing that means, for a trigger τ at seq s, time t:
//!  - τ falls in an open incident (a `ladder` down or floor less than 600 s before t, no `zone_start` since): that
//!    incident's demotion answers it, and it costs nothing more;
//!  - or an earlier trigger is still pending (no `ladder` down since it): the demotion that answers it answers τ;
//!  - or τ is pending itself: no climb comes before its demotion, and the next `ladder` down is it,
//!    `trigger {kind, seq: s}`, from ℓ to max(ℓ − 1, 0) (`floor` at L0: an incident that costs no level).
//!
//!  A panic always costs one level: its own `ladder` follows it at once, in an open incident, behind a pending trigger
//!  (which it answers) or not. The stream ends with no trigger pending. The pending trigger and the incident come from
//!  `Oracle`, a model of these rules written from the spec (§3.13.3, ADR-011 §7.3), not from `Level`.
//!
//! And `ledger::verify` reports nothing on the generated chain, reports a forged climb past the next level, and
//! reports a forged climb to the next level exactly when its criteria do not hold there. `ledger::tick`, `demote` and
//! panic.rs need a running Root, so the harness builds their `ladder` records as they do; `verify` is the real check.

use crate::ledger::{Level, NO_ROLLBACK, SUPPORTED_MAX_LEVEL, Step, cap, down_dir, verify};
use crate::util::{parse_rfc3339, rfc3339};
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::test_runner::{TestCaseError, TestRunner};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};

const T0: i64 = 1_893_456_000_000; // 2030-01-01T00:00:00Z
const DAY: i64 = 86_400_000;
const MIN: i64 = 60_000;
const KERNEL: &str = "kernel:0123456789ab";
/// §3.13.3: an incident ends at its rollback target's `zone_start`, or 600 s after its demotion.
const INCIDENT: i64 = 600_000;
/// ADR-011 §7.3: `harm_rate` demotes at L1…L4 when the direct harm rollbacks in the last 30 closed groups exceed twice
/// the level's `direct_max`.
const DIRECT_MAX: [usize; 4] = [6, 4, 3, 3];
const LAST: usize = 30;
const OUTCOMES: [(&str, Option<&str>); 7] = [("clean", None), ("quiet", None), ("flagged", None), ("rolled_back", Some("direct")),
    ("rolled_back", Some("suspect")), ("collateral", None), ("rolled_back", None)];
const CAPS: [&str; 4] = ["skill/a", "skill/b", "ext/c", "tool/d"];
/// The kinds of `Oracle::trigger`, for the coverage count.
const TRIGGERS: [&str; 10] = ["ceiling_hit", "crash_loop", "panic", "quarantine_debt", "harm_rate", "escapee", "audit", "mutation", "body_safe", "gate"];

#[derive(Clone, Copy, Debug)]
enum Op {
    /// The clock moves this many seconds; the 60 s timer evaluates.
    Wait(u32),
    /// An owner day ends: its `turns` (owner turns, corrections).
    Day(u8, u8),
    /// That many groups admitted and closed clean, with 5 to 12 owner turns in the window and a new tuple each.
    Clean(u8),
    /// A group admitted and closed with an outcome (`OUTCOMES`) and that many window turns.
    Group(u8, u8),
    /// A group admitted and left open; the oldest open group closed (`OUTCOMES`, turns).
    Open,
    Close(u8, u8),
    /// That many direct harm rollbacks in a row (`harm_rate` at L1 and above).
    Harmful(u8),
    Quarantine(u8),
    /// A weekly twin report, with a regression or not.
    Twin(bool),
    /// A trigger of `trigger_rec` (its last variant is the same kind that does not demote).
    Trigger(u8, u8),
    Panic,
    Resume,
    ZoneStart,
    Safe(bool),
    /// The owner applies a charter: `autonomy.max_level`, `extend.mode` free.
    Charter(u8, bool),
    /// The supervisor answers its next demotion that many evaluations late.
    Lag(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (1u32..1200).prop_map(Op::Wait),
        3 => (20u32..1500).prop_map(|m| Op::Wait(m * 60)),
        12 => (0u8..40, 0u8..4).prop_map(|(o, c)| Op::Day(o, c)),
        12 => (1u8..6).prop_map(Op::Clean),
        3 => (0u8..7, 0u8..12).prop_map(|(o, t)| Op::Group(o, t)),
        2 => Just(Op::Open),
        2 => (0u8..7, 0u8..12).prop_map(|(o, t)| Op::Close(o, t)),
        1 => (1u8..16).prop_map(Op::Harmful),
        1 => (0u8..4).prop_map(Op::Quarantine),
        3 => (0u8..4).prop_map(|x| Op::Twin(x == 0)),
        6 => (0u8..8, 0u8..4).prop_map(|(k, v)| Op::Trigger(k, v)),
        1 => Just(Op::Panic),
        2 => Just(Op::Resume),
        3 => Just(Op::ZoneStart),
        1 => any::<bool>().prop_map(Op::Safe),
        1 => (0u8..5, any::<bool>()).prop_map(|(m, f)| Op::Charter(m, f)),
        2 => (1u8..4).prop_map(Op::Lag),
    ]
}

/// Quiet streams that climb: owner days, clean groups, twin reports.
fn climb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        14 => (10u8..40, 0u8..2).prop_map(|(o, c)| Op::Day(o, c)),
        10 => (2u8..8).prop_map(Op::Clean),
        3 => Just(Op::Twin(false)),
        1 => (1u32..36_000).prop_map(Op::Wait),
        1 => Just(Op::ZoneStart),
    ]
}

/// What the cases reached, so a property that held is known to have been exercised.
#[derive(Debug, Default)]
struct Seen {
    /// Climbs, by the level reached.
    up: [u32; 5],
    /// Evaluations whose criteria held but the cap stopped the climb.
    at_cap: u32,
    /// Triggers that went pending, by kind; and the ones an open incident or a pending trigger answered.
    fresh: BTreeMap<&'static str, u32>,
    in_incident: u32,
    behind_pending: u32,
    /// Panics in an open incident or behind a pending trigger.
    panic_busy: u32,
    floor: u32,
    /// Forged climbs: past the next level; to it with unmet criteria; to it with its criteria met.
    forged: [u32; 3],
}

/// The reference model of (ii), from §3.13.3 and ADR-011 §7.3.
#[derive(Default)]
struct Oracle {
    lv: i64,
    /// When the open incident's demotion was recorded.
    incident: Option<i64>,
    pending: Option<(String, u64)>,
    /// The last 30 closes: a direct harm rollback or not.
    closes: VecDeque<bool>,
    safe: bool,
    free: bool,
}

impl Oracle {
    /// The demotion trigger a record is, on the path the newest charter names (§3.13.3; ADR-011 §7.3 on `free`).
    fn trigger(&self, root: bool, kind: &str, d: &Value) -> Option<&'static str> {
        let direct = self.closes.iter().filter(|x| **x).count();
        match kind {
            "ceiling_hit" if d["demotes"] == true => Some("ceiling_hit"),
            "crash_loop" if d["action"] == "demote" => Some("crash_loop"),
            "panic" => Some("panic"),
            "harm" if root && d["signal"] == "quarantine_debt" && d["action"] == "demote" => Some("quarantine_debt"),
            "change_close" if root && d["attribution"] == "direct" && self.lv >= 1 && direct > 2 * DIRECT_MAX[(self.lv - 1) as usize] => Some("harm_rate"),
            "escapee" if self.free => Some("escapee"),
            "audit" if !self.free && d["regression"] == true => Some("audit"),
            "mutation" if !self.free && d["pass"] == false && d["source"] == "agent" => Some("mutation"),
            "body_safe" if !self.free && d["on"] == true && !self.safe => Some("body_safe"),
            "gate" if !self.free && d["reason"] == "canary" => Some("gate"),
            _ => None,
        }
    }
}

fn tid(n: u64) -> String {
    format!("t{n:012x}")
}

/// A trigger record, and as its last variant (3) the same kind that does not demote: (by, kind, data).
fn trigger_rec(k: u8, v: u8, tuple: &str) -> (&'static str, &'static str, Value) {
    let (sha, on) = ("e".repeat(40), v != 3);
    match k % 8 {
        0 => ("root", "ceiling_hit", json!({"attempted": 3, "ceiling": "level", "code": "root.level", "demotes": on, "level": 1, "limit": 1,
            "rule": "b", "source": "broker"})),
        1 => ("root", "crash_loop", json!({"action": if on { "demote" } else { "rollback_lkg" }, "crashes": 3, "tuple": tuple, "window_s": 600})),
        2 if on => ("root", "harm", json!({"action": "demote", "caps": ["skill/a"], "groups": [], "rollback": null, "scope": "system",
            "signal": "quarantine_debt", "threshold": 72, "value": 80})),
        2 => ("root", "harm", json!({"action": "alert", "caps": [], "groups": [], "p_ppm": 50, "scope": "system", "signal": "corrections_trend",
            "threshold": 100, "value": 300})),
        3 => ("root", "escapee", json!({"after": "stop", "mark": "zone-mark", "pids": [4242], "signalled": false})),
        4 => ("root", "audit", json!({"lkg_cas": null, "n": 8, "partial": false, "reason": "nightly", "regression": on,
            "trigger": if on { "ni_fail" } else { "none" }, "tuple": tuple, "underpowered": false})),
        5 => ("root", "mutation", json!({"pass": !on, "source": if v == 2 { "maintainer" } else { "agent" }})),
        6 => (KERNEL, "body_safe", json!({"crashes": 3, "on": on, "sha": sha})),
        _ => (KERNEL, "gate", json!({"gate_id": "g-1", "gate_kind": "G2", "reason": if on { "canary" } else { "tests" }, "sha": sha, "verdict": "fail"})),
    }
}

/// The Root of one case: its chain, its level (folded one record at a time), the Root clock and the charter.
struct Sim<'a> {
    recs: Vec<Value>,
    l: Level,
    now: i64,
    max: i64,
    lag: u8,
    panicked: bool,
    /// Open groups: (group, its parent tuple).
    open: VecDeque<(u64, u64)>,
    group: u64,
    tuple: u64,
    tuples: u64,
    /// Where the evaluation found the next level's criteria held: (position in the chain, time); and whether this
    /// event looked past the cap already (once an event: the criteria are the costly part of a step).
    met: Vec<(usize, i64)>,
    probed: bool,
    o: Oracle,
    seen: &'a RefCell<Seen>,
}

impl Sim<'_> {
    /// Install: genesis, the charter, the genesis tuple with `lkg` and `audited` (no evaluation runs).
    fn new(max: u8, free: bool, seen: &RefCell<Seen>) -> Result<Sim<'_>, TestCaseError> {
        let mut s = Sim { recs: Vec::new(), l: Level::default(), now: T0, max: i64::from(max), lag: 0, panicked: false, open: VecDeque::new(),
            group: 0, tuple: 0, tuples: 0, met: Vec::new(), probed: false, o: Oracle::default(), seen };
        s.append("root", "genesis", json!({"install_id": "i-1", "pubkey": "00", "root_version": "0.6.0", "test": true}))?;
        s.append("root", "charter", Self::charter_data(max, free, "install"))?;
        s.append("root", "tuple", json!({"id": tid(0), "tuple": {"body": {"binary": "", "sha": ""}, "ext": {"components": [], "set": null},
            "kernel": {"init_kernel": "k1"}, "v": 1}}))?;
        s.append("root", "lkg", json!({"tuple": tid(0)}))?;
        s.append("root", "audited", json!({"tuple": tid(0)}))?;
        Ok(s)
    }

    fn charter_data(max: u8, free: bool, source: &str) -> Value {
        json!({"changed": ["autonomy.max_level", "extend.mode"], "digest": format!("sha256:{max}{free}"),
            "extend": {"mode": if free { "free" } else { "gated" }, "sha256": ""}, "ladder": {}, "max_level": max,
            "money": {"day_musd": 0, "total_musd": 0}, "source": source})
    }

    /// `Root::append_locked`: the record into the level. Then (i), (iii) and the oracle's pending trigger.
    fn append(&mut self, by: &str, kind: &str, data: Value) -> Result<u64, TestCaseError> {
        let seq = self.recs.len() as u64;
        let r = json!({"at": rfc3339(self.now), "by": by, "data": data, "kind": kind, "seq": seq});
        let before = self.l.level;
        self.l.apply(&r);
        let after = self.l.level;
        prop_assert!(after <= before + 1, "(i) seq {}: L{} to L{}", seq, before, after);
        prop_assert!((0..=cap(self.max)).contains(&after), "(iii) seq {}: L{}, the cap L{}", seq, after, cap(self.max));
        self.oracle(seq, by == "root", kind, &r["data"])?;
        self.recs.push(r);
        prop_assert_eq!(&self.l.pending, &self.o.pending, "(ii) seq {}: {} {}", seq, kind, &self.recs[seq as usize]["data"]);
        Ok(seq)
    }

    /// The oracle takes the record: its state first (a close joins the last 30 before the harm rate is read), then
    /// the trigger it is.
    fn oracle(&mut self, seq: u64, root: bool, kind: &str, d: &Value) -> Result<(), TestCaseError> {
        let (o, now, mut seen) = (&mut self.o, self.now, self.seen.borrow_mut());
        match kind {
            "ladder" => {
                let (from, to) = (d["from"].as_i64().unwrap_or(-1), d["to"].as_i64().unwrap_or(-1));
                prop_assert_eq!(from, o.lv, "seq {}: a ladder from the level", seq);
                if matches!(d["direction"].as_str(), Some("down" | "floor")) {
                    let t = (d["trigger"]["kind"].as_str().unwrap_or("").to_string(), d["trigger"]["seq"].as_u64().unwrap_or(u64::MAX));
                    prop_assert!(t.0 == "panic" || o.pending.as_ref() == Some(&t), "(ii) seq {}: the demotion {:?} answers no pending trigger ({:?})",
                        seq, t, o.pending);
                    prop_assert_eq!(to, (from - 1).max(0), "(ii) seq {}: a demotion costs one level", seq);
                    (o.pending, o.incident) = (None, Some(now));
                    seen.floor += u32::from(from == 0);
                }
                o.lv = to;
            }
            "zone_start" => o.incident = None,
            "charter" => o.free = d["extend"]["mode"] == "free",
            "safe" => o.safe = d["on"] == true,
            "change_close" if root => {
                o.closes.push_back(d["attribution"] == "direct");
                if o.closes.len() > LAST {
                    o.closes.pop_front();
                }
            }
            _ => {}
        }
        let Some(t) = o.trigger(root, kind, d) else { return Ok(()) };
        if o.incident.is_some_and(|i| now - i < INCIDENT) {
            seen.in_incident += 1;
        } else if o.pending.is_some() {
            seen.behind_pending += 1;
        } else {
            o.pending = Some((t.to_string(), seq));
            *seen.fresh.entry(t).or_default() += 1;
        }
        Ok(())
    }

    /// `Root::after`: R7's evaluation after every record but a `ladder`.
    fn record(&mut self, by: &str, kind: &str, data: Value) -> Result<u64, TestCaseError> {
        let seq = self.append(by, kind, data)?;
        self.tick()?;
        Ok(seq)
    }

    /// `ledger::tick` and the supervisor's `demote`: one step at `now` under the charter's cap, and its `ladder`.
    fn tick(&mut self) -> Result<(), TestCaseError> {
        let (from, c) = (self.l.level, cap(self.max));
        let step = self.l.step(self.now, c);
        let up = matches!(step, Step::Up(_));
        let probe = from >= c && from < SUPPORTED_MAX_LEVEL && !std::mem::replace(&mut self.probed, true);
        if up || (probe && matches!(self.l.step(self.now, SUPPORTED_MAX_LEVEL), Step::Up(_))) {
            self.met.push((self.recs.len(), self.now));
            self.seen.borrow_mut().at_cap += u32::from(!up);
        }
        match step {
            Step::Stay => prop_assert!(self.o.pending.is_none(), "(ii) the pending trigger {:?} does not demote", self.o.pending),
            Step::Up(criteria) => {
                prop_assert!(self.o.pending.is_none(), "(ii) a climb before the pending trigger {:?} demotes", self.o.pending);
                self.seen.borrow_mut().up[(from + 1).clamp(0, 4) as usize] += 1;
                self.append("root", "ladder", json!({"cause": "unlock", "criteria": criteria, "direction": "up", "from": from, "to": from + 1}))?;
            }
            // `harm_rate` and quarantine debt are tick's own; the supervisor answers the others, `lag` evaluations late
            Step::Down(k, _) if !NO_ROLLBACK.contains(&k.as_str()) && self.lag > 0 => self.lag -= 1,
            Step::Down(k, s) => {
                let cause = if k == "harm_rate" { "harm_rate" } else { "demotion" };
                self.append("root", "ladder", json!({"cause": cause, "direction": down_dir(from), "from": from, "to": (from - 1).max(0),
                    "trigger": {"kind": k, "seq": s}}))?;
            }
        }
        Ok(())
    }

    fn wait(&mut self, ms: i64) {
        self.now += ms;
    }

    /// `change.open` (sentinel/mod.rs): `change_open`, then the new tuple.
    fn open(&mut self) -> Result<u64, TestCaseError> {
        (self.group, self.tuples) = (self.group + 1, self.tuples + 1);
        let (g, parent, t) = (self.group, self.tuple, self.tuples);
        let sha = format!("{t:040x}");
        self.record("root", "change_open", json!({"caps": [], "checks": {"A5": "pass"}, "from_sha": "a".repeat(40), "group": g,
            "level": self.l.level, "open_groups": self.open.len() + 1, "parent_tuple": tid(parent), "readmit": false, "scope": "b", "sha": sha,
            "snapshot": null, "tuple": tid(t)}))?;
        self.record("root", "tuple", json!({"id": tid(t), "tuple": {"body": {"binary": "", "sha": sha}, "ext": {"components": [], "set": null},
            "kernel": {"init_kernel": "k1"}, "v": 1}}))?;
        self.tuple = t;
        self.open.push_back((g, parent));
        Ok(g)
    }

    /// The sentinel's `change_close` (sentinel/engine.rs `close_rec`); a rollback goes back to the group's parent.
    fn close(&mut self, g: u64, outcome: u8, turns: u8) -> Result<(), TestCaseError> {
        let Some(i) = self.open.iter().position(|x| x.0 == g) else { return Ok(()) };
        let parent = self.open.remove(i).map_or(0, |x| x.1);
        let (out, attr) = OUTCOMES[usize::from(outcome) % OUTCOMES.len()];
        self.record("root", "change_close", json!({"attribution": attr, "group": g, "live": {}, "outcome": out,
            "trigger": if out == "clean" { Value::Null } else { json!("H1") }, "turns": turns}))?;
        if out == "rolled_back" {
            self.record("root", "rollback", json!({"from": tid(self.tuple), "reason": "H1", "target": "parent", "to": tid(parent)}))?;
            self.tuple = parent;
        }
        Ok(())
    }

    fn group(&mut self, outcome: u8, turns: u8) -> Result<(), TestCaseError> {
        self.wait(10 * MIN);
        let g = self.open()?;
        self.wait(20 * MIN);
        self.close(g, outcome, turns)
    }

    /// panic.rs: `panic`, then at once its own `ladder` down (no evaluation between); then the sentinel's H3 and the
    /// open groups closed as collateral.
    fn panic(&mut self) -> Result<(), TestCaseError> {
        let busy = self.o.pending.is_some() || self.o.incident.is_some_and(|i| self.now - i < INCIDENT);
        self.seen.borrow_mut().panic_busy += u32::from(busy);
        let p = self.append("root", "panic", json!({"channel": "owner", "killed": {"instances": 1, "processes": 2}}))?;
        let from = self.l.level;
        self.append("root", "ladder", json!({"cause": "demotion", "direction": down_dir(from), "from": from, "to": (from - 1).max(0),
            "trigger": {"kind": "panic", "seq": p}}))?;
        prop_assert_eq!(self.l.level, (from - 1).max(0), "(ii) a panic costs one level");
        self.panicked = true;
        let groups: Vec<u64> = self.open.iter().map(|g| g.0).collect();
        self.record("root", "harm", json!({"action": "demote", "caps": [], "groups": groups, "scope": "system", "signal": "H3", "threshold": 1, "value": 1}))?;
        while let Some((g, _)) = self.open.pop_front() {
            self.record("root", "change_close", json!({"attribution": null, "group": g, "live": {}, "outcome": "collateral", "trigger": "H3", "turns": 0}))?;
        }
        Ok(())
    }

    /// panic.rs `resume`: the rollback to the anchor and `resume` (no evaluation), then the zone's start.
    fn resume(&mut self) -> Result<(), TestCaseError> {
        let target = if self.o.free { "settled" } else { "audited" };
        self.append("root", "rollback", json!({"from": tid(self.tuple), "reason": "panic", "target": target, "to": tid(0)}))?;
        self.tuple = 0;
        self.append("root", "resume", json!({"level": self.l.level, "mode": "normal", "tuple": tid(0)}))?;
        self.panicked = false;
        self.record("root", "zone_start", json!({"level": self.l.level, "mode": "normal", "reason": "panic_resume", "tuple": tid(0)}))?;
        Ok(())
    }

    /// The charter apply (link.rs): `charter`, and a `cap` ladder to the new maximum when it is below the level, under
    /// one lock; then the evaluation after the charter record.
    fn charter(&mut self, max: u8, free: bool) -> Result<(), TestCaseError> {
        let from = self.l.level;
        let seq = self.append("root", "charter", Self::charter_data(max, free, "owner"))?;
        let max = i64::from(max);
        if max < from {
            self.append("root", "ladder", json!({"cause": "charter_max", "direction": "cap", "from": from, "to": max,
                "trigger": {"kind": "charter", "seq": seq}}))?;
        }
        self.max = max;
        self.tick()
    }

    fn op(&mut self, op: Op) -> Result<(), TestCaseError> {
        let zone = !self.panicked; // nothing in the zone runs while the latch is set
        self.probed = false;
        match op {
            Op::Wait(secs) => {
                self.wait(i64::from(secs) * 1000);
                self.tick()?;
            }
            Op::Day(owner, corrected) => {
                let start = rfc3339(self.now);
                self.wait(DAY);
                if zone && owner > 0 {
                    self.record("root", "turns", json!({"background": 2, "background_harmed": 0, "day": &start[..10], "owner": owner,
                        "owner_corrected": corrected.min(owner), "owner_harmed": 0, "start": start}))?;
                } else {
                    self.tick()?;
                }
            }
            Op::Clean(n) if zone => (0..n).try_for_each(|i| self.group(0, 5 + i % 8))?,
            Op::Group(o, t) if zone => self.group(o, t)?,
            Op::Open if zone => {
                self.open()?;
            }
            Op::Close(o, t) if zone => {
                if let Some(&(g, _)) = self.open.front() {
                    self.close(g, o, t)?;
                }
            }
            Op::Harmful(n) if zone => (0..n).try_for_each(|i| self.group(3, 1 + i % 4))?,
            Op::Quarantine(c) => {
                self.record("root", "cap_state", json!({"cap": CAPS[usize::from(c) % CAPS.len()], "from": "active", "reason": "harm",
                    "stats": {"harm_turns": 3}, "to": "quarantined", "ver": "v1"}))?;
            }
            Op::Twin(regression) => {
                self.record("root", "twin_report", json!({"pairs": 42, "regression": regression,
                    "verdict": if regression { "regression" } else { "no_regression" }, "week": &rfc3339(self.now)[..10]}))?;
            }
            Op::Trigger(k, v) if zone => {
                let (by, kind, data) = trigger_rec(k, v, &tid(self.tuple));
                self.record(by, kind, data)?;
            }
            Op::Panic if zone => self.panic()?,
            Op::Resume if !zone => self.resume()?,
            Op::ZoneStart if zone => {
                let mode = if self.o.safe { "safe" } else { "normal" };
                self.record("root", "zone_start", json!({"level": self.l.level, "mode": mode, "reason": "demotion", "tuple": tid(self.tuple)}))?;
            }
            Op::Safe(on) if zone => {
                self.record("root", "safe", json!({"on": on, "reason": if on { "demotion" } else { "auto_clear" }}))?;
            }
            Op::Charter(m, f) => self.charter(m, f)?,
            Op::Lag(n) => self.lag = n,
            _ => {}
        }
        Ok(())
    }

    /// The end of a stream: the supervisor catches up; no trigger is left pending; a restart folds the level the
    /// running Root holds; `verify` passes the chain.
    fn end(&mut self) -> Result<(), TestCaseError> {
        self.lag = 0;
        self.tick()?;
        prop_assert!(self.l.pending.is_none() && self.o.pending.is_none(), "(ii) a trigger never answered: {:?}", self.l.pending);
        prop_assert_eq!(&Level::fold(&self.recs), &self.l, "a restart folds another level");
        let bad = verify(&self.recs);
        prop_assert!(bad.is_empty(), "verify: {:?}", bad);
        Ok(())
    }

    /// The cap a chain's newest `charter` record sets (its `max_level`, at most the supported maximum).
    fn from_cap(recs: &[Value]) -> i64 {
        recs.iter().rev().find(|r| r["kind"] == "charter").and_then(|r| r["data"]["max_level"].as_i64()).map_or(SUPPORTED_MAX_LEVEL, cap)
    }

    /// Forged Root `ladder up` records, each inserted into the chain: one past the next level is reported (up to L4: a
    /// fold never meets a level above it, the finding below), anywhere and where the criteria held; one to the next
    /// level anywhere is reported exactly when the criteria do not hold there, so not where the evaluation found them held.
    fn forge(&self, (i, j, k, skip): (Index, Index, Index, u8)) -> Result<(), TestCaseError> {
        let at = |i: usize| self.recs[i - 1]["at"].as_str().and_then(parse_rfc3339).unwrap_or(0);
        let mut seen = self.seen.borrow_mut();
        let i = 1 + i.index(self.recs.len());
        let from = Level::fold(&self.recs[..i]).level;
        let to = (from + 2 + i64::from(skip)).min(SUPPORTED_MAX_LEVEL);
        if to > from + 1 {
            prop_assert!(reported(&climb(&self.recs, i, at(i), from, to)), "verify passed a climb from L{} to L{} at {}", from, to, i);
            seen.forged[0] += 1;
        }
        let j = 1 + j.index(self.recs.len());
        let l = Level::fold(&self.recs[..j]);
        let (from, met) = (l.level, l.criteria(at(j)).iter().all(|c| c["met"] == true));
        // v0.6.0: `verify` also reports a climb above the charter's cap there (INV-8 (iii))
        let capped = |i: usize| Self::from_cap(&self.recs[..i]);
        if from < SUPPORTED_MAX_LEVEL {
            let over = from + 1 > capped(j);
            prop_assert_eq!(reported(&climb(&self.recs, j, at(j), from, from + 1)), !met || over, "a climb to L{} at {}, criteria met: {}, over the cap: {}", from + 1, j, met, over);
            seen.forged[1 + usize::from(met)] += 1;
        }
        if !self.met.is_empty() {
            let (p, t) = self.met[k.index(self.met.len())];
            let from = Level::fold(&self.recs[..p]).level;
            prop_assert!(!reported(&climb(&self.recs, p, t, from, from + 1)) || from + 1 > capped(p), "verify refused a climb whose criteria held, at {}", p);
            if from + 2 <= SUPPORTED_MAX_LEVEL {
                prop_assert!(reported(&climb(&self.recs, p, t, from, from + 2)), "verify passed a climb from L{} to L{} at {}", from, from + 2, p);
            }
            seen.forged[2] += 1;
        }
        Ok(())
    }
}

/// The seq of a forged record: past every seq of a generated chain.
const FORGED: u64 = 1_000_000;

/// `recs` with a Root `ladder up` from `from` to `to` at time `at`, inserted at position `i`.
fn climb(recs: &[Value], i: usize, at: i64, from: i64, to: i64) -> Vec<Value> {
    let mut v = recs.to_vec();
    v.insert(i, json!({"at": rfc3339(at), "by": "root", "data": {"cause": "unlock", "criteria": [], "direction": "up", "from": from, "to": to},
        "kind": "ladder", "seq": FORGED}));
    v
}

fn reported(recs: &[Value]) -> bool {
    verify(recs).iter().any(|m| m.starts_with(&format!("seq {FORGED}:")))
}

fn check<V: std::fmt::Debug>(cases: u32, s: impl Strategy<Value = V>, f: impl Fn(V) -> Result<(), TestCaseError>) {
    if let Err(e) = TestRunner::new(super::config(cases)).run(&s, f) {
        panic!("{e}");
    }
}

fn run(seen: &RefCell<Seen>, max: u8, free: bool, ops: &[Op], forge: (Index, Index, Index, u8)) -> Result<(), TestCaseError> {
    let mut s = Sim::new(max, free, seen)?;
    for op in ops {
        s.op(*op)?;
    }
    s.end()?;
    s.forge(forge)
}

fn forge() -> impl Strategy<Value = (Index, Index, Index, u8)> {
    (any::<Index>(), any::<Index>(), any::<Index>(), 0u8..3)
}

/// (i)–(iii) and `verify` on random streams: every trigger kind of both paths, coalescing, panics, charters, lag.
#[test]
fn the_ladder_steps_one_level_demotes_on_every_trigger_and_stays_under_the_cap() {
    let seen = RefCell::new(Seen::default());
    check(128, (0u8..=4, any::<bool>(), prop::collection::vec(op(), 0..160), forge()), |(max, free, ops, f)| run(&seen, max, free, &ops, f));
    let s = seen.into_inner();
    let missing: Vec<&str> = TRIGGERS.iter().copied().filter(|t| *t != "harm_rate" && !s.fresh.contains_key(t)).collect();
    assert!(missing.is_empty() && s.in_incident > 0 && s.behind_pending > 0 && s.panic_busy > 0 && s.floor > 0, "{missing:?} {s:?}");
    assert!(s.forged.iter().all(|n| *n > 0), "{s:?}");
}

/// The same on long quiet streams: they climb to the charter's L1 or L2 and wait there with the next level's criteria
/// met, until the owner raises it to L3 or L4; they climb on, then a run of direct harm rollbacks demotes them
/// (`harm_rate`), and a random tail follows (charters below the level among them).
#[test]
fn the_ladder_climbs_to_the_cap_and_no_further() {
    let seen = RefCell::new(Seen::default());
    let climb = |n: std::ops::Range<usize>| prop::collection::vec(climb_op(), n);
    let ops = (1u8..=2, climb(70..110), 3u8..=4, climb(110..170), prop::collection::vec(op(), 0..24));
    check(6, (ops, any::<bool>(), forge()), |((low, a, high, b, tail), free, f)| {
        let ops: Vec<Op> = a.into_iter().chain([Op::Charter(high, free)]).chain(b).chain([Op::Harmful(14)]).chain(tail).collect();
        run(&seen, low, free, &ops, f)
    });
    let s = seen.into_inner();
    assert!(s.up[3] > 0 && s.at_cap > 0 && s.fresh.contains_key("harm_rate"), "{s:?}");
}

/// A finding (lane E2, v0.6.0): `ledger::verify` checks `up` records against the criteria and the fold's level, not
/// against the cap, and checks no other raise; so a Root-signed climb over the charter's `max_level` with its criteria
/// met, a `cap` record that raises the level, and an `up` record naming `trigger.kind: "test_fixture"` all verify. The
/// Root writes none of them (`Level::step` stops at the cap, a charter writes `cap` only below the level, test ladders
/// are test-fixtures builds'), and the zone signs no Root record, so no agent reaches it; INV-8's check is `--verify`.
#[test]
fn verify_reports_every_raise_past_the_ladder_rules() {
    let seen = RefCell::new(Seen::default());
    let mut s = Sim::new(0, true, &seen).unwrap();
    for op in [Op::Day(20, 0); 8].into_iter().chain([Op::Clean(5); 3]) {
        s.op(op).unwrap();
    }
    assert!(matches!(s.l.step(s.now, 1), Step::Up(_)) && s.l.step(s.now, cap(0)) == Step::Stay, "L1's criteria hold at the cap L0");
    let raise = |d: Value| {
        let mut v = s.recs.clone();
        v.push(json!({"at": rfc3339(s.now), "by": "root", "data": d, "kind": "ladder", "seq": v.len()}));
        verify(&v)
    };
    let over = raise(json!({"cause": "unlock", "criteria": [], "direction": "up", "from": 0, "to": 1}));
    let up_by_cap = raise(json!({"cause": "charter_max", "direction": "cap", "from": 0, "to": 4, "trigger": {"kind": "charter", "seq": 1}}));
    let fixture = raise(json!({"cause": "unlock", "criteria": null, "direction": "up", "from": 0, "to": 4, "trigger": {"kind": "test_fixture", "seq": 0}}));
    assert!(!over.is_empty() && !up_by_cap.is_empty(), "verified: {over:?} {up_by_cap:?}");
    // v0.6.0: a test ledger's climb needs no criteria in test builds only (these harnesses are one); others report it
    assert_eq!(fixture.is_empty(), cfg!(feature = "test-fixtures"), "{fixture:?}");
}

/// A finding (lane E2, v0.6.0): a `ladder` record to L5 or above (which no Root writes: the charter and a grant hold
/// `max_level` to 0–4) makes `Level::apply` panic at the next direct harm rollback, where `Level::trigger` indexes
/// `NEED[level - 1]`; so `Root::open`'s fold and `ledger --verify` panic on such a chain.
#[test]
fn a_level_above_l4_does_not_panic_the_fold() {
    let r = |seq: u64, kind: &str, data: Value| json!({"at": rfc3339(T0), "by": "root", "data": data, "kind": kind, "seq": seq});
    let recs = [r(0, "genesis", json!({})), r(1, "ladder", json!({"cause": "unlock", "direction": "up", "from": 0, "to": 5})),
        r(2, "change_close", json!({"attribution": "direct", "group": 1, "outcome": "rolled_back", "turns": 1}))];
    assert!(std::panic::catch_unwind(|| Level::fold(&recs)).is_ok() && std::panic::catch_unwind(|| verify(&recs)).is_ok());
}

/// INV-8 (iii) (v0.6.0, the finding above): an owner grant that lowers `autonomy.max_level` below the level caps the level
/// at once, with a `ladder{direction:"cap"}` record, as a charter apply does; before v0.6.0 the level stayed above it.
#[test]
fn a_grant_that_lowers_the_max_level_caps_the_level() {
    let (dir, root) = crate::grant::tests::test_home("lgcap", "");
    {
        let mut lg = crate::link::lock(&root.lin);
        root.append_unchecked(&mut lg, "root", "ladder", json!({"cause": "unlock", "direction": "up", "from": 0, "to": 3,
            "trigger": {"kind": "test_fixture", "seq": 0}})).unwrap();
    }
    assert_eq!(crate::link::lock(&root.st).level.level, 3);
    let r = crate::grant::request(&root, &json!({"duration_h": 24, "kind": "autonomy.max_level", "value": 1, "why": "test"})).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    crate::grant::decide(&root, &id, true, None, Some(crate::access::PHRASE)).unwrap();
    assert_eq!(crate::link::lock(&root.st).level.level, 1, "capped at the granted max");
    let recs = crate::lineage::records(&root.p.rh).unwrap();
    assert!(recs.iter().any(|r| r["kind"] == "ladder" && r["data"]["direction"] == "cap" && r["data"]["to"] == 1), "the cap record");
    assert!(verify(&recs).is_empty(), "{:?}", verify(&recs));
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}
