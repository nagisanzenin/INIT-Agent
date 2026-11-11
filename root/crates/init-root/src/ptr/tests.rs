//! The pointer core's refusals, one record sequence each (v0.6.0 lane E2). The state machines over the real Root
//! operations are in props/ptr_sm.rs.

use super::*;
use serde_json::json;

fn r(kind: &str, data: Value) -> Value {
    json!({"by": "root", "data": data, "kind": kind})
}

fn t(id: &str, k: &str) -> Value {
    r("tuple", json!({"id": id, "tuple": {"body": {"sha": id}, "kernel": {"init_kernel": k}}}))
}

fn core(recs: &[Value]) -> Core {
    Core::fold(recs)
}

#[test]
fn lkg_moves_only_onto_a_tuple_that_ran_and_no_open_group() {
    let c = core(&[t("tA", "k1"), r("lkg", json!({"tuple": "tA"}))]);
    assert!(c.admit("lkg", &json!({"tuple": "tA"})).is_ok());
    assert!(c.admit("lkg", &json!({"tuple": "tN"})).unwrap_err().contains("never ran"), "a tuple never current");
    assert!(c.admit("lkg", &json!({"tuple": null})).is_err());
    let c = core(&[t("tA", "k1"), r("change_open", json!({"group": 3, "tuple": "tB"})), t("tB", "k1")]);
    assert!(c.admit("lkg", &json!({"tuple": "tB"})).unwrap_err().contains("open change group 3"));
    let c = core(&[t("tA", "k1"), r("change_open", json!({"group": 3, "tuple": "tB"})), t("tB", "k1"),
        r("change_close", json!({"group": 3, "outcome": "clean"}))]);
    assert!(c.admit("lkg", &json!({"tuple": "tB"})).is_ok(), "closed");
    let k = core(&[t("tA", "k1"), json!({"by": "kernel:000000000000", "data": {"id": "tX"}, "kind": "tuple"})]);
    assert!(k.admit("lkg", &json!({"tuple": "tX"})).is_err(), "only Root records fold (INV-7)");
    assert_eq!(k.current.as_deref(), Some("tA"));
}

/// INV-5, INV-12: `lkg` never names a kernel change before its swap installs (the E2 kernel-window case: a kernel
/// group's window closing first, onto a kernel that never ran), nor the candidate during probation.
#[test]
fn lkg_never_names_a_swap_candidate_in_probation() {
    let mut recs = vec![t("tP", "k1"), r("lkg", json!({"tuple": "tP"})), r("change_open", json!({"group": 1, "scope": "k", "tuple": "tK"}))];
    assert!(core(&recs).admit("lkg", &json!({"tuple": "tK"})).unwrap_err().contains("never ran"), "open, not installed");
    recs.push(r("change_close", json!({"group": 1, "outcome": "clean"})));
    assert!(core(&recs).admit("lkg", &json!({"tuple": "tK"})).unwrap_err().contains("never ran"), "closed before its swap");
    // the gated path's swap (no group)
    let mut recs = vec![t("tP", "k1"), r("lkg", json!({"tuple": "tP"})), r("kernel_upgrade", json!({"job": "s-000001", "stage": "requested", "to": "tK"}))];
    let c = core(&recs);
    assert!(c.admit("tuple", &json!({"id": "tK", "tuple": {"kernel": {"init_kernel": "k2"}}})).is_ok(), "the swap's install");
    assert!(c.admit("tuple", &json!({"id": "tJ", "tuple": {"kernel": {"init_kernel": "k2"}}})).is_err(), "another tuple on its kernel");
    recs.extend([t("tK", "k2"), r("kernel_upgrade", json!({"job": "s-000001", "stage": "installed", "to": "tK"}))]);
    assert!(core(&recs).admit("lkg", &json!({"tuple": "tK"})).unwrap_err().contains("INV-12"));
    recs.push(r("kernel_upgrade", json!({"job": "s-000001", "stage": "probation_pass", "to": "tK"})));
    assert!(core(&recs).admit("lkg", &json!({"tuple": "tK"})).is_ok());
}

/// INV-12: a kernel changes only by a swap or an owner upgrade; V10: no tuple forms while the owner's /rollback waits.
#[test]
fn a_tuple_keeps_current_kernel_outside_a_swap() {
    let c = core(&[t("tA", "k1")]);
    assert!(c.admit("tuple", &json!({"id": "tB", "tuple": {"kernel": {"init_kernel": "k1"}}})).is_ok());
    assert!(c.admit("tuple", &json!({"id": "tB", "tuple": {"kernel": {"init_kernel": "k2"}}})).unwrap_err().contains("INV-12"));
    assert!(c.admit("tuple", &json!({"id": "tB", "tuple": {"kernel": {"init_kernel": "k2"}}, "upgrade": {"id": "u-1"}})).is_ok());
    assert!(Core::default().admit("tuple", &json!({"id": "tG", "tuple": {"kernel": {"init_kernel": "k0"}}})).is_ok(), "genesis");
    let c = core(&[t("tA", "k1"), r("lkg", json!({"tuple": "tA"})), t("tB", "k1"), r("lkg", json!({"tuple": "tB"})),
        r("lkg", json!({"reason": "owner_rollback", "tuple": "tA", "undo": "tB"}))]);
    assert!(c.admit("tuple", &json!({"id": "tC", "tuple": {"kernel": {"init_kernel": "k1"}}})).unwrap_err().contains("V10"));
    let mut recs = vec![t("tA", "k1"), r("lkg", json!({"tuple": "tA"})), r("lkg", json!({"reason": "owner_rollback", "tuple": "tA", "undo": "tB"}))];
    recs.push(r("rollback", json!({"target": "parent", "to": "tA"})));
    assert!(core(&recs).admit("tuple", &json!({"id": "tC", "tuple": {"kernel": {"init_kernel": "k1"}}})).is_ok(), "the zone restarted on it");
}

/// INV-10: after an owner upgrade's commit no pointer moves onto, and no rollback installs, a kernel it replaced; its
/// rollback lifts that, and an agent's later kernel is not retired.
#[test]
fn an_upgrade_retires_the_kernels_before_it() {
    let up = |id: &str| r("tuple", json!({"id": id, "tuple": {"kernel": {"init_kernel": "k2"}}, "upgrade": {"from": "0.5", "id": "u-1", "to": "0.6"}}));
    let mut recs = vec![t("tG", "k0"), r("lkg", json!({"tuple": "tG"})), r("audited", json!({"tuple": "tG"})), t("tA", "k1"),
        r("lkg", json!({"tuple": "tA"})), up("tU")];
    let c = core(&recs);
    assert_eq!(c.swap().map(|s| s.upgrade.as_deref()), Some(Some("u-1")));
    assert!(c.admit("lkg", &json!({"tuple": "tU"})).unwrap_err().contains("INV-12"), "only the commit");
    assert!(c.admit("lkg", &json!({"tuple": "tU", "upgrade": "u-1"})).is_ok());
    assert!(c.retired_by(&json!({"init_kernel": "k1"})).is_none(), "not before the commit");
    recs.push(r("lkg", json!({"tuple": "tU", "upgrade": "u-1"})));
    let c = core(&recs);
    assert_eq!(c.swap(), None);
    assert_eq!(c.retired_by(&json!({"init_kernel": "k1"})), Some("u-1"));
    assert_eq!(c.retired_by(&json!({"init_kernel": "k0"})), Some("u-1"));
    assert_eq!(c.retired_by(&json!({"init_kernel": "k2"})), None);
    assert!(c.admit("audited", &json!({"tuple": "tA"})).unwrap_err().contains("INV-10"), "an anchor back on the old kernel");
    assert!(c.admit("lkg", &json!({"tuple": "tA"})).unwrap_err().contains("INV-10"));
    assert!(c.admit("audited", &json!({"from": "tG", "tuple": "tG2", "upgrade": "u-1"})).is_ok(), "re-anchored");
    recs.push(r("audited", json!({"from": "tG", "tuple": "tG2", "upgrade": "u-1"})));
    let mut agent = recs.clone();
    agent.extend([r("kernel_upgrade", json!({"job": "s-000001", "stage": "requested", "to": "tK"})), t("tK", "k3"),
        r("kernel_upgrade", json!({"job": "s-000001", "stage": "probation_pass", "to": "tK"}))]);
    let c = core(&agent);
    assert!(c.admit("lkg", &json!({"tuple": "tK"})).is_ok(), "a kernel the agent swapped in after the upgrade");
    assert!(c.admit("lkg", &json!({"tuple": "tG2"})).unwrap_err().contains("never ran"));
    recs.push(r("rollback", json!({"from": "tU", "reason": "panic", "target": "genesis", "to": "tG3", "upgrade": "u-1"})));
    let c = core(&recs);
    assert!(c.admit("lkg", &json!({"tuple": "tG3"})).is_ok(), "genesis on the release's kernel (D9)");
    // the upgrade's rollback after a commit that stopped part way
    let mut back = recs.clone();
    back.extend([r("rollback", json!({"from": "tG3", "reason": "upgrade_failed", "target": "pre_upgrade", "to": "tA", "upgrade": "u-1"})),
        r("lkg", json!({"from": "tU", "rolled_back": true, "tuple": "tA", "upgrade": "u-1"}))]);
    let c = core(&back);
    assert!(c.retired_by(&json!({"init_kernel": "k1"})).is_none());
    assert!(c.admit("lkg", &json!({"from": "tU", "rolled_back": true, "tuple": "tA", "upgrade": "u-1"})).is_ok());
}

#[test]
fn records_that_move_no_pointer_pass() {
    let c = Core::default();
    for k in ["change_open", "change_close", "kernel_upgrade", "harm", "ladder", "panic", "resume"] {
        assert!(c.admit(k, &json!({"tuple": "tZ"})).is_ok(), "{k}");
    }
    assert!(c.admit("settled", &json!({"tuple": null})).is_err(), "cleared outside an upgrade");
    assert!(c.admit("twin", &json!({"tuple": null, "upgrade": "u-1", "skipped": "missing"})).is_ok());
}

/// V10 (v0.6.0): while the owner's gated `/rollback` waits for its restart, no `lkg` move but the owner's own or an owner
/// upgrade's (a sealed audit's included: sealed/audit.rs `owner_rollback`).
#[test]
fn no_lkg_move_while_the_owners_rollback_waits() {
    let mut recs = vec![t("tA", "k1"), r("lkg", json!({"tuple": "tA"})), t("tB", "k1"), r("lkg", json!({"tuple": "tB"})),
        r("lkg", json!({"reason": "owner_rollback", "tuple": "tA", "undo": "tB"}))];
    let c = core(&recs);
    assert!(c.admit("lkg", &json!({"tuple": "tB"})).unwrap_err().contains("V10"));
    assert!(c.admit("audited", &json!({"tuple": "tB"})).is_ok(), "the audit refuses its own `audited` (lkg_cas)");
    assert!(c.admit("lkg", &json!({"tuple": "tB", "upgrade": "u-1"})).is_ok());
    recs.push(r("root_start", json!({})));
    let c = core(&recs);
    assert_eq!(c.undo(), Some("tA"), "v0.6.0: a Root restart keeps it, and replays the restart (sup.rs `replayed`)");
    assert!(c.admit("lkg", &json!({"tuple": "tB"})).unwrap_err().contains("V10"));
    let mut fell_back = recs.clone();
    recs.push(r("rollback", json!({"target": "parent", "to": "tA"})));
    assert!(core(&recs).admit("lkg", &json!({"tuple": "tB"})).is_ok(), "the replayed restart landed");
    // v0.6.0: tA failed to verify and the restart fell back to another tuple: the zone left the undone change, so the
    // wait ends (it would otherwise refuse promotions, and `upgrade`, until the store healed)
    fell_back.push(r("rollback", json!({"from": "tB", "target": "settled", "to": "tG"})));
    assert_eq!(core(&fell_back).undo(), None);
}

/// INV-10: the newest commit's retired set is in force: an upgrade rolled back and redone, or a later release on a kernel
/// an earlier commit retired, runs; that commit's rollback brings the earlier set back.
#[test]
fn the_newest_upgrade_decides_what_is_retired() {
    let up = |id: &str, u: &str, k: &str| r("tuple", json!({"id": id, "tuple": {"kernel": {"init_kernel": k}}, "upgrade": {"id": u}}));
    let mut recs = vec![t("tG", "k0"), r("lkg", json!({"tuple": "tG"})), up("tX", "u-1", "k2"),
        r("rollback", json!({"target": "pre_upgrade", "to": "tG", "upgrade": "u-1"})), up("tY", "u-2", "k3"), r("lkg", json!({"tuple": "tY", "upgrade": "u-2"}))];
    assert_eq!(core(&recs).retired_by(&json!({"init_kernel": "k2"})), Some("u-2"), "every kernel seen before the commit");
    recs.extend([up("tZ", "u-3", "k2"), r("lkg", json!({"tuple": "tZ", "upgrade": "u-3"}))]);
    let c = core(&recs);
    assert_eq!(c.retired_by(&json!({"init_kernel": "k2"})), None, "u-3's release");
    assert_eq!(c.retired_by(&json!({"init_kernel": "k3"})), Some("u-3"));
    recs.extend([r("rollback", json!({"target": "pre_upgrade", "to": "tY", "upgrade": "u-3"})),
        r("lkg", json!({"rolled_back": true, "tuple": "tY", "upgrade": "u-3"}))]);
    assert_eq!(core(&recs).retired_by(&json!({"init_kernel": "k2"})), Some("u-2"), "u-3 rolled back");
    // before its commit, the newest upgrade's kernel is the release's even when an older commit retired it
    let mut probe = recs.clone();
    probe.push(up("tW", "u-4", "k2"));
    assert_eq!(core(&probe).retired_by(&json!({"init_kernel": "k2"})), None, "u-4 in its probe");
}

/// v0.6.0 (the coordinator's decision): the tuple the owner panicked from is held until a rollback lands on it (only the
/// owner's choice does: tuple.rs `rollback` halts an automatic one), across a Root restart too, since it folds from the
/// `panic` record.
#[test]
fn the_tuple_the_owner_panicked_from_is_held_until_the_owner_runs_it() {
    let mut recs = vec![t("tA", "k1"), r("lkg", json!({"tuple": "tA"})), r("audited", json!({"tuple": "tA"})), t("tB", "k1"),
        r("lkg", json!({"tuple": "tB"})), r("panic", json!({"channel": "owner"}))];
    assert!(core(&recs).panic_held("tB"));
    recs.extend([r("rollback", json!({"from": "tB", "reason": "panic", "target": "audited", "to": "tA"})), r("resume", json!({"tuple": "tA"})),
        r("root_start", json!({}))]);
    assert_eq!(held(&recs), ["tB"], "the resume ran audited-good; a Root restart keeps the hold");
    let mut formed = recs.clone();
    recs.push(r("rollback", json!({"from": "tA", "reason": "rollback_system", "target": "parent", "to": "tB"})));
    assert!(held(&recs).is_empty(), "the owner's /rollback lkg ran it");
    // the agent's gate formed it again (the same content, the same id): the zone runs it, and the hold ends
    formed.push(t("tB", "k1"));
    assert!(held(&formed).is_empty());
    // a resume that lands on the tuple it panicked from (current was audited-good): the `resume` record names it
    let mut on = vec![t("tA", "k1"), r("lkg", json!({"tuple": "tA"})), r("audited", json!({"tuple": "tA"})), r("panic", json!({}))];
    let mut demoted = on.clone();
    on.push(r("rollback", json!({"from": "tA", "reason": "panic", "target": "audited", "to": "tA"})));
    // REV-E-ROOT RE-S1: its rollback is the owner's choice and ends the hold already (a Root that dies before `resume`
    // then restarts on it, as the owner chose, and no start on it halts `panic_hold`); the resume names it again
    assert!(held(&on).is_empty(), "the owner's rollback onto the tuple it leaves ran it");
    on.push(r("resume", json!({"tuple": "tA"})));
    assert!(held(&on).is_empty());
    // a rollback that is not the owner's choice, onto the tuple it leaves, moves nothing
    demoted.push(r("rollback", json!({"from": "tA", "reason": "demotion", "target": "audited", "to": "tA"})));
    assert_eq!(held(&demoted), ["tA"], "a rollback onto the tuple it leaves moves nothing");
    for reason in ["panic_resume", "owner_resume"] {
        let mut own = demoted.clone();
        own.push(r("rollback", json!({"from": "tA", "reason": reason, "target": "audited", "to": "tA"})));
        assert!(held(&own).is_empty(), "{reason}");
    }
    assert!(Core::default().panic_from().is_empty());
}

fn held(recs: &[Value]) -> Vec<String> {
    core(recs).panic_from().iter().cloned().collect()
}

/// Review §4.3 S1: a second panic, from the audited-good tuple the first resume ran, keeps the hold on the tuple the
/// owner first panicked from. Before, the hold was the newest panic's only: the second resume, landing on audited-good,
/// ended it, and a crash loop there rolled forward to the first one with no owner choice.
#[test]
fn a_second_panic_keeps_the_hold_on_the_first() {
    let mut recs = vec![t("tA", "k1"), r("lkg", json!({"tuple": "tA"})), r("audited", json!({"tuple": "tA"})), t("tT", "k1"),
        r("lkg", json!({"tuple": "tT"})), r("panic", json!({"channel": "owner"})),
        r("rollback", json!({"from": "tT", "reason": "panic", "target": "audited", "to": "tA"})), r("resume", json!({"tuple": "tA"}))];
    assert_eq!(held(&recs), ["tT"]);
    // halted on the crash loop's refused rollback to LKG, then a second panic and resume, both on audited-good
    recs.push(r("panic", json!({"channel": "owner"})));
    assert_eq!(held(&recs), ["tA", "tT"], "each panic's tuple");
    // REV-E-ROOT RE-S1: the resume's rollback is the owner's choice, so it ends that hold also from the tuple itself
    recs.push(r("rollback", json!({"from": "tA", "reason": "panic", "target": "audited", "to": "tA"})));
    assert_eq!(held(&recs), ["tT"], "the resume ran audited-good: that hold ends, the first stays");
    recs.push(r("resume", json!({"tuple": "tA"})));
    assert_eq!(held(&recs), ["tT"]);
    assert!(core(&recs).panic_held("tT") && !core(&recs).panic_held("tA"));
    // each end condition removes only its own tuple
    let mut both = recs.clone();
    both.truncate(both.len() - 2);
    both.push(r("rollback", json!({"from": "tA", "reason": "owner_resume", "target": "lkg", "to": "tT"})));
    assert_eq!(held(&both), ["tA"], "a rollback onto tT ends its hold only");
    both.push(t("tA", "k1"));
    assert!(held(&both).is_empty(), "formed again through the gate");
}
