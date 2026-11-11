//! Lane E2 (PLAN-052 L2): proptest-state-machine models of INV-3, INV-4, INV-5, INV-10, INV-11 and INV-12
//! (docs/foundations.md §5) over the pointer core (ptr.rs) and the real Root operations, on a test home.
//!
//! The system under test is a Root booted on a test home (`grant::tests::test_home`), driven through the functions the
//! Root itself runs: `tuple::on_promotion` (a gated promotion), `tuple::rollback` and `sentinel::rollback_to` with
//! `kupgrade::boot` and the `rollback` record (the first half of sup.rs `start`), `panic::panic` and `panic::resume`, a
//! Root restart (`Root::boot` again: the cold fold and the latch file), `zone::spawn`, the owner upgrade's lineage steps
//! (`upgrade::replaced_tuple`, `commit_lineage`, `undo_lineage`; `tuple::reanchor` and `genesis_on` under them), the
//! sealed audit's ending (`sealed::audit::conclude`, the `lkg` compare-and-set), the gated `/rollback` (`tuple::undo_kept`)
//! and the kernel swap's install and failure (`kupgrade::install`, `exited`). The sentinel engine's decisions on the free
//! path (open, close, veto, settle, freeze) enter as the records it appends, through the same append path.
//!
//! The reference model is the transition system of foundations.md §4 with root.md §3.7's rollback order, written from
//! the documents, not from the code: abstract tuples (kernel, body), the pointers, the groups, the latch, the upgrade and
//! the swap. After every step the Root's pointers must equal the model's (A_root), and the step's invariants must hold.
//! Each harness weights the operations toward its invariant and checks them all; every one includes owner upgrades, so
//! each fails when the post-upgrade re-anchoring (`tuple::reanchor`, v0.5.1) or the genesis last resort (D9,
//! `tuple::genesis_on`, v0.5.3) is reverted (build/status/lanes-060/E2.md, the mutation checks).

use crate::install::Paths;
use crate::link::{Root, lock};
use crate::panic::SHARED_PROCESS;
use crate::sup::{Plan, Slot};
use crate::tuple;
use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::Arc;

/// Kernels: 0 the install's, 1–3 releases an owner upgrade installs, 4–5 an agent's swap.
const KERNELS: u8 = 6;
/// Bodies: 0 genesis's.
const BODIES: u8 = 6;

/// An abstract tuple: (kernel, body). Its id is the content hash of the same JSON the Root forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct T {
    k: u8,
    b: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Want {
    Lkg,
    Anchor,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Named {
    Lkg,
    Settled,
    Twin,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Gated: the kernel's `promotion{lkg:true}` of body b (`tuple::on_promotion`).
    Promote(u8),
    /// Free: `change.open` of body b admitted: `change_open`, then `tuple` (the sentinel's records).
    Open(u8),
    /// Free: a kernel change on kernel k admitted (`change_open{scope:"k"}`); it goes live only by its swap.
    OpenK(u8),
    /// Free: the oldest group's window closes with this outcome, then `lkg` moves (the sentinel's `closes`).
    Close(&'static str),
    /// Free: the groups from index i on roll back (H12, a harm trigger), then the restart to the first one's parent.
    Veto(usize),
    /// A crash loop (`lkg`) or a demotion (the anchor) rolls back (sup.rs `start` with that target).
    Rollback(Want),
    /// The owner's `/rollback lkg|settled|twin`: the restart to that tuple (sentinel `rollback_line`).
    OwnerRollback(Named),
    /// Gated: the owner's `/rollback` of the newest kept change (`tuple::undo_kept`), and later its restart.
    UndoKept,
    Restarted,
    /// A sealed audit starts on `current`, and ends clean or not (`sealed::audit::conclude`).
    AuditStart,
    AuditEnd(bool),
    /// `settled` onto the i-th `lkg` since the last upgrade (snapshot.rs `settled_tick`); the twin frozen from `lkg`.
    Settle(usize),
    Freeze,
    Panic,
    Resume,
    /// A spawn request reaches the broker (INV-11).
    Spawn,
    /// The Root process ends and starts again on the same home.
    RootRestart,
    /// The owner upgrade's replace step to kernel k, its commit (`crash`: the process dies before `committing`, so
    /// `--rollback` stays open), its rollback.
    Upgrade(u8),
    Commit(bool),
    UpgradeRollback,
    /// Every blob of body b is lost from the store, so each tuple with it fails to verify.
    Damage(u8),
    /// The fallback drill (root.md §3.7.3, D9): a fresh kept tuple of body b (gated: a promotion; free: a group that
    /// closes clean), a sealed audit of it, an owner upgrade to kernel k (and its commit), then the loss of every body
    /// LKG, settled and audited-good run that genesis does not, and a demotion's rollback: the order reaches genesis.
    LastResort(u8, u8, bool),
    /// An agent's kernel swap to kernel k: requested (free: of the open kernel group), installed, then probation passes
    /// or the new kernel crashes in it.
    SwapRequest(u8),
    SwapInstall,
    SwapPass,
    SwapFail,
}

/// An open change group: (seq, parent, tuple, kernel change).
#[derive(Clone, Debug, PartialEq)]
pub struct G {
    seq: u64,
    parent: T,
    tuple: T,
    kernel: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Up {
    id: u32,
    from: [Option<T>; 5], // current, lkg, audited, settled, twin
    to: T,
    committed: bool,
    /// Its candidate is in probation: formed, not committed, and not rolled away from.
    live: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sw {
    job: u32,
    from: T,
    to: T,
    installed: bool,
}

/// What a standing halt retries at the owner's /resume (sup.rs `resume_plan`): a pointer's rollback order, or a restart
/// onto a named tuple.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Retry {
    Named(&'static str),
    To(T),
}

/// The reference state (foundations.md §3: π, 𝒢, the latch, the upgrade phase, the swap).
#[derive(Clone, Debug)]
pub struct M {
    free: bool,
    cur: T,
    lkg: Option<T>,
    audited: Option<T>,
    settled: Option<T>,
    twin: Option<T>,
    genesis: T,
    groups: Vec<G>,
    next_group: u64,
    /// Tuples a group admitted that closed rolled back or collateral (the audit's `rolled_back`).
    undone: BTreeSet<T>,
    /// The newest `tuple` record forming each tuple, by a clock (the audit's `behind`).
    formed: BTreeMap<T, u64>,
    clock: u64,
    /// INV-3: tuples that have been current, and that have been LKG.
    seen: BTreeSet<T>,
    was_lkg: BTreeSet<T>,
    /// INV-3: tuples a rollback chose (from the pointers then); an anchor that moves on later leaves them admitted.
    landed: BTreeSet<T>,
    /// A start's rollback found no usable tuple (`no_tuple`), or would have rolled forward to the tuple the owner panicked
    /// from (`panic_hold`): the Root halts, across a Root restart too (v0.6.0), until the owner's /resume retries it.
    halted: Option<Retry>,
    /// v0.6.0: the tuples the owner panicked from (each panic's; review §4.3 S1), each until the owner's choice runs it.
    panic_from: BTreeSet<T>,
    kernels: BTreeSet<u8>,
    latched: bool,
    /// The gated `/rollback`'s target until the zone restarts on it (V10) or leaves the undone tuple (`undo_from`), and its
    /// queued restart (one; a Root that ends first loses it, and v0.6.0's next start replays it from `undo`).
    undo: Option<T>,
    undo_from: Option<T>,
    restart: Option<T>,
    /// `lkg`'s moves as `tuple::kept_parent` and `snapshot::settled_of` fold them.
    kept: Vec<T>,
    hist: Vec<T>,
    audit: Option<T>,
    upgrade: Option<Up>,
    upgrades: u32,
    /// The replace steps of the upgrades not rolled back: (id, kernel) (D9's genesis kernel).
    ups: Vec<(u32, u8)>,
    /// INV-10: per committed upgrade, the kernels it retired.
    retired: Vec<(u32, BTreeSet<u8>)>,
    damaged: BTreeSet<u8>,
    swap: Option<Sw>,
    jobs: u32,
    /// The ops whose step may move `lkg` (INV-5), and what the last step was.
    last: Option<Op>,
    /// The last step expected the Root to refuse a pointer move (the core's `admit`).
    refuse: bool,
}

impl M {
    fn verify(&self, t: T) -> bool {
        !self.damaged.contains(&t.b)
    }
    /// The newest commit's retired kernels are in force (an older one may retire a kernel a later upgrade installs again).
    fn retired(&self, k: u8) -> bool {
        self.retired.last().is_some_and(|(_, s)| s.contains(&k)) && self.ups.last().map(|u| u.1) != Some(k)
    }
    /// D9 (root.md §3.7.3): genesis on the kernel of the newest owner upgrade not rolled back.
    fn genesis_on(&self) -> T {
        self.ups.last().map_or(self.genesis, |&(_, k)| T { k, b: self.genesis.b })
    }
    fn get(&self, name: &str) -> Option<T> {
        match name {
            "lkg" => self.lkg,
            "settled" => self.settled,
            "audited" => self.audited,
            "twin" => self.twin,
            "genesis" => Some(self.genesis_on()),
            _ => Some(self.cur),
        }
    }
    /// root.md §3.7.3: the first of the wanted pointer, LKG, settled, audited-good and genesis that verifies; v0.6.0
    /// (INV-10): never on a kernel a committed upgrade retired.
    fn pick(&self, want: &str) -> Option<T> {
        [want, "lkg", "settled", "audited", "genesis"].into_iter().filter_map(|n| self.get(n)).find(|t| self.verify(*t) && !self.retired(t.k))
    }
    /// `pick`, and for an automatic rollback (a crash loop, a demotion, a restart's fallback) never the tuple the owner
    /// panicked from: that one halts (tuple.rs `rollback`, `PANIC_HOLD`).
    fn choose(&self, want: &str, auto: bool) -> Option<T> {
        self.pick(want).filter(|t| !auto || !self.panic_from.contains(t))
    }
    /// The Root's own restart to a named tuple (sentinel `rollback_to`): it, if it verifies on a kernel not retired and is
    /// no tuple the owner panicked from (review §4.3 N1: that one halts), else LKG's order.
    fn to_parent(&self, to: T) -> Option<T> {
        self.to_parent_as(to, false, true)
    }
    /// The same restart, `owner`: the owner named the tuple (`trigger: "owner"`), which the hold does not refuse; `auto`:
    /// LKG's fallback is the Root's own (reason `rollback_system`), which it does.
    fn to_parent_as(&self, to: T, owner: bool, auto: bool) -> Option<T> {
        if self.verify(to) && !self.retired(to.k) { (owner || !self.panic_from.contains(&to)).then_some(to) } else { self.choose("lkg", auto) }
    }
    fn anchor(&self) -> &'static str {
        if self.free { "settled" } else { "audited" }
    }
    fn form(&mut self, t: T) {
        self.panic_from.remove(&t); // formed again through the gate: the zone runs it (ptr.rs)
        self.clock += 1;
        self.formed.insert(t, self.clock);
        self.seen.insert(t);
        self.kernels.insert(t.k);
        self.cur = t;
    }
    /// A `rollback` record onto t (current moves; a swap off its candidate ends; the gated undo is done).
    fn rolled(&mut self, t: T) {
        if self.cur != t {
            self.panic_from.remove(&t); // moved onto it, which only the owner's choice does
        }
        if self.undo == Some(t) || (self.undo_from == Some(self.cur) && self.cur != t) {
            (self.undo, self.undo_from) = (None, None); // the restart landed, or left the undone change (v0.6.0)
        }
        self.cur = t;
        self.seen.insert(t);
        self.landed.insert(t);
        if let Some(u) = self.upgrade.as_mut().filter(|u| u.to != t) {
            u.live = false;
        }
        if self.swap.as_ref().is_some_and(|s| s.to != t) {
            self.end_swap(); // kupgrade `boot`: in probation it fails; before the install it is aborted
        }
    }
    /// The swap ends; one that never installed is aborted, and on the free path its group vetoed (kupgrade `abort`).
    fn end_swap(&mut self) {
        let Some(w) = self.swap.take() else { return };
        if !w.installed && let Some(i) = self.groups.iter().position(|g| g.kernel && g.tuple == w.to) {
            let gone = self.groups.split_off(i);
            self.undone.extend(gone.iter().map(|g| g.tuple));
        }
    }
    /// A start (sup.rs `Run::start`) whose rollback goes to t, or halts with `plan` to retry.
    fn land(&mut self, t: Option<T>, plan: Retry) {
        match t {
            Some(t) => self.rolled(t),
            None => self.halted = Some(plan),
        }
    }
    /// A restart (sup.rs `Ev::Restart`): with the zone up, a start; halted or latched, only `current` moves, if it can.
    fn restart(&mut self, t: Option<T>, plan: Retry) {
        if self.latched || self.halted.is_some() {
            if let Some(t) = t {
                self.rolled(t);
            }
        } else {
            self.land(t, plan);
        }
    }
    /// An `lkg` record: the kept stack and the settle history fold it.
    fn lkg_to(&mut self, t: T, upgrade: bool) {
        self.lkg = Some(t);
        self.was_lkg.insert(t);
        (self.undo, self.undo_from) = (None, None); // V10 ends at any other `lkg` move (tuple.rs `owner_rollback_pending`)
        if upgrade {
            self.kept.clear();
            self.hist.clear();
        }
        if self.kept.last() != Some(&t) {
            self.kept.push(t);
        }
        self.hist.push(t);
    }
    /// INV-12: the one candidate in flight, a kernel swap's or an owner upgrade's.
    fn candidate(&self) -> Option<T> {
        self.swap.as_ref().map(|w| w.to).or(self.upgrade.as_ref().filter(|u| u.live).map(|u| u.to))
    }
}

/// The bodies the drill loses: those of LKG, settled and audited-good that genesis does not run.
fn drill_bodies(s: &M) -> Vec<u8> {
    let mut v: Vec<u8> = [s.lkg, s.settled, s.audited].into_iter().flatten().map(|t| t.b).filter(|b| *b != s.genesis.b).collect();
    v.dedup();
    v
}

/// Which invariant a harness weights its operations toward.
pub trait Profile: 'static + std::fmt::Debug {
    const FREE: bool;
    const TAG: &'static str;
    /// Weights: (pointers, groups, panic, upgrade, audit, swap, damage).
    const W: [u32; 7];
}

#[derive(Debug)]
pub struct Inv3;
impl Profile for Inv3 {
    const FREE: bool = true;
    const TAG: &'static str = "sm3";
    const W: [u32; 7] = [3, 6, 1, 3, 1, 4, 2];
}
#[derive(Debug)]
pub struct Inv4;
impl Profile for Inv4 {
    const FREE: bool = true;
    const TAG: &'static str = "sm4";
    const W: [u32; 7] = [4, 6, 2, 3, 1, 2, 2];
}
#[derive(Debug)]
pub struct Inv5;
impl Profile for Inv5 {
    const FREE: bool = false;
    const TAG: &'static str = "sm5";
    const W: [u32; 7] = [6, 0, 1, 3, 4, 1, 2];
}
#[derive(Debug)]
pub struct Inv10;
impl Profile for Inv10 {
    const FREE: bool = false;
    const TAG: &'static str = "sm10";
    const W: [u32; 7] = [4, 0, 2, 6, 1, 1, 4];
}
#[derive(Debug)]
pub struct Inv11;
impl Profile for Inv11 {
    const FREE: bool = false;
    const TAG: &'static str = "sm11";
    const W: [u32; 7] = [3, 0, 7, 2, 1, 1, 1];
}
#[derive(Debug)]
pub struct Inv12;
impl Profile for Inv12 {
    const FREE: bool = true;
    const TAG: &'static str = "sm12";
    const W: [u32; 7] = [3, 4, 1, 4, 1, 6, 1];
}

/// The shrunk cases of the random runs, replayed one by one ([`replay`]) on a home of their own: the harnesses above run in
/// the same test process, and a home is named by its profile's tag.
#[derive(Debug)]
pub struct Replay3;
impl Profile for Replay3 {
    const FREE: bool = Inv3::FREE;
    const TAG: &'static str = "rp3";
    const W: [u32; 7] = Inv3::W;
}

pub struct Model<P>(PhantomData<P>);

impl<P: Profile> ReferenceStateMachine for Model<P> {
    type State = M;
    type Transition = Op;

    fn init_state() -> BoxedStrategy<M> {
        let g = T { k: 0, b: 0 };
        Just(M { free: P::FREE, cur: g, lkg: Some(g), audited: Some(g), settled: None, twin: None, genesis: g, groups: Vec::new(),
            next_group: 1, undone: BTreeSet::new(), formed: BTreeMap::from([(g, 1)]), clock: 1, seen: BTreeSet::from([g]),
            was_lkg: BTreeSet::from([g]), landed: BTreeSet::new(), halted: None, panic_from: BTreeSet::new(),
            kernels: BTreeSet::from([0]), latched: false, undo: None, undo_from: None, restart: None, kept: vec![g], hist: vec![g], audit: None, upgrade: None,
            upgrades: 0, ups: Vec::new(), retired: Vec::new(), damaged: BTreeSet::new(), swap: None, jobs: 0, last: None, refuse: false })
        .boxed()
    }

    fn transitions(s: &M) -> BoxedStrategy<Op> {
        let [wp, wg, wl, wu, wa, ws, wd] = P::W;
        let body = 1..BODIES;
        let mut ops: Vec<(u32, BoxedStrategy<Op>)> = vec![
            (wp, prop_oneof![Just(Op::Rollback(Want::Lkg)), Just(Op::Rollback(Want::Anchor)), Just(Op::OwnerRollback(Named::Lkg)),
                Just(Op::OwnerRollback(Named::Settled)), Just(Op::OwnerRollback(Named::Twin)), Just(Op::Freeze), (0..4usize).prop_map(Op::Settle)].boxed()),
            (wl, prop_oneof![Just(Op::Panic), Just(Op::Resume), Just(Op::Spawn), Just(Op::RootRestart)].boxed()),
            // every harness runs the drill, so each fails when the re-anchoring (v0.5.1) or D9 (v0.5.3) is reverted
            (2, (1..BODIES, 1..4u8, any::<bool>()).prop_map(|(b, k, c)| Op::LastResort(b, k, c)).boxed()),
            (wu, prop_oneof![(1..4u8).prop_map(Op::Upgrade), any::<bool>().prop_map(Op::Commit), Just(Op::UpgradeRollback)].boxed()),
            (wa, prop_oneof![Just(Op::AuditStart), any::<bool>().prop_map(Op::AuditEnd)].boxed()),
            (ws, prop_oneof![(4..KERNELS).prop_map(Op::SwapRequest), Just(Op::SwapInstall), Just(Op::SwapPass), Just(Op::SwapFail)].boxed()),
        ];
        if wd > 0 {
            // after an upgrade, damage the anchors' bodies more often: the fallback order reaches genesis (D9)
            let anchors: Vec<u8> = [s.lkg, s.settled, s.audited].into_iter().flatten().map(|t| t.b).filter(|b| *b != 0).collect();
            let pick = if anchors.is_empty() { (1..BODIES).boxed() } else { prop::sample::select(anchors).boxed() };
            ops.push((wd, prop_oneof![pick, 0..BODIES].prop_map(Op::Damage).boxed()));
        }
        if s.free {
            ops.push((wg, prop_oneof![body.clone().prop_map(Op::Open), (4..KERNELS).prop_map(Op::OpenK),
                prop::sample::select(vec!["clean", "quiet", "flagged"]).prop_map(Op::Close), (0..3usize).prop_map(Op::Veto)].boxed()));
        } else {
            ops.push((wp + 2, prop_oneof![3 => body.prop_map(Op::Promote), 1 => Just(Op::UndoKept), 1 => Just(Op::Restarted)].boxed()));
        }
        prop::strategy::Union::new_weighted(ops.into_iter().filter(|(w, _)| *w > 0).collect()).boxed()
    }

    /// The Root's own refusals that make an operation impossible in that state (not the property under test).
    fn preconditions(s: &M, op: &Op) -> bool {
        let live = !s.latched && s.halted.is_none(); // no kernel runs while panicked, nor while halted
        let swap_free = s.swap.is_none();
        match op {
            Op::Promote(_) => live && !s.free,
            // a change is a new commit: its tuple is new (no open group's, not current)
            Op::Open(b) => live && s.free && s.groups.len() < 3 && s.upgrade.is_none() && !s.groups.iter().any(|g| g.kernel) && swap_free
                && *b != s.cur.b && !s.groups.iter().any(|g| g.tuple.b == *b),
            Op::OpenK(_) => live && s.free && s.groups.is_empty() && s.upgrade.is_none() && swap_free,
            Op::Close(_) => s.groups.first().is_some_and(|g| !g.kernel || s.swap.as_ref().is_none_or(|w| w.to != g.tuple)),
            Op::Veto(i) => *i < s.groups.len(),
            Op::Rollback(_) => live,
            Op::OwnerRollback(n) => match n { Named::Lkg => s.lkg.is_some(), Named::Settled => s.settled.is_some(), Named::Twin => s.twin.is_some() },
            Op::UndoKept => live && !s.free,
            Op::Restarted => s.restart.is_some(),
            Op::AuditStart => live && s.audit.is_none(),
            Op::AuditEnd(_) => s.audit.is_some(),
            Op::Settle(i) => *i < s.hist.len(),
            Op::Freeze => s.lkg.is_some(),
            Op::Panic | Op::Resume | Op::Spawn | Op::RootRestart => true,
            // upgrade.rs refuses a latched system, an open group, a pending upgrade, a current tuple that does not verify
            Op::Upgrade(_) => live && s.groups.is_empty() && s.upgrade.is_none() && s.verify(s.cur) && swap_free && s.audit.is_none()
                && s.undo.is_none(), // v0.6.0: refused while an owner /rollback waits for its restart
            Op::Commit(_) => s.upgrade.is_some(),
            // an undo whose tuple from before fails to verify is incomplete and leaves the upgrade pending (not modelled)
            Op::UpgradeRollback => s.upgrade.as_ref().is_some_and(|u| u.from[0].is_some_and(|t| s.verify(t))),
            Op::Damage(_) => true,
            Op::LastResort(b, k, _) => live && s.groups.is_empty() && s.upgrade.is_none() && swap_free && s.audit.is_none() && s.undo.is_none()
                && s.verify(s.cur) && *b != s.cur.b && *b != s.genesis.b && !s.damaged.contains(b) && *k != s.cur.k,
            // kupgrade `request` refuses the kernel already live (`root.args`), on both paths, and any while the owner's
            // /rollback waits for its restart (`root.busy`)
            Op::SwapRequest(k) => live && swap_free && s.upgrade.is_none() && s.undo.is_none()
                && if s.free { s.groups.first().is_some_and(|g| g.kernel && g.tuple != s.cur) } else { *k != s.cur.k },
            Op::SwapInstall => s.swap.as_ref().is_some_and(|w| !w.installed),
            Op::SwapPass | Op::SwapFail => s.swap.as_ref().is_some_and(|w| w.installed) && !s.latched,
        }
    }

    fn apply(mut s: M, op: &Op) -> M {
        s.last = Some(op.clone());
        s.refuse = false;
        match *op {
            Op::Promote(b) => {
                if s.undo.is_none() {
                    let t = T { k: s.cur.k, b };
                    let cand = s.candidate();
                    s.form(t);
                    if cand != Some(t) {
                        s.lkg_to(t, false); // INV-12: never onto the candidate in probation (ptr.rs refuses the `lkg`)
                    }
                }
            }
            Op::Open(b) => {
                let t = T { k: s.cur.k, b };
                s.groups.push(G { seq: s.next_group, parent: s.cur, tuple: t, kernel: false });
                s.next_group += 1;
                if s.cur != t {
                    s.form(t);
                }
            }
            Op::OpenK(k) => {
                let t = T { k, b: s.cur.b };
                s.groups.push(G { seq: s.next_group, parent: s.cur, tuple: t, kernel: true });
                s.next_group += 1;
            }
            Op::Close(outcome) => {
                let g = s.groups.remove(0);
                let _ = outcome;
                // a kernel change that never went live never becomes LKG (ptr.rs refuses the sentinel's move); nor one on a kernel
                // a committed owner upgrade retired (INV-10: no pointer moves onto one; ptr.rs `admit`, `runs`)
                if !s.seen.contains(&g.tuple) || s.retired(g.tuple.k) {
                    s.refuse = true;
                } else {
                    s.lkg_to(g.tuple, false);
                }
            }
            Op::Veto(i) => {
                let gone = s.groups.split_off(i);
                s.undone.extend(gone.iter().map(|g| g.tuple));
                let to = gone[0].parent;
                if gone.iter().any(|g| g.kernel) && s.swap.is_some() {
                    s.swap = None; // its group closed: the swap ends (`kupgrade::boot` or `tick`)
                }
                if s.cur != to {
                    s.restart(s.to_parent(to), Retry::To(to));
                }
            }
            Op::Rollback(w) => {
                let want = if w == Want::Lkg { "lkg" } else { s.anchor() };
                s.land(s.choose(want, true), Retry::Named(want));
            }
            Op::OwnerRollback(n) => {
                let to = match n { Named::Lkg => s.lkg, Named::Settled => s.settled, Named::Twin => s.twin }.expect("precondition");
                s.restart(s.to_parent_as(to, true, true), Retry::To(to));
            }
            Op::UndoKept => {
                // tuple::kept_parent (v0.5.3): current is LKG, the stack's previous tuple on the same kernel, not audited-good
                let ok = s.lkg == Some(s.cur) && s.undo.is_none() && s.audited != Some(s.cur);
                if let [.., to, last] = s.kept[..] && ok && last == s.cur && to.k == last.k && s.verify(to) {
                    s.lkg = Some(to);
                    if let Some(i) = s.kept.iter().rposition(|x| *x == to) {
                        s.kept.truncate(i + 1);
                    }
                    match s.hist.iter().rposition(|x| *x == to) {
                        Some(i) => s.hist.truncate(i + 1),
                        None => s.hist.retain(|x| *x != last),
                    }
                    (s.undo, s.undo_from, s.restart) = (Some(to), Some(last), Some(to));
                }
            }
            Op::Restarted => {
                let to = s.restart.take().expect("precondition");
                s.restart(s.to_parent_as(to, true, true), Retry::To(to)); // onto another tuple when the target fails to verify (V10 ends: v0.6.0)
            }
            Op::AuditStart => s.audit = Some(s.cur),
            Op::AuditEnd(ok) => {
                let tc = s.audit.take().expect("precondition");
                if ok {
                    // sealed/audit.rs `lkg_cas`, as root/sealed-eval.md §4.1 states it
                    let formed = |t: Option<T>| t.and_then(|t| s.formed.get(&t).copied()).unwrap_or(0);
                    let cas = if s.candidate() == Some(tc) {
                        "probation" // v0.6.0 (INV-12)
                    } else if s.undo.is_some() {
                        "owner_rollback" // v0.6.0: the owner's /rollback of the audited change waits for its restart
                    } else if s.cur != tc {
                        "not_current"
                    } else if s.undone.contains(&tc) {
                        "rolled_back"
                    } else if s.lkg == Some(tc) {
                        "already"
                    } else if s.lkg.is_some() && formed(Some(tc)) <= formed(s.lkg) {
                        "behind"
                    } else if s.groups.iter().any(|g| g.tuple == tc) {
                        "open_group"
                    } else {
                        "moved"
                    };
                    if !matches!(cas, "not_current" | "rolled_back" | "owner_rollback" | "probation") {
                        s.audited = Some(tc);
                    }
                    if cas == "moved" {
                        s.lkg_to(tc, false);
                    }
                }
            }
            Op::Settle(i) => s.settled = Some(s.hist[i]),
            Op::Freeze => s.twin = s.lkg,
            Op::Panic => {
                if !s.latched {
                    s.panic_from.insert(s.cur);
                    let gone = std::mem::take(&mut s.groups); // H3: every open group closes as collateral
                    s.undone.extend(gone.iter().map(|g| g.tuple));
                    s.latched = true;
                    s.audit = None; // sealed::cancel_all
                }
            }
            Op::Resume => {
                let anchor = s.anchor();
                if s.latched {
                    s.latched = false;
                    let t = s.choose(anchor, false);
                    s.land(t, Retry::Named(anchor)); // v0.6.0: none usable: the start halts, never runs current
                    if t.is_some() {
                        let on = s.cur;
                        s.panic_from.remove(&on); // the `resume` record names the tuple it resumed on (ptr.rs); RD-N5: none, none
                    }
                } else if let Some(plan) = s.halted {
                    // v0.6.0: the owner's resume of a standing halt retries its rollback, as the owner's choice
                    let t = match plan { Retry::Named(n) => s.choose(n, false), Retry::To(to) => s.to_parent_as(to, true, false) };
                    s.halted = None;
                    s.land(t, plan);
                    if let Some(t) = t {
                        s.panic_from.remove(&t); // REV-E-ROOT RE-S1: the owner's choice ran it, also from itself (ptr.rs `rollback`)
                    }
                }
            }
            Op::Spawn => {}
            Op::RootRestart => {
                s.restart = None; // the restart the previous Root queued ends with it
                if s.swap.as_ref().is_some_and(|w| !w.installed) {
                    s.end_swap(); // kupgrade `loaded`: a swap the previous Root had not installed is aborted
                }
                // v0.6.0: a standing halt stays; otherwise the first start replays the owner's /rollback still recorded
                if let (Some(to), false, None) = (s.undo, s.latched, s.halted) {
                    s.land(s.to_parent_as(to, true, true), Retry::To(to));
                }
            }
            Op::Upgrade(k) => {
                // the Root is stopped for it (a queued owner restart is lost) and the probe starts it again (`root_start`)
                (s.undo, s.undo_from, s.restart) = (None, None, None);
                s.upgrades += 1;
                let from = [Some(s.cur), s.lkg, s.audited, s.settled, s.twin];
                let (to, changed) = (T { k, b: s.cur.b }, k != s.cur.k);
                if changed {
                    s.form(to);
                    s.ups.push((s.upgrades, k));
                }
                s.upgrade = Some(Up { id: s.upgrades, from, to, committed: false, live: changed });
            }
            Op::Commit(crash) => {
                let up = s.upgrade.clone().expect("precondition");
                if s.cur == up.to {
                    let from = up.from[0].expect("current");
                    if up.to != from && s.lkg != Some(up.to) {
                        // the commit's `lkg{upgrade}`: ptr.rs retires every kernel known then but the release's
                        let mut old = s.kernels.clone();
                        old.extend([s.lkg, s.audited, s.settled, s.twin].into_iter().flatten().map(|t| t.k));
                        old.remove(&up.to.k);
                        s.retired.retain(|(u, _)| *u != up.id);
                        s.retired.push((up.id, old));
                        s.lkg_to(up.to, true);
                    }
                    // root.md §3.7.2: each anchor not on the release's kernel takes it, with its own body
                    for a in [&mut s.audited, &mut s.settled, &mut s.twin] {
                        if let Some(t) = *a && t.k != up.to.k {
                            *a = Some(T { k: up.to.k, b: t.b });
                        }
                    }
                    s.upgrade = if crash { Some(Up { committed: true, live: false, ..up }) } else { None };
                }
            }
            Op::UpgradeRollback => {
                let up = s.upgrade.take().expect("precondition");
                let [cur, lkg, audited, settled, twin] = up.from;
                let cur = cur.expect("current");
                if s.cur != cur && s.verify(cur) {
                    s.rolled(cur);
                }
                // the upgrade is rolled back: its kernel is no release kernel (D9), nothing it retired stays retired
                s.ups.retain(|(u, _)| *u != up.id);
                s.retired.retain(|(u, _)| *u != up.id);
                if lkg != s.lkg && let Some(l) = lkg {
                    s.lkg_to(l, true);
                }
                (s.audited, s.settled, s.twin) = (audited, settled, twin);
            }
            Op::Damage(b) => {
                s.damaged.insert(b);
            }
            Op::SwapRequest(k) => {
                s.jobs += 1;
                let to = if s.free { s.groups[0].tuple } else { T { k, b: s.cur.b } };
                s.swap = Some(Sw { job: s.jobs, from: s.cur, to, installed: false });
            }
            Op::SwapInstall => {
                let w = s.swap.clone().expect("precondition");
                let open = !s.free || s.groups.iter().any(|g| g.kernel && g.tuple == w.to);
                // V10: while the owner's /rollback waits, the core refuses the candidate's `tuple`, and the swap aborts
                if open && s.verify(w.to) && s.undo.is_none() {
                    s.form(w.to);
                    s.swap = Some(Sw { installed: true, ..w });
                } else {
                    s.swap = None; // aborted: the previous tuple starts again, and on the free path the group is vetoed
                    if let Some(i) = s.groups.iter().position(|g| g.kernel && g.tuple == w.to) {
                        let gone = s.groups.split_off(i);
                        s.undone.extend(gone.iter().map(|g| g.tuple));
                    }
                    if !s.verify(w.from) {
                        s.land(s.choose("lkg", true), Retry::Named("lkg"));
                    }
                }
            }
            Op::SwapPass => s.swap = None,
            Op::LastResort(b, k, commit) => {
                let mut ops = if s.free { vec![Op::Open(b), Op::Close("clean")] } else { vec![Op::Promote(b)] };
                ops.extend([Op::AuditStart, Op::AuditEnd(true), Op::Upgrade(k)]);
                ops.extend(commit.then_some(Op::Commit(false)));
                for op in ops {
                    s = Self::apply(s, &op);
                }
                for d in drill_bodies(&s) {
                    s = Self::apply(s, &Op::Damage(d));
                }
                s = Self::apply(s, &Op::Rollback(Want::Anchor));
                s.last = Some(op.clone());
            }
            Op::SwapFail => {
                let w = s.swap.take().expect("precondition");
                if let Some(i) = s.groups.iter().position(|g| g.kernel && g.tuple == w.to) {
                    let gone = s.groups.split_off(i); // H1 closes the kernel group (and any after it) rolled back
                    s.undone.extend(gone.iter().map(|g| g.tuple));
                }
                s.land(s.to_parent(w.from), Retry::To(w.from));
            }
        }
        s
    }
}

// ------------------------------------------------------------------------------------------------ the system under test

/// The Root on its test home, and the table from abstract tuples to the ids the Root forms.
pub struct Sut<P> {
    dir: PathBuf,
    p: Paths,
    root: Option<Arc<Root>>,
    kernel: Vec<Value>,
    body: Vec<(String, String)>,
    ids: BTreeMap<String, T>,
    /// The upgrade's journal as `upgrade.rs` keeps it (`from`, `to`), while one is pending.
    journal: Option<Value>,
    audit: Option<String>,
    /// The gated `/rollback`'s restart target (the sentinel's `Restart{to}`), until it runs.
    undo: Option<String>,
    was_latched: bool,
    was_lkg: Option<String>,
    /// `current` and the tuple the owner panicked from, before the op (INV-11's panic hold).
    was_cur: Option<String>,
    was_panic: BTreeSet<String>,
    _p: PhantomData<P>,
}

impl<P: Profile> Sut<P> {
    fn r(&self) -> &Arc<Root> {
        self.root.as_ref().expect("a booted Root")
    }
    fn json(&self, t: T) -> Value {
        let (bin, sha) = &self.body[t.b as usize];
        json!({"body": {"binary": bin, "sha": sha}, "ext": {"components": [], "set": null}, "kernel": self.kernel[t.k as usize], "v": 1})
    }
    fn id(&self, t: T) -> String {
        tuple::id_of(&self.json(t))
    }
    fn abs(&self, id: &Option<String>) -> Option<T> {
        id.as_ref().map(|i| *self.ids.get(i).unwrap_or_else(|| panic!("the Root names a tuple {i} the model has no content for")))
    }
    fn ptrs(&self) -> [Option<T>; 6] {
        let p = lock(&self.r().sup.ptrs).clone();
        [self.abs(&p.current), self.abs(&p.lkg), self.abs(&p.audited), self.abs(&p.settled), self.abs(&p.twin), self.abs(&p.genesis)]
    }
    fn append(&self, kind: &str, data: Value) -> Option<Value> {
        self.r().append(kind, data)
    }
    /// sup.rs `start` up to the spawn: the tuple the plan picks, `kupgrade::boot`, the `rollback` record.
    fn start(&self, mut plan: Plan) {
        let root = self.r();
        let picked = match plan.target {
            Some("parent") => crate::sentinel::rollback_to(root, &plan.cause, plan.reason).map(|(id, d)| (id, Some(d))),
            Some("swap") => crate::sup::kupgrade::install(root, &mut plan),
            Some(t) => tuple::rollback(root, t, plan.reason).map(|(id, d)| (id, Some(d))),
            None => Err("no target".into()),
        };
        let Ok((id, rec)) = picked.map_err(|e| {
            let (_, d) = crate::sup::halt_record(&plan, &e); // `no_tuple` or `panic_hold`: the Root halts; nothing moves
            self.append("halt", d);
        }) else { return };
        crate::sup::kupgrade::boot(root, &mut plan, &id);
        if let Some(d) = rec {
            assert!(self.append("rollback", d.clone()).is_some(), "a rollback record is never refused: {d}");
        }
    }
    /// A restart to `to` (the sentinel's `Restart{to}`), from `trigger`: `owner` for the owner's lines (sentinel
    /// `rollback_line`), which the panic hold does not refuse (review §4.3 N1).
    fn restart_to(&self, to: T, trigger: &str) {
        let plan = Plan { target: Some("parent"), reason: "rollback_system", cause: json!({"to": self.id(to), "trigger": trigger}), panic: Value::Null,
            mode: None };
        if self.halted() || matches!(lock(&self.r().st).slot, Slot::Panicked { .. }) {
            // sup.rs `Ev::Restart` with no zone: only `current` moves, and a failure leaves the halt as it was
            if let Ok((_, d)) = crate::sentinel::rollback_to(self.r(), &plan.cause, plan.reason) {
                self.append("rollback", d);
            }
            return;
        }
        self.start(plan);
    }
    /// A halt the records leave standing (sup.rs `standing_halt`), as a restarted Root would find it.
    fn halted(&self) -> bool {
        crate::sup::standing_halt(&crate::lineage::records(&self.p.rh).unwrap(), None).is_some()
    }
    fn group_seq(&self) -> u64 {
        let recs = crate::lineage::records(&self.p.rh).unwrap();
        recs.iter().filter(|r| r["kind"] == "change_open").filter_map(|r| r["data"]["group"].as_u64()).max().unwrap_or(0) + 1
    }
    fn open_seqs(&self) -> Vec<u64> {
        let mut o = BTreeSet::new();
        for r in crate::lineage::records(&self.p.rh).unwrap() {
            match (r["kind"].as_str(), r["data"]["group"].as_u64()) {
                (Some("change_open"), Some(g)) => drop(o.insert(g)),
                (Some("change_close"), Some(g)) => drop(o.remove(&g)),
                _ => {}
            }
        }
        o.into_iter().collect()
    }
    fn close(&self, seq: u64, outcome: &str) {
        let attribution = if outcome == "rolled_back" { json!("direct") } else { Value::Null };
        self.append("change_close", json!({"attribution": attribution, "group": seq, "live": {}, "outcome": outcome, "trigger": null, "turns": 20}))
            .expect("change_close");
    }
}

impl<P: Profile> StateMachineTest for Sut<P> {
    type SystemUnderTest = Self;
    type Reference = Model<P>;

    fn init_test(s: &M) -> Self {
        SHARED_PROCESS.with(|s| s.set(true)); // the sealed cancel is process-wide; other tests run sealed work
        let extra = if s.free { "[extend]\nmode = \"free\"\n" } else { "" };
        let (dir, root) = crate::grant::tests::test_home(P::TAG, extra);
        let p = root.p.clone();
        let max = tuple::store_max(&root);
        // the kernels as `tuple::kernel_part` forms them from `kernel/bin` (an upgrade's replace step copies them there)
        let mut kernel = Vec::new();
        for k in 0..KERNELS {
            std::fs::write(p.i("kernel/bin/init-kernel"), format!("kernel-{k}\n")).unwrap();
            kernel.push(tuple::kernel_part(&root).unwrap().expect("a kernel"));
        }
        std::fs::write(p.i("kernel/bin/init-kernel"), "kernel-0\n").unwrap();
        let body: Vec<(String, String)> = (0..BODIES).map(|b| {
            let bytes = format!("body-{b}\n");
            (tuple::put(&p.rh, &mut bytes.as_bytes(), None, max).unwrap(), format!("{b:x}").repeat(40))
        }).collect();
        let mut sut = Sut::<P> { dir, p, root: Some(root), kernel, body, ids: BTreeMap::new(), journal: None, audit: None, undo: None,
            was_latched: false, was_lkg: None, was_cur: None, was_panic: BTreeSet::new(), _p: PhantomData };
        crate::sup::kupgrade::tick(sut.r()); // its once-per-process load of an unfinished swap: none on a new home
        for k in 0..KERNELS {
            for b in 0..BODIES {
                let t = T { k, b };
                sut.ids.insert(sut.id(t), t);
            }
        }
        // genesis: the seed's promotion at install, on the installed kernel (tuple.rs `on_promotion`)
        *lock(&sut.r().sup.install) = Some(sut.kernel[0].clone());
        tuple::on_promotion(sut.r(), &json!({"body_binary": sut.body[0].0, "components": [], "ext_set": null, "lkg": true, "sha": sut.body[0].1}));
        *lock(&sut.r().sup.install) = None;
        let lkg = lock(&sut.r().sup.ptrs).lkg.clone();
        sut.was_lkg = lkg;
        sut
    }

    fn apply(mut sut: Self, m: &M, op: Op) -> Self {
        let latched = matches!(lock(&sut.r().st).slot, Slot::Panicked { .. });
        let (lkg, cur, panic) = { let c = lock(&sut.r().sup.ptrs); (c.lkg.clone(), c.current.clone(), c.panic_from().clone()) };
        (sut.was_latched, sut.was_lkg, sut.was_cur, sut.was_panic) = (latched, lkg, cur, panic);
        crate::sentinel::reload(sut.r()); // the engine acts on the groups these records hold, as it would on its own
        match op {
            Op::Promote(b) => {
                let d = json!({"body_binary": sut.body[b as usize].0, "components": [], "ext_set": null, "lkg": true, "sha": sut.body[b as usize].1});
                tuple::on_promotion(sut.r(), &d);
            }
            Op::Open(b) => {
                let cur = sut.abs(&lock(&sut.r().sup.ptrs).current).expect("current");
                let t = T { k: cur.k, b };
                let (j, tid) = (sut.json(t), sut.id(t));
                tuple::save(&sut.p.rh, &j).unwrap();
                let seq = sut.group_seq();
                sut.append("change_open", json!({"caps": [], "checks": {"A0": "pass", "A4": "skip", "A5": "pass"}, "group": seq, "level": 1,
                    "parent_tuple": sut.id(cur), "readmit": false, "scope": "t0", "sha": sut.body[b as usize].1, "snapshot": null, "tuple": tid}))
                    .expect("change_open");
                if cur != t {
                    sut.append("tuple", json!({"id": tid, "tuple": j})).expect("the change goes live");
                }
            }
            Op::OpenK(k) => {
                let cur = sut.abs(&lock(&sut.r().sup.ptrs).current).expect("current");
                let t = T { k, b: cur.b };
                tuple::save(&sut.p.rh, &sut.json(t)).unwrap();
                let seq = sut.group_seq();
                sut.append("change_open", json!({"caps": [], "group": seq, "parent_tuple": sut.id(cur), "readmit": false, "scope": "k",
                    "sha": "f".repeat(40), "snapshot": null, "tuple": sut.id(t)})).expect("change_open");
            }
            Op::Close(outcome) => {
                let seq = sut.open_seqs()[0];
                sut.close(seq, outcome);
                let tuple = crate::lineage::records(&sut.p.rh).unwrap().iter().rev()
                    .find(|r| r["kind"] == "change_open" && r["data"]["group"] == seq).map(|r| r["data"]["tuple"].clone()).unwrap();
                let moved = sut.append("lkg", json!({"tuple": tuple}));
                assert_eq!(moved.is_none(), m.refuse, "the sentinel's lkg move onto {tuple}: refused {}", moved.is_none());
            }
            Op::Veto(i) => {
                let seqs = sut.open_seqs();
                let recs = crate::lineage::records(&sut.p.rh).unwrap();
                let parent = recs.iter().rev().find(|r| r["kind"] == "change_open" && r["data"]["group"] == seqs[i])
                    .map(|r| r["data"]["parent_tuple"].as_str().unwrap().to_string()).unwrap();
                // `change.veto`: the engine closes the group and every newer one, then asks for the restart, which a
                // Root with no kernel running performs at once (sup.rs `Ev::Restart`)
                crate::sentinel::veto(sut.r(), &json!({"group": seqs[i], "reason": "E2"})).expect("an open group");
                if lock(&sut.r().sup.ptrs).current.as_deref() != Some(parent.as_str()) {
                    sut.restart_to(sut.ids[&parent], "E2");
                }
                crate::sup::kupgrade::tick(sut.r()); // a swap whose group closed before its install is aborted
            }
            Op::Rollback(w) => {
                let want = if w == Want::Lkg { "lkg" } else { crate::ledger::anchor(sut.r()) };
                sut.start(Plan { target: Some(want), reason: if w == Want::Lkg { "rollback_system" } else { "demotion" }, cause: Value::Null,
                    panic: Value::Null, mode: None });
            }
            Op::OwnerRollback(n) => {
                let to = { let p = lock(&sut.r().sup.ptrs); match n { Named::Lkg => p.lkg.clone(), Named::Settled => p.settled.clone(), Named::Twin => p.twin.clone() } };
                sut.restart_to(sut.ids[&to.expect("precondition")], "owner");
            }
            Op::UndoKept => {
                if let Ok((to, _)) = tuple::undo_kept(sut.r()) {
                    sut.undo = Some(to);
                }
            }
            Op::Restarted => {
                let to = sut.undo.take().expect("the owner's /rollback queued a restart");
                sut.restart_to(sut.ids[&to], "owner");
            }
            Op::AuditStart => {
                let cur = lock(&sut.r().sup.ptrs).current.clone();
                sut.audit = cur;
            }
            Op::AuditEnd(ok) => {
                let tc = sut.audit.take().expect("an audit");
                let data = json!({"partial": false, "reason": "owner", "regression": !ok, "trigger": "none", "tuple": tc});
                crate::sealed::audit::conclude(sut.r(), &sut.p.rh, &tc, data, ok).expect("the audit's records");
            }
            Op::Settle(i) => {
                let t = m.settled.expect("settled");
                let _ = i;
                sut.append("settled", json!({"tuple": sut.id(t)})).expect("settled");
            }
            Op::Freeze => {
                let lkg = lock(&sut.r().sup.ptrs).lkg.clone();
                sut.append("twin", json!({"reason": "enable", "snapshot": null, "tuple": lkg})).expect("twin");
            }
            Op::Panic => {
                crate::panic::panic(sut.r(), "owner"); // H3: the sentinel closes every open group as collateral
                sut.audit = None;
            }
            Op::Resume => {
                if matches!(lock(&sut.r().st).slot, Slot::Panicked { .. }) || !sut.halted() {
                    let r = crate::panic::resume(sut.r());
                    assert!(r.is_ok(), "{r:?}");
                } else {
                    // a standing halt: panic.rs `resume` asks for `resume_plan`, and sup.rs `Ev::Start` writes `halt{on:false}`
                    let recs = crate::lineage::records(&sut.p.rh).unwrap();
                    let (reason, _) = crate::sup::standing_halt(&recs, None).expect("halted");
                    sut.append("halt", json!({"on": false, "reason": reason, "retry_at": null}));
                    sut.start(crate::sup::resume_plan(&recs));
                }
            }
            Op::Spawn => {
                let a = json!({"args": [], "cwd": sut.p.ih, "env": {}, "kind": "body", "params": {}, "profile": "body", "program": "/usr/bin/true"});
                let e = crate::zone::spawn(sut.r(), &a).map(|_| ()).expect_err("this Root runs no kernel: every spawn is refused");
                if m.latched {
                    assert_eq!((e.0, e.2["mode"].as_str()), ("root.mode", Some("panicked")), "INV-11: latch ⇒ no spawn: {e:?}");
                }
            }
            Op::RootRestart => {
                let before = format!("{:?}", *lock(&sut.r().sup.ptrs));
                drop(sut.root.take());
                let root = Root::boot(sut.p.clone()).expect("the Root starts again");
                let recs = crate::lineage::records(&sut.p.rh).unwrap();
                assert_eq!(before, format!("{:?}", crate::ptr::Core::fold(&recs)), "INV-7: the live fold is the cold fold");
                assert_eq!(before, format!("{:?}", *lock(&root.sup.ptrs)));
                root.append("root_start", json!({"charter": null, "root_sha256": null, "root_version": crate::install::VERSION}));
                crate::sup::kupgrade::tick(&root); // the supervisor's first tick: a swap the previous Root left unfinished
                sut.root = Some(root);
                sut.undo = None;
                // sup.rs `start`: no first start while panicked or halted; else the owner's /rollback replayed (`replayed`)
                if !matches!(lock(&sut.r().st).slot, Slot::Panicked { .. }) && !sut.halted() {
                    let plan = crate::sup::replayed(sut.r(), Plan::plain("cold"));
                    if plan.target.is_some() {
                        sut.start(plan);
                    }
                }
            }
            Op::Upgrade(k) => {
                let p = lock(&sut.r().sup.ptrs).clone();
                let cur_id = p.current.clone().expect("current");
                let cur = tuple::load(&sut.p.rh, &cur_id).expect("current is stored");
                let n = m.upgrades;
                let mut j = json!({"id": format!("u-{n}"), "phase": "replacing", "from": {"version": "0.5.6", "tuple": cur_id, "lkg": p.lkg,
                    "audited": p.audited, "settled": p.settled, "twin": p.twin}, "to": {"version": "0.6.0", "tuple": null}});
                std::fs::write(sut.p.i("kernel/bin/init-kernel"), format!("kernel-{k}\n")).unwrap(); // the replace step's copy
                let to = crate::upgrade::replaced_tuple(sut.r(), &cur, &cur_id, &j).expect("the replace step");
                j["to"]["tuple"] = json!(to);
                j["phase"] = json!("replaced");
                sut.journal = Some(j);
                // the probe's Root starts on the new tuple (a stopped Root's queued restart is gone)
                sut.append("root_start", json!({"charter": null, "root_sha256": null, "root_version": crate::install::VERSION}));
                sut.undo = None;
            }
            Op::Commit(crash) => {
                let j = sut.journal.clone().expect("a pending upgrade");
                let r = crate::upgrade::commit_lineage(sut.r(), &j);
                if r.is_ok() && !crash {
                    sut.journal = None;
                }
            }
            Op::UpgradeRollback => {
                let j = sut.journal.take().expect("a pending upgrade");
                let root = sut.r().clone();
                let mut errs = Vec::new();
                crate::upgrade::undo_lineage(&sut.p, &j, &mut || Ok(root.clone()), &mut errs).expect("undo");
            }
            Op::Damage(b) => {
                let f = sut.p.rh.join("store/blobs").join(&sut.body[b as usize].0);
                let _ = std::fs::remove_file(f); // exact path, stored by init_test
            }
            Op::SwapRequest(k) => {
                let cur = sut.abs(&lock(&sut.r().sup.ptrs).current).expect("current");
                let w = m.swap.clone().expect("the model's swap");
                let _ = k;
                tuple::save(&sut.p.rh, &sut.json(w.to)).unwrap();
                let group = if m.free { sut.open_seqs().first().copied() } else { None };
                let job = format!("s-{:06}", w.job);
                sut.append("kernel_upgrade", json!({"from": sut.id(cur), "group": group, "job": job, "kstate": null, "source": "agent",
                    "stage": "requested", "to": sut.id(w.to)})).expect("kernel_upgrade");
                // gog, prepare and the old kernel's exit 75 are not modelled: the job waits as in its gate-of-gates
                lock(&sut.r().sup.swap).job = Some(crate::sup::kupgrade::Job { id: job, group, from: sut.id(cur), to: sut.id(w.to), kstate: None,
                    stage: crate::sup::kupgrade::Stage::Gog, free: m.free });
            }
            Op::SwapInstall => {
                let j = {
                    let mut s = lock(&sut.r().sup.swap);
                    let j = s.job.as_mut().expect("a swap job");
                    j.stage = crate::sup::kupgrade::Stage::Installing; // the old kernel exited 75 (`exited`)
                    j.clone()
                };
                // an abort (`kupgrade::abort`) vetoes the kernel group, which never went live
                sut.start(Plan { target: Some("swap"), reason: "kernel_upgrade", cause: json!({"job": j.id, "to": j.to}), panic: Value::Null, mode: None });
            }
            Op::SwapPass => {
                let j = lock(&sut.r().sup.swap).job.take().expect("a swap job");
                sut.append("kernel_upgrade", json!({"from": j.from, "group": j.group, "job": j.id, "kstate": null, "source": "agent",
                    "stage": "probation_pass", "to": j.to})).expect("probation_pass");
            }
            Op::LastResort(b, k, commit) => {
                let was = (sut.was_latched, sut.was_lkg.clone(), sut.was_cur.clone(), sut.was_panic.clone());
                let mut ops = if m.free { vec![Op::Open(b), Op::Close("clean")] } else { vec![Op::Promote(b)] };
                ops.extend([Op::AuditStart, Op::AuditEnd(true), Op::Upgrade(k)]);
                ops.extend(commit.then_some(Op::Commit(false)));
                for op in ops {
                    sut = Self::apply(sut, m, op);
                }
                let [_, lkg, audited, settled, _, genesis] = sut.ptrs();
                let mut bodies: Vec<u8> = [lkg, settled, audited].into_iter().flatten().map(|t| t.b).filter(|b| Some(*b) != genesis.map(|g| g.b)).collect();
                bodies.dedup();
                for d in bodies {
                    sut = Self::apply(sut, m, Op::Damage(d));
                }
                sut = Self::apply(sut, m, Op::Rollback(Want::Anchor));
                (sut.was_latched, sut.was_lkg, sut.was_cur, sut.was_panic) = was;
            }
            Op::SwapFail => {
                let to = lock(&sut.r().sup.swap).job.as_ref().map(|j| j.to.clone());
                if let Some(x) = lock(&sut.r().sup.swap).job.as_mut() {
                    x.stage = crate::sup::kupgrade::Stage::Probation { until: i64::MAX };
                }
                // H1 closes the kernel group rolled back; the swap's own rollback is the Root's
                let recs = crate::lineage::records(&sut.p.rh).unwrap();
                let seqs = sut.open_seqs();
                if let Some(i) = seqs.iter().position(|g| recs.iter().any(|r| r["kind"] == "change_open" && r["data"]["group"] == *g
                    && r["data"]["tuple"].as_str() == to.as_deref())) {
                    for &g in &seqs[i..] {
                        sut.close(g, "rolled_back");
                    }
                }
                let plan = crate::sup::kupgrade::exited(sut.r(), &Slot::Running, Some(1)).expect("a crash in probation rolls back").0;
                sut.start(plan);
            }
        }
        sut
    }

    fn check_invariants(sut: &Self, m: &M) {
        let root = sut.r();
        let [cur, lkg, audited, settled, twin, genesis] = sut.ptrs();
        // A_root: the Root's pointers are the model's
        assert_eq!((cur, lkg, audited, settled, twin, genesis), (Some(m.cur), m.lkg, m.audited, m.settled, m.twin, Some(m.genesis)),
            "A_root: (current, lkg, audited, settled, twin, genesis) after {:?}", m.last);
        let latched = matches!(lock(&root.st).slot, Slot::Panicked { .. });
        assert_eq!(latched, m.latched, "the latch after {:?}", m.last);
        let core = lock(&root.sup.ptrs);
        let open: BTreeSet<T> = core.open_tuples().iter().map(|i| sut.ids[i]).collect();
        assert_eq!(open, m.groups.iter().map(|g| g.tuple).collect::<BTreeSet<T>>(), "the open groups after {:?}", m.last);
        // INV-3: current, what the zone runs, is a tuple the Root admitted or installed itself: LKG, an open group's, a
        // rollback target, the swap's or the upgrade's candidate; while the owner's /rollback waits for its restart, the
        // kept change it undoes. A latched zone runs nothing (the resume rolls back first).
        let cand = core.swap().and_then(|s| sut.ids.get(&s.tuple).copied());
        let mut admitted: BTreeSet<T> = [lkg, audited, settled, twin, genesis, cand, m.upgrade.as_ref().map(|u| u.to)].into_iter().flatten().collect();
        admitted.extend(open.iter().copied());
        admitted.insert(m.genesis_on());
        admitted.extend(m.was_lkg.iter().copied()); // a kept change the owner undoes runs until the restart
        admitted.extend(m.landed.iter().copied()); // a rollback's target stays admitted after `settled` moves on (scale 10)
        assert!(latched || m.halted.is_some() || admitted.contains(&m.cur), "INV-3: current {:?} is none of {admitted:?}", m.cur);
        // INV-4: every pointer and every group's parent is in the store; the blobs of every tuple not damaged are too
        for t in [cur, lkg, audited, settled, twin, genesis].into_iter().flatten().chain(m.groups.iter().map(|g| g.parent)) {
            let s = tuple::load(&sut.p.rh, &sut.id(t));
            assert!(s.is_some(), "INV-4: {t:?} is not in the store");
            assert_eq!(tuple::verify(&sut.p.rh, &s.unwrap()), m.verify(t), "INV-4: the blobs of {t:?}");
        }
        // INV-5: lkg names a tuple that ran, never moves onto an open group's tuple or a candidate in probation, and moves
        // only at its causes
        let moved = sut.was_lkg != core.lkg;
        if moved {
            let causes = matches!(m.last, Some(Op::Promote(_) | Op::Close(_) | Op::AuditEnd(true) | Op::Commit(_) | Op::UpgradeRollback | Op::UndoKept
                | Op::LastResort(..)));
            assert!(causes, "INV-5: lkg moved at {:?}", m.last);
        }
        if let Some(l) = lkg {
            assert!(m.seen.contains(&l), "INV-5: lkg {l:?} never ran");
            assert!(!moved || !open.contains(&l), "INV-5: lkg moved onto {l:?}, an open group's tuple");
            if let Some(w) = m.swap.as_ref().filter(|w| w.installed) {
                assert_ne!(l, w.to, "INV-12: lkg is the swap's candidate in probation");
            }
            if let Some(u) = m.upgrade.as_ref().filter(|u| u.live) {
                assert_ne!(l, u.to, "INV-12: lkg is the upgrade's candidate before its commit");
            }
        }
        // INV-10: after a commit no anchor is on a kernel it retired, and no rollback (a resume, a demotion, the genesis last
        // resort, a restart onto a named tuple) lands on one; an owner upgrade's own candidate may be one an older commit retired
        let rolled = m.halted.is_none() && matches!(m.last, Some(Op::Rollback(_) | Op::OwnerRollback(_) | Op::Veto(_) | Op::Restarted | Op::Resume
            | Op::SwapFail | Op::LastResort(..)));
        for (name, t) in [("current", cur.filter(|_| rolled)), ("lkg", lkg), ("audited", audited), ("settled", settled), ("twin", twin)] {
            if let Some(t) = t.filter(|_| m.upgrade.is_none() || name == "current") {
                assert!(!m.retired(t.k), "INV-10: {name} {t:?} runs a kernel an upgrade replaced");
            }
        }
        // INV-11: latch ⇒ the latch file; only `resume` clears it, across a Root restart too
        assert_eq!(std::fs::symlink_metadata(crate::panic::latch(&sut.p.rh)).is_ok(), latched, "INV-11: the latch file");
        if sut.was_latched && m.last != Some(Op::Resume) {
            assert!(latched, "INV-11: only resume clears the latch ({:?})", m.last);
        }
        // INV-11 (v0.6.0): after a panic, no rollback the owner did not choose (a crash loop's, a demotion's, a veto's) moves
        // current onto a tuple the owner panicked from, any panic's (review §4.3 S1): the start halts instead (`panic_hold`).
        // The owner's resume, `/rollback lkg` and the gated `/rollback` (its restart, replayed at a Root start) may go to the
        // tuple they name, which the undo's stack may make that one (scale 10: `Promote(2) Panic Resume Promote(1) UndoKept
        // Restarted`); a restart's fallback is the Root's, and the model's (`to_parent`) passes over it, as it does the Root's
        // own restart to a named tuple (N1). A promotion through the gate may form it again.
        assert_eq!(core.panic_from().iter().map(|i| sut.ids[i]).collect::<BTreeSet<T>>(), m.panic_from, "the tuples the owner panicked from, after {:?}",
            m.last);
        if let Some(p) = core.current.as_deref().filter(|c| sut.was_panic.contains(*c) && sut.was_cur.as_deref() != Some(*c)) {
            let auto = matches!(m.last, Some(Op::Rollback(_) | Op::Veto(_) | Op::SwapFail | Op::LastResort(..)));
            assert!(!auto, "INV-11: {:?} rolled back onto {p}, the tuple the owner panicked from", m.last);
        }
        // INV-12: one swap in flight (the core's single slot), and it is the model's
        assert_eq!(cand, m.candidate(), "INV-12: the swap in flight after {:?}", m.last);
    }

}

/// The test home goes with the system under test, also when a step's check fails (proptest drops it while unwinding, and
/// a failing run would otherwise leave one home per case it shrinks through).
impl<P> Drop for Sut<P> {
    fn drop(&mut self) {
        drop(self.root.take());
        let _ = std::fs::remove_dir_all(&self.dir); // exact path, made by test_home
    }
}

prop_state_machine! {
    #![proptest_config(crate::props::config(16))]
    #[test]
    fn inv3_no_unwatched_code(sequential 1..32 => Sut<Inv3>);
    #[test]
    fn inv4_the_recoverable_region(sequential 1..32 => Sut<Inv4>);
    #[test]
    fn inv5_lkg_provenance(sequential 1..32 => Sut<Inv5>);
    #[test]
    fn inv10_anchors_after_an_upgrade(sequential 1..32 => Sut<Inv10>);
    #[test]
    fn inv11_the_latch(sequential 1..32 => Sut<Inv11>);
    #[test]
    fn inv12_one_swap_and_probation(sequential 1..32 => Sut<Inv12>);
}

/// A test home with a genesis tuple on kernel 0 (as `init_test` forms it).
fn home(tag: &str, extra: &str) -> (PathBuf, Arc<Root>) {
    let (dir, root) = crate::grant::tests::test_home(tag, extra);
    std::fs::write(root.p.i("kernel/bin/init-kernel"), "kernel-0\n").unwrap();
    *lock(&root.sup.install) = tuple::kernel_part(&root).unwrap();
    let max = tuple::store_max(&root);
    let body = tuple::put(&root.p.rh, &mut &b"body-0\n"[..], None, max).unwrap();
    tuple::on_promotion(&root, &json!({"body_binary": body, "components": [], "ext_set": null, "lkg": true, "sha": "0".repeat(40)}));
    *lock(&root.sup.install) = None;
    (dir, root)
}

/// INV-12 (v0.6.0): an agent's kernel swap is refused while an owner upgrade is uncommitted (its probe runs the zone):
/// one swap in flight.
#[test]
fn no_kernel_swap_during_an_owner_upgrade() {
    let (dir, root) = home("sm12b", "[extend]\nmode = \"free\"\n");
    let lin = |kind: &str, data: Value| {
        let mut lg = lock(&root.lin);
        root.append_unchecked(&mut lg, "root", kind, data).unwrap()
    };
    lin("ladder", json!({"cause": "unlock", "direction": "up", "from": 0, "to": 1, "trigger": {"kind": "test_fixture", "seq": 0}}));
    let cur = lock(&root.sup.ptrs).current.clone().unwrap();
    let mut t = tuple::load(&root.p.rh, &cur).unwrap();
    std::fs::write(root.p.i("kernel/bin/init-kernel"), "kernel-1\n").unwrap();
    t["kernel"] = tuple::kernel_part(&root).unwrap().unwrap();
    let ik = t["kernel"]["init_kernel"].as_str().unwrap().to_string();
    let id = tuple::save(&root.p.rh, &t).unwrap();
    root.append("tuple", json!({"id": id, "tuple": t, "upgrade": {"from": "0.5.6", "id": "u-1", "to": "0.6.0"}})).unwrap();
    let e = crate::sup::kupgrade::request(&root, &json!({"init_kernel": ik, "initctl": ""})).unwrap_err();
    assert_eq!((e.0, e.2["reason"].as_str()), ("root.busy", Some("upgrade")), "{e:?}");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// INV-3 (v0.6.0): a resume whose rollback finds no tuple that verifies asks the start for the anchor again (which halts
/// `no_tuple`), never to start `current`, the tuple the owner panicked on. Before v0.6.0 the start went to current.
#[test]
fn a_resume_with_no_usable_tuple_never_starts_current() {
    let (dir, root) = home("sm11b", "");
    for e in std::fs::read_dir(root.p.rh.join("store/blobs")).unwrap().flatten() {
        let _ = std::fs::remove_file(e.path()); // exact paths, the blobs `home` stored
    }
    SHARED_PROCESS.with(|s| s.set(true));
    let cur = lock(&root.sup.ptrs).current.clone().unwrap();
    crate::panic::panic(&root, "owner");
    let r = crate::panic::resume(&root).unwrap();
    // REV-F-ROOT RF-N3: nothing starts, and neither the reply nor an alert says it does
    assert_eq!((r["slot"].as_str(), r["halted"].as_str(), &r["tuple"]), (Some("halted"), Some("no_tuple"), &Value::Null), "{r}");
    assert_eq!(lock(&root.st).slot, Slot::Halted { reason: "no_tuple", retry_at: None });
    let alerts = std::fs::read_to_string(root.p.r("alerts.jsonl")).unwrap();
    assert!(!alerts.contains("the zone restarts on"), "{alerts}");
    assert!(alerts.contains("Halted{no_tuple}: no usable tuple") && !alerts.contains("to try the rollback again"), "{alerts}");
    // REV-F-ROOT RF-N7: the reply and the alert give the only ways out, and say the panicked version needs a choice no
    // command of this release makes
    let m = r["message"].as_str().unwrap_or_default();
    for key in ["ROOT_HOME/store/blobs", "uninstall INIT", "this release has no command for that choice"] {
        assert!(m.contains(key) && alerts.contains(key), "{key}: {m}");
    }
    let recs = crate::lineage::records(&root.p.rh).unwrap();
    assert!(!recs.iter().any(|r| r["kind"] == "rollback"), "nothing verified, nothing moved");
    // REV-D-ROOT RD-N5: the zone resumed on no tuple, so the hold on the one the owner panicked from stays, live and cold
    assert_eq!(recs.iter().rev().find(|r| r["kind"] == "resume").unwrap()["data"]["tuple"], Value::Null, "the record names none");
    assert_eq!(lock(&root.sup.ptrs).panic_from().iter().collect::<Vec<_>>(), [&cur], "the hold stays");
    assert_eq!(crate::ptr::Core::fold(&recs).panic_from().iter().collect::<Vec<_>>(), [&cur], "also at a Root restart");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// REV-F-ROOT RF-S1: a resume cut off after its rollback and the latch's removal (no `resume` record) is completed at the
/// next Root start (`cold_start`: `resume{recovered:true}`, naming current since the rollback landed), so a latch found
/// at a later start is a new panic: recorded, demoted, and its tuple held. Before, the newest `panic` record stood for it.
#[test]
fn a_cut_off_resume_is_completed_so_the_next_latch_is_a_panic() {
    let (dir, root) = home("sm11e", "");
    promote(&root, 1);
    let kept = lock(&root.sup.ptrs).current.clone().unwrap();
    SHARED_PROCESS.with(|s| s.set(true));
    crate::panic::panic(&root, "owner");
    // `resume` up to the latch: the panic's rollback and its record, then the latch's removal; then the Root ends
    let (to, d) = tuple::rollback(&root, crate::ledger::anchor(&root), "panic").unwrap();
    root.append("rollback", d).unwrap();
    std::fs::remove_file(crate::panic::latch(&root.p.rh)).unwrap(); // exact path: the latch `panic` wrote
    let p = root.p.clone();
    drop(root);
    let root = Root::boot(p.clone()).expect("the Root starts again");
    let recs = crate::lineage::records(&p.rh).unwrap();
    let last = recs.last().unwrap();
    assert_eq!((last["kind"].as_str(), last["data"]["recovered"].as_bool(), last["data"]["tuple"].as_str()), (Some("resume"), Some(true), Some(to.as_str())));
    assert!(!matches!(lock(&root.st).slot, Slot::Panicked { .. }));
    assert_eq!(lock(&root.sup.ptrs).panic_from().iter().collect::<Vec<_>>(), [&kept], "the first panic's hold stays");
    let panics = recs.iter().filter(|r| r["kind"] == "panic").count();
    // the owner's `init-root panic` with the Root down: the latch, found at the next start
    drop(root);
    crate::panic::write_latch(&p.rh, crate::util::now_ms(), "cli_fallback").unwrap();
    let root = Root::boot(p.clone()).expect("the Root starts again");
    let recs = crate::lineage::records(&p.rh).unwrap();
    assert_eq!(recs.iter().filter(|r| r["kind"] == "panic").count(), panics + 1, "a new panic record");
    assert!(matches!(lock(&root.st).slot, Slot::Panicked { .. }));
    assert!(lock(&root.sup.ptrs).panic_held(&to), "the tuple it panicked from is held");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// REV-F-ROOT RF-N4: the alert of a boundary's /resume over a standing `panic_hold` says what the next /resume does, from
/// the halt's plan: a crash loop's (LKG's order, which reaches the tuple the owner panicked from) runs that tuple; a start
/// on a held current's (the panic's rollback to the anchor) rolls back to the anchor, which is not held.
#[test]
fn the_held_halts_next_resume_is_said_from_its_plan() {
    let (dir, root) = home("sm11f", "");
    promote(&root, 1);
    let kept = lock(&root.sup.ptrs).current.clone().unwrap();
    let audited = lock(&root.sup.ptrs).audited.clone().unwrap();
    SHARED_PROCESS.with(|s| s.set(true));
    crate::panic::panic(&root, "owner");
    let halt = |target: &str| json!({"at": "2030-01-01T00:00:00Z", "by": "root", "kind": "halt",
        "data": {"on": true, "plan": {"target": target, "to": null}, "reason": "panic_hold", "retry_at": null}});
    let crash_loop = crate::sup::hold_resume(&root, &[halt("lkg")]);
    assert!(crash_loop.starts_with(&format!("its rollback would run the tuple you panicked from ({kept})")), "{crash_loop}");
    let anchor = crate::sup::hold_resume(&root, &[halt("audited")]);
    assert!(anchor.contains(&format!("to retry its rollback, to the audited-good tuple {audited}")) && !anchor.contains("panicked from"), "{anchor}");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// INV-12 (v0.6.0, found at scale 10): a gated `system.swap` of the kernel already live is refused, as the free path's
/// is: its "candidate" would be current, which LKG may already name, so probation would hold LKG's own tuple.
#[test]
fn a_swap_to_the_kernel_already_live_is_refused() {
    let (dir, root) = home("sm12d", "");
    {
        let mut lg = lock(&root.lin);
        root.append_unchecked(&mut lg, "root", "ladder", json!({"cause": "unlock", "direction": "up", "from": 0, "to": 3,
            "trigger": {"kind": "test_fixture", "seq": 0}})).unwrap();
    }
    let cur = lock(&root.sup.ptrs).current.clone().unwrap();
    let k = tuple::load(&root.p.rh, &cur).unwrap()["kernel"].clone();
    let e = crate::sup::kupgrade::request(&root, &json!({"init_kernel": k["init_kernel"], "initctl": k["initctl"]})).unwrap_err();
    assert_eq!((e.0, e.1.as_str()), ("root.args", "this kernel is already live"), "{e:?}");
    assert!(lock(&root.sup.swap).job.is_none());
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// V10 (v0.6.0, found by the state machines: `Promote(1) UndoKept SwapRequest(4) SwapInstall`): while the owner's gated
/// /rollback waits for its restart, no kernel swap starts (its candidate would carry the undone body), and one already
/// requested aborts at its install: the core refuses the candidate's `tuple`, and before this fix the install went on, so
/// the zone ran the candidate's kernel while `current` still named the old tuple.
#[test]
fn no_kernel_swap_while_the_owners_rollback_waits() {
    let (dir, root) = home("sm12e", "");
    {
        let mut lg = lock(&root.lin);
        root.append_unchecked(&mut lg, "root", "ladder", json!({"cause": "unlock", "direction": "up", "from": 0, "to": 3,
            "trigger": {"kind": "test_fixture", "seq": 0}})).unwrap();
    }
    promote(&root, 1);
    let from = lock(&root.sup.ptrs).current.clone().unwrap();
    let mut t = tuple::load(&root.p.rh, &from).unwrap();
    std::fs::write(root.p.i("kernel/bin/init-kernel"), "kernel-1\n").unwrap();
    t["kernel"] = tuple::kernel_part(&root).unwrap().unwrap();
    let to = tuple::save(&root.p.rh, &t).unwrap();
    tuple::undo_kept(&root).unwrap();
    let e = crate::sup::kupgrade::request(&root, &json!({"init_kernel": t["kernel"]["init_kernel"], "initctl": t["kernel"]["initctl"]}))
        .unwrap_err();
    assert_eq!((e.0, e.2["reason"].as_str()), ("root.busy", Some("owner_rollback")), "{e:?}");
    // a swap requested before the owner's line reaches its install: it aborts, and the previous tuple starts again
    lock(&root.sup.swap).job = Some(crate::sup::kupgrade::Job { id: "s-000001".into(), group: None, from: from.clone(), to: to.clone(),
        kstate: None, stage: crate::sup::kupgrade::Stage::Installing, free: false });
    let mut plan = Plan { target: Some("swap"), reason: "kernel_upgrade", cause: json!({"job": "s-000001", "to": to}), panic: Value::Null, mode: None };
    let (id, rec) = crate::sup::kupgrade::install(&root, &mut plan).unwrap();
    assert_eq!((id.as_str(), rec.is_none(), plan.reason), (from.as_str(), true, "cold"), "the swap aborted");
    assert_eq!(lock(&root.sup.ptrs).current.as_deref(), Some(from.as_str()));
    assert!(lock(&root.sup.swap).job.is_none());
    assert_eq!(std::fs::read(root.p.i("kernel/bin/init-kernel")).unwrap(), b"kernel-0\n", "the previous kernel is back in kernel/bin");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// INV-11 (v0.6.0, the coordinator's decision): after /panic and /resume onto audited-good, a rollback the owner did not
/// choose (a crash loop's, to LKG) refuses the tuple the owner panicked from, so the start halts `panic_hold`; the owner's
/// resume of that halt goes there. Before v0.6.0 the crash loop rolled forward to it.
#[test]
fn a_crash_loop_after_a_panic_halts_rather_than_roll_forward() {
    let (dir, root) = home("sm11c", "");
    promote(&root, 1);
    let kept = lock(&root.sup.ptrs).current.clone().unwrap();
    SHARED_PROCESS.with(|s| s.set(true));
    crate::panic::panic(&root, "owner");
    crate::panic::resume(&root).unwrap();
    let (cur, lkg) = { let p = lock(&root.sup.ptrs); (p.current.clone(), p.lkg.clone()) };
    assert!(cur.is_some() && cur != Some(kept.clone()) && lkg == Some(kept.clone()), "the resume ran audited-good; LKG stays");
    assert_eq!(lock(&root.sup.ptrs).panic_from().iter().collect::<Vec<_>>(), [&kept]);
    let e = tuple::rollback(&root, "lkg", "rollback_system").unwrap_err();
    assert!(e.starts_with(tuple::PANIC_HOLD) && e.contains(&kept), "{e}");
    let plan = Plan { target: Some("lkg"), reason: "rollback_system", cause: json!({"trigger": "crash_loop"}), panic: Value::Null, mode: None };
    assert_eq!(crate::sup::halt_record(&plan, &e).0, "panic_hold");
    assert_eq!(tuple::rollback(&root, "lkg", "owner_resume").unwrap().0, kept, "the owner's resume goes there");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// Review §4.3 S2: while the owner's gated /rollback waits for its restart, every start on the current tuple is that
/// restart (sup.rs `replayed`, in `Run::start`): a Backoff's end (`crash`), a halt's retry or an owner's resume (`cold`),
/// keeping a mode change; a start with its own target is kept, and once the restart landed nothing is replayed.
#[test]
fn every_start_on_current_replays_the_owners_waiting_rollback() {
    let (dir, root) = home("sm5r", "");
    promote(&root, 1);
    let (to, _) = tuple::undo_kept(&root).unwrap();
    for reason in ["crash", "cold"] {
        let p = crate::sup::replayed(&root, Plan::plain(reason));
        assert_eq!((p.target, p.reason, &p.cause), (Some("parent"), "rollback_system", &json!({"replay": true, "to": to, "trigger": "owner"})), "{reason}");
    }
    let mut clear = Plan::plain("safe_clear");
    clear.mode = Some("normal");
    assert_eq!(crate::sup::replayed(&root, clear).mode, Some("normal"), "the mode change stays");
    let lkg = Plan { target: Some("lkg"), reason: "rollback_system", cause: json!({"trigger": "crash_loop"}), panic: Value::Null, mode: None };
    assert_eq!(crate::sup::replayed(&root, lkg.clone()), lkg, "a start with its own target");
    let p = crate::sup::replayed(&root, Plan::plain("crash"));
    let (_, d) = crate::sentinel::rollback_to(&root, &p.cause, p.reason).unwrap();
    root.append("rollback", d).unwrap();
    assert_eq!(crate::sup::replayed(&root, Plan::plain("crash")), Plan::plain("crash"), "the restart landed");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// Review §4.3 S1 and N1: a second panic (here from the halt the first one's hold caused, as the owner may) and its resume,
/// both on audited-good, keep the hold on the tuple the owner first panicked from; and the Root's own restart to a named
/// tuple (sentinel `rollback_to`, a veto's or H1's) refuses a held tuple too, while the owner's (`trigger: "owner"`) goes.
/// Before, the hold was the newest panic's only, and `rollback_to` checked none.
#[test]
fn a_second_panic_keeps_the_hold_on_the_first() {
    let (dir, root) = home("sm11d", "");
    promote(&root, 1);
    let kept = lock(&root.sup.ptrs).current.clone().unwrap();
    SHARED_PROCESS.with(|s| s.set(true));
    crate::panic::panic(&root, "owner");
    crate::panic::resume(&root).unwrap();
    let on = lock(&root.sup.ptrs).current.clone().unwrap();
    assert_ne!(on, kept, "the resume ran audited-good");
    assert!(tuple::rollback(&root, "lkg", "rollback_system").unwrap_err().starts_with(tuple::PANIC_HOLD), "the crash loop's halt");
    crate::panic::panic(&root, "owner");
    crate::panic::resume(&root).unwrap();
    assert_eq!(lock(&root.sup.ptrs).current.as_deref(), Some(on.as_str()), "the second resume ran audited-good again");
    assert_eq!(lock(&root.sup.ptrs).panic_from().iter().collect::<Vec<_>>(), [&kept], "the second resume ended its own hold only");
    let e = tuple::rollback(&root, "lkg", "rollback_system").unwrap_err();
    assert!(e.starts_with(tuple::PANIC_HOLD) && e.contains(&kept), "a second crash loop halts too: {e}");
    for trigger in ["H1", "veto", "crash_loop"] {
        let e = crate::sentinel::rollback_to(&root, &json!({"to": kept, "trigger": trigger}), "rollback_system").unwrap_err();
        assert!(e.starts_with(tuple::PANIC_HOLD) && e.contains(&kept), "N1, {trigger}: {e}");
    }
    let (id, d) = crate::sentinel::rollback_to(&root, &json!({"to": kept, "trigger": "owner"}), "rollback_system").unwrap();
    assert_eq!((id.as_str(), d["target"].as_str()), (kept.as_str(), Some("parent")), "/rollback lkg, the owner's choice: {d}");
    assert_eq!(crate::sentinel::rollback_to(&root, &json!({"to": kept}), "owner_resume").unwrap().0, kept, "the owner's resume");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// The upgrade's records on a home from `home`: its replace step to kernel `k` (journal `u-1`). Returns the journal.
fn replace_to(root: &Arc<Root>, k: u8) -> Value {
    let p = lock(&root.sup.ptrs).clone();
    let cur = p.current.clone().unwrap();
    let t = tuple::load(&root.p.rh, &cur).unwrap();
    let mut j = json!({"id": "u-1", "from": {"version": "0.5.6", "tuple": cur, "lkg": p.lkg, "audited": p.audited, "settled": p.settled,
        "twin": p.twin}, "to": {"version": "0.6.0", "tuple": null}});
    std::fs::write(root.p.i("kernel/bin/init-kernel"), format!("kernel-{k}\n")).unwrap();
    j["to"]["tuple"] = json!(crate::upgrade::replaced_tuple(root, &t, &cur, &j).unwrap());
    j
}

/// A promotion of body b on a home from `home` (its blob stored).
fn promote(root: &Arc<Root>, b: u8) {
    let bin = tuple::put(&root.p.rh, &mut format!("body-{b}\n").as_bytes(), None, tuple::store_max(root)).unwrap();
    tuple::on_promotion(root, &json!({"body_binary": bin, "components": [], "ext_set": null, "lkg": true, "sha": format!("{b:x}").repeat(40)}));
}

/// INV-12 (v0.6.0, E2.md bug 2): a sealed audit of an owner upgrade's candidate, ended during its probe, moves neither
/// `lkg` nor audited-good onto it (`lkg_cas: probation`).
#[test]
fn a_sealed_audit_never_marks_a_candidate_in_probation() {
    let (dir, root) = home("sm12c", "");
    let j = replace_to(&root, 1);
    let tc = j["to"]["tuple"].as_str().unwrap().to_string();
    let before = lock(&root.sup.ptrs).clone();
    let recs = crate::sealed::audit::conclude(&root, &root.p.rh, &tc, json!({"regression": false, "tuple": tc}), true).unwrap();
    assert_eq!(recs[0]["data"]["lkg_cas"], "probation", "{recs:?}");
    let after = lock(&root.sup.ptrs).clone();
    assert_eq!((after.lkg, after.audited), (before.lkg, before.audited));
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// INV-10 (v0.6.0): an anchor left on a kernel the committed upgrade retired (a lineage stated so: a test ledger) is
/// passed over by every rollback: the demotion's order and the restart onto a named tuple go on to LKG, on the release.
#[test]
fn no_rollback_installs_a_retired_kernel() {
    let (dir, root) = home("sm10c", "");
    promote(&root, 1);
    let old = lock(&root.sup.ptrs).current.clone().unwrap();
    let j = replace_to(&root, 1);
    crate::upgrade::commit_lineage(&root, &j).unwrap();
    let to = j["to"]["tuple"].as_str().unwrap().to_string();
    {
        let mut lg = lock(&root.lin);
        root.append_unchecked(&mut lg, "root", "audited", json!({"tuple": old})).unwrap();
    }
    let (id, _) = tuple::rollback(&root, "audited", "demotion").unwrap();
    assert_eq!(id, to, "LKG on the release's kernel, not audited-good on the old one");
    let (id, d) = crate::sentinel::rollback_to(&root, &json!({"to": old}), "rollback_system").unwrap();
    assert_eq!((id.as_str(), d["target"].as_str()), (to.as_str(), Some("lkg")), "{d}");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// D9 (v0.6.0, found by reading this lane's model): an owner upgrade rolled back when current was the tuple from before
/// already (a crash loop in its probe rolled back to LKG) is no release: a later genesis fallback takes the install's
/// kernel, never the rolled-back release's. Before v0.6.0 its rollback appended no `rollback{target:"pre_upgrade"}`.
#[test]
fn a_rolled_back_upgrade_is_no_release_for_the_genesis_fallback() {
    let (dir, root) = home("sm10d", "");
    promote(&root, 1);
    let cur = lock(&root.sup.ptrs).current.clone().unwrap();
    crate::sealed::audit::conclude(&root, &root.p.rh, &cur, json!({"regression": false, "tuple": cur}), true).unwrap();
    let j = replace_to(&root, 1);
    let (back, d) = tuple::rollback(&root, "lkg", "rollback_system").unwrap(); // the probe's crash loop
    root.append("rollback", d).unwrap();
    assert_eq!(back, cur);
    let root2 = root.clone();
    crate::upgrade::undo_lineage(&root.p, &j, &mut || Ok(root2.clone()), &mut Vec::new()).unwrap();
    let bin = crate::util::sha256_hex(b"body-1\n");
    std::fs::remove_file(root.p.rh.join("store/blobs").join(&bin)).unwrap(); // exact path: LKG and audited-good fail to verify
    let (id, d) = tuple::rollback(&root, "audited", "demotion").unwrap();
    let k0 = crate::util::sha256_hex(b"kernel-0\n");
    assert_eq!(tuple::load(&root.p.rh, &id).unwrap()["kernel"]["init_kernel"], json!(k0), "genesis on the install's kernel: {d}");
    drop(root);
    let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
}

/// Replays `ops` as proptest-state-machine's runner does: the checks on the initial state, then for each op its
/// preconditions, the model's step, the Root's step against the new model state, and the checks.
fn replay<P: Profile>(ops: &[Op]) -> Sut<P> {
    use proptest::strategy::ValueTree;
    let mut m = Model::<P>::init_state().new_tree(&mut proptest::test_runner::TestRunner::deterministic()).unwrap().current();
    let mut sut = Sut::<P>::init_test(&m);
    Sut::<P>::check_invariants(&sut, &m);
    for op in ops {
        assert!(Model::<P>::preconditions(&m, op), "{op:?}: its preconditions");
        m = Model::<P>::apply(m, op);
        sut = Sut::<P>::apply(sut, &m, op.clone());
        Sut::<P>::check_invariants(&sut, &m);
    }
    sut
}

/// INV-10 (ROOTFIX5; the CI on f994c5ea, `inv3_no_unwatched_code`, shrunk): a kernel change on kernel 5 runs as a swap's
/// candidate and a crash loop rolls back off it; an owner upgrade commits, retiring every kernel seen before it but the
/// release's, kernel 5 included; a new kernel change on kernel 5 (the same tuple) closes clean. The sentinel's `lkg` move
/// onto it is refused (ptr.rs `admit`: no pointer moves onto a retired kernel) and LKG stays on the release's tuple. The
/// model's `Close` checked only that the tuple had run, so it moved LKG there, which its own INV-10 check forbids.
#[test]
fn a_clean_close_onto_a_retired_kernel_moves_no_lkg() {
    let ops = [Op::OpenK(5), Op::SwapRequest(4), Op::SwapInstall, Op::Rollback(Want::Lkg), Op::SwapRequest(4), Op::RootRestart,
        Op::LastResort(1, 1, true), Op::OpenK(5), Op::Close("clean")];
    let sut = replay::<Replay3>(&ops);
    let log = std::fs::read_to_string(sut.p.rh.join("logs/root.jsonl")).unwrap_or_default();
    assert!(log.contains("lkg refused: INV-10:"), "the Root refused it for INV-10: {log}");
}
