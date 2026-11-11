//! The pointer core (v0.6.0 lane E2; docs/foundations.md §3 π, §5 INV-3, INV-5, INV-10, INV-12; root/root.md §3.7.2).
//! The Root's lineage pointers (`current`, the tuple; `lkg`; the rollback targets `audited`, `settled`, `twin` and
//! genesis) and what the invariants read beside them (the open change groups, the one swap in flight, the kernels an
//! owner upgrade retired) are folded here from Root records only (INV-7). Every Root record that moves a pointer passes
//! [`Core::admit`] first, under the lineage lock (link.rs `append_locked`), so a move the invariants forbid is refused
//! there and never reaches the lineage. Rollbacks are not refused here: their target is chosen through
//! [`Core::retired_by`] before any kernel is installed (tuple.rs `rollback`, sentinel `rollback_to`).

use crate::tuple::Ptrs;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The kinds whose Root records move a pointer.
const MOVES: [&str; 6] = ["tuple", "rollback", "lkg", "audited", "settled", "twin"];

/// A kernel's identity: its `init_kernel` sha256 (the bytes that run), else the whole kernel object (test tuples).
fn kid(kernel: &Value) -> String {
    kernel["init_kernel"].as_str().map_or_else(|| kernel.to_string(), String::from)
}

/// INV-12: the one swap in flight. A kernel swap from `kernel_upgrade{requested}` to its end (`probation_pass`, a
/// failure or an abort); an owner upgrade from its replace step (`tuple{upgrade}`) to its commit (`lkg{upgrade}`) or
/// rollback. A rollback away from the candidate ends it too.
#[derive(Clone, Debug, PartialEq)]
pub struct Swap {
    pub tuple: String,
    /// The owner upgrade's id, or the kernel swap's job.
    pub upgrade: Option<String>,
    pub job: Option<String>,
}

/// The Root's pointer state. It derefs to the pointer view ([`Ptrs`]); it is not `Clone`, so `lock(&sup.ptrs).clone()`
/// copies the view only, and no code outside this file can assign a pointer.
#[derive(Debug, Default, PartialEq)]
pub struct Core {
    p: Ptrs,
    /// INV-3: every tuple that has been `current` (formed by a `tuple` record or reached by a `rollback`).
    seen: BTreeSet<String>,
    /// The kernel of every tuple a record named, as far as the lineage says it.
    kernel: BTreeMap<String, String>,
    /// Every kernel a `tuple` record carried.
    kernels: BTreeSet<String>,
    /// The open change groups: group → its tuple.
    open: BTreeMap<u64, String>,
    swap: Option<Swap>,
    /// The owner upgrades formed by a replace step and not rolled back, oldest first: (id, the release's kernel). The
    /// newest one's kernel is the release's, never retired, also before its commit (D9: genesis runs on it).
    upgrades: Vec<(String, String)>,
    /// INV-10: per committed owner upgrade not rolled back, the kernels it retired (every kernel seen before its commit
    /// but the release's). The newest commit's set is the one in force; an upgrade's rollback brings back the one before.
    retired: Vec<(String, BTreeSet<String>)>,
    /// V10 (v0.5.3): the owner's gated `/rollback` moved `lkg` here and the zone has not restarted on it. v0.6.0: it
    /// stays across a Root restart, which replays the restart (sup.rs `replayed`); it ends when a rollback lands on it, or
    /// takes the zone off the undone tuple (`undone`; the target failed to verify and the restart fell back), and at an
    /// owner upgrade's replace step.
    undo: Option<String>,
    undone: Option<String>,
    /// v0.6.0 (the coordinator's decision): the tuples the owner panicked from (`current` at each `panic`), each until the
    /// zone runs it again: a rollback moves `current` onto it (only an owner's choice may: tuple.rs `rollback`, sentinel
    /// `rollback_to`), a promotion forms it again through the gate, or the resume lands on it. No automatic rollback rolls
    /// forward to one. A set (review §4.3 S1): a second panic, from the tuple the first resume ran, keeps the first's hold.
    panic_from: BTreeSet<String>,
}

impl std::ops::Deref for Core {
    type Target = Ptrs;
    fn deref(&self) -> &Ptrs {
        &self.p
    }
}

impl Core {
    pub fn fold(records: &[Value]) -> Core {
        let mut c = Core::default();
        records.iter().for_each(|r| c.apply(r));
        c
    }

    /// INV-12: the swap in flight, if any.
    pub fn swap(&self) -> Option<&Swap> {
        self.swap.as_ref()
    }

    /// V10: the target of the owner's gated `/rollback` while its restart has not run (a Root restart replays it).
    pub fn undo(&self) -> Option<&str> {
        self.undo.as_deref()
    }

    /// The tuples the owner panicked from, while no owner choice has run them again (the tests read them).
    #[cfg(test)]
    pub fn panic_from(&self) -> &BTreeSet<String> {
        &self.panic_from
    }

    /// `t` is a tuple the owner panicked from (the hold: no automatic rollback goes there).
    pub fn panic_held(&self, t: &str) -> bool {
        self.panic_from.contains(t)
    }

    /// INV-10: the committed owner upgrade that retired `kernel` (a tuple's kernel half), if any: no rollback installs it.
    pub fn retired_by(&self, kernel: &Value) -> Option<&str> {
        self.retired_kid(&kid(kernel))
    }

    /// The newest commit's retired set, but the newest upgrade's own kernel (an older commit may have retired a kernel a
    /// later release ships again).
    fn retired_kid(&self, k: &str) -> Option<&str> {
        let release = self.upgrades.last().map(|(_, r)| r.as_str());
        self.retired.last().filter(|(_, set)| set.contains(k) && release != Some(k)).map(|(u, _)| u.as_str())
    }

    /// The tuples of the open change groups (the property harnesses read them).
    #[cfg(all(test, feature = "test-fixtures"))]
    pub fn open_tuples(&self) -> Vec<String> {
        self.open.values().cloned().collect()
    }

    fn kernel_of(&self, t: &str) -> Option<&str> {
        self.kernel.get(t).map(String::as_str)
    }

    /// INV-10 for a pointer move onto `t`: not onto a kernel an upgrade retired (a tuple of unknown kernel fails closed
    /// once an upgrade is committed).
    fn runs(&self, t: &str) -> Result<(), String> {
        if self.retired.is_empty() {
            return Ok(());
        }
        let k = self.kernel_of(t).ok_or_else(|| format!("INV-10: the kernel of {t} is unknown after an owner upgrade"))?;
        match self.retired_kid(k) {
            Some(u) => Err(format!("INV-10: {t} runs a kernel the owner upgrade {u} replaced")),
            None => Ok(()),
        }
    }

    /// The check before a Root record of `kind` is appended (link.rs `append_locked`, under the lineage lock): Err names
    /// the invariant a pointer move would break. Records that move no pointer pass.
    pub fn admit(&self, kind: &str, d: &Value) -> Result<(), String> {
        if !MOVES.contains(&kind) {
            return Ok(());
        }
        let restore = d["rolled_back"] == true; // an upgrade rollback puts back what its commit moved
        let upgrade = d["upgrade"].as_str();
        match kind {
            "lkg" => {
                let Some(t) = d["tuple"].as_str() else {
                    return if restore { Ok(()) } else { Err("INV-5: lkg names no tuple".into()) };
                };
                if !self.seen.contains(t) {
                    return Err(format!("INV-3, INV-5: lkg onto {t}, a tuple that never ran"));
                }
                if let Some(g) = self.open.iter().find(|(_, x)| x.as_str() == t).map(|(g, _)| g) {
                    return Err(format!("INV-5: lkg onto {t}, the tuple of open change group {g}"));
                }
                if let Some(u) = self.undo.as_ref().filter(|_| d["reason"] != "owner_rollback" && upgrade.is_none()) {
                    return Err(format!("V10: lkg onto {t} while the owner's /rollback to {u} waits for the zone to restart"));
                }
                if let Some(s) = self.swap.as_ref().filter(|s| s.tuple == t && (s.upgrade.is_none() || s.upgrade.as_deref() != upgrade)) {
                    return Err(format!("INV-12: lkg onto {t}, the candidate of the swap {} in probation",
                        s.upgrade.as_deref().or(s.job.as_deref()).unwrap_or("?")));
                }
                if restore { Ok(()) } else { self.runs(t) }
            }
            "audited" | "settled" | "twin" => match d["tuple"].as_str() {
                None if upgrade.is_some() || restore => Ok(()), // an anchor the upgrade could not read is cleared
                None => Err(format!("{kind} cleared outside an owner upgrade")),
                Some(_) if restore => Ok(()),
                Some(t) if upgrade.is_some() => {
                    // the upgrade's commit re-anchors onto the release's kernel (tuple.rs `reanchor`): the kernel of `lkg`
                    let want = self.p.lkg.as_deref().and_then(|l| self.kernel_of(l));
                    match (d["from"].as_str(), want) {
                        (Some(_), Some(_)) => Ok(()),
                        _ => Err(format!("INV-10: {kind} re-anchored onto {t} with no committed release kernel")),
                    }
                }
                Some(t) if !self.seen.contains(t) => Err(format!("INV-3: {kind} onto {t}, a tuple that never ran")),
                Some(t) => self.runs(t),
            },
            "tuple" => {
                let id = d["id"].as_str().unwrap_or("");
                if d["upgrade"]["id"].is_string() || self.p.current.is_none() {
                    return Ok(()); // an owner upgrade's replace step; the genesis tuple
                }
                if let Some(u) = &self.undo {
                    return Err(format!("V10: a tuple formed while the owner's /rollback to {u} waits for the zone to restart"));
                }
                if self.swap.as_ref().is_some_and(|s| s.tuple == id && s.job.is_some()) {
                    return Ok(()); // the kernel swap's install (sup/kupgrade.rs `install`)
                }
                // INV-12: a kernel changes only by a swap or an upgrade; a promotion or a body change keeps current's
                let cur = self.p.current.as_deref().and_then(|c| self.kernel_of(c));
                match cur {
                    Some(k) if k != kid(&d["tuple"]["kernel"]) => Err(format!("INV-12: {id} changes the kernel outside a swap or an owner upgrade")),
                    _ => Ok(()),
                }
            }
            _ => Ok(()), // `rollback`: its target is chosen through `retired_by` before anything is installed
        }
    }

    /// Folds one record (Root records only, INV-7): after its append, and at cold start.
    pub fn apply(&mut self, r: &Value) {
        if r["by"] != "root" {
            return;
        }
        let d = &r["data"];
        let s = |v: &Value| v.as_str().map(String::from);
        let cur_kernel = self.p.current.as_deref().and_then(|c| self.kernel.get(c)).cloned();
        let prev = self.p.current.clone(); // where the zone was (a record's own `from` may name another tuple: upgrade.rs `undo_lineage`)
        self.p.apply(r);
        match r["kind"].as_str().unwrap_or("") {
            "tuple" => {
                let (Some(id), k) = (s(&d["id"]), kid(&d["tuple"]["kernel"])) else { return };
                self.seen.insert(id.clone());
                self.panic_from.remove(&id); // formed again: the zone runs it
                if d["tuple"]["kernel"].is_object() { // a record that names no kernel (a test ledger's) leaves it unknown
                    self.kernels.insert(k.clone());
                    self.kernel.insert(id.clone(), k.clone());
                }
                if let Some(u) = s(&d["upgrade"]["id"]) {
                    self.upgrades.retain(|(x, _)| *x != u);
                    self.upgrades.push((u.clone(), k));
                    self.swap = Some(Swap { tuple: id, upgrade: Some(u), job: None });
                    (self.undo, self.undone) = (None, None); // the owner upgraded from what runs: a queued /rollback restart is moot
                }
            }
            "rollback" => {
                let Some(to) = s(&d["to"]) else { return };
                self.seen.insert(to.clone());
                let release = s(&d["upgrade"]).and_then(|u| self.upgrades.iter().find(|(x, _)| *x == u).map(|(_, k)| k.clone()));
                if let Some(k) = release.filter(|_| !self.kernel.contains_key(&to)) {
                    self.kernel.insert(to.clone(), k); // genesis on the release's kernel (tuple.rs `genesis_on`)
                }
                if d["target"] == "pre_upgrade" {
                    let u = s(&d["upgrade"]);
                    self.retired.retain(|(x, _)| Some(x) != u.as_ref());
                    self.upgrades.retain(|(x, _)| Some(x) != u.as_ref()); // no release now (tuple.rs `upgraded_kernel`)
                    self.swap = self.swap.take().filter(|w| w.upgrade.is_none() || w.upgrade != u);
                }
                self.swap = self.swap.take().filter(|w| w.tuple == to);
                if self.undo.as_ref() == Some(&to) || (self.undone.is_some() && prev == self.undone && prev.as_ref() != Some(&to)) {
                    (self.undo, self.undone) = (None, None); // the zone left the undone change (tuple.rs `owner_rollback_pending`)
                }
                // moved onto it; REV-E-ROOT RE-S1: or the owner's choice ran it (the panic's resume, the owner's /resume of a
                // halt), also from itself, so no later start on it halts (sup.rs `Run::start`)
                if prev.as_ref() != Some(&to) || matches!(d["reason"].as_str(), Some("panic" | "panic_resume" | "owner_resume")) {
                    self.panic_from.remove(&to);
                }
            }
            "lkg" => {
                (self.undo, self.undone) = match d["reason"] == "owner_rollback" { true => (s(&d["tuple"]), s(&d["undo"])), false => (None, None) };
                match (s(&d["upgrade"]), d["rolled_back"] == true) {
                    (Some(u), true) => self.retired.retain(|(x, _)| *x != u),
                    (Some(u), false) => {
                        let release = s(&d["tuple"]).and_then(|t| self.kernel.get(&t).cloned());
                        let mut old = self.kernels.clone();
                        old.extend(self.kernel.values().cloned());
                        if let Some(k) = &release {
                            old.remove(k);
                        }
                        self.retired.retain(|(x, _)| *x != u);
                        self.retired.push((u.clone(), old));
                        self.swap = self.swap.take().filter(|w| w.upgrade.as_ref() != Some(&u));
                    }
                    _ => {}
                }
            }
            "audited" | "settled" | "twin" if d["upgrade"].is_string() && d["rolled_back"] != true => {
                // a re-anchored tuple runs the release's kernel: current's (the commit moved `lkg` there first)
                if let (Some(t), Some(k)) = (s(&d["tuple"]), cur_kernel) {
                    self.kernel.entry(t).or_insert(k);
                }
            }
            "change_open" => {
                if let (Some(g), Some(t)) = (d["group"].as_u64(), s(&d["tuple"])) {
                    self.open.insert(g, t);
                }
            }
            "change_close" => {
                if let Some(g) = d["group"].as_u64() {
                    self.open.remove(&g);
                }
            }
            "kernel_upgrade" => match d["stage"].as_str() {
                Some("requested") => self.swap = s(&d["to"]).map(|t| Swap { tuple: t, upgrade: None, job: s(&d["job"]) }),
                Some("probation_pass" | "probation_fail" | "boot_fail" | "aborted" | "gog_fail") => {
                    self.swap = self.swap.take().filter(|w| w.job.is_none() || w.job != s(&d["job"]));
                }
                _ => {}
            },
            "panic" => self.panic_from.extend(self.p.current.clone()),
            "resume" => {
                if let Some(t) = d["tuple"].as_str() {
                    self.panic_from.remove(t); // it resumed on that tuple
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
