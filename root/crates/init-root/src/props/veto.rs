//! Lane E2 (PLAN-052 L2): the control link's handler table, and veto monotonicity over the real sentinel engine.
//!
//! (1) [`TABLE`]: every command the kernel can send on the control link, and every owner-socket request, frame and line,
//! with its effect class on Root state (foundations.md §3). `every_command_is_classified` reads the dispatchers'
//! source and fails on a command the table does not classify, or a row whose command is gone.
//! (2) `a_veto_is_monotone`: random zone and owner inputs drive `sentinel::engine::Engine` (the code `change.open`,
//! `change.veto`, the kernel's `body_rollback`, the owner's `/reject` and `/rollback`, turn frames and the clock drive)
//! through [`World`], a model of sentinel/mod.rs's adapter. Once a group closes by a rollback, no input un-does it
//! (V0–V8, each stated at its check).
//! (3) The bugs it found, reported to lane E2-main and not fixed here: an `#[ignore]`d minimal case each, and a filter
//! in (2) marked `// E2 <name>` (see [`known`]), so the property keeps guarding everything else.

use crate::sentinel::engine::{self, Act, Ctx, Engine, Open, Pick, Plan, Steer};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

// ------------------------------------------------------------------------------------------------ (1) the table

/// What a command can do to Root state ρ = ⟨Λ, B, π, 𝒢, ℓ, χ, μ, latch, phase⟩ (foundations.md §3).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Class {
    /// Changes nothing.
    ReadOnly,
    /// Appends records, stores a blob or a file, or keeps bookkeeping; moves no pointer, group, level, mode or latch.
    Records,
    /// Can only close or roll back groups, move `current` back to a tuple the Root holds, demote, stop, kill or refuse.
    Cautious,
    /// Can open a group, form a tuple, move `current` or `lkg` forward, advance an upgrade, or loosen (a level, a
    /// budget, the latch, access): the Root checks that guard it.
    Admission(&'static str),
}

/// Where a command arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Via {
    /// A kernel request `sup.rs` `handle` answers (`goal.*` and `card.*` through `goal.rs` `kernel`).
    Kernel,
    /// A kernel request `read_loop` runs on its own thread.
    Thread,
    /// A kernel event (`read_loop`'s `match ev`).
    Event,
    /// A kernel response to a Root request (`read_loop`'s `else if` branches).
    Response,
    /// An owner-socket request frame (`link.rs` `request`, `keys.set` in `conn`).
    Owner,
    /// An owner-socket channel frame (`link.rs` `conn`; any other frame ends the connection).
    Frame,
    /// An owner line the Root handles (`link.rs` `line`: exact lines, then each dispatcher's lines by first word).
    Line,
    /// An owner line relayed to the kernel that the sentinel classifies (engine.rs `CORRECTIONS`, `NOT_STEERS`).
    Relayed,
}

/// One command: where it arrives, its name, its class, what it does.
struct Row(Via, &'static str, Class, &'static str);

use Class::{Admission, Cautious, ReadOnly, Records};
use Via::{Event, Frame, Kernel, Line, Owner, Relayed, Response, Thread};

const OPEN_CHECKS: &str = "A0 (the candidate's blobs verify in the store; the Root's binary, profiles and charter re-hash, else \
    root.boundary and a halt), the benchmark freeze, scope and sha syntax; X3's plan (hist's re-admission bound, a re-admission \
    only with no group open, no rollback in progress, a kernel change at L1+ with no group open, no body group before a kernel \
    change's probation, the per-day budgets, H5a's freeze, the open-group budget); X4's A4 probe, disk room and snapshot; X6's A5 \
    (debts, bloat, dep grants); X8's K probe. A body change's `tuple` record moves current";
const APPEND_CHECKS: &str = "only kernel kinds (lineage::kernel_append, root.lineage), dedup by idem; promotion{lkg:true} forms a \
    tuple and moves lkg: tuple::check_promotion, the benchmark freeze, V10's owner_rollback_pending, and on the free path \
    ledger::promotion_closed (INV-3); body_rollback confirms only the pending R1 target's body on the same kernel";
const SWAP_CHECKS: &str = "L1 (free) or L3 (gated), a refusal demotes (D6 b); not safe mode; one swap at a time; the binaries in \
    the store; on the free path an open kernel group with these binaries and the body unchanged (root.unwatched_change); the \
    gate-of-gates on the gated path; the install only while the group is open";

/// The control link (root.md §4.1) and the owner socket (§4.2), command by command.
const TABLE: &[Row] = &[
    // sup.rs `handle`
    Row(Kernel, "hello", Records, "the slot's hello flag and the heartbeat clock; answers the boot block"),
    Row(Kernel, "ready", Admission("only the kernel instance the supervisor started, in Starting: Running and `zone_start`; a \
        swapped kernel's probation starts only for the Root's own swap job with current = its candidate (kupgrade::ready)"),
        "the slot to Running; owner lines redelivered; a swap's probation starts"),
    Row(Kernel, "spawn", Records, "a zone process through the broker: its profile, params (V1–V6) and quotas (INV-1); H6 counts it"),
    Row(Kernel, "kill", Cautious, "SIGTERM or SIGKILL to a zone instance (never the kernel itself); not a crash for H1"),
    Row(Kernel, "instances", ReadOnly, "the zone's instances"),
    Row(Kernel, "store.put", Records, "a blob, hashed while read (root.store on a mismatch, the kind's size limit)"),
    Row(Kernel, "store.get", ReadOnly, "a read-only fd of a blob"),
    Row(Kernel, "tuple.get", ReadOnly, "current, lkg, audited"),
    Row(Kernel, "lineage.append", Admission(APPEND_CHECKS), "a kernel record; promotion{lkg:true} moves lkg"),
    Row(Kernel, "ledger.get", ReadOnly, "ledger.json"),
    Row(Kernel, "ceilings.get", ReadOnly, "ceilings.json"),
    Row(Kernel, "system.swap", Admission(SWAP_CHECKS), "a kernel swap job: prepare_swap, install (current moves), probation"),
    Row(Kernel, "system.swap_status", ReadOnly, "a recorded swap's last stage"),
    Row(Kernel, "sealed.family_eval", Cautious, "always refused: below L3 with a demoting ceiling_hit (D6 b); at L3+ this Root has \
        no handler, so root.unknown_cmd"),
    Row(Kernel, "proposal.file", Records, "a proposal file and record, 5 a day, never applied"),
    Row(Kernel, "change.veto", Cautious, "H12: the open group and newer ones rolled back (newer as collateral); root.not_found \
        for a group that is not open"),
    Row(Kernel, "grant.request", Records, "a grant request, stored and alerted; only the owner's /grant decides"),
    Row(Kernel, "alert", Records, "an alert from the kernel, 30 an hour"),
    // goal.rs `kernel` (sup.rs: `goal.*`, `card.*`)
    Row(Kernel, "goal.status", ReadOnly, "the live goal, calibration, cards"),
    Row(Kernel, "goal.propose", Records, "a goal proposal, stored and alerted; only /goal adopt makes it a goal"),
    Row(Kernel, "goal.predict", Records, "a prediction record"),
    Row(Kernel, "goal.stop", Cautious, "the agent stops the live goal"),
    Row(Kernel, "card.read", ReadOnly, "an observation card's reading"),
    Row(Kernel, "card.measure", Records, "a measurement request for a card"),
    // read_loop, on their own threads
    Row(Thread, "change.open", Admission(OPEN_CHECKS), "opens or joins a change group (X3): snapshot, change_open"),
    Row(Thread, "sealed.g4_slice", Records, "a sealed measurement (normal mode, budget, one at a time); its ratchet signal is read \
        by the kernel's gate; no pointer"),
    // read_loop's events and responses
    Row(Event, "hb", Records, "the heartbeat clock and busy (H2's idle rule; /undo waits for an idle body)"),
    Row(Event, "owner.out", Records, "display, echo, notice, state relayed to clients; echo binds a steer, state{busy:false} ends \
        the owner turn, a display ask pauses a goal's clock"),
    Row(Response, "prepare_swap", Admission("only the answer to this swap's own prepare_swap request id; the kernel must then \
        exit 75 within 10 s, and the install needs the group open"), "the swap to Prepared"),
    Row(Response, "owner.in", Records, "ok drops the line from the owner queue; H2's ack"),
    // link.rs `request` and `conn`
    Row(Owner, "access.get", ReadOnly, "the AccessView"),
    Row(Owner, "workspace.set", Admission("owner only (peer check); the cwd rules of §3.17.1, else refused"), "the session's workspace"),
    Row(Owner, "full.set", Admission("owner only; charter sandbox.allow_full; a typed confirmation under sandbox.mode = workspace"),
        "full access on or off"),
    Row(Owner, "undo", Cautious, "restores a workspace snapshot (a correction); refused while the body is busy"),
    Row(Owner, "status", ReadOnly, "the Root's status"),
    Row(Owner, "ledger", ReadOnly, "the ledger"),
    Row(Owner, "panic", Cautious, "§3.9: kill the zone, set the latch, groups collateral, demote"),
    Row(Owner, "resume", Admission("owner only; clears the latch and restarts on a rollback anchor (settled, audited, lkg, genesis; \
        INV-10, INV-11)"), "the zone runs again"),
    Row(Owner, "stop", Cautious, "the zone stops (no demotion)"),
    Row(Owner, "start", Admission("owner only; refused in panic (only resume clears the latch)"), "the zone starts on current"),
    Row(Owner, "charter.apply", Admission("owner only; the charter checks C1–C22"),
        "the owner's charter (modes, budgets, sandbox, keys)"),
    Row(Owner, "providers.list", ReadOnly, "the provider catalog"),
    Row(Owner, "providers.add", Records, "a provider entry in the Root's config"),
    Row(Owner, "model.use", Records, "the model the egress routes to"),
    Row(Owner, "catalog.status", ReadOnly, "the active model catalog's version, source and findings"),
    Row(Owner, "models.list", ReadOnly, "the models the charter routes, their prices now and why one cannot be chosen"),
    Row(Owner, "model.select", Records, "the owner's default model (state/model.json, its published copy, a model_select record)"),
    Row(Owner, "catalog.apply", Admission("owner only; the Root re-checks the file's SSHSIG under the init-catalog namespace with \
        the release keys and CAT-1…16; never older than the built-in catalog, newer than the active one unless allow_downgrade; \
        a rollback only to a kept prev/ file"), "the active catalog the egress prices and admits by (active.toml, prev/), a \
        `catalog` record"),
    Row(Owner, "catalog.approve", Admission("owner only; rows of the catalog in force, for its version only (a later catalog's \
        decreases need their own approval)"), "the decrease floors the egress meters catalog rows at (floors.json), a \
        `catalog_approve` record"),
    Row(Owner, "keys.reload", Records, "the egress re-reads its keys"),
    Row(Owner, "keys.set", Records, "a provider key into the Root's key store (zeroed in the request)"),
    Row(Owner, "login.start", Records, "PV-08: a Sign in with ChatGPT sign-in starts (the Root's own loopback listener; no token yet)"),
    Row(Owner, "login.complete", Records, "PV-08: a pasted redirect completes the sign-in: tokens into the key store (the frame zeroed), credential{login}"),
    Row(Owner, "login.consent", Admission("owner only (peer check); background use turns on only with the typed phrase (root.confirm)"),
        "PV-08: background use of the ChatGPT plan, credential{consent_on|consent_off}"),
    Row(Owner, "logout", Records, "PV-08: revoke, then delete the plan's tokens; credential{logout}"),
    Row(Owner, "egress.stats", ReadOnly, "the egress ceilings"),
    Row(Owner, "lineage.tail", ReadOnly, "the newest records and a verify"),
    Row(Owner, "audit.run", Admission("lkg_cas under the lineage lock: never onto an open group's tuple, never backwards, never a \
        tuple rolled back during the audit (INV-5)"), "a sealed audit: audited, and lkg by compare-and-set"),
    Row(Owner, "sealed.gog", Records, "the gate-of-gates on a gate"),
    Row(Owner, "sealed.draw", Records, "draws S v1"),
    Row(Owner, "sealed.calibrate", Records, "a sealed calibration"),
    Row(Owner, "sealed.probe", Records, "a sealed probe"),
    Row(Owner, "sealed.milestone", Records, "a sealed milestone"),
    Row(Owner, "sealed.slice", Records, "a sealed slice"),
    Row(Owner, "test.clock", Admission("test-fixtures builds and root.test_mode only"), "moves the Root clock"),
    Row(Owner, "test.append", Admission("test-fixtures builds and root.test_mode only"), "appends any record, by any signer"),
    Row(Frame, "panic", Cautious, "as the panic request"),
    Row(Frame, "attach", ReadOnly, "the ring replay and a greeting"),
    Row(Frame, "line", Records, "an owner line: the Root's lines below, else queued for the kernel"),
    Row(Frame, "interrupt", Cautious, "relayed to a ready kernel; the sentinel marks a correction"),
    Row(Frame, "retract", Records, "relayed; the sentinel takes the echoed steer back"),
    // link.rs `line`
    Row(Line, "/panic", Cautious, "as the panic request"),
    Row(Line, "/resume", Admission("owner only, and only in Panicked, Halted or Stopped (else relayed to the kernel)"), "as resume"),
    Row(Line, "/root status", ReadOnly, "a notice"),
    Row(Line, "/root ledger", ReadOnly, "a notice"),
    Row(Line, "/root stop", Cautious, "as stop"),
    Row(Line, "/root help", ReadOnly, "a notice"),
    Row(Line, "/root", ReadOnly, "a notice"),
    // its dispatchers, by first word
    Row(Line, "/rollback", Cautious, "H3: [sha|cap] the matching open group (newer collateral); settled|lkg|twin: every group \
        collateral, the whole system to that anchor; plain on the gated path: lkg back to the tuple the newest kept change replaced"),
    Row(Line, "/undo", Cautious, "a correction; access.rs restores a workspace snapshot"),
    Row(Line, "/goal", Records, "owner goals and outcomes"),
    Row(Line, "/grants", ReadOnly, "a notice"),
    Row(Line, "/grant", Admission("owner only; a typed confirmation where the grant asks one"), "a grant overlay (budgets, a level)"),
    Row(Line, "/deny", Records, "a grant request denied"),
    Row(Line, "/release", Admission("owner only"), "a quarantined capability may be added again"),
    Row(Line, "/twin", Admission("owner only, free path, a typed confirmation"), "refreeze: the twin pointer to lkg"),
    Row(Line, "/workspace", ReadOnly, "a notice"),
    Row(Line, "/full", Admission("as full.set"), "full access on or off"),
    Row(Line, "/model", Records, "a notice, or as model.select"),
    Row(Line, "/providers", ReadOnly, "a notice"),
    Row(Line, "/login", Records, "as login.start (the sign-in address as a notice), or login.consent's off; on needs the typed phrase \
        (the TUI or the CLI)"),
    Row(Line, "/logout", Records, "as logout"),
    // engine.rs `CORRECTIONS` and `NOT_STEERS`, read in relayed lines
    Row(Relayed, "/stop", Cautious, "the kernel stops the turn; a correction"),
    Row(Relayed, "/reject", Cautious, "H3: the group of <sha|cap> rolled back, direct (a cap is quarantined)"),
    Row(Relayed, "/later", ReadOnly, "neither a correction nor a steer"),
    Row(Relayed, "/status", ReadOnly, "the kernel's"),
    Row(Relayed, "/kernel", ReadOnly, "the kernel's"),
    Row(Relayed, "/accept", Admission(APPEND_CHECKS), "the kernel keeps a gated change: its promotion is lineage.append's row"),
    Row(Relayed, "/bless", Admission(APPEND_CHECKS), "as /accept"),
];

/// `src` from `start` to the first `end` after it.
fn span<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
    let i = src.find(start).unwrap_or_else(|| panic!("{start:?} is no longer in the source: update props/veto.rs's parser"));
    &src[i..src[i..].find(end).map_or(src.len(), |j| i + j)]
}

fn quoted(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split('"').skip(1).step_by(2).map(String::from)
}

/// The literals match arms start with (`"a" | "b" if … =>`, `(true, "a") =>`, `Some("a") =>`, `["/a", ..] =>`).
fn arms(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for l in body.lines().map(str::trim_start) {
        let Some(head) = l.find("=>").and_then(|i| l[..i].split(" if ").next()) else { continue };
        if ["\"", "(true, \"", "Some(\"", "Some(t @ (\"", "[\""].iter().any(|p| head.starts_with(p)) {
            out.extend(quoted(head));
        }
    }
    out
}

/// The literal after each `pat` (`pat` ends with its opening quote).
fn after(body: &str, pat: &str) -> Vec<String> {
    body.match_indices(pat).filter_map(|(i, _)| body[i + pat.len()..].split('"').next().map(String::from)).collect()
}

/// The commands the dispatchers handle today, from their source.
fn parsed() -> BTreeSet<(Via, String)> {
    let (sup, goal, link) = (include_str!("../sup.rs"), include_str!("../goal.rs"), include_str!("../link.rs"));
    let (sen, eng) = (include_str!("../sentinel/mod.rs"), include_str!("../sentinel/engine.rs"));
    let mut got = BTreeSet::new();
    let mut add = |via: Via, cmds: Vec<String>| got.extend(cmds.into_iter().map(|c| (via, c)));
    let handle = span(sup, "fn handle(root: &Arc<Root>", "\n}\n");
    add(Kernel, arms(handle));
    let prefixes: Vec<String> = handle.lines().filter(|l| l.trim_start().starts_with("c if ")).flat_map(|l| after(l, "starts_with(\"")).collect();
    assert_eq!(prefixes, ["goal.", "card."], "sup.rs `handle` delegates a new command prefix: parse its dispatcher here and classify its commands");
    add(Kernel, arms(span(goal, "pub fn kernel(root: &Root, cmd: &str", "\n}\n")));
    let rl = span(sup, "fn read_loop(", "\n}\n");
    add(Thread, after(rl, "cmd == \""));
    add(Event, arms(rl));
    for l in rl.lines().filter_map(|l| l.trim_start().strip_prefix("} else if ")).filter(|l| !l.contains("v[\"ev\"]")) {
        let known = [("kupgrade::answer(", "prepare_swap"), ("lock(&k.pending)", "owner.in")];
        let Some((_, cmd)) = known.iter().find(|(n, _)| l.contains(n)) else {
            panic!("sup.rs `read_loop` answers a new kind of response ({l}): add a Row(Response, \"<the Root request it answers>\", …) \
                to TABLE in root/crates/init-root/src/props/veto.rs and its needle to `known` in `parsed`")
        };
        add(Response, vec![cmd.to_string()]);
    }
    add(Owner, arms(span(link, "    fn request(self: &Arc<Self>, v: &Value)", "\n    }\n")));
    let conn = span(link, "    fn conn(self: Arc<Self>", "\n    }\n");
    add(Owner, after(conn, "v[\"cmd\"] == \""));
    add(Frame, arms(conn));
    let line = span(link, "    fn line(self: &Arc<Self>, text: &str)", "\n    }\n");
    add(Line, arms(line));
    // the dispatchers `line` tries in turn: each one's lines by first word
    let mods: Vec<String> = line.lines().filter_map(|l| l.trim_start().strip_prefix("_ if crate::")).filter_map(|l| l.split('(').next())
        .map(String::from).collect();
    let srcs = [("sentinel::owner_text", sen, "pub fn owner_text("), ("goal::line", goal, "pub fn line("),
        ("grant::line", include_str!("../grant.rs"), "pub fn line("), ("twin::owner_text", include_str!("../twin.rs"), "pub fn owner_text("),
        ("access::line", include_str!("../access.rs"), "pub fn line("), ("models::line", include_str!("../models.rs"), "pub fn line(")];
    for m in &mods {
        let Some((_, src, start)) = srcs.iter().find(|(n, _, _)| n == m) else {
            panic!("link.rs `line` tries a new dispatcher crate::{m}: add it to `srcs` in props/veto.rs `parsed`, and a Row(Line, …) per line")
        };
        let f = span(src, start, "\n}\n");
        let words = arms(f).into_iter().chain(after(f, "strip_prefix(\"")).chain(after(f, "Some(&\""))
            .filter(|w| w.starts_with('/')).filter_map(|w| w.split_whitespace().next().map(String::from)).collect();
        add(Line, words);
    }
    assert_eq!(mods.len(), srcs.len(), "a dispatcher left link.rs `line`: drop it from `srcs` in props/veto.rs and its rows");
    for c in ["const CORRECTIONS", "const NOT_STEERS"] {
        add(Relayed, quoted(span(eng, c, "\n")).collect());
    }
    got
}

/// (1) Every command a dispatcher handles has its row, and every row names a command still handled. Run it after
/// adding a Root command: the failure says which row to add.
#[test]
fn every_command_is_classified() {
    let got = parsed();
    let rows: BTreeSet<(Via, String)> = TABLE.iter().map(|r| (r.0, r.1.to_string())).collect();
    assert_eq!(rows.len(), TABLE.len(), "a duplicate row in TABLE");
    assert!(TABLE.iter().all(|r| !r.3.is_empty() && !matches!(r.2, Admission(""))), "every row says what it does, every admission its checks");
    let mut bad = Vec::new();
    for (via, cmd) in &got {
        // a Root line also read by the sentinel (`/undo`, `/rollback`, `/panic`, `/resume`) has its Line row
        let line_row = *via == Relayed && rows.contains(&(Line, cmd.clone()));
        if !rows.contains(&(*via, cmd.clone())) && !line_row {
            bad.push(format!("no row for {cmd:?} ({via:?}): add Row({via:?}, {cmd:?}, <ReadOnly | Records | Cautious | \
                Admission(\"<the Root checks that guard it>\")>, \"<what it does to Root state>\") to TABLE in \
                root/crates/init-root/src/props/veto.rs, in its {via:?} block"));
        }
    }
    for r in TABLE.iter().filter(|r| !got.contains(&(r.0, r.1.to_string()))) {
        bad.push(format!("Row({:?}, {:?}, …) names a command no dispatcher handles any more: remove it from TABLE", r.0, r.1));
    }
    assert!(bad.is_empty(), "the control-link handler table (props/veto.rs) is out of date:\n{}", bad.join("\n"));
    let n = |c: fn(&Class) -> bool| TABLE.iter().filter(|r| c(&r.2)).count();
    eprintln!("handler table: {} commands: {} read-only, {} records only, {} cautious, {} admission", TABLE.len(), n(|c| *c == ReadOnly),
        n(|c| *c == Records), n(|c| *c == Cautious), n(|c| matches!(c, Admission(_))));
}

/// The parser itself: each dispatcher yields the commands it is known to hold (a parser that finds nothing would pass
/// the table vacuously).
#[test]
fn the_table_parser_reads_every_dispatcher() {
    let got = parsed();
    for (via, cmd) in [(Kernel, "change.veto"), (Kernel, "hello"), (Kernel, "card.measure"), (Thread, "change.open"), (Event, "hb"),
        (Response, "prepare_swap"), (Owner, "keys.set"), (Owner, "access.get"), (Owner, "test.append"), (Frame, "retract"),
        (Line, "/root help"), (Line, "/rollback"), (Line, "/twin"), (Line, "/full"), (Relayed, "/reject"), (Relayed, "/bless")] {
        assert!(got.contains(&(via, cmd.to_string())), "{via:?} {cmd:?} not parsed");
    }
    assert_eq!(arms("        \"a\" | \"b\" if x == \"c\" => {\n        let y = match z { Some(\"q\") => 1 };\n"), ["a", "b"]);
}

// ------------------------------------------------------------------------------------------------ (2) veto monotonicity

const T0: i64 = 1_900_000_000_000;
const HOOKS_MS: i64 = 300_000;
const HOUR: i64 = engine::HOUR_MS;
const GENESIS: &str = "tP";
const CAPS: [&str; 3] = ["skill/a", "skill/b", "ext/c"];

/// Change `i`'s commit sha: six body changes, three kernel changes.
fn sha(i: u8, kernel: bool) -> String {
    let c = if kernel { b"123"[usize::from(i) % 3] } else { b"abcdef"[usize::from(i) % 6] };
    char::from(c).to_string().repeat(40)
}

/// A tuple here is its derivation, `tP/ba/k1/bb`: genesis, then one step per admitted change, formed on `current` as
/// `change.open` forms it (the candidate's body carries the body it was built on; a kernel change keeps the body).
fn formed(on: &str, sha: &str, kernel: bool) -> String {
    format!("{on}/{}{}", if kernel { 'k' } else { 'b' }, &sha[..1])
}

/// τ carries τ′: τ is τ′ or was formed on it.
fn carries(t: &str, base: &str) -> bool {
    t == base || t.strip_prefix(base).is_some_and(|r| r.starts_with('/'))
}

/// A tuple's `body.sha` and its kernel, as `tuple::load` gives them.
fn body_of(t: &str) -> String {
    format!("body:{}", t.split('/').filter(|s| s.starts_with('b')).collect::<Vec<_>>().join("/"))
}
fn kernel_of(t: &str) -> &str {
    t.split('/').rfind(|s| s.starts_with('k')).unwrap_or("")
}

fn rolled(outcome: &str) -> bool {
    matches!(outcome, "rolled_back" | "collateral")
}
fn eligible(outcome: &str) -> bool {
    matches!(outcome, "clean" | "quiet" | "flagged")
}

#[derive(Clone, Debug)]
enum Arg {
    /// Body change 0–5 or kernel change 6–8, by an 8-character prefix.
    Sha(u8),
    Cap(u8),
    /// Under 7 characters: names no change.
    Short,
}

impl Arg {
    fn text(&self) -> String {
        match self {
            Arg::Sha(i) => sha(i % 6, *i >= 6)[..8].to_string(),
            Arg::Cap(i) => CAPS[usize::from(*i) % 3].to_string(),
            Arg::Short => "ab".into(),
        }
    }
}

#[derive(Clone, Debug)]
enum Text {
    Plain,
    Stop,
    Later,
    Accept,
    Reject(Arg),
}

/// What a zone or the owner can do, and the Root's own steps the engine is told about.
#[derive(Clone, Debug)]
enum Op {
    /// `change.open` whole: X3's plan, X4's hooks, the records, the commit.
    Open { sha: u8, kernel: bool, cap: u8 },
    /// `change.open` up to its hooks (A4 can take minutes, with no engine lock): anything until `Commit` races it.
    Plan { sha: u8, kernel: bool, cap: u8 },
    Commit,
    /// `change.veto{group}` (H12).
    Veto(u64),
    /// `change.veto` of the i-th open group (modulo their number).
    VetoOpen(usize),
    /// An owner line relayed to a ready kernel, acknowledged or not.
    Line { text: Text, ack: bool },
    /// `/undo` (a Root line: a correction).
    Undo,
    /// `/rollback [sha|cap]`.
    Rollback(Option<Arg>),
    /// `/rollback lkg`: every group collateral, the whole system to lkg.
    RollbackLkg,
    Interrupt,
    /// One zone request: its cost (µUSD) and whether it failed.
    Req { cost: u64, err: bool },
    /// The kernel relayed `state{busy:false}`; the next tick closes a finished owner turn.
    Idle,
    Hb(bool),
    /// The clock advances, then the sentinel's tick.
    Tick(i64),
    /// The kernel's `body_rollback` to the pending target's body, or to another.
    Confirm(bool),
    /// The swap installs an open kernel group's tuple (its `tuple` record); the new kernel is ready.
    KInstall,
    /// `kernel_upgrade{stage:"probation_pass", group}`.
    KSettle,
    BodyExit(bool),
    KernelCrash,
    Ready,
    /// `/panic`, then the owner's `/resume` to lkg (resume's anchor; settled is lkg's past).
    Panic,
    /// H4: a demoting refusal.
    Scope,
    MemCap,
    /// The Root restarts: state/sentinel.json as last saved, groups and history re-folded from the lineage.
    RootRestart,
}

/// The case's world: the level, the body window (charter `[extend]` bounds), full rings or not, and a kernel change
/// already live past its probation, or not.
#[derive(Clone, Debug)]
struct Setup {
    level: i64,
    win: (usize, i64, i64),
    armed: bool,
    kernel: bool,
}

/// A group as the monitor saw it.
#[derive(Clone, Debug, Default)]
struct Seen {
    /// The tuple each of its changes formed, and when that change was planned (X3's admission decision); the last is
    /// the group's. Its changes' shas, a later version's replaced one included.
    tuples: Vec<(String, u64)>,
    shas: Vec<String>,
    kernel: bool,
    /// Its `change_close`: when, and the outcome.
    closed: Option<(u64, String)>,
}

impl Seen {
    fn tuple(&self) -> &str {
        self.tuples.last().map_or("", |t| t.0.as_str())
    }
    fn eligible_at(&self) -> Option<u64> {
        self.closed.as_ref().filter(|c| eligible(&c.1)).map(|c| c.0)
    }
}

/// A group closed by a rollback.
struct Rolled {
    g: u64,
    tuple: String,
    tuples: Vec<String>,
    planned: u64,
    closed: u64,
}

/// A change after a rollback: whether one was `direct` (and a later, weaker close of a group that held it can have
/// overwritten that), and its admissions since the first.
#[derive(Clone, Debug, Default)]
struct Back {
    direct: bool,
    downgraded: bool,
    since: u32,
}

/// The engine, and a model of sentinel/mod.rs's adapter around it: the Root's records (`current` and `lkg` folded from
/// them by `tuple::Ptrs`), restarts that land at once, `change.open`'s steps, and the monitor.
struct World {
    e: Engine,
    lim: engine::Limits,
    now: i64,
    level: i64,
    running: bool,
    ptrs: crate::tuple::Ptrs,
    recs: Vec<Value>,
    /// state/sentinel.json at the last `Save`, kept only for a case with a Root restart.
    saved: Option<String>,
    restarts: bool,
    /// Groups closed by a rollback in this step (V5 is checked for them at once, for every group at the end).
    closed_now: Vec<u64>,
    /// A `change.open` between its plan and its commit, and the Root time it was planned at.
    pending: Option<(Open, Plan, u64, i64)>,
    n: u64,
    /// The monitor's clock: one tick per record and per plan.
    clock: u64,
    groups: BTreeMap<u64, Seen>,
    back: BTreeMap<String, Back>,
    /// Every tuple that was current.
    ran: BTreeSet<String>,
    /// The targets of R1 rollbacks pending when a /panic came, those that landed, the groups panics closed, and the groups
    /// an R2 restart left open (see `known_bug`).
    stale: BTreeSet<String>,
    revived: BTreeSet<String>,
    panicked: BTreeSet<u64>,
    orphans: BTreeSet<u64>,
    bad: Vec<String>,
    /// The inputs and the engine's actions, kept only when a failing case is replayed for its message.
    log: Option<Vec<String>>,
}

type Snap = (Value, VecDeque<String>, VecDeque<Steer>);

/// The engine's whole state (the persisted part and the fields `serde` skips but `lim`).
fn snap(e: &Engine) -> Snap {
    (serde_json::to_value(e).unwrap_or_default(), e.early_acks.clone(), e.steers.clone())
}

/// The group seqs of a rollback's `groups`.
fn seqs(v: &Value) -> Vec<u64> {
    v.as_array().into_iter().flatten().filter_map(Value::as_u64).collect()
}

/// The open groups' change shas before a call (a rollback's `change_close` names only the group).
fn changes(e: &Engine) -> BTreeMap<u64, Vec<String>> {
    e.groups.iter().map(|g| (g.seq, g.changes.iter().map(|c| c.sha.clone()).collect())).collect()
}

impl World {
    fn new(s: &Setup, restarts: bool) -> World {
        let lim = engine::Limits { budget: engine::budget(s.level), win: engine::Win { turns: s.win.0, max_ms: s.win.1 * HOUR,
            min_ms: s.win.2 * HOUR, quiet: engine::WIN.quiet }, ..engine::Limits::default() };
        let mut w = World { e: Engine::new(Some(GENESIS)), lim, now: T0, level: s.level, running: true, ptrs: Default::default(),
            recs: Vec::new(), saved: None, restarts: false, closed_now: Vec::new(), pending: None, n: 0, clock: 0, groups: BTreeMap::new(), back: BTreeMap::new(), ran: BTreeSet::new(),
            stale: BTreeSet::new(), revived: BTreeSet::new(), panicked: BTreeSet::new(), orphans: BTreeSet::new(), bad: Vec::new(), log: None };
        w.append("tuple", json!({"id": GENESIS}));
        w.append("lkg", json!({"tuple": GENESIS}));
        if s.armed {
            // the baseline rings full (40 units of clean owner turns), so chronic signals and S1 can fire
            for i in 0..40 {
                w.e.session_started();
                w.step(&Op::Line { text: Text::Plain, ack: true });
                w.step(&Op::Req { cost: 900 + i % 7 * 30, err: false });
                w.step(&Op::Tick(60_000));
            }
            w.e.req_ring.extend(std::iter::repeat_n(false, engine::REQ_RING));
            w.e.req_ring.truncate(engine::REQ_RING);
        }
        if s.kernel {
            [Op::Open { sha: 0, kernel: true, cap: 0 }, Op::KInstall, Op::KSettle].iter().for_each(|op| w.step(op));
        }
        w.restarts = restarts;
        w.saved = restarts.then(|| serde_json::to_string(&w.e).ok()).flatten();
        w
    }

    fn cx(&self) -> Ctx {
        Ctx { now: self.now, level: self.level, current: self.ptrs.current.clone(), running: self.running,
            day: self.now - self.now.rem_euclid(engine::DAY_MS), free: Some(100 << 30), free_mode: true }
    }

    fn fail(&mut self, m: String) {
        self.bad.push(m);
    }

    /// One engine call, as mod.rs `with`: the limits set, the context read, then the actions.
    fn call(&mut self, f: impl FnOnce(&mut Engine, &Ctx) -> Vec<Act>) {
        let cx = self.cx();
        self.e.lim = self.lim;
        let pre = changes(&self.e);
        let acts = f(&mut self.e, &cx);
        self.run(acts, &pre);
    }

    /// mod.rs `run`: records appended in order, the state saved, then the supervisor's restarts.
    fn run(&mut self, acts: Vec<Act>, pre: &BTreeMap<u64, Vec<String>>) {
        if let Some(log) = self.log.as_mut() {
            log.extend(acts.iter().filter(|a| !matches!(a, Act::Save | Act::TurnClosed(_))).map(|a| format!("    {a:?}")));
        }
        let (mut save, mut restarts) = (false, Vec::new());
        for a in acts {
            match a {
                Act::Append(kind, data) => self.root_append(kind, data, pre),
                Act::Event("extend.rollback", d) => self.target(d["to"].as_str().unwrap_or(""), &seqs(&d["groups"])),
                Act::Restart { to, reason, cause, restore } => {
                    if restore.is_some() {
                        self.orphans.extend(self.e.groups.iter().map(|g| g.seq)); // R2 (see `known_bug`)
                    }
                    if let Some(t) = &to {
                        self.target(t, &seqs(&cause["groups"]));
                    }
                    restarts.push((to, reason));
                }
                Act::Save => save = true,
                _ => {}
            }
        }
        if save && self.restarts {
            self.saved = serde_json::to_string(&self.e).ok();
        }
        for (to, reason) in restarts {
            self.land(to, reason);
        }
    }

    /// The supervisor's restart (sup.rs `start`): the zone stops, §3.7.3 runs to the target and records `rollback`.
    fn land(&mut self, to: Option<String>, reason: &str) {
        let cx = self.cx();
        self.e.zone_stopping(&cx);
        if let Some(t) = to {
            let from = self.ptrs.current.clone();
            self.append("rollback", json!({"from": from, "reason": reason, "target": "parent", "to": t}));
        }
        self.running = false;
    }

    /// A Root record: the pointers fold it, and mod.rs `record` tells the engine the parts it reads.
    fn append(&mut self, kind: &str, data: Value) {
        self.clock += 1;
        let rec = json!({"at": crate::util::rfc3339(self.now), "by": "root", "data": data, "kind": kind, "seq": self.recs.len() + 1});
        self.ptrs.apply(&rec);
        self.ran.extend(self.ptrs.current.clone());
        if kind == "rollback" && self.e.rollback.as_ref().is_some_and(|p| rec["data"]["to"] == p.to.as_str()) {
            self.e.rollback = None; // the Root's own whole-system rollback reached the target
        }
        self.recs.push(rec);
    }

    /// The groups closed by a rollback.
    fn rolled(&self) -> Vec<Rolled> {
        self.groups.iter().filter_map(|(g, s)| s.closed.as_ref().filter(|c| rolled(&c.1)).map(|c| Rolled { g: *g, tuple: s.tuple().into(),
            tuples: s.tuples.iter().map(|t| t.0.clone()).collect(), planned: s.tuples.first().map_or(0, |t| t.1), closed: c.0 })).collect()
    }

    /// Another group vouches for tuple `t` despite r's rollback: it formed a tuple `t` carries, itself carrying `base`,
    /// planned after r closed (a re-admission, which `hist` bounds), or it closed clean, quiet or flagged before r was
    /// admitted.
    fn vouched(&self, t: &str, base: &str, r: &Rolled) -> bool {
        self.groups.iter().filter(|(h, _)| **h != r.g).any(|(_, x)| {
            let before = x.eligible_at().is_some_and(|c| c < r.planned);
            x.tuples.iter().any(|(tx, px)| carries(t, tx) && carries(tx, base) && (*px > r.closed || before))
        })
    }

    /// V8: no rollback (R1's `extend.rollback`, a whole-system restart, or a confirmed `body_rollback`) after g's close
    /// lands on a tuple carrying g's, unless another group vouches for it. `groups`: the groups the rollback takes.
    fn target(&mut self, t: &str, groups: &[u64]) {
        if self.stale.contains(t) {
            self.revived.insert(t.into());
        }
        for r in self.rolled() {
            if carries(t, &r.tuple) && !self.vouched(t, &r.tuple, &r) && !self.known_bug(t, &r, groups) {
                self.fail(format!("V8: a rollback to {t}, which carries group {}'s tuple {}, after its rollback close", r.g, r.tuple));
            }
        }
    }

    /// The filters of the bugs reported to lane E2-main for V4 and V8, each with its `#[ignore]`d minimal case below.
    fn known_bug(&self, t: &str, r: &Rolled, groups: &[u64]) -> bool {
        // E2 kernel-carry (`a_vetoed_kernel_change_never_comes_back_as_lkg`): a body group that closed beside an open
        // kernel group keeps its lkg candidate when the kernel group is rolled back, so lkg then moves onto a tuple
        // carrying the rolled-back kernel
        let carry = known("kernel-carry") && self.groups.get(&r.g).is_some_and(|s| s.kernel)
            && self.groups.iter().any(|(h, x)| *h > r.g && x.tuple() == t && x.eligible_at().is_some_and(|c| c < r.closed));
        // E2 panic-pending (`a_panic_leaves_no_rollback_onto_a_group_it_closed`): /panic closes every group collateral but
        // keeps a pending R1 rollback, whose target can be such a group's tuple; it lands at its 120 s deadline or by the
        // kernel's confirm, and later groups form on it
        let pending = known("panic-pending") && self.panicked.contains(&r.g)
            && (self.stale.contains(t) || self.revived.iter().any(|x| carries(t, x) && carries(x, &r.tuple)));
        // E2 r2-open (`r2_closes_the_groups_its_restart_leaves`): H1's R2 (the rollback target crashed again) restarts the
        // whole system on the target but keeps the groups opened since open, on a line the system left; a later rollback
        // of them lands on that line's tuples, and one closing moves lkg onto its tuple
        let r2 = known("r2-open") && (groups.iter().any(|g| self.orphans.contains(g))
            || self.orphans.iter().any(|o| self.groups.get(o).is_some_and(|s| s.tuple() == t)));
        carry || pending || r2
    }

    fn root_append(&mut self, kind: &str, data: Value, pre: &BTreeMap<u64, Vec<String>>) {
        match kind {
            "change_close" => {
                let (g, outcome) = (data["group"].as_u64().unwrap_or(0), data["outcome"].as_str().unwrap_or("").to_string());
                let at = self.clock + 1;
                // V2: a group closes once; nothing closes it again
                if let Some((_, o)) = self.groups.entry(g).or_default().closed.replace((at, outcome.clone())) {
                    self.fail(format!("V2: group {g} closed {outcome} after it had closed {o}"));
                }
                if rolled(&outcome) {
                    self.closed_now.push(g);
                    let direct = data["attribution"] == "direct";
                    for sha in pre.get(&g).into_iter().flatten() {
                        self.back.entry(sha.clone()).or_default().direct |= direct;
                    }
                    // a weaker close of a group that held the sha: the engine's `hist` (live, or re-folded from every
                    // `change_open` of the group at a Root restart) keeps the last status
                    for sha in self.groups.get(&g).map(|s| s.shas.clone()).unwrap_or_default() {
                        if let Some(b) = self.back.get_mut(&sha) {
                            b.downgraded |= b.direct && !direct;
                        }
                    }
                }
            }
            "lkg" => {
                let t = data["tuple"].as_str().unwrap_or("").to_string();
                // V4: after g's rollback close, lkg never names a tuple carrying g's, unless another group vouches for it
                for r in self.rolled() {
                    if carries(&t, &r.tuple) && !self.vouched(&t, &r.tuple, &r) && !self.known_bug(&t, &r, &[]) {
                        self.fail(format!("V4: lkg moved to {t}, which carries group {}'s tuple {}, after its rollback close", r.g, r.tuple));
                    }
                }
                // lkg names a tuple that ran. E2 kernel-window (lane E2-main's own): a kernel group's window can close before
                // its swap installs, so lkg moves onto a kernel that never ran
                let kwin = known("kernel-window") && self.groups.values().any(|s| s.kernel && s.tuple() == t);
                if !self.ran.contains(&t) && !kwin {
                    self.fail(format!("V4: lkg moved to {t}, which never ran"));
                }
            }
            "rollback" => self.target(data["to"].as_str().unwrap_or(""), &[]), // the kernel confirmed R1
            _ => {}
        }
        self.append(kind, data);
    }

    /// V5: `ledger::promotion_closed(records, τ)` (the free-path check of a kernel `promotion{lkg:true}`) holds for a
    /// tuple a rolled-back group formed only through another group that formed τ and closed clean, quiet or flagged,
    /// planned after g's close or closed before g was admitted: g's own rollback close never makes it true. Checked when
    /// g closes, and for every group at a case's end (it only goes from false to true).
    fn promotion(&mut self, only: Option<&[u64]>) {
        for r in self.rolled().into_iter().filter(|r| only.is_none_or(|o| o.contains(&r.g))) {
            for t in &r.tuples {
                let other = self.groups.iter().filter(|(h, _)| **h != r.g).any(|(_, x)| x.eligible_at().is_some_and(|c| c < r.planned
                    || x.tuples.iter().any(|(tx, px)| tx == t && *px > r.closed)) && x.tuples.iter().any(|(tx, _)| tx == t));
                // E2 r2-open (see `known_bug`): a group R2 left open closes and vouches for a tuple it shares
                let r2 = known("r2-open") && self.orphans.iter().filter_map(|o| self.groups.get(o))
                    .any(|x| x.eligible_at().is_some() && x.tuples.iter().any(|(tx, _)| tx == t));
                if crate::ledger::promotion_closed(&self.recs, t) && !other && !r2 {
                    self.fail(format!("V5: promotion_closed holds for {t}, formed by group {}, after its rollback close", r.g));
                }
            }
        }
    }

    /// X3's plan for change `sha` on current (sentinel/mod.rs `change_open` up to its hooks).
    fn plan(&mut self, sha_i: u8, kernel: bool, cap: u8) -> Option<(Open, Plan, u64)> {
        let s = sha(sha_i, kernel);
        let tuple = formed(self.ptrs.current.as_deref().unwrap_or(GENESIS), &s, kernel);
        let caps = if kernel { vec![] } else { vec![CAPS[usize::from(cap) % 3].to_string()] };
        let o = Open { sha: s, scope: if kernel { "k" } else { "t1" }.into(), caps, tuple };
        self.e.lim = self.lim;
        self.clock += 1;
        self.e.plan(&self.cx(), &o).ok().map(|p| (o, p, self.clock))
    }

    /// The rest of `change_open` after its hooks: the group's snapshot, `change_open` and (body scopes) `tuple`, the commit.
    fn commit(&mut self, o: Open, p: Plan, planned: u64) {
        let snapshot = if p.first { Some(format!("s{}", p.group)) } else { self.e.groups.iter().find(|g| g.seq == p.group).and_then(|g| g.snapshot.clone()) };
        let caps: Vec<Value> = o.caps.iter().map(|c| json!({"id": c, "op": "add", "evidence": "zone"})).collect();
        self.append("change_open", json!({"caps": caps, "checks": {"A0": "pass", "A4": "skip", "A5": "pass"}, "from_sha": "", "group": p.group,
            "parent_tuple": p.parent, "readmit": p.readmit, "scope": o.scope, "sha": o.sha, "snapshot": snapshot, "tuple": o.tuple}));
        if o.scope != "k" && self.ptrs.current.as_deref() != Some(o.tuple.as_str()) {
            self.append("tuple", json!({"id": o.tuple}));
        }
        // V6: a change rolled back returns at most once, as a re-admission, and never after a `direct` rollback (`hist`)
        if let Some(b) = self.back.get_mut(&o.sha) {
            b.since += 1;
            // E2 hist-downgrade (reported to lane E2-main; `a_direct_rollback_bars_its_change_when_an_older_group_held_it_too`):
            // one sha in two groups (or replaced by a join, for the re-fold); a later, weaker rollback of the other group
            // overwrites `hist`'s `direct`
            let (direct, since) = (b.direct && !(known("hist-downgrade") && b.downgraded), b.since);
            if direct || since > 1 || !p.readmit {
                self.fail(format!("V6: {} admitted again (readmit {}, {since} since its rollback, direct {direct})", &o.sha[..8], p.readmit));
            }
        }
        // V1: a group closed by a rollback never opens again
        match self.groups.get(&p.group).and_then(|s| s.closed.clone()) {
            Some((_, out)) => self.fail(format!("V1: group {} ({out}) opened again by a change planned before its close", p.group)),
            None => {
                let s = self.groups.entry(p.group).or_default();
                s.tuples.push((o.tuple.clone(), planned));
                s.shas.push(o.sha.clone());
                s.kernel = o.scope == "k";
            }
        }
        self.call(|e, cx| e.commit(cx, &o, &p, snapshot));
    }

    /// The pending `change.open` commits: its hooks ended, or the next `change.open` waits for it. E2 open-race (reported
    /// to lane E2-main; `a_change_planned_before_a_veto_never_reopens_the_vetoed_group`): a commit after the group it joins
    /// closed, or after any rollback close, since its plan is dropped here, as if refused.
    fn finish(&mut self) {
        let Some((o, p, at, _)) = self.pending.take() else { return };
        let stale = self.groups.iter().any(|(g, s)| s.closed.as_ref().is_some_and(|(c, out)| *c > at && (*g == p.group || rolled(out))));
        // v0.6.0 (open-race fixed): sentinel/mod.rs `change_open` refuses a plan a rollback or a collateral close made stale
        // during its hooks (the engine's `era`), so nothing is appended; the engine's `commit` voids one that races past it
        if self.e.era != p.era {
            return;
        }
        if !(stale && known("open-race")) { // E2 open-race
            self.commit(o, p, at);
        }
    }

    /// V0, V7: `change.veto` of an open group is honoured (it closes `rolled_back`); of any other group it is refused
    /// `root.not_found` and changes nothing.
    fn veto(&mut self, g: u64) {
        let open = self.e.groups.iter().any(|x| x.seq == g);
        let (before, cx, pre) = (snap(&self.e), self.cx(), changes(&self.e));
        self.e.lim = self.lim;
        match self.e.veto(&cx, g) {
            Err((code, _)) if !open && code == "root.not_found" && snap(&self.e) == before => {}
            Err((code, m)) => self.fail(format!("V7: veto({g}) refused {code} ({m}), open {open}, the engine changed {}", snap(&self.e) != before)),
            Ok(acts) => {
                self.run(acts, &pre);
                let closed = self.groups.get(&g).and_then(|s| s.closed.clone()).map(|c| c.1);
                if !open {
                    self.fail(format!("V7: veto({g}) of a group that is not open was accepted"));
                } else if closed.as_deref() != Some("rolled_back") || self.e.groups.iter().any(|x| x.seq == g) {
                    self.fail(format!("V0: veto({g}) of an open group did not roll it back (closed {closed:?})"));
                }
            }
        }
    }

    /// link.rs `deliver`: a frame reaches only a ready kernel (else the line stays queued); the kernel may ack it.
    fn relay(&mut self, frame: Value, ack: bool) {
        if !self.running {
            return;
        }
        self.n += 1;
        let q = format!("q{}", self.n);
        self.call(|e, cx| e.frame(cx, &q, &frame));
        if ack {
            self.e.ack(&q);
        }
    }

    fn step(&mut self, op: &Op) {
        if let Some(log) = self.log.as_mut() {
            log.push(format!("{op:?} at +{} s; current {:?}, lkg {:?}, open {:?}, pending R1 {:?}", (self.now - T0) / 1000, self.ptrs.current,
                self.ptrs.lkg, self.e.groups.iter().map(|g| (g.seq, g.tuple.as_str())).collect::<Vec<_>>(), self.e.rollback.as_ref().map(|p| &p.to)));
        }
        match op {
            Op::Open { sha, kernel, cap } => {
                self.finish(); // `change.open` runs one at a time (mod.rs `open`)
                if let Some((o, p, at)) = self.plan(*sha, *kernel, *cap) {
                    self.commit(o, p, at);
                }
            }
            Op::Plan { sha, kernel, cap } => {
                self.finish();
                self.pending = self.plan(*sha, *kernel, *cap).map(|(o, p, at)| (o, p, at, self.now));
            }
            Op::Commit => self.finish(),
            Op::Veto(g) => self.veto(*g),
            Op::VetoOpen(i) => {
                let g = self.e.groups.get(i % self.e.groups.len().max(1)).map_or(1, |g| g.seq);
                self.veto(g);
            }
            Op::Line { text, ack } => {
                let t = match text {
                    Text::Plain => "fix the tests".to_string(),
                    Text::Stop => "/stop".into(),
                    Text::Later => "/later look at it".into(),
                    Text::Accept => "/accept".into(),
                    Text::Reject(a) => format!("/reject {}", a.text()),
                };
                self.relay(json!({"t": "line", "text": t}), *ack);
            }
            Op::Undo => self.call(|e, cx| {
                e.interrupt(cx);
                Vec::new()
            }),
            Op::Rollback(arg) => {
                let a = arg.as_ref().map(Arg::text);
                self.call(|e, cx| {
                    e.interrupt(cx);
                    e.reversal(cx, a.as_deref(), "/rollback")
                });
            }
            Op::RollbackLkg => {
                // mod.rs `rollback_line` with `lkg`
                if let Some(to) = self.ptrs.lkg.clone() {
                    self.call(|e, cx| {
                        e.interrupt(cx);
                        let mut acts = e.trigger(cx, "H3", 1, 1, Pick::Collateral, "rollback_all");
                        acts.retain(|a| !matches!(a, Act::Event("extend.rollback", _)));
                        e.rollback = None;
                        acts.push(Act::Restart { to: Some(to.clone()), reason: "rollback_system", cause: json!({"to": to, "trigger": "owner"}), restore: None });
                        acts
                    });
                }
            }
            Op::Interrupt => self.relay(json!({"t": "interrupt"}), false),
            Op::Req { cost, err } => {
                self.n += 1;
                let id = format!("r{}", self.n);
                self.call(|e, cx| e.req_start_as(cx, &id, 2000, false));
                self.now += 1500;
                self.call(|e, cx| e.req_end(cx, &id, *cost, *err));
            }
            Op::Idle => {
                self.call(|e, cx| e.idle(cx));
                self.call(|e, cx| e.tick(cx));
            }
            Op::Hb(busy) => self.e.hb(*busy),
            Op::Tick(dt) => {
                // X4's hooks end within HOOKS_MS (A4 boots twice, 90 s each): the clock does not pass a pending commit
                let to = self.now + dt;
                if let Some(t) = self.pending.as_ref().map(|x| x.3 + HOOKS_MS).filter(|t| to >= *t) {
                    self.now = self.now.max(t);
                    self.finish();
                }
                self.now = self.now.max(to);
                self.call(|e, cx| e.tick(cx));
            }
            Op::Confirm(right) => {
                // mod.rs `record` `body_rollback`: the target's body, on the current tuple's kernel only
                let cur = self.ptrs.current.clone().unwrap_or_default();
                let to_sha = match self.e.rollback.as_ref() {
                    Some(p) if *right => body_of(&p.to),
                    _ => body_of(&format!("{cur}/bx")),
                };
                let k = kernel_of(&cur).to_string();
                self.call(|e, cx| e.confirmed(cx, &to_sha, |id: &str| (kernel_of(id) == k).then(|| body_of(id))));
            }
            Op::KInstall => {
                // kupgrade `request` and `install`: an open kernel group's tuple, the body unchanged, not yet live
                let cur = self.ptrs.current.clone().unwrap_or_default();
                let t = self.e.groups.iter().find(|g| g.kernel && g.tuple != cur && body_of(&g.tuple) == body_of(&cur)).map(|g| g.tuple.clone());
                if let Some(t) = t.filter(|_| self.running) {
                    let cx = self.cx();
                    self.e.zone_stopping(&cx);
                    self.append("tuple", json!({"id": t}));
                }
            }
            Op::KSettle => {
                // kupgrade `tick`: probation passed while the candidate runs
                let cur = self.ptrs.current.clone();
                let g = self.e.groups.iter().find(|g| g.kernel && Some(&g.tuple) == cur.as_ref()).map(|g| g.seq);
                if let Some(g) = g.filter(|_| self.running) {
                    self.append("kernel_upgrade", json!({"group": g, "job": "s-000001", "stage": "probation_pass"}));
                    self.call(|e, cx| e.ksettle(cx, g));
                }
            }
            Op::BodyExit(crash) => self.call(|e, cx| e.body_exit(cx, *crash)),
            Op::KernelCrash => {
                self.running = false;
                self.append("zone_exit", json!({"class": "crash"}));
                self.call(|e, cx| e.kernel_crash(cx));
            }
            Op::Ready => self.running = true,
            Op::Panic => {
                self.stale.extend(self.e.rollback.as_ref().map(|p| p.to.clone()));
                let open: Vec<u64> = self.e.groups.iter().map(|g| g.seq).collect();
                self.call(|e, cx| e.panic(cx));
                self.panicked.extend(open);
                self.running = false;
                let to = self.ptrs.lkg.clone().unwrap_or_else(|| GENESIS.into());
                self.target(&to, &[]);
                self.land(Some(to), "panic_resume");
            }
            Op::Scope => self.call(|e, cx| e.scope(cx)),
            Op::MemCap => self.call(|e, cx| e.mem_event(cx, "mem_cap")),
            Op::RootRestart => {
                // mod.rs `load`: the saved statistics, then groups and history re-folded from the lineage
                let mut e: Engine = self.saved.as_deref().and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_else(|| Engine::new(self.ptrs.current.as_deref()));
                crate::sentinel::fold(&mut e, &self.recs);
                (self.e, self.running, self.pending) = (e, false, None);
            }
        }
        self.now += 10;
        let now = std::mem::take(&mut self.closed_now);
        if !now.is_empty() {
            self.promotion(Some(&now));
        }
        // V1, V3: a group closed by a rollback is never open again, and its outcome stays
        let mut bad = Vec::new();
        for (g, o) in self.groups.iter().filter_map(|(g, s)| s.closed.as_ref().filter(|c| rolled(&c.1)).map(|c| (*g, &c.1))) {
            if self.e.groups.iter().any(|x| x.seq == g) {
                bad.push(format!("V1: group {g} is open again after closing {o}"));
            }
            if self.e.outcomes.get(&g) != Some(o) {
                bad.push(format!("V3: group {g}'s outcome is {:?}, not {o}", self.e.outcomes.get(&g)));
            }
        }
        self.bad.extend(bad);
    }
}

fn arg() -> impl Strategy<Value = Arg> {
    prop_oneof![3 => (0u8..9).prop_map(Arg::Sha), 1 => (0u8..3).prop_map(Arg::Cap), 1 => Just(Arg::Short)]
}

fn op() -> impl Strategy<Value = Op> {
    let text = prop_oneof![4 => Just(Text::Plain), 1 => Just(Text::Stop), 1 => Just(Text::Later), 1 => Just(Text::Accept),
        2 => arg().prop_map(Text::Reject)];
    let dt = prop_oneof![3 => 200i64..5_000, 4 => Just(31_000i64), 2 => 120_000i64..2 * HOUR, 2 => HOUR..30 * HOUR, 1 => 24 * HOUR..130 * HOUR];
    let change = (0u8..6, prop::bool::weighted(0.2), 0u8..3);
    prop_oneof![
        6 => change.clone().prop_map(|(sha, kernel, cap)| Op::Open { sha, kernel, cap }),
        2 => change.prop_map(|(sha, kernel, cap)| Op::Plan { sha, kernel, cap }),
        2 => Just(Op::Commit),
        3 => (0u64..8).prop_map(Op::Veto),
        4 => (0usize..4).prop_map(Op::VetoOpen),
        8 => (text, prop::bool::weighted(0.85)).prop_map(|(text, ack)| Op::Line { text, ack }),
        1 => Just(Op::Undo),
        2 => prop::option::of(arg()).prop_map(Op::Rollback),
        1 => Just(Op::RollbackLkg),
        1 => Just(Op::Interrupt),
        8 => (prop_oneof![9 => 0u64..5_000, 1 => 400_000u64..700_000], prop::bool::weighted(0.1)).prop_map(|(cost, err)| Op::Req { cost, err }),
        3 => Just(Op::Idle),
        1 => any::<bool>().prop_map(Op::Hb),
        10 => dt.prop_map(Op::Tick),
        3 => any::<bool>().prop_map(Op::Confirm),
        3 => Just(Op::KInstall),
        3 => Just(Op::KSettle),
        2 => prop::bool::weighted(0.7).prop_map(Op::BodyExit),
        1 => Just(Op::KernelCrash),
        3 => Just(Op::Ready),
        1 => Just(Op::Panic),
        1 => Just(Op::Scope),
        1 => Just(Op::MemCap),
        1 => Just(Op::RootRestart),
    ]
}

fn setup() -> impl Strategy<Value = Setup> {
    (1i64..=2, prop_oneof![Just((10usize, 24i64, 1i64)), Just((20, 72, 2))], prop::bool::weighted(0.3), prop::bool::weighted(0.25))
        .prop_map(|(level, win, armed, kernel)| Setup { level, win, armed, kernel })
}

const CASES: u32 = 1000;
/// A known bug's filter, each marked `// E2 <name>` where it applies: on, unless `INIT_PROPS_UNFILTER` names it
/// (`open-race,kernel-carry`, or `all`), which shows the bug again, or checks its fix.
fn known(name: &str) -> bool {
    // v0.6.0 lane E2-main fixed all six (build/status/lanes-060/E2.md); a bug found later is listed here until it is fixed
    const OPEN: &[&str] = &[];
    OPEN.contains(&name) && !std::env::var("INIT_PROPS_UNFILTER").is_ok_and(|v| v == "all" || v.split(',').any(|x| x == name))
}
const LEN: usize = 120;

proptest! {
    #![proptest_config(crate::props::config(CASES))]

    /// (2) Veto monotonicity: no sequence of zone and owner inputs un-vetoes a group (V0–V8).
    #[test]
    fn a_veto_is_monotone(s in setup(), ops in prop::collection::vec(op(), 1..LEN)) {
        let restarts = ops.iter().any(|o| matches!(o, Op::RootRestart));
        let mut w = World::new(&s, restarts);
        prop_assert!(w.bad.is_empty(), "setup: {}", w.bad.join("; "));
        for (i, op) in ops.iter().enumerate() {
            w.step(op);
            if i + 1 == ops.len() && w.bad.is_empty() {
                w.promotion(None);
            }
            if !w.bad.is_empty() {
                // the same inputs again, with the engine's actions kept, for the message
                let mut r = World::new(&s, restarts);
                r.log = Some(Vec::new());
                ops[..=i].iter().for_each(|op| r.step(op));
                prop_assert!(false, "step {i} {op:?}: {}\ntrace:\n{}", w.bad.join("; "), r.log.unwrap_or_default().join("\n"));
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------ the bugs it found

/// The world of the minimal cases below: L1, the swap's candidate `tP/k1` live once installed.
fn at(now: i64, current: &str) -> Ctx {
    Ctx { now, level: 1, current: Some(current.into()), running: true, day: T0 - T0.rem_euclid(engine::DAY_MS), free: Some(100 << 30), free_mode: true }
}

fn change(sha: char, scope: &str, tuple: &str) -> Open {
    Open { sha: sha.to_string().repeat(40), scope: scope.into(), caps: if scope == "k" { vec![] } else { vec!["skill/a".into()] }, tuple: tuple.into() }
}

/// E2 kernel-carry (found by `a_veto_is_monotone`, V4; reported to lane E2-main, not fixed here). A body group opened
/// beside a kernel group after its probation closes first (a 72 h body window against the kernel's 120 h), and its
/// `lkg` candidate waits for the older kernel group. A veto of the kernel group (or any rollback or collateral close of
/// it) drops only the rolled-back groups' candidates, so the next tick moves `lkg` onto the body tuple, which carries the
/// vetoed kernel: a later rollback to lkg runs that kernel again.
#[test]
fn a_vetoed_kernel_change_never_comes_back_as_lkg() {
    let mut e = Engine::new(Some(GENESIS));
    e.lim.budget = engine::budget(1);
    let k = change('1', "k", "tP/k1");
    let p = e.plan(&at(T0, "tP"), &k).unwrap();
    e.commit(&at(T0, "tP"), &k, &p, Some("s1".into()));
    e.ksettle(&at(T0, "tP/k1"), p.group); // installed, probation passed
    let b = change('a', "t1", "tP/k1/ba");
    let pb = e.plan(&at(T0 + 1000, "tP/k1"), &b).unwrap();
    e.commit(&at(T0 + 1000, "tP/k1"), &b, &pb, Some("s2".into()));
    let acts = e.tick(&at(T0 + 73 * HOUR, "tP/k1/ba"));
    assert!(acts.iter().any(|a| matches!(a, Act::Append("change_close", d) if d["group"] == 2 && d["outcome"] == "quiet")), "{acts:?}");
    let acts = e.veto(&at(T0 + 73 * HOUR, "tP/k1/ba"), 1).unwrap();
    assert!(acts.iter().any(|a| matches!(a, Act::Restart { to: Some(t), .. } if t == "tP")), "{acts:?}");
    let acts = e.tick(&at(T0 + 73 * HOUR + 200, "tP"));
    assert!(!acts.iter().any(|a| matches!(a, Act::Append("lkg", d) if d["tuple"] == "tP/k1/ba")), "lkg onto the vetoed kernel: {acts:?}");
}

/// E2 open-race (found by `a_veto_is_monotone`, V1; reported to lane E2-main, not fixed here). sentinel/mod.rs
/// `change_open` plans with the engine, runs X4's hooks with no engine lock (A4's probe takes minutes), then commits.
/// A veto between the two (`change.veto` is served on the control-link reader, not under the `open` lock) closes the
/// group the change was planned to join, and `commit` opens it again under the same seq, with the vetoed change in its
/// tuple. Planned as a new group instead, it opens on the vetoed tuple as its parent.
#[test]
fn a_change_planned_before_a_veto_never_reopens_the_vetoed_group() {
    let mut e = Engine::new(Some(GENESIS));
    e.lim.budget = engine::budget(1);
    e.line(&at(T0, "tP"), "q1", "build a tool");
    let a = change('a', "t1", "tP/ba");
    let pa = e.plan(&at(T0 + 100, "tP"), &a).unwrap();
    e.commit(&at(T0 + 100, "tP"), &a, &pa, Some("s1".into()));
    let b = change('b', "t1", "tP/ba/bb");
    let pb = e.plan(&at(T0 + 200, "tP/ba"), &b).unwrap();
    assert_eq!((pb.group, pb.first), (1, false), "it joins group 1");
    e.veto(&at(T0 + 300, "tP/ba"), 1).unwrap(); // during X4's hooks
    e.commit(&at(T0 + 60_000, "tP/ba/bb"), &b, &pb, None);
    assert!(!e.groups.iter().any(|g| g.seq == 1), "the vetoed group 1 is open again: {:?}", e.groups);
}

/// E2 panic-pending (found by `a_veto_is_monotone`, V8; reported to lane E2-main, not fixed here). `/panic` closes every
/// open group collateral (`close_all_collateral`) but keeps a pending R1 rollback, whose target is an older group's
/// tuple. After the owner's resume, its 120 s deadline (or the kernel's `body_rollback`) restarts the zone on that
/// tuple, the tuple of a group the panic closed.
#[test]
fn a_panic_leaves_no_rollback_onto_a_group_it_closed() {
    let mut e = Engine::new(Some(GENESIS));
    e.lim.budget = engine::budget(1);
    let (a, b) = (change('a', "t1", "tP/ba"), change('b', "t1", "tP/ba/bb"));
    let pa = e.plan(&at(T0, "tP"), &a).unwrap();
    e.commit(&at(T0, "tP"), &a, &pa, Some("s1".into()));
    let pb = e.plan(&at(T0 + 100, "tP/ba"), &b).unwrap();
    assert_eq!((pb.group, pb.first), (2, true));
    e.commit(&at(T0 + 100, "tP/ba"), &b, &pb, Some("s2".into()));
    e.reversal(&at(T0 + 200, "tP/ba/bb"), None, "/rollback"); // group 2; R1 to tP/ba pending
    assert_eq!(e.rollback.as_ref().map(|p| p.to.as_str()), Some("tP/ba"));
    e.panic(&at(T0 + 300, "tP/ba/bb")); // group 1 collateral; the owner resumes on lkg, tP
    let acts = e.tick(&at(T0 + 300 + engine::ROLLBACK_MS, "tP"));
    assert!(!acts.iter().any(|a| matches!(a, Act::Restart { to: Some(t), .. } if t == "tP/ba")), "a restart onto group 1's tuple: {acts:?}");
}

/// E2 hist-downgrade (found by `a_veto_is_monotone`, V6; reported to lane E2-main, not fixed here). One commit sha
/// admitted in two groups (a new group in a later turn), rolled back `direct` in the newer one, then rolled back weaker
/// in the older (a veto: `vetoed`): `hist` keeps the last status, so the change `direct` harm barred is re-admitted.
#[test]
fn a_direct_rollback_bars_its_change_when_an_older_group_held_it_too() {
    let mut e = Engine::new(Some(GENESIS));
    e.lim.budget = engine::budget(1);
    let off = |now: i64, cur: &str| Ctx { running: false, ..at(now, cur) };
    let (a1, a2) = (change('a', "t1", "tP/ba"), change('a', "t1", "tP/ba/ba"));
    let p1 = e.plan(&off(T0, "tP"), &a1).unwrap();
    e.commit(&off(T0, "tP"), &a1, &p1, None);
    let p2 = e.plan(&off(T0 + 100, "tP/ba"), &a2).unwrap();
    assert_eq!((p2.group, p2.first, p2.readmit), (2, true, false));
    e.commit(&off(T0 + 100, "tP/ba"), &a2, &p2, None);
    e.reversal(&off(T0 + 200, "tP/ba/ba"), None, "/rollback"); // group 2, direct
    assert_eq!(e.hist[&a1.sha].status, "direct");
    e.veto(&off(T0 + 300, "tP/ba"), 1).unwrap(); // group 1, vetoed
    assert_eq!(e.plan(&off(T0 + 400, "tP"), &a1).map_err(|n| n.0), Err("extend.readmit"), "hist {:?}", e.hist[&a1.sha]);
}

/// E2 hist-downgrade, at a Root restart (found by `a_veto_is_monotone`, V6). `sentinel::fold` gives a closed group's
/// status to every sha its `change_open` records name, a version a join replaced included, in lineage order: the newer
/// group's `direct` close of b, then the older group's veto (which held b before a replaced it) leaves b `vetoed`,
/// re-admissible, where the live engine kept it `direct`.
#[test]
fn a_root_restart_keeps_a_direct_rollbacks_bar() {
    let r = |kind: &str, data: Value| json!({"at": "2030-01-01T00:00:00Z", "by": "root", "data": data, "kind": kind});
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let open = |g: u64, sha: &str, tuple: &str| r("change_open", json!({"caps": [{"id": "skill/x", "op": "add"}], "group": g, "parent_tuple": "tP",
        "readmit": false, "scope": "t1", "sha": sha, "tuple": tuple}));
    let recs = [open(1, &b, "tP/bb"), open(1, &a, "tP/bb/ba"), open(2, &b, "tP/bb/ba/bb"),
        r("change_close", json!({"attribution": "direct", "group": 2, "outcome": "rolled_back", "trigger": "H3"})),
        r("change_close", json!({"attribution": null, "group": 1, "outcome": "rolled_back", "trigger": "H12"}))];
    let mut e = Engine::new(Some(GENESIS));
    crate::sentinel::fold(&mut e, &recs);
    assert_eq!(e.hist[&b].status, "direct", "{:?}", e.hist);
}

/// E2 r2-open (found by `a_veto_is_monotone` at scale 10, V8; reported to lane E2-main, not fixed here). After an H1 or
/// kernel rollback the engine watches its target for 600 s; groups may open on it meanwhile. When the target crashes
/// again, `escalate` (R2) restarts the whole system on the target with the snapshot restored, but keeps those groups
/// open, on a line the system left: their windows go on, and a later rollback of them lands on that line's tuples (in
/// the case found, on a tuple equal to a collateral group's, so its change stayed live).
#[test]
fn r2_closes_the_groups_its_restart_leaves() {
    let mut e = Engine::new(Some(GENESIS));
    e.lim.budget = engine::budget(1);
    let off = |now: i64, cur: &str| Ctx { running: false, ..at(now, cur) };
    let (a, b) = (change('a', "t1", "tP/ba"), change('b', "t1", "tP/bb"));
    let p = e.plan(&off(T0, "tP"), &a).unwrap();
    e.commit(&off(T0, "tP"), &a, &p, Some("s1".into()));
    e.body_exit(&off(T0 + 1000, "tP/ba"), true);
    let acts = e.body_exit(&off(T0 + 2000, "tP/ba"), true); // H1: group 1 rolled back to tP, which is watched
    assert!(acts.iter().any(|a| matches!(a, Act::Restart { to: Some(t), .. } if t == "tP")) && e.watch.is_some(), "{acts:?}");
    let p = e.plan(&off(T0 + 3000, "tP"), &b).unwrap();
    e.commit(&off(T0 + 3000, "tP"), &b, &p, Some("s2".into()));
    let acts = e.kernel_crash(&off(T0 + 4000, "tP/bb")); // the target crashed again: R2
    assert!(acts.iter().any(|a| matches!(a, Act::Restart { to: Some(t), restore: Some(_), .. } if t == "tP")), "{acts:?}");
    assert!(e.groups.is_empty(), "group 2 stays open after the restart on tP: {:?}", e.groups.iter().map(|g| (g.seq, &g.tuple)).collect::<Vec<_>>());
}

/// E2 kernel-window (lane E2-main, fixed in v0.6.0): a kernel change's window runs from its probation's pass. Before it
/// the group never closes, so its tuple, a kernel that never ran, never becomes LKG and its turns on the old kernel never
/// count as a clean close (INV-3, INV-12). After the pass the window starts again.
#[test]
fn a_kernel_change_that_never_ran_never_closes_clean() {
    let mut e = Engine::new(Some(GENESIS));
    e.lim.budget = engine::budget(1);
    let k = change('1', "k", "tP/k1");
    let p = e.plan(&at(T0, "tP"), &k).unwrap();
    e.commit(&at(T0, "tP"), &k, &p, Some("s1".into()));
    let acts = e.tick(&at(T0 + 121 * HOUR, "tP"));
    assert!(!acts.iter().any(|a| matches!(a, Act::Append("change_close" | "lkg", _))), "closed before its swap: {acts:?}");
    e.ksettle(&at(T0 + 122 * HOUR, "tP/k1"), p.group); // installed; probation passed
    let acts = e.tick(&at(T0 + 123 * HOUR, "tP/k1"));
    assert!(!acts.iter().any(|a| matches!(a, Act::Append("change_close", _))), "the window starts at the pass: {acts:?}");
    let acts = e.tick(&at(T0 + 243 * HOUR, "tP/k1"));
    assert!(acts.iter().any(|a| matches!(a, Act::Append("lkg", d) if d["tuple"] == "tP/k1")), "{acts:?}");
}
