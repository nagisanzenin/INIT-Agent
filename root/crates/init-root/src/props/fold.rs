//! INV-7 and FG-2 (docs/foundations.md §5, §7): the differential ("self-composition") test of the folds. One run is a
//! lineage of Root records (`by:"root"`) shaped as their writers shape them; the other is the same records, at the same
//! seq and time, interleaved with kernel-signed records (`by:"kernel:<12 hex>"`) of the kinds a kernel can append
//! (`kinds::KERNEL` and `x_*`, each accepted by `check_kernel`): inserted, removed, or altered into other kernel records.
//! In (b) and (d) they also carry the Root kinds those folds read only when `by == "root"`, as defense beyond (f).
//! Equal across the runs: (a) the pointers (`Ptrs::apply`, `snapshot::settled_of`), (b) the level, its climb criteria
//! and the rest of its fold, (c) the cap table and its quarantines, (d) goal `met`; and (b) the next step is the same
//! or a demotion (a gated-path `gate` canary or `body_safe`: the agent can only make the system more cautious).
//! (e): a Root that took the records one at a time (a Root record into the level, the pointers and the cap table,
//! `Root::append_locked`; a kernel record into the level only, `lineage::kernel_append`), restarted anywhere, holds
//! what a restart folds from the whole chain (`Root::open`). (f), the premise: `check_kernel` refuses every Root kind.
//!
//! Folds that read a record without `by == "root"`, each only for Root kinds, so no kernel record reaches them by (f):
//! `Ptrs::apply` (all its kinds), `Level::apply` (`ladder`, `charter`, `safe`, `panic`, `resume`, `zone_start`,
//! `genesis`; the counters' `zone_exit`, `rollback`, `kernel_upgrade`; the triggers `ceiling_hit`, `crash_loop`,
//! `panic`, `escapee`, `audit`, `mutation`), `snapshot::settled_of` (all its kinds), `goal::met_check`'s
//! `card_reading` filter. The any-kind variant of (a) shows that a kernel-signed pointer kind moves no pointer (v0.6.0,
//! the pointer core; before it a kernel-signed `lkg` moved `Ptrs`).

use crate::extend::Extend;
use crate::goal::{Goal, Pred, met_check};
use crate::ledger::{Level, Step};
use crate::lineage::{KernelCtx, kinds};
use crate::snapshot::settled_of;
use crate::ptr::Core;
use crate::util::rfc3339;
use proptest::prelude::*;
use proptest::test_runner::{TestCaseError, TestRunner};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::BTreeSet;

const T0: i64 = 1_893_456_000_000; // 2030-01-01T00:00:00Z
const DAY: i64 = 86_400_000;
const BY: [&str; 2] = ["kernel:0123456789ab", "kernel:fedcba987654"];
const CAPS: [&str; 4] = ["skill/a", "skill/b", "ext/c", "tool/d"];

/// The pointer fold under test, through one helper (E2 ptr core redirects it to ptr.rs), and its one-record step.
/// The Root's pointer state: the pointer core (ptr.rs), the whole of it, not only the view.
fn pointers(recs: &[Value]) -> Core {
    Core::fold(recs)
}
fn pointer_apply(p: &mut Core, r: &Value) {
    p.apply(r)
}

/// Root kinds and their weight in a generated lineage.
const ROOT_GEN: [(&str, usize); 31] = [("turns", 6), ("tuple", 5), ("lkg", 4), ("audited", 2), ("settled", 2), ("twin", 1),
    ("rollback", 3), ("change_open", 5), ("change_close", 5), ("ladder", 3), ("cap_state", 4), ("cap_use", 1), ("twin_report", 2),
    ("panic", 1), ("resume", 1), ("safe", 1), ("charter", 1), ("zone_start", 2), ("harm", 2), ("card_reading", 8), ("goal", 1),
    ("goal_predict", 1), ("goal_outcome", 1), ("crash_loop", 1), ("ceiling_hit", 1), ("escapee", 1), ("audit", 1), ("mutation", 1),
    ("zone_exit", 1), ("kernel_upgrade", 1), ("root_start", 1)];

fn root_kinds() -> Vec<&'static str> {
    ROOT_GEN.iter().flat_map(|(k, w)| std::iter::repeat_n(*k, *w)).collect()
}

/// What a kernel can append: every `KERNEL` kind, and `x_*` kinds named after Root ones.
fn kernel_kinds() -> Vec<&'static str> {
    kinds::KERNEL.iter().map(|k| k.0).chain(["x_lkg", "x_tuple", "x_ladder", "x_card_reading"]).collect()
}

/// Any kind at all, the Root's included (the any-kind variants).
fn any_kinds() -> Vec<&'static str> {
    root_kinds().into_iter().chain(kernel_kinds()).collect()
}

/// What a kernel can append, and the Root kinds a fold reads only when `by == "root"`, with their Root data (defense
/// beyond (f): a kernel-signed copy of such a record moves nothing).
fn guarded(root: &[&'static str]) -> Vec<&'static str> {
    kernel_kinds().into_iter().chain(root.iter().copied()).collect()
}
/// `Level::apply` and `Level::trigger` check `by` on these; `goal::undone` on these.
const LEVEL_GUARDED: [&str; 6] = ["turns", "harm", "change_open", "change_close", "cap_state", "twin_report"];
const UNDONE_GUARDED: [&str; 4] = ["change_open", "change_close", "tuple", "rollback"];

fn pick<'a>(xs: &[&'a str], i: u8) -> &'a str {
    xs[usize::from(i) % xs.len()]
}
fn tid(i: u8) -> String {
    format!("t{:012x}", u64::from(i % 6) * 0x0101_0101)
}
/// Eight commit ids; changes and tuples use the first four, so the readings of the other four are never undone.
fn sha(i: u8) -> String {
    pick(&["a", "b", "c", "d", "e", "f", "0", "1"], i).repeat(40)
}

/// A Root record's data as its writer shapes it (tuple.rs, sentinel/, ledger.rs, extend/, goal.rs, twin.rs, sup.rs,
/// panic.rs, sealed/, link.rs), from six bytes; `at` is its time.
fn root_data(kind: &str, p: [u8; 6], at: i64) -> Value {
    let [a, b, c, d, e, f] = p;
    let lv = i64::from(a % 5);
    match kind {
        "turns" => {
            let start = rfc3339(at - DAY);
            json!({"background": b % 4, "background_harmed": 0, "day": &start[..10], "owner": a % 40, "owner_corrected": c % 4,
                "owner_harmed": d % 2, "start": start})
        }
        "tuple" => {
            let mut v = json!({"id": tid(a), "tuple": {"body": {"binary": "", "sha": sha(b % 4)}, "ext": {"components": [], "set": null},
                "kernel": {"init_kernel": pick(&["k1", "k2"], c)}, "v": 1}});
            if d % 6 == 0 {
                v["upgrade"] = json!({"from": "0.5.6", "id": "u-1", "to": "0.6.0"});
            }
            v
        }
        "lkg" => match b % 5 {
            0 => json!({"reason": "owner_rollback", "tuple": tid(a), "undo": tid(c)}),
            1 => json!({"tuple": tid(a), "upgrade": "u-1"}),
            _ => json!({"tuple": tid(a)}),
        },
        "audited" | "settled" => match b % 4 {
            0 => json!({"from": tid(c), "skipped": "its tuple file is missing from the store", "tuple": null, "upgrade": "u-1"}),
            _ => json!({"tuple": tid(a)}),
        },
        "twin" => json!({"reason": "freeze", "snapshot": null, "tuple": tid(a)}),
        "rollback" => json!({"from": tid(a), "reason": pick(&["demotion", "rollback_system", "H1", "panic"], b),
            "target": pick(&["lkg", "settled", "audited", "genesis", "parent", "pre_upgrade"], c), "to": tid(d), "upgrade": "u-1"}),
        "change_open" => json!({"caps": [{"evidence": pick(&["root", "zone"], e), "id": pick(&CAPS, a), "op": pick(&["add", "modify", "remove", "baseline"], f),
            "prev_ver": null, "ver": pick(&["v1", "v2"], b)}], "checks": {"A5": "pass"}, "from_sha": sha(a % 4), "group": b % 6, "level": lv,
            "open_groups": 1, "parent_tuple": tid(c), "readmit": false, "scope": "b", "sha": sha(d % 4), "snapshot": null, "tuple": tid(e)}),
        "change_close" => json!({"attribution": ([json!(null), json!("direct"), json!("suspect")][usize::from(c % 3)]), "group": a % 6, "live": {},
            "outcome": pick(&["clean", "clean", "quiet", "flagged", "rolled_back", "collateral"], b), "trigger": null, "turns": d % 12}),
        "ladder" => {
            let down = json!({"cause": "demotion", "direction": crate::ledger::down_dir(lv), "from": lv, "to": (lv - 1).max(0),
                "trigger": {"kind": pick(&["panic", "ceiling_hit", "crash_loop", "gate", "audit"], c), "seq": d}});
            match b % 3 {
                0 => json!({"cause": "unlock", "criteria": [], "direction": "up", "from": lv, "to": (lv + 1).min(4)}),
                1 => down,
                _ => json!({"cause": "charter_max", "direction": "cap", "from": lv, "to": i64::from(c % 5).min(lv), "trigger": {"kind": "charter", "seq": d}}),
            }
        }
        "cap_state" => json!({"cap": pick(&CAPS, a), "from": "active", "reason": pick(&["harm", "release", "decay", "archived"], c), "stats": null,
            "to": pick(&["quarantined", "quarantined", "cold", "archive_due", "archived", "active"], b), "ver": pick(&["v1", "v2"], d)}),
        "cap_use" => json!({"caps": [{"evidence": pick(&["root", "zone"], b), "harm_turns": c % 3, "id": pick(&CAPS, a), "last_turn_seq": d,
            "turns": e % 9, "uses": f % 9}], "day": &rfc3339(at)[..10]}),
        "twin_report" if a % 2 == 0 => json!({"regression": b % 3 == 0, "verdict": "no_regression", "week": &rfc3339(at)[..10]}),
        "twin_report" => json!({"cost": {"median_ratio_permille": 800 + u64::from(b) * 4}, "ended": {"cur": c % 50, "p_ppm": u64::from(d) * 1000, "twin": e % 50},
            "pairs": f % 80}),
        "panic" => json!({"channel": "owner", "killed": {"instances": a % 3, "processes": b % 5}}),
        "resume" => json!({"level": lv, "mode": "normal", "tuple": tid(b)}),
        "safe" => json!({"on": a % 2 == 0, "reason": "demotion"}),
        "charter" => json!({"changed": [], "digest": "sha256:00", "extend": {"mode": pick(&["free", "gated"], b), "sha256": ""}, "ladder": {},
            "max_level": lv, "money": {"day_musd": 0, "total_musd": 0}, "source": "owner"}),
        "zone_start" => json!({"level": lv, "mode": pick(&["normal", "safe"], b), "reason": "start", "tuple": tid(c)}),
        "harm" => json!({"action": pick(&["demote", "alert", "rollback_all"], a), "caps": [pick(&CAPS, c)], "groups": [d % 6], "scope": "system",
            "signal": pick(&["quarantine_debt", "corrections_trend", "H1", "H3", "H4"], b), "threshold": 1, "value": 1}),
        "card_reading" => {
            let verdict = pick(&["better", "better", "worse", "noise", "no_noise_floor"], d);
            json!({"action": pick(&["none", "none", "none", "none", "rollback", "cancelled", "closed"], a), "card": pick(&["cost_turn", "cost_turn", "wall_turn"], b),
                "delta_milli": i64::from(c) * 4000 - 600_000, "goal": pick(&["G-000001", "G-000001", "G-000002"], e), "mean_after_milli": i64::from(f) * 4000,
                "mean_before_milli": 600_000, "measure": "M-000001", "p_better_ppm": ([10u64, 4000, 400_000][usize::from(e % 3)]),
                "p_worse_ppm": ([10u64, 4000, 400_000][usize::from(f % 3)]),
                "prediction": ([json!("P-000001"), json!("P-000001"), json!("P-000002"), json!(null)][usize::from(c % 4)]),
                "registered": b % 8 != 0, "sha": sha(a / 6), "verdict": verdict, "z_permille": 0})
        }
        "goal" => json!({"event": "set", "id": "G-000001", "kind": "card:cost_turn"}),
        "goal_predict" => json!({"expect": "better", "goal": "G-000001", "goal_kind": "card:cost_turn", "id": "P-000001", "p_permille": 600, "sha": sha(a)}),
        "goal_outcome" => json!({"goal_kind": "card:cost_turn", "o": a % 2, "p_permille": 600, "prediction": "P-000001"}),
        "crash_loop" => json!({"action": pick(&["demote", "rollback_lkg", "halt"], a), "crashes": 3, "tuple": tid(b), "window_s": 600}),
        "ceiling_hit" => json!({"attempted": 3, "ceiling": pick(&["level", "parallel_bodies", "unwatched_change"], b), "code": "root.level",
            "demotes": a % 2 == 0, "rule": "b", "source": "broker"}),
        "escapee" => json!({"after": "stop", "mark": "zone-mark", "pids": [a], "signalled": false}),
        "audit" => json!({"lkg_cas": "moved", "n": 4, "partial": false, "regression": a % 3 == 0, "trigger": "none", "tuple": tid(b), "underpowered": false}),
        "mutation" => json!({"pass": a % 2 == 0, "source": pick(&["agent", "maintainer"], b)}),
        "zone_exit" => json!({"class": pick(&["crash", "stop", "exit"], a), "code": 1, "signal": null, "tuple": tid(b)}),
        "kernel_upgrade" => json!({"stage": pick(&["installed", "boot_fail", "probation_fail", "gog_fail", "prepared"], a)}),
        _ => json!({}),
    }
}

/// A kernel record's data: the fields `check_kernel` requires (typed where it types them), and, in half the records,
/// the fields the folds read with values they would act on, so a fold that took it for a Root record would move.
fn kernel_data(kind: &str, p: [u8; 6]) -> Value {
    let [a, b, c, d, e, f] = p;
    let mut o = Map::new();
    if f % 2 == 0 {
        for (k, v) in [("action", json!(pick(&["demote", "rollback_all"], a))), ("attribution", json!("direct")), ("card", json!("cost_turn")),
            ("caps", json!([{"evidence": "root", "id": pick(&CAPS, b), "op": "add", "ver": "v1"}])), ("cap", json!(pick(&CAPS, b))),
            ("demotes", json!(true)), ("direction", json!("up")), ("extend", json!({"mode": "free"})), ("from", json!(a % 5)),
            ("goal", json!("G-000001")), ("group", json!(b % 6)), ("id", json!(tid(c))), ("max_level", json!(4)), ("mean_after_milli", json!(0)),
            ("on", json!(d % 2 == 0)), ("outcome", json!("clean")), ("owner", json!(40)), ("prediction", json!("P-000001")),
            ("reason", json!(pick(&["canary", "tests"], e))), ("registered", json!(true)), ("regression", json!(e % 2 == 0)),
            ("sha", json!(sha(f / 2))), ("signal", json!("quarantine_debt")), ("start", json!(rfc3339(T0))), ("to", json!(tid(a))),
            ("tuple", json!(tid(b))), ("turns", json!(12)), ("verdict", json!("better"))]
        {
            o.insert(k.into(), v);
        }
    }
    let req = kinds::KERNEL.iter().find(|k| k.0 == kind).map_or(&[][..], |k| k.1);
    for &k in req {
        let v = match k {
            "lkg" | "on" => json!(c % 2 == 0),
            "components" => json!([]),
            "reason" => json!(pick(&["canary", "tests"], e)),
            "sha" => json!(sha(d)),
            _ => Value::Null,
        };
        o.entry(k).or_insert(v);
    }
    if kind == "owner" {
        let s = pick(&["accept", "bless", "reject"], a);
        o.insert("signal".into(), json!(s));
        o.insert("qid".into(), json!(format!("q-{s}")));
    }
    Value::Object(o)
}

/// The kernel context `check_kernel` takes: an owner line `/accept` (`/bless`, `/reject`) was relayed as `q-accept`.
fn ctx<T>(f: impl FnOnce(&KernelCtx) -> T) -> T {
    let deny = vec!["/Users/owner".to_string()];
    let relayed = |q: &str| q.strip_prefix("q-").map(|s| format!("/{s}"));
    f(&KernelCtx { build: "0123456789ab", deny: &deny, relayed: &relayed })
}

/// One generated record: a Root one, or a kernel one and the kernel record that replaces it in the altered run.
#[derive(Clone, Debug)]
enum Item {
    Root(&'static str, [u8; 6]),
    Kernel((&'static str, [u8; 6]), (&'static str, [u8; 6])),
}

/// Items with the time gap before each (seconds to a day).
fn items(n: usize, kernel: Vec<&'static str>) -> impl Strategy<Value = Vec<(Item, u8)>> {
    let k = prop::sample::select(kernel);
    let item = prop_oneof![
        3 => (prop::sample::select(root_kinds()), any::<[u8; 6]>()).prop_map(|(k, p)| Item::Root(k, p)),
        1 => ((k.clone(), any::<[u8; 6]>()), (k, any::<[u8; 6]>())).prop_map(|(a, b)| Item::Kernel(a, b)),
    ];
    prop::collection::vec((item, any::<u8>()), 0..n)
}

fn gap(g: u8) -> i64 {
    let g64 = i64::from(g);
    match g % 8 {
        0..=2 => g64 * 1000,
        3 | 4 => g64 * 60_000,
        5 | 6 => g64 * 450_000,
        _ => DAY,
    }
}

fn rec(seq: u64, at: i64, by: &str, kind: &str, data: Value) -> Value {
    json!({"at": rfc3339(at), "by": by, "data": data, "kind": kind, "seq": seq})
}

/// The runs of one case: `root` (the kernel records removed), `all` (inserted), `alt` (altered), the kernel records'
/// seqs, and the newest record's time.
struct Runs {
    root: Vec<Value>,
    all: Vec<Value>,
    alt: Vec<Value>,
    kernel: BTreeSet<u64>,
    end: i64,
}

/// `any`: a kernel record keeps the Root data shape of its kind (the any-kind variants).
fn runs(items: &[(Item, u8)], any: bool) -> Runs {
    let genesis = rec(0, T0, "root", "genesis", json!({"install_id": "i-1", "pubkey": "00", "root_version": "0.6.0", "test": true}));
    let (mut all, mut alt, mut kernel, mut at) = (vec![genesis.clone()], vec![genesis], BTreeSet::new(), T0);
    let k = |seq: u64, at: i64, by: &str, (kind, p): (&str, [u8; 6])| {
        let data = if any && !kind.starts_with("x_") && !kinds::KERNEL.iter().any(|k| k.0 == kind) { root_data(kind, p, at) } else { kernel_data(kind, p) };
        rec(seq, at, by, kind, data)
    };
    for (i, (it, g)) in items.iter().enumerate() {
        at += gap(*g);
        let seq = i as u64 + 1;
        match it {
            Item::Root(kind, p) => {
                let r = rec(seq, at, "root", kind, root_data(kind, *p, at));
                all.push(r.clone());
                alt.push(r);
            }
            Item::Kernel(a, b) => {
                all.push(k(seq, at, BY[0], *a));
                alt.push(k(seq, at, BY[1], *b));
                kernel.insert(seq);
            }
        }
    }
    let root = all.iter().filter(|r| r["by"] == "root").cloned().collect();
    Runs { root, all, alt, kernel, end: at }
}

/// Every kernel record of a kernel kind is one `check_kernel` accepts: the generator is the kernel's capability.
fn appendable(r: &Runs) -> Result<(), TestCaseError> {
    ctx(|k| {
        for x in r.all.iter().chain(&r.alt).filter(|x| x["by"] != "root" && !kinds::ROOT.iter().any(|k| x["kind"] == *k)) {
            let kind = x["kind"].as_str().unwrap_or("");
            prop_assert!(kinds::check_kernel(kind, &x["data"], k).is_ok(), "{kind}: {:?}", kinds::check_kernel(kind, &x["data"], k));
        }
        Ok(())
    })
}

fn check<V: std::fmt::Debug>(cases: u32, s: impl Strategy<Value = V>, f: impl Fn(V) -> Result<(), TestCaseError>) {
    if let Err(e) = TestRunner::new(super::config(cases)).run(&s, f) {
        panic!("{e}");
    }
}

fn bump(c: &Cell<u32>, yes: bool) {
    c.set(c.get() + u32::from(yes));
}

/// (a) The pointers and `settled` are the Root records' fold: the kernel records inserted, removed or altered move
/// none of them.
#[test]
fn a_the_pointers_are_root_evidence() {
    let (lkg, settled) = (Cell::new(0), Cell::new(0));
    check(192, (items(160, kernel_kinds()), 0..30 * DAY), |(items, off)| {
        let r = runs(&items, false);
        appendable(&r)?;
        let (p, now) = (pointers(&r.root), r.end + off);
        prop_assert_eq!(&pointers(&r.all), &p, "kernel records inserted");
        prop_assert_eq!(&pointers(&r.alt), &p, "kernel records altered");
        let s = settled_of(&r.root, now);
        prop_assert_eq!(&settled_of(&r.all, now), &s);
        prop_assert_eq!(&settled_of(&r.alt, now), &s);
        bump(&lkg, p.lkg.is_some());
        bump(&settled, s.is_some());
        Ok(())
    });
    assert!(lkg.get() > 10 && settled.get() > 0, "the pointers moved in {} cases, settled in {}", lkg.get(), settled.get());
}

/// (a) with kernel records of any kind, a Root kind with its Root data included (`by:"kernel:…", kind:"lkg"`).
/// v0.6.0: the pointer core (ptr.rs) folds Root records only (before it, `Ptrs::apply` read no `by`, and this failed).
#[test]
fn a_the_pointers_ignore_kernel_records_of_any_kind() {
    check(192, items(160, any_kinds()), |items| {
        let r = runs(&items, true);
        let p = pointers(&r.root);
        prop_assert_eq!(&pointers(&r.all), &p, "kernel records inserted");
        prop_assert_eq!(&pointers(&r.alt), &p, "kernel records altered");
        Ok(())
    });
}

/// The level's fold but its newest seq and its pending trigger, which a kernel record may set (b).
fn same(l: &Level) -> Level {
    let mut l = l.clone();
    (l.seq, l.pending) = (None, None);
    l
}

/// (b) The level, its climb criteria at a fixed `now` and the rest of its fold are the Root records'; a kernel record
/// may leave a trigger pending (a gated `gate` canary, `body_safe`), so the next step is the same or a demotion, never
/// a climb or a stay the Root records alone do not give. A Root trigger pending stays pending. The kernel records
/// include kernel-signed `LEVEL_GUARDED` records with their Root data.
#[test]
fn b_the_level_is_root_evidence_and_kernel_records_only_demote() {
    let (demoted, moved) = (Cell::new(0), Cell::new(0));
    check(192, (items(160, guarded(&LEVEL_GUARDED)), 0..30 * DAY), |(items, off)| {
        let r = runs(&items, true);
        appendable(&r)?;
        let (a, now) = (Level::fold(&r.root), r.end + off);
        for (run, x) in [("inserted", Level::fold(&r.all)), ("altered", Level::fold(&r.alt))] {
            prop_assert_eq!(x.level, a.level, "{}", run);
            prop_assert_eq!(x.criteria(now), a.criteria(now), "{}", run);
            prop_assert_eq!(same(&x), same(&a), "{}", run);
            let kernel = x.pending.as_ref().is_some_and(|p| r.kernel.contains(&p.1));
            prop_assert!(x.pending == a.pending || kernel, "{}: pending {:?}, Root records alone {:?}", run, x.pending, a.pending);
            prop_assert!(a.pending.is_none() || x.pending.is_some(), "{}: a Root trigger was dropped", run);
            for cap in 0..=4 {
                let (s0, s1) = (a.step(now, cap), x.step(now, cap));
                prop_assert!(s1 == s0 || matches!(s1, Step::Down(..)), "{}: cap {}: {:?}, Root records alone {:?}", run, cap, s1, s0);
                prop_assert!(!matches!(s0, Step::Down(..)) || matches!(s1, Step::Down(..)), "{}: cap {}: {:?} lost the demotion {:?}", run, cap, s1, s0);
                bump(&demoted, s1 != s0);
            }
        }
        let lv = a.level;
        bump(&moved, lv > 0 && a.criteria(now).iter().any(|c| c["have"] != 0));
        Ok(())
    });
    assert!(demoted.get() > 0 && moved.get() > 10, "kernel records demoted in {} steps; {} cases had a level and a record", demoted.get(), moved.get());
}

fn quarantined(recs: &[Value]) -> (Vec<crate::extend::CapRow>, BTreeSet<String>) {
    let x = Extend::default();
    recs.iter().for_each(|r| x.apply(r));
    let t = x.table();
    let q = t.iter().filter(|r| r.state == "quarantined").map(|r| r.id.clone()).collect();
    (t, q)
}

/// (c) The cap table, and so the quarantined caps, are the Root records' fold; `Extend::apply` takes Root records
/// only, so this holds against kernel records of any kind too.
#[test]
fn c_quarantine_is_root_evidence() {
    let q = Cell::new(0);
    let strategy = any::<bool>().prop_flat_map(|any| (items(160, if any { any_kinds() } else { kernel_kinds() }), Just(any)));
    check(192, strategy, |(items, any)| {
        let r = runs(&items, any);
        if !any {
            appendable(&r)?;
        }
        let (t, set) = quarantined(&r.root);
        for (run, recs) in [("inserted", &r.all), ("altered", &r.alt)] {
            let (t1, set1) = quarantined(recs);
            prop_assert_eq!(&set1, &set, "{}", run);
            prop_assert_eq!(&t1, &t, "{}", run);
        }
        bump(&q, !set.is_empty());
        Ok(())
    });
    assert!(q.get() > 10, "caps were quarantined in {} cases", q.get());
}

/// (d) Goal `met` (`goal::met_check`) is the Root records' fold: the verdict and the attribution are equal. The kernel
/// records include kernel-signed `UNDONE_GUARDED` records with their Root data.
#[test]
fn d_goal_met_is_root_evidence() {
    let (met, reached) = (Cell::new(0), Cell::new(0));
    let goal = (prop_oneof![Just("<="), Just(">=")], 50i64..900, 1u64..12, prop_oneof![Just("better"), Just("worse")]);
    check(256, (items(160, guarded(&UNDONE_GUARDED)), goal), |(items, (op, value, rounds, expect))| {
        let r = runs(&items, true);
        appendable(&r)?;
        let g = Goal { id: "G-000001".into(), kind: "card:cost_turn".into(), done: json!({"card": "cost_turn", "kind": "card", "op": op, "value": value}),
            rounds, state: "active".into(), ..Goal::default() };
        let pred = |i: u8, expect: &str| Pred { id: format!("P-00000{i}"), goal: g.id.clone(), sha: sha(i - 1), card: Some("cost_turn".into()),
            expect: expect.into(), p: 600, seq: 1, kind: g.kind.clone(), ..Pred::default() };
        let preds = [pred(1, expect), pred(2, if expect == "better" { "worse" } else { "better" })];
        let v = met_check(&g, &r.root, &preds);
        prop_assert_eq!(&met_check(&g, &r.all, &preds), &v, "kernel records inserted");
        prop_assert_eq!(&met_check(&g, &r.alt, &preds), &v, "kernel records altered");
        bump(&met, v.0 == true);
        bump(&reached, v.1.is_some());
        Ok(())
    });
    assert!(met.get() > 0 && reached.get() > met.get(), "met in {} cases, the threshold reached in {}", met.get(), reached.get());
}

/// (e) A Root that ran the records one at a time from a restart at `cut` (a Root record into the level, the pointers
/// and the cap table, `Root::append_locked`; a kernel record into the level only, `lineage::kernel_append`) holds what
/// a restart folds from the whole chain (`Root::open`: `Level::fold`, then every record into the pointers and the
/// cap table).
#[test]
fn e_one_record_at_a_time_is_the_batch_fold() {
    check(192, (items(160, kernel_kinds()), any::<prop::sample::Index>()), |(items, cut)| {
        let r = runs(&items, false);
        let cut = cut.index(r.all.len() + 1);
        let (head, tail) = r.all.split_at(cut);
        let (mut l, mut p, x) = (Level::fold(head), pointers(head), Extend::default());
        head.iter().for_each(|h| x.apply(h));
        for t in tail {
            l.apply(t);
            if t["by"] == "root" {
                pointer_apply(&mut p, t);
                x.apply(t);
            }
        }
        prop_assert_eq!(l, Level::fold(&r.all));
        prop_assert_eq!(p, pointers(&r.all));
        prop_assert_eq!(x.table(), quarantined(&r.all).0);
        Ok(())
    });
}

/// (f) The premise of (a)–(e): `check_kernel` refuses every Root kind, whatever its data (here its Root data shape
/// with every field any kernel kind requires, typed as `check_kernel` types them), and no Root kind is a kernel kind;
/// the same data under a kernel kind passes, so the refusal is the kind's. The Root signs a kernel record
/// `kernel:<build>` itself (`Lineage::append_kernel`), so it never reads `by:"root"`.
#[test]
fn f_check_kernel_refuses_every_root_kind() {
    assert!(kinds::ROOT.iter().all(|k| !kinds::KERNEL.iter().any(|x| x.0 == *k) && !k.starts_with("x_")));
    check(128, any::<[u8; 6]>(), |p| {
        ctx(|k| {
            for kind in kinds::ROOT {
                let mut d = kernel_data("promotion", p);
                for (f, v) in root_data(kind, p, T0).as_object().into_iter().flatten() {
                    d[f.as_str()] = v.clone();
                }
                for (_, req) in kinds::KERNEL {
                    for f in *req {
                        if d.get(f).is_none() {
                            d[*f] = Value::Null;
                        }
                    }
                }
                (d["lkg"], d["on"], d["components"], d["signal"], d["qid"]) = (json!(true), json!(true), json!([]), json!("accept"), json!("q-accept"));
                prop_assert!(kinds::check_kernel(kind, &d, k).is_err(), "{} passed check_kernel with {}", kind, d);
                prop_assert!(kinds::check_kernel("x_note", &d, k).is_ok(), "{}: {:?}", d, kinds::check_kernel("x_note", &d, k));
            }
            Ok(())
        })
    });
}
