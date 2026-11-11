//! R1: panic and resume (root/root.md §3.9): the owner-socket and latch-file channels, the watch
//! paths, the latch, the records (panic demotes one level, CH-2), resume, the CLI fallback latch.
//! `egress::panic` and `egress::resume` (WP22). WP21: the signal channel (SIGUSR1), the kill of every
//! instance the Root holds, the panic and its demotion under one lineage lock (so a resume can never land
//! between them), the rollback to audited-good and the `panic_resume` start. WP23 adds the mirror-ref
//! channel, WP24 `sealed::cancel_all`. Live-system safety: panic signals only held pids and process groups
//! (ADR-008); in the held-only build the result says so (`sweep`), and zone.rs reports any escapee.

use crate::lineage::Lineage;
use crate::link::{Refusal, Root, lock};
use crate::sup::{Ev, INTEGRITY, Plan, Slot};
use crate::util::{self, icj, now_ms, rfc3339};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// ROOT-MSG (v0.5.1): how the owner restarts after a panic, runnable as printed (`init-root` is not on PATH).
pub fn resume_hint(p: &crate::install::Paths) -> String {
    format!("To restart: type /resume in init-agent, or run {}.", p.cmd("resume"))
}

pub fn latch(root_home: &Path) -> PathBuf {
    root_home.join("run/panic")
}

/// Creates the latch `{"at","channel","v":1}` (fsynced) unless one exists; a hand-made latch is kept.
pub fn write_latch(root_home: &Path, at: i64, channel: &str) -> std::io::Result<()> {
    let l = latch(root_home);
    if fs::symlink_metadata(&l).is_ok() {
        return Ok(());
    }
    let body = icj(&json!({"at": rfc3339(at), "channel": channel, "v": 1}))? + "\n";
    util::write_atomic(&l, body.as_bytes(), 0o600)
}

#[cfg(test)]
thread_local! {
    /// Test builds: this thread's panics leave the process-wide sealed cancel alone (props/ptr_sm.rs).
    pub static SHARED_PROCESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// §3.9.2. A second panic while panicked reports the first and does nothing else. The lineage lock is
/// taken first and held until the demotion is recorded, so `resume` (which takes it first too) waits.
pub fn panic(root: &Arc<Root>, channel: &str) -> Value {
    let at = now_ms();
    let mut lg = lock(&root.lin);
    {
        let mut st = lock(&root.st);
        if let Slot::Panicked { at, channel } = &st.slot {
            return json!({"already": true, "at": rfc3339(*at), "channel": channel});
        }
        st.slot = Slot::Panicked { at, channel: channel.into() }; // 3. the broker refuses every spawn from here
    }
    let _ = crate::lineage::env_fault("root.panic.before_latch"); // test builds: a slow latch fsync (tests/e2.rs)
    if let Err(e) = write_latch(&root.p.rh, at, channel) {
        util::log(&root.p.rh, "error", &format!("panic latch: {e}"));
    }
    if let Some(e) = root.egress.get() {
        e.panic(); // 2. refuse new requests, drop in-flight ones
    }
    // 3. the sealed instances, by pid; their run roots by exact path. Unit tests run many test Roots in one process, where
    // that cancel (sealed/run.rs `CANCEL`, `HELD`) is process-wide; a harness that panics a test Root opts out
    #[cfg(test)]
    let shared = SHARED_PROCESS.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let shared = false;
    if !shared {
        crate::sealed::cancel_all(&root.p.rh);
    }
    // 4. every instance the Root holds, by pid and process group
    *lock(&root.sup.k) = None; // the supervisor ignores this kernel's exit
    let (instances, processes) = root.zone.kill_all();
    let (from, to) = record(root, &mut lg, channel, instances as u64, processes as u64);
    drop(lg);
    crate::sentinel::panicked(root); // X3: H3, open groups go as collateral
    root.sync_egress();
    // ADR-008 (review F5): say what this build's kill reached; escapees are reported (zone.rs), never killed. v0.6.0
    // (PANICHOLD): in plain words, and on macOS only: on Linux each instance's pid namespace ends with it, so nothing in the
    // sandbox outside a held group survives there and the old note was false; "outside", not "left" (REV-J J2-S1): an
    // older body's call or a job left behind never left anything
    let sweep = if cfg!(feature = "live-sweep") { "d1" } else { "held_only" };
    let note = if sweep == "held_only" && cfg!(target_os = "macos") { " (a program outside the process groups INIT holds is reported, not killed)" } else { "" };
    // v0.6.0 (U2; user session v0.5.6-new: this line was UTC, `/undo list` local): the owner's clock; the answer's `at` stays UTC
    let msg = format!("PANIC at {} via {channel}: killed {processes} processes in {instances} instances; egress closed; \
        level {from}→{to}. {}{note}", crate::access::local(at), resume_hint(&root.p));
    root.alert("panic", &msg);
    root.publish();
    json!({"at": rfc3339(at), "channel": channel, "killed": {"instances": instances, "processes": processes},
        "level": {"from": from, "to": to}, "message": msg, "sweep": sweep})
}

/// Step 5: `panic{channel, killed}`, then `ladder down` by one level (L0 stays 0→0), under the caller's
/// lineage lock. Returns (from, to).
fn record(root: &Root, lg: &mut Option<Lineage>, channel: &str, instances: u64, processes: u64) -> (i64, i64) {
    let from = lock(&root.st).level.level;
    let data = json!({"channel": channel, "killed": {"instances": instances, "processes": processes}});
    let Ok(p) = root.append_locked(lg, "root", "panic", data) else {
        return (from, from);
    };
    let to = (from - 1).max(0);
    let down = json!({"cause": "demotion", "direction": crate::ledger::down_dir(from), "from": from, "to": to, "trigger": {"kind": "panic", "seq": p["seq"]}});
    let _ = root.append_locked(lg, "root", "ladder", down);
    (from, to)
}

/// §3.6.5 step 6: a latch at start means `Panicked`; a panic not yet in the lineage (a hand-made
/// latch, the CLI fallback, a crash after the latch) is recorded now, exactly once.
pub fn cold_start(root: &Arc<Root>, records: &[Value]) {
    let l = latch(&root.p.rh);
    if fs::symlink_metadata(&l).is_err() {
        // REV-F-ROOT RF-S1: no latch, and the newest panic/resume record is a `panic`: its resume was cut off between the
        // latch's removal and its `resume` record (or the latch was lost). That record is written now, so the next latch
        // found here is recorded as a new panic (its demotion, its hold) and the ledger's `panicked` ends; it names current
        // only when the panic's rollback landed (null keeps the hold and a standing `no_tuple`, as ptr.rs and sup.rs read it)
        if let Some(i) = records.iter().rposition(|r| matches!(r["kind"].as_str(), Some("panic" | "resume"))).filter(|&i| records[i]["kind"] == "panic") {
            let landed = records[i..].iter().any(|r| r["kind"] == "rollback" && r["by"] == "root" && r["data"]["reason"] == "panic");
            let tuple = if landed { lock(&root.sup.ptrs).current.clone() } else { None };
            let (mode, level) = { let st = lock(&root.st); (st.mode, st.level.level) };
            let _ = root.append_locked(&mut lock(&root.lin), "root", "resume", json!({"level": level, "mode": mode, "recovered": true, "tuple": tuple}));
            util::log(&root.p.rh, "warn", "a resume after a panic ended before its record; recorded now (recovered)");
        }
        return;
    }
    let body: Value = fs::read_to_string(&l).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let at = body["at"].as_str().and_then(util::parse_rfc3339).unwrap_or_else(now_ms);
    let channel = body["channel"].as_str().unwrap_or("latch_file").to_string();
    lock(&root.st).slot = Slot::Panicked { at, channel: channel.clone() };
    let last = records.iter().rev().find_map(|r| r["kind"].as_str().filter(|k| *k == "panic" || *k == "resume"));
    if last != Some("panic") {
        record(root, &mut lock(&root.lin), &channel, 0, 0);
        root.alert("panic", &format!("PANIC (latched at {}, via {channel}) found at Root start. {}", crate::access::local(at), resume_hint(&root.p)));
    }
}

/// §3.9.5 (and `/resume` while Stopped or Halted, §3.6.6). Refused while a watch path exists, or while the
/// mirror's `refs/heads/panic` does (the mirror-ref channel on; L5). After a
/// panic: the zone rolls back to audited-good (the `rollback` record; with tuples of which none verifies, `halt{no_tuple}`
/// and no start; with no tuple ever formed, no rollback and a first start), then the latch goes (REV-E-ROOT RE-S1: not
/// before), `resume` is recorded, and the supervisor starts the kernel with reason `panic_resume` in the mode of the panic.
pub fn resume(root: &Arc<Root>) -> Result<Value, Refusal> {
    let watch = lock(&root.st).charter.as_ref().map(|l| l.ch.panic.watch_paths.clone()).unwrap_or_default();
    if let Some(w) = watch.iter().find(|w| fs::symlink_metadata(w).is_ok()) {
        return Err(("root.mode", format!("resume refused: the panic watch path {w} still exists; remove it first")));
    }
    // §3.9.5 step 1, the mirror ref (build-deviations §5 L5): as the mirror thread's last poll saw it
    let mirror = lock(&root.st).charter.as_ref().and_then(|l| crate::lineage::mirror::Cfg::of(&root.p, &l.ch));
    if let Some(id) = crate::lineage::mirror::panic_ref_seen(mirror.as_ref()) {
        return Err(("root.mode", format!("resume refused: the mirror's refs/heads/panic still exists (commit {}); delete that \
            branch first; the Root looks again within a second", id.get(..12).unwrap_or(&id))));
    }
    let mut lg = lock(&root.lin);
    let (mode, level, at, channel) = {
        let st = lock(&root.st);
        let (at, channel) = match &st.slot {
            Slot::Panicked { at, channel } => (*at, channel.clone()),
            Slot::Halted { reason, .. } if INTEGRITY.contains(reason) => {
                return Err(("root.mode", format!("Halted{{{reason}}} is an integrity failure, which /resume cannot clear: fix the cause the \
                    Root's log names (logs/root.jsonl in ROOT_HOME), then restart the Root: {}, then {}", crate::install::stop_hint(&root.p),
                    crate::install::start_hint(&root.p))));
            }
            // v0.6.0 (lane E2): a standing no_tuple or panic_hold retries the rollback its halt record names
            Slot::Halted { reason: "no_tuple" | "panic_hold", .. } => {
                drop(st);
                drop(lg);
                root.sup.send(Ev::Start(crate::sup::resume_plan(&crate::lineage::records(&root.p.rh).unwrap_or_default())));
                return Ok(json!({"slot": "halted"}));
            }
            s @ (Slot::Halted { .. } | Slot::Stopped | Slot::Backoff { .. }) => {
                let name = s.name();
                drop(st);
                drop(lg);
                root.sup.send(Ev::Start(Plan::plain("cold")));
                return Ok(json!({"slot": name}));
            }
            s => return Ok(json!({"slot": s.name()})),
        };
        (st.mode, st.level.level, at, channel)
    };
    // REV-E-ROOT RE-S1: the slot stays `Panicked` and the latch stays until the rollback's record (or, with no tuple that
    // verifies, the halt's) is appended, so a Root that dies first (the rollback hashes the tuple's blobs: seconds) starts
    // `Panicked` again, and the owner's next /resume repeats this step. Test builds: `INIT_FAULT` ends the Root here.
    let fault = |point: &'static str| crate::lineage::env_fault(point).map_err(|e| ("root.internal", format!("{point}: {e}")));
    fault("root.resume.rollback")?;
    let anchor = crate::ledger::anchor(root);
    let mut plan = Plan { target: None, reason: "panic_resume", cause: Value::Null, panic: json!({"at": rfc3339(at), "channel": channel}), mode: None };
    // ROOTFIX5: no tuple was ever formed (a home installed without a release: no kernel, or one whose first start has not
    // formed genesis yet). Nothing ran, so the panic held nothing, and no blob is missing: not `no_tuple` (§3.7.1, seedless
    // homes). The resume starts as a first start does (v0.5.6's plain start): genesis from the installed kernel, or
    // `Stopped` with the no-kernel notice (sup.rs `Run::start`)
    let unformed = lock(&root.sup.ptrs).current.is_none();
    let (to, halted) = match crate::tuple::rollback(root, anchor, "panic") { // ADR-011 §4.1: `settled` on the free path
        Ok((_, d)) => {
            let to = crate::tuple::pointer_name(d["target"].as_str().unwrap_or("")).to_string();
            let _ = root.append_locked(&mut lg, "root", "rollback", d);
            (to, None)
        }
        Err(_) if unformed => (String::new(), None),
        // v0.6.0 (lane E2, INV-3): no tuple verifies; the zone halts (`no_tuple`, on the record that carries this rollback, so
        // the owner's /resume retries it: sup.rs `resume_plan`) rather than run current, the tuple the owner panicked on
        Err(why) => {
            plan.target = Some(anchor);
            let (reason, d) = crate::sup::halt_record(&plan, &why);
            let _ = root.append_locked(&mut lg, "root", "halt", d);
            (crate::tuple::pointer_name(anchor).to_string(), Some((reason, why)))
        }
    };
    {
        // the latch goes before the slot changes, under the lock, so the watcher never re-panics on it
        let mut st = lock(&root.st);
        let gone = fs::remove_file(latch(&root.p.rh)).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) });
        if let Err(e) = gone {
            return Err(("root.internal", format!("could not remove the latch: {e}")));
        }
        st.slot = halted.as_ref().map_or(Slot::Stopped, |&(reason, _)| Slot::Halted { reason, retry_at: None });
    }
    fault("root.resume.after_latch")?;
    if let Some(e) = root.egress.get() {
        e.resume();
    }
    let tuple = lock(&root.sup.ptrs).current.clone();
    // REV-D-ROOT RD-N5: with no tuple verified (`halted`), the zone resumes on none: the record names none, so the hold on
    // the tuple the owner panicked from (still `current`) stays (ptr.rs `resume`), and so does the halt (sup.rs `standing_halt`)
    let resumed = if halted.is_none() { tuple.clone() } else { None };
    let _ = root.append_locked(&mut lg, "root", "resume", json!({"level": level, "mode": mode, "tuple": resumed}));
    drop(lg);
    fault("root.resume.after_resume")?;
    let restarts = halted.is_none(); // else E2's INV-3 path: no tuple verified, and the zone stands `Halted{no_tuple}`
    if restarts {
        root.sup.send(Ev::Start(plan));
    }
    // v0.5.3: the tuple the rollback chose (on the free path `settled` or LKG, not audited-good as this said before).
    // v0.6.0 (user session v0.5.6-new, finding 2): with its body, and the way back to the LKG tuple the resume left, which
    // the panic does not demote (an owner stop, not a failed check): `/rollback lkg` (sentinel `rollback_line`)
    let body = |id: &str| crate::tuple::body12(&root.p.rh, id).map(|b| format!(" (body {b})")).unwrap_or_default();
    let on = tuple.as_deref().filter(|_| restarts).map(|t| format!(" {t}{}", body(t))).unwrap_or_default();
    let back = lock(&root.sup.ptrs).lkg.clone().filter(|l| Some(l) != tuple.as_ref())
        .map(|l| format!(". The last-known-good tuple {l}{} no longer runs; /rollback lkg runs it again", body(&l))).unwrap_or_default();
    // REV-F-ROOT RF-N3: with no tuple verified nothing starts: no "restarts on" alert, and the reply says the halt
    let Some((reason, why)) = &halted else {
        let msg = match unformed {
            true => format!("[root] resumed after panic at level L{level}; no tuple has been formed yet, so the zone starts as a first start does"),
            false => format!("[root] resumed after panic at level L{level}; the zone restarts on the {to} tuple{on}{back}"),
        };
        root.alert("resume", &msg);
        root.publish();
        return Ok(json!({"level": level, "mode": mode, "slot": "starting", "tuple": tuple}));
    };
    // REV-F-ROOT RF-N7: the reason, and the only ways out that exist (the alert and the reply alike)
    let message = format!("[root] Halted{{{reason}}}: {}. {}", why.strip_prefix(crate::tuple::PANIC_HOLD).unwrap_or(why),
        crate::sup::no_tuple_ways(root));
    root.alert("halted", &message);
    crate::zone::save(root);
    root.publish();
    Ok(json!({"halted": reason, "level": level, "message": message, "mode": mode, "slot": "halted", "tuple": null}))
}

/// The signal channel (§3.9.1) and orderly shutdown: SIGUSR1 panics; SIGINT and SIGTERM stop the zone as `stop` does,
/// with its records, and the Root exits (sup.rs `Ev::Shutdown`). The zone cannot signal the Root (Seatbelt Z7), so a
/// SIGINT is the owner's Ctrl-C in the Root's terminal (`stop{by:"owner"}`); a SIGTERM comes from launchd or systemd,
/// for the owner, a logout, or a `launchctl remove` run from anywhere (`by:"signal"`). SIGHUP (the Root's terminal closed)
/// is a SIGTERM, unless `hup` is false: SIGHUP was ignored when the process started (`nohup`), and it stays ignored. A
/// second signal kills the zone at once, so the stop ends without waiting for the kernel, and ends the Root after 2 s if
/// it is still up. A SIGHUP after a SIGHUP is not a second signal: a terminal that closes sends two (the shell passes its
/// own on, then one more comes as the shell exits), so the kernel keeps its stop, bounded by `stop_grace_s` as for
/// `init-root stop`; a SIGINT or SIGTERM after it still is.
pub fn signals(root: Arc<Root>, hup: bool) {
    let sigs = [libc::SIGUSR1, libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
    let r = crate::sys::signal_pipe(&sigs[..if hup { 4 } else { 3 }]);
    let Ok(mut r) = r.map_err(|e| util::log(&root.p.rh, "error", &format!("signal handlers: {e}"))) else { return };
    std::thread::spawn(move || {
        let (mut b, mut first) = ([0u8; 1], None);
        while r.read_exact(&mut b).is_ok() {
            match i32::from(b[0]) {
                libc::SIGUSR1 => drop(panic(&root, "signal")),
                libc::SIGHUP if first == Some(libc::SIGHUP) => {}
                _ if first.is_some() => {
                    root.zone.kill_all();
                    std::thread::sleep(Duration::from_secs(2));
                    crate::sup::leave(&root, 1);
                }
                s => {
                    first = Some(s);
                    root.sup.send(Ev::Shutdown(if s == libc::SIGINT { "owner" } else { "signal" }));
                }
            }
        }
    });
}

/// The watcher's panic channels (§3.9.1): the latch file and the owner's watch paths, every second.
pub fn watch(root: Arc<Root>) {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let (panicked, watch) = {
            let st = lock(&root.st);
            (matches!(st.slot, Slot::Panicked { .. }), st.charter.as_ref().map(|l| l.ch.panic.watch_paths.clone()).unwrap_or_default())
        };
        if panicked {
            continue;
        }
        if fs::symlink_metadata(latch(&root.p.rh)).is_ok() {
            panic(&root, "latch_file");
        } else if watch.iter().any(|w| fs::symlink_metadata(w).is_ok()) {
            panic(&root, "watch_path");
        }
    }
}
