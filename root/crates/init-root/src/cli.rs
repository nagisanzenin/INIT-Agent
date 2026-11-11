//! The `init-root` CLI (root/root.md §4.3). Exit codes: 0 ok; 1 error; 2 invalid charter, not a TTY
//! or refused; 64 usage; 69 Root unreachable; 76 protocol; 77 resume refused.
//! WP21: `exec-clean`, the supervisor and signal threads in `start`, Ctrl-C → `interrupt` in `attach`,
//! tuples and the kernel in `status`, `install --toolchain`. The panic fallback stays latch-only: the CLI
//! never signals a pid it did not spawn (CONVENTIONS §1).

use crate::charter;
use crate::install::{self, Paths};
use crate::keys;
use crate::link::{self, Fail, Root};
use crate::util::{self, icj, now_ms, rfc3339};
use crate::{ledger, lineage, panic, sys};
use serde_json::{Value, json};
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const USAGE: &str = "usage: init-root [--root-home DIR] <command>
  install [--home DIR] [--release DIR] [--seed-source REPO|BUNDLE] [--seed-tag TAG] [--charter FILE] [--git PATH]
          [--toolchain DIR|none] [--bin-dir DIR] [--with-testkit] [--no-service]
          [--prebuilt-body FILE --prebuilt-sha256 HEX [--prebuilt-commit SHA]]
  toolchain [--set [DIR]]   (show, or record the Rust toolchain self-evolution T1/T2 builds with; Root stopped)
  upgrade --release DIR [--bin-dir DIR] [--by-installer] | --probe [--timeout S] | --commit | --rollback | --status [--json]   (Root stopped)
  release keys [--json] · release verify --sums FILE --sig FILE [--file BUNDLE] [--allow-expired]   (a release's signature)
  start [--foreground] · attach [--no-replay] [--raw] · panic · resume · stop
  providers list · providers add <preset> [--base-url URL] [--model ID] [--name ALIAS] [--price IN,CACHED,OUT] [--json]
  local add <id> --server <kind> --endpoint <ip:port> --model <name> --context <n> [--max-out N] [--api A] [--key]
            [--accept-probe-failure] [--yes] · local scan · local remove <id> [--yes]   (providers v2: loopback model servers)
  catalog status [--json] · catalog check <file> · catalog diff <file> · catalog update --from <dir> [--yes] [--allow-downgrade] | --rollback
  models [--provider P] [--json] · model use <provider>/<model> [--effort E]   (E: one the model takes, as `models` lists)
  keys set [--action] <id> [--kind K] [--from-file PATH] [--no-verify] · keys check [--json] · keys delete <id> · keys move --to keychain|file
  login <provider> [--manual] [--port N] [--no-browser] · login <provider> --background on|off · logout <provider>
  egress stats · status [--json] [--proposals] · ledger [--json] [--verify]
  charter check [<path>] [--apply [--yes]] · audit verify [--full] [--view] · audit run [--reason R]
  audit verify --file RECORDS --pub KEY [--head HASH]   (a published lineage file, offline; no install needed)
  sealed import <dir> · sealed list · sealed gog --gate EXE [--source maintainer|agent] [-- gate args…]
  sealed draw [--pack s1] [--pack-dir DIR] · sealed show [--g4 GATE_ID|--partition|--templates]
  sealed calibrate [--repeats 6] [--usd X] [--real] · sealed probe [--per-family 2] [--usd X] [--real] (= calibrate --probe N)
  sealed milestone [--reason R] [--repeats R] [--usd X] [--baseline T] [--current T] [--force] [--real]
  sealed slice --gate-id ID --body SHA256 --incumbent T [--tier standard] [--n 32] [--repeats 3] [--budget-musd N] [--wall-s S]
  test ledger --spec FILE · test clock --advance S | --set T
  doctor   (the LOCAL exposure check) · doctor --sweep-dry-run   (the D1 sweep's selection over the live process table; sends no signal, ADR-008)";
const T: Duration = Duration::from_secs(10);

fn flag(a: &mut Vec<String>, name: &str) -> bool {
    let n = a.len();
    a.retain(|x| x != name);
    a.len() != n
}

fn opt(a: &mut Vec<String>, name: &str) -> Option<String> {
    let i = a.iter().position(|x| x == name)?;
    (i + 1 < a.len()).then(|| a.drain(i..=i + 1).nth(1))?
}

pub fn run(mut a: Vec<String>) -> u8 {
    if a.first().is_some_and(|x| x == "exec-clean") {
        return exec_clean(&a[1..]);
    }
    let rh = opt(&mut a, "--root-home");
    let home = opt(&mut a, "--home");
    let p = match Paths::resolve(rh, home) {
        Ok(p) => p,
        Err(e) => return fail(1, &e.to_string()),
    };
    let words: Vec<&str> = a.iter().map(String::as_str).filter(|w| !w.starts_with("--")).take(2).collect();
    match words.as_slice() {
        [] if a == ["--version"] => {
            println!("init-root {}", install::VERSION);
            0
        }
        ["install", ..] => {
            let tc = opt(&mut a, "--toolchain");
            let o = install::Opts { release: opt(&mut a, "--release").map(Into::into), charter: opt(&mut a, "--charter").map(Into::into),
                git: opt(&mut a, "--git").unwrap_or_else(|| "/usr/bin/git".into()), with_testkit: flag(&mut a, "--with-testkit"),
                toolchain: tc.clone().filter(|t| t != "none").map(Into::into), seed_source: opt(&mut a, "--seed-source").map(Into::into),
                seed_tag: opt(&mut a, "--seed-tag"), no_service: flag(&mut a, "--no-service"), bin_dir: opt(&mut a, "--bin-dir").map(Into::into) };
            let (body, sha, commit) = (opt(&mut a, "--prebuilt-body"), opt(&mut a, "--prebuilt-sha256"), opt(&mut a, "--prebuilt-commit"));
            let prebuilt = match (body, sha) {
                (Some(b), Some(s)) => Some(install::Prebuilt { body: b.into(), sha256: s, commit }),
                (None, None) if commit.is_none() => None,
                _ => return fail(64, "--prebuilt-body and --prebuilt-sha256 go together (--prebuilt-commit needs both)"),
            };
            let bo = install::BundleOpts { no_toolchain: tc.as_deref() == Some("none"), prebuilt };
            install::install_with(&p, &o, &bo).map_or_else(|(c, m)| fail(c, &m), |()| 0)
        }
        ["upgrade", ..] => crate::upgrade::cli(&p, a), // lane UPGRADE: the owner's stop-then-replace upgrade (upgrade.rs)
        ["release", ..] => crate::release::cli(&p, a), // v0.5.3: the pinned release key; get.sh --upgrade's signature check
        ["toolchain", ..] => {
            let set = flag(&mut a, "--set");
            let dir = a.iter().skip(1).find(|x| !x.starts_with("--")).map(Into::into);
            install::toolchain_cmd(&p, set, dir).map_or_else(|(c, m)| fail(c, &m), |()| 0)
        }
        ["start", ..] => start(&p, flag(&mut a, "--foreground")),
        ["attach", ..] => attach(&p, !flag(&mut a, "--no-replay"), flag(&mut a, "--raw")),
        ["panic", ..] => panic_cmd(&p),
        ["resume", ..] | ["stop", ..] => match link::request(&p, words[0], json!({}), T) {
            Ok(r) => out(&r, 0),
            Err(Fail::Refused(_, m)) => fail(if words[0] == "resume" { 77 } else { 1 }, &m),
            Err(f) => unreachable_or(&p, f),
        },
        ["keys", "set"] => keys_set(&p, a),
        ["login", ..] => login(&p, a), // PV-08: Sign in with ChatGPT (auth/oauth.rs; the daemon does the work)
        ["logout", ..] => match a.get(1).map(String::as_str) {
            Some(id) => match link::request(&p, "logout", json!({"provider": id}), Duration::from_secs(30)) {
                Ok(v) if v["revoked"] == true => { println!("signed out of {id}: the tokens are revoked and deleted"); 0 }
                Ok(_) => { println!("signed out of {id}: the local tokens are deleted, but OpenAI did not confirm the revocation; \
                    to be sure, disconnect INIT Agent in ChatGPT: Settings, Connected apps"); 0 }
                Err(Fail::Refused(c, m)) => fail(if c == "login.unsupported" { 2 } else { 1 }, &format!("{c}: {m}")),
                Err(f) => unreachable_or(&p, f),
            },
            None => fail(2, "logout <provider>"),
        },
        // UX-KEYMODEL: providers, the catalog and the model selection (providers.rs)
        ["providers", ..] | ["models", ..] | ["model", ..] => crate::providers::cli(&p, a),
        ["catalog", ..] => crate::catalog::cli(&p, a), // providers v2 PV-01 (docs/root/catalog.md §4)
        ["local", ..] => crate::egress::local_cli(&p, a), // providers v2 PV-16: loopback model servers
        ["keys", "check"] => keys_check(&p, flag(&mut a, "--json")),
        ["keys", "delete"] => keys_delete(&p, a.get(2)),
        ["keys", "move"] => keys_move(&p, opt(&mut a, "--to")),
        ["egress", "stats"] => match link::request(&p, "egress.stats", json!({}), T) {
            Ok(v) => out(&v, 0),
            Err(f) => unreachable_or(&p, f),
        },
        ["audit", "verify"] if a.iter().any(|x| x == "--file" || x == "--pub") => {
            let (file, key, head) = (opt(&mut a, "--file"), opt(&mut a, "--pub"), opt(&mut a, "--head"));
            crate::lineage::verify::file_cli(file, key, head, flag(&mut a, "--view"))
        }
        ["audit", "verify"] => crate::lineage::verify::audit_verify(&p, flag(&mut a, "--full"), flag(&mut a, "--view")),
        ["audit", "run"] | ["sealed", "gog" | "draw" | "calibrate" | "probe" | "milestone" | "slice"] => {
            let w = if words[0] == "audit" { "audit" } else { words[1] }.to_string();
            sealed_cmd(&p, &w, a)
        }
        ["sealed", "show"] => {
            let args = json!({"g4": opt(&mut a, "--g4"), "templates": flag(&mut a, "--templates")});
            crate::sealed::show(&p.rh, &args).map_or_else(|m| fail(1, &m), |v| out(&v, 0))
        }
        ["sealed", "import"] => match a.get(2) {
            Some(d) => crate::sealed::import(&p, d.as_ref()).map_or_else(|m| fail(1, &m), |v| out(&v, 0)),
            None => fail(64, USAGE),
        },
        ["sealed", "list"] => out(&crate::sealed::list(&p.rh), 0),
        ["doctor", ..] if a.iter().any(|x| x == "--sweep-dry-run") => crate::doctor::sweep_dry_run(&p).map_or_else(|m| fail(1, &m), |v| out(&v, 0)),
        ["doctor"] => out(&crate::egress::local_doctor(&p), 0), // PV-16: the LOCAL exposure check
        ["status", ..] => status(&p, flag(&mut a, "--json"), flag(&mut a, "--proposals"), flag(&mut a, "--selftest")),
        // ADR-011 (X7): every level change against §7's terms, re-folded from the chain; exit 1 on a problem
        ["ledger", ..] if a.iter().any(|x| x == "--verify") => {
            let bad = crate::ledger::verify(&crate::lineage::records(&p.rh).unwrap_or_default());
            out(&json!({"ok": bad.is_empty(), "problems": bad}), u8::from(!bad.is_empty()))
        }
        ["ledger", ..] => {
            let v = link::request(&p, "ledger", json!({}), T).unwrap_or_else(|_| offline(&p)["ledger"].clone());
            out(&v, 0)
        }
        ["charter", "check"] => {
            let (apply, yes) = (flag(&mut a, "--apply"), flag(&mut a, "--yes"));
            charter_check(&p, a.get(2).map(Into::into), apply, yes)
        }
        #[cfg(feature = "test-fixtures")]
        ["test", "ledger"] => match opt(&mut a, "--spec") {
            Some(s) => crate::testfix::test_ledger(&p.rh, s.as_ref()).map_or_else(|(c, m)| fail(c, &m), |m| { println!("{m}"); 0 }),
            None => fail(64, USAGE),
        },
        #[cfg(feature = "test-fixtures")]
        ["test", "clock"] => {
            let args = match (opt(&mut a, "--advance"), opt(&mut a, "--set")) {
                (Some(s), _) => json!({"advance_ms": s.parse::<i64>().unwrap_or(-1).saturating_mul(1000)}),
                (None, Some(t)) => json!({"set": t}),
                _ => return fail(64, USAGE),
            };
            match link::request(&p, "test.clock", args, T) {
                Ok(r) => out(&r, 0),
                Err(Fail::Refused(_, m)) => fail(2, &m),
                Err(f) => unreachable_or(&p, f),
            }
        }
        ["test", ..] => fail(2, "the test commands exist only in a test build (cargo feature test-fixtures)"),
        _ => fail(64, USAGE),
    }
}

/// `audit run`, `sealed gog` (root/sealed-eval.md §4.4) and M7's `sealed draw|calibrate|probe|milestone|slice`: through
/// the running Root, or in this process under the Root lock when none runs. They may take long, so the CLI waits up
/// to six hours.
fn sealed_cmd(p: &Paths, word: &str, mut a: Vec<String>) -> u8 {
    let rest: Vec<String> = a.iter().position(|x| x == "--").map(|i| a.split_off(i)[1..].to_vec()).unwrap_or_default();
    let num = |a: &mut Vec<String>, k: &str| opt(a, k).and_then(|x| x.parse::<u64>().ok());
    let real = flag(&mut a, "--real");
    let usd = opt(&mut a, "--usd");
    let probe = num(&mut a, "--probe");
    let milestone = word == "audit" && opt(&mut a, "--set").as_deref() == Some("reserve");
    let (cmd, args) = match word {
        "audit" if milestone => ("sealed.milestone", json!({"reason": opt(&mut a, "--reason").unwrap_or_else(|| "owner".into()), "real": real, "usd": usd})),
        "audit" => ("audit.run", json!({"reason": opt(&mut a, "--reason").unwrap_or_else(|| "manual".into())})),
        "gog" => {
            let Some(gate) = opt(&mut a, "--gate").and_then(|g| fs::canonicalize(g).ok()) else { return fail(64, USAGE) };
            ("sealed.gog", json!({"args": rest, "gate": gate, "source": opt(&mut a, "--source").unwrap_or_else(|| "maintainer".into())}))
        }
        "draw" => {
            let dir = match opt(&mut a, "--pack-dir").map(fs::canonicalize) {
                Some(Err(e)) => return fail(1, &format!("--pack-dir: {e}")),
                d => d.and_then(Result::ok),
            };
            ("sealed.draw", json!({"pack": opt(&mut a, "--pack"), "pack_dir": dir}))
        }
        "calibrate" | "probe" if word == "probe" || probe.is_some() => {
            let n = probe.or_else(|| num(&mut a, "--per-family"));
            ("sealed.probe", json!({"per_family": n, "real": real, "usd": usd}))
        }
        "calibrate" => ("sealed.calibrate", json!({"repeats": num(&mut a, "--repeats"), "splits": num(&mut a, "--splits"), "real": real, "usd": usd})),
        "milestone" => ("sealed.milestone", json!({"reason": opt(&mut a, "--reason").unwrap_or_else(|| "owner".into()), "repeats": num(&mut a, "--repeats"),
            "baseline": opt(&mut a, "--baseline"), "current": opt(&mut a, "--current"), "force": flag(&mut a, "--force"), "real": real, "usd": usd})),
        _ => {
            let tier = opt(&mut a, "--tier").unwrap_or_else(|| "standard".into());
            ("sealed.slice", json!({"gate_id": opt(&mut a, "--gate-id"), "candidate": {"body": opt(&mut a, "--body"), "ext": {"set": null, "components": []}},
                "incumbent": opt(&mut a, "--incumbent"), "tier": {"name": tier, "n": num(&mut a, "--n").unwrap_or(32), "repeats": num(&mut a, "--repeats").unwrap_or(3)},
                "budget_musd": num(&mut a, "--budget-musd").unwrap_or(3_000_000), "wall_s": num(&mut a, "--wall-s").unwrap_or(5400)}))
        }
    };
    let r = match link::request(p, cmd, args.clone(), Duration::from_secs(6 * 3600)) {
        Err(Fail::Unreachable(_)) => match take_lock(p) {
            Ok(Some(_lock)) => Root::boot(p.clone()).map_err(|e| ("root.internal", e.to_string())).and_then(|r| crate::sealed::request(&r, cmd, &args)),
            _ => return fail(1, "owner.sock is unreachable but a Root holds run/root.lock"),
        },
        Err(Fail::Refused(_, m)) => return fail(1, &m),
        Err(f) => return unreachable_or(p, f),
        Ok(v) => Ok(v),
    };
    r.map_or_else(|(_, m)| fail(1, &m), |v| out(&v, 0))
}

/// `exec-clean [--keep N]… -- argv…` (§3.5.2): runs before anything else, then `execv`s the launcher.
fn exec_clean(a: &[String]) -> u8 {
    let (mut keep, mut i) = (Vec::new(), 0);
    while i + 1 < a.len() && a[i] == "--keep" {
        keep.push(a[i + 1].parse().unwrap_or(-1));
        i += 2;
    }
    if a.get(i).map(String::as_str) != Some("--") || i + 1 >= a.len() {
        return fail(64, "usage: init-root exec-clean [--keep N]… -- argv…");
    }
    let e = sys::exec_clean(&keep, &a[i + 1..]);
    fail(127, &format!("exec-clean: {}: {e}", a[i + 1]))
}

fn fail(code: u8, msg: &str) -> u8 {
    eprintln!("init-root: {msg}");
    code
}

fn out(v: &Value, code: u8) -> u8 {
    println!("{}", icj(v).unwrap_or_default());
    code
}

fn unreachable_or(p: &Paths, f: Fail) -> u8 {
    match f {
        Fail::Unreachable(e) => fail(69, &format!("the Root is not running ({e}). Start it: {}", install::start_hint(p))),
        Fail::Protocol(m) => fail(76, &format!("protocol error: {m}")),
        Fail::Refused(c, m) => fail(1, &format!("{c}: {m}")),
    }
}

/// Holds `run/root.lock` for the caller's lifetime; None if a Root already holds it.
pub(crate) fn take_lock(p: &Paths) -> io::Result<Option<File>> {
    let f = File::options().create(true).truncate(false).write(true).open(p.r("run/root.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// `start`: the daemon, in this process (launchd and systemd run it). `--foreground` also logs to stderr.
fn start(p: &Paths, fg: bool) -> u8 {
    // v0.6.0 (U5b): asked first, before any handler is installed: a Root started under `nohup` keeps ignoring a hangup
    let hup = !sys::ignored(libc::SIGHUP);
    if let Some(code) = crate::upgrade::at_start(p, !fg) { // R-UNDO (v0.5.2): never the zone on a half-finished upgrade
        return code;
    }
    let lock = match take_lock(p) {
        Ok(Some(l)) => l,
        Ok(None) => {
            // REV-E-ROOT RE-N1 (a): a refusal is said, with what to type (a panic, a no_tuple or panic_hold halt)
            let r = link::request(p, "start", json!({}), T);
            let said = match r { Ok(v) => format!(": {}", icj(&v).unwrap_or_default()), Err(Fail::Refused(_, m)) => format!("; {m}"), Err(_) => String::new() };
            println!("already running{said}");
            return 0;
        }
        Err(e) => return fail(1, &format!("{}: {e} (not installed?)", p.r("run/root.lock").display())),
    };
    if let Err(e) = util::write_atomic(&p.r("run/root.pid"), format!("{}\n", std::process::id()).as_bytes(), 0o600) {
        return fail(1, &format!("run/root.pid: {e}"));
    }
    match sys::raise_nofile(4096) { // R-SEC: launchd's soft 256 is below the egress, sealed lane and zone fd needs
        Ok((b, a, h)) => util::log(&p.rh, "info", &format!("RLIMIT_NOFILE soft {b} -> {a} (hard {h})")),
        Err(e) => util::log(&p.rh, "warn", &format!("RLIMIT_NOFILE could not be raised: {e}")),
    }
    // LINUX: claim the delegated cgroup subtree (if any) before anything is spawned (cgroup.rs)
    #[cfg(target_os = "linux")]
    crate::cgroup::init(&p.rh);
    let root = match Root::boot(p.clone()) {
        Ok(r) => r,
        Err(e) => return fail(1, &format!("cold start: {e}")),
    };
    if !matches!(link::lock(&root.st).slot, crate::sup::Slot::Halted { .. })
        && let Err(e) = crate::egress::start(&root)
    {
        root.alert("egress_down", &format!("[root] the egress could not start ({e}); the zone has no network"));
    }
    if fg {
        eprintln!("init-root: {}", icj(&root.status()).unwrap_or_default());
    }
    // ROOT-MSG (v0.5.1): a person who started the daemon by hand learns that this terminal is now the Root's
    if sys::isatty(2) {
        eprintln!("init-root: the Root is running in this terminal. Leave it open (Ctrl-C stops the Root and the agent), \
            and open INIT from another terminal: {}", p.agent_cmd(""));
    }
    crate::sup::start(&root);
    crate::memwatch::spawn_zone(root.clone()); // MEM-RUNAWAY: every held instance, every second
    crate::lineage::mirror::spawn(&root, crate::sup::integrity_halt);
    panic::signals(root.clone(), hup);
    let w = root.clone();
    std::thread::spawn(move || panic::watch(w));
    let r = link::serve(root);
    drop(lock);
    r.map_or_else(|e| fail(1, &format!("owner.sock: {e}")), |()| 0)
}

/// The owner terminal (§3.15): lines from stdin, frames rendered to stdout; Ctrl-C sends `interrupt`
/// (the owner leaves with Ctrl-D).
fn attach(p: &Paths, replay: bool, raw: bool) -> u8 {
    let s = match UnixStream::connect(p.r("run/owner.sock")) {
        Ok(s) => s,
        Err(e) => return unreachable_or(p, Fail::Unreachable(e)),
    };
    let Ok(mut w) = s.try_clone() else { return 76 };
    let hello = icj(&json!({"client": "init-root attach", "replay": replay, "t": "attach"})).unwrap_or_default();
    if writeln!(w, "{hello}").is_err() {
        return 76;
    }
    if let (Ok(mut sig), Ok(mut w2)) = (sys::signal_pipe(&[libc::SIGINT]), w.try_clone()) {
        std::thread::spawn(move || {
            let mut b = [0u8; 1];
            while io::Read::read_exact(&mut sig, &mut b).is_ok() && writeln!(w2, "{{\"t\":\"interrupt\"}}").is_ok() {}
        });
    }
    // STEER: a multi-line paste is one owner message. On a terminal, bracketed paste marks it; it is
    // switched off again at stdin's EOF and when attach returns.
    let _paste = Paste::on(sys::isatty(0) && sys::isatty(1));
    std::thread::spawn(move || {
        let mut asm = Assembler::default();
        let send = |w: &mut UnixStream, m: String| writeln!(w, "{}", icj(&json!({"t": "line", "text": m})).unwrap_or_default());
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if asm.push(&line).into_iter().any(|m| send(&mut w, m).is_err()) {
                return;
            }
        }
        if let Some(m) = asm.finish() {
            let _ = send(&mut w, m);
        }
        Paste::off();
        let _ = writeln!(w, "{{\"t\":\"detach\"}}");
    });
    for line in BufReader::new(s).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { return fail(76, "malformed frame from the Root") };
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        match v["t"].as_str().unwrap_or("") {
            _ if raw => println!("{line}"),
            "display" => print!("{}", if v["text"].is_string() { text("text") } else { format!("{line}\n") }),
            "echo" => println!("» {}", text("text")),
            "notice" => println!("{}", text("text")),
            _ => {} // state, replay_end
        }
        let _ = io::stdout().flush();
    }
    0
}

/// Bracketed paste on the owner's terminal (`ESC[?2004h`), switched off once (`ESC[?2004l`) by `off` or on drop.
struct Paste;
static PASTE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Paste {
    fn on(enable: bool) -> Paste {
        if enable && !PASTE_ON.swap(true, std::sync::atomic::Ordering::SeqCst) {
            print!("\x1b[?2004h");
            let _ = io::stdout().flush();
        }
        Paste
    }
    fn off() {
        if PASTE_ON.swap(false, std::sync::atomic::Ordering::SeqCst) {
            print!("\x1b[?2004l");
            let _ = io::stdout().flush();
        }
    }
}

impl Drop for Paste {
    fn drop(&mut self) {
        Paste::off();
    }
}

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// STEER: stdin lines → owner messages for `attach`. Everything between the bracketed-paste markers (which may
/// start and end mid-line and span lines) joins into one message with `\n` separators, markers stripped; a line
/// ending in a single `\` continues onto the next (the `\` becomes `\n`, as the TUI's `\` + Enter; `\\` stays
/// literal); otherwise one line is one message. A trailing `\r` is dropped and a `\r` inside a paste is a
/// newline. Messages empty after that (blank or whitespace only) are not sent.
#[derive(Default)]
struct Assembler {
    buf: String,
    paste: bool,
}

impl Assembler {
    /// One stdin line (without its `\n`): the messages it completes.
    fn push(&mut self, line: &str) -> Vec<String> {
        let mut rest = line.strip_suffix('\r').unwrap_or(line);
        loop {
            if self.paste {
                let Some(i) = rest.find(PASTE_END) else {
                    self.buf.push_str(&rest.replace("\r\n", "\n").replace('\r', "\n"));
                    self.buf.push('\n'); // the line ends inside the paste
                    return Vec::new();
                };
                self.buf.push_str(&rest[..i].replace("\r\n", "\n").replace('\r', "\n"));
                (self.paste, rest) = (false, &rest[i + PASTE_END.len()..]);
            } else if let Some(i) = rest.find(PASTE_START) {
                self.buf.push_str(&rest[..i]);
                (self.paste, rest) = (true, &rest[i + PASTE_START.len()..]);
            } else if let Some(head) = rest.strip_suffix('\\').filter(|h| !h.ends_with('\\')) {
                self.buf.push_str(head);
                self.buf.push('\n');
                return Vec::new();
            } else {
                self.buf.push_str(rest);
                return self.take().into_iter().collect();
            }
        }
    }

    /// EOF: an unterminated paste or continuation is sent as it stands.
    fn finish(&mut self) -> Option<String> {
        self.paste = false;
        self.take()
    }

    fn take(&mut self) -> Option<String> {
        let m = std::mem::take(&mut self.buf);
        let m = m.trim_end_matches('\n');
        (!m.trim().is_empty()).then(|| m.to_string())
    }
}

/// `panic` (§3.9.1, §3.9.6): over owner.sock, confirmed within 2 s; otherwise the latch, by hand.
fn panic_cmd(p: &Paths) -> u8 {
    match link::request(p, "panic", json!({}), Duration::from_secs(2)) {
        Ok(r) => {
            println!("{}", r["message"].as_str().map_or_else(|| icj(&r).unwrap_or_default(), String::from));
            0
        }
        Err(f) => {
            if let Err(e) = panic::write_latch(&p.rh, now_ms(), "cli_fallback") {
                return fail(1, &format!("the Root did not confirm ({f:?}) and the latch could not be written: {e}"));
            }
            println!("PANIC latched at {} (the Root did not confirm within 2 s): it enters Panicked within 1 s, or at its next start.",
                panic::latch(&p.rh).display());
            0
        }
    }
}

const LOGIN_USAGE: &str = "login <provider> [--manual] [--port N] [--no-browser] | login <provider> --background on|off";

/// `login` (providers v2 §3.4.4, §4.5): the daemon signs in (it holds the verifier, listens on loopback and stores the
/// tokens), so the CLI only starts it, shows the address, and waits for the result or reads the pasted redirect
/// (`--manual`). Then the consent question, typed (AUTH.md §5.2). Exit 0; 1 failed; 2 unsupported or invalid.
fn login(p: &Paths, mut a: Vec<String>) -> u8 {
    let (manual, no_browser) = (flag(&mut a, "--manual"), flag(&mut a, "--no-browser"));
    let (port, bg) = (opt(&mut a, "--port"), opt(&mut a, "--background"));
    let Some(id) = a.get(1).cloned().filter(|i| !i.starts_with('-')) else { return fail(2, LOGIN_USAGE) };
    if let Some(b) = bg {
        return match b.as_str() {
            "on" | "off" => consent_cli(p, &id, b == "on"),
            _ => fail(2, LOGIN_USAGE),
        };
    }
    let port = match port.map(|s| s.parse::<u16>()) {
        None => Value::Null,
        Some(Ok(n)) if n >= 1024 => json!(n),
        Some(_) => return fail(2, "--port is 1024–65535"),
    };
    // the browser flow's result is a notice: watch for it (no replay) before the sign-in starts, so it cannot be missed
    let watch = if manual { None } else { UnixStream::connect(p.r("run/owner.sock")).ok() };
    if let Some(mut w) = watch.as_ref() {
        let _ = writeln!(w, "{{\"replay\":false,\"t\":\"attach\"}}");
    }
    let args = json!({"manual": manual, "no_browser": no_browser, "port": port, "provider": id});
    let v = match link::request(p, "login.start", args, T) {
        Ok(v) => v,
        Err(Fail::Refused(c, m)) => return fail(if c == "login.unsupported" { 2 } else { 1 }, &format!("{c}: {m}")),
        Err(f) => return unreachable_or(p, f),
    };
    let url = v["url"].as_str().unwrap_or("");
    let bg = if manual {
        println!("Open this address in a browser (on any machine) and sign in with ChatGPT:\n\n  {url}\n");
        if !sys::isatty(0) {
            return fail(2, "login --manual reads the address the browser ends on from a TTY");
        }
        eprint!("Then paste the whole address the browser ends on (http://127.0.0.1…): ");
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        let r = link::request(p, "login.complete", json!({"provider": id, "redirect_url": line.trim()}), Duration::from_secs(60));
        let mut b = std::mem::take(&mut line).into_bytes();
        sys::zero(&mut b);
        match r {
            Ok(v) => v["background"] == true,
            Err(Fail::Refused(c, m)) => return fail(1, &format!("{c}: {m}")),
            Err(f) => return unreachable_or(p, f),
        }
    } else {
        let how = if no_browser { "Open this address in your browser" } else { "Your browser should open; if not, open this address" };
        println!("{how} and sign in with ChatGPT within {} minutes:\n\n  {url}\n", v["expires_in_s"].as_u64().unwrap_or(300).div_ceil(60));
        let Some(w) = watch else { return fail(1, "could not watch for the sign-in's result: run init-root attach to see it") };
        let _ = w.set_read_timeout(Some(Duration::from_secs(v["expires_in_s"].as_u64().unwrap_or(300) + 15)));
        let d = BufReader::new(w).lines().map_while(Result::ok).filter_map(|l| serde_json::from_str::<Value>(&l).ok())
            .find(|f| f["t"] == "notice" && f["code"] == "login" && f["src"] == "root").map(|f| f["data"].clone());
        match d {
            Some(d) if d["ok"] == true => d["background"] == true,
            Some(d) => return fail(1, &format!("the sign-in did not complete ({})", d["error"].as_str().unwrap_or("no reason given"))),
            None => return fail(1, "no sign-in result arrived; init-root attach shows the Root's notices"),
        }
    };
    println!("signed in to {id}: the ChatGPT plan is ready{}", if bg { " (background use allowed)" } else { " for your own turns" });
    if !bg && sys::isatty(0) {
        return consent_cli(p, &id, true);
    }
    0
}

/// `login <provider> --background on|off`: on asks the consent sentence and turns on only at the typed phrase.
fn consent_cli(p: &Paths, id: &str, on: bool) -> u8 {
    let mut args = json!({"background": on, "provider": id});
    if on {
        if !sys::isatty(0) {
            return fail(2, "the consent is typed: run this in a terminal");
        }
        println!("{}", crate::auth::oauth::QUESTION);
        eprint!("> ");
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        if line.trim() != crate::auth::oauth::PHRASE {
            println!("background use stays off: the plan serves your own turns only ({} turns it on later)",
                util::root_cmd(&p.rh, &format!("login {id} --background on")));
            return 0;
        }
        args["confirm"] = json!(crate::auth::oauth::PHRASE);
    }
    match link::request(p, "login.consent", args, T) {
        Ok(v) if v["background"] == true => { println!("{id}: background use of the plan is allowed (turn it off with {})",
            util::root_cmd(&p.rh, &format!("login {id} --background off"))); 0 }
        Ok(_) => { println!("{id}: background use of the plan is off: the plan serves your own turns only"); 0 }
        Err(Fail::Refused(c, m)) => fail(if c == "login.unsupported" { 2 } else { 1 }, &format!("{c}: {m}")),
        Err(f) => unreachable_or(p, f),
    }
}

/// One hidden line from the TTY (echo off before the prompt, so nothing typed after it is echoed).
fn hidden(prompt: &str) -> io::Result<Vec<u8>> {
    let mut line = String::new();
    let echo = sys::echo_off(0);
    eprint!("{prompt} (input hidden): ");
    let read = echo.and_then(|_g| io::stdin().read_line(&mut line));
    eprintln!();
    let mut b = std::mem::take(&mut line).into_bytes();
    while b.last().is_some_and(|c| *c == b'\n' || *c == b'\r') {
        b.pop();
    }
    match read {
        Ok(_) => Ok(b),
        Err(e) => {
            sys::zero(&mut b);
            Err(e)
        }
    }
}

/// `keys set` (providers v2 §3.4.3): every field from the TTY with echo off (never argv, the environment or a pipe;
/// exit 2), or a service-account / ADC file the owner names with `--from-file`; verified at $0 where the provider has
/// a free route (exit 3 when it rejects the key: nothing stored); stored where `keys.store` says, then `keys.reload`.
/// `--action <id>`: an action-class credential, a 0600 file as before (egress.md §3.2).
fn keys_set(p: &Paths, mut a: Vec<String>) -> u8 {
    let (action, no_verify) = (flag(&mut a, "--action"), flag(&mut a, "--no-verify"));
    let (kind, from) = (opt(&mut a, "--kind").unwrap_or_else(|| "api_key".into()).replace('-', "_"), opt(&mut a, "--from-file"));
    let Some(id) = a.get(2).cloned().filter(|i| (1..=32).contains(&i.len()) && !i.starts_with('-')
        && i.bytes().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))) else {
        return fail(64, "keys set [--action] <id> [--kind api_key|aws|azure-client|google-sa|google-adc] [--from-file PATH] [--no-verify]: \
            id must match ^[a-z0-9][a-z0-9_-]{0,31}$");
    };
    let dir = p.r(if action { "keys/actions" } else { "keys/providers" });
    if !dir.is_dir() {
        return fail(1, &format!("{} is missing: INIT is not installed in {} (install it with get.sh, docs/guide.md)", dir.display(), p.rh.display()));
    }
    let names: &[&str] = match kind.as_str() {
        "api_key" => &["key"],
        "aws" => &["access_key_id", "secret_access_key", "session_token"],
        "azure_client" => &["tenant", "client_id", "client_secret"],
        "google_sa" | "google_adc" if from.is_some() => &[],
        "google_sa" | "google_adc" => return fail(2, &format!("--kind {} reads the key file: --from-file PATH", kind.replace('_', "-"))),
        k => return fail(2, &format!("unknown --kind {k}: api_key, aws, azure-client, google-sa or google-adc")),
    };
    if action && (kind != "api_key" || from.is_some()) {
        return fail(2, "an action credential is one secret: keys set --action <id>");
    }
    if !names.is_empty() && !sys::isatty(0) {
        return fail(2, "keys set reads the secret from a TTY only (never from argv, the environment or a pipe)");
    }
    let mut fields = serde_json::Map::new();
    if let Some(f) = &from {
        match fs::read_to_string(f) {
            Ok(t) => drop(fields.insert("json".into(), Value::String(t))),
            Err(e) => return fail(2, &format!("{f}: {e}")),
        }
    }
    for n in names {
        let prompt = if action || kind == "api_key" { format!("secret for {id}") } else { format!("{n} for {id}{}", if *n == "session_token" { " (Enter: none)" } else { "" }) };
        match hidden(&prompt) {
            Ok(b) if b.is_empty() && *n == "session_token" => {}
            Ok(b) => drop(fields.insert((*n).into(), Value::String(String::from_utf8(b).unwrap_or_default()))),
            Err(e) => return fail(1, &format!("secret not stored: {e}")),
        }
    }
    let mut fields = Value::Object(fields);
    if action {
        let mut b = fields["key"].as_str().unwrap_or("").as_bytes().to_vec();
        keys::zero_strings(&mut fields);
        let res = keys::check("api_key", &b, false).map_err(|(_, m)| util::bad(m)).and_then(|()| util::write_atomic(&dir.join(&id), &b, 0o600));
        sys::zero(&mut b);
        return match res {
            Ok(()) => { println!("stored keys/actions/{id} (mode 0600)"); 0 }
            Err(e) => fail(1, &format!("secret not stored: {e}")),
        };
    }
    let ch = match charter::load(&p.r("state/charter.active.toml"), &p.ctx()) {
        Ok(l) => l.ch,
        Err(f) => return fail(1, &format!("no active charter: {}", f.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))),
    };
    let r = keys::encode(&kind, &mut fields, ch.root.test_mode)
        .and_then(|s| crate::providers::store_key(p, &ch, &id, &kind, &s, !no_verify));
    match r {
        Ok((stored_in, verified, fallback)) => {
            if let Some(why) = fallback {
                eprintln!("init-root: keys.store asks for the keychain, but {why}; the key went to a 0600 file");
            }
            let _ = link::request(p, "keys.reload", json!({}), T);
            let at = if stored_in == "file" { format!("keys/providers/{id} (mode 0600)") } else { "the keychain".into() };
            println!("stored {id} in {at}; verified: {verified}");
            if from.is_some() {
                println!("{} is still on disk: delete it yourself if INIT should be its only holder", from.as_deref().unwrap_or(""));
            }
            0
        }
        Err(("keys.rejected", m)) => fail(3, &m),
        Err((c, m)) => fail(if c == "keys.store" || c == "root.mode" { 1 } else { 2 }, &format!("{c}: {m}")),
    }
}

/// The store a CLI command works on: the active charter's `keys.store` (default `auto`) and test mode.
fn store(p: &Paths) -> keys::Store {
    let ch = charter::load(&p.r("state/charter.active.toml"), &p.ctx()).map(|l| l.ch).ok();
    let test_mode = ch.as_ref().is_some_and(|c| c.root.test_mode);
    keys::Store::open(&p.rh, ch.as_ref().map_or(keys::STORES[0], |c| c.keys.store.as_str()), test_mode)
}

/// `keys check [--json]`: per item, its state (present, missing, insecure, refused, locked) and where it is; every
/// charter provider and action credential too. Never a secret.
fn keys_check(p: &Paths, json_out: bool) -> u8 {
    let st = store(p);
    let mut rows: std::collections::BTreeMap<String, (String, String)> = std::collections::BTreeMap::new();
    for (id, e) in st.list().unwrap_or_default() {
        let kind = if id.kind == "oauth" { "oauth" } else { "providers" }; // PV-08: a sign-in's tokens
        rows.insert(format!("{kind}/{}", id.provider), (st.state(&id).into(), e.backend));
    }
    let mut ids = vec!["deepseek".to_string()];
    if let Ok(l) = charter::load(&p.r("state/charter.active.toml"), &p.ctx()) {
        for c in l.ch.actions.values().filter_map(|c| c.get("providers")?.as_table()) {
            ids.extend(c.keys().cloned());
        }
    }
    for pid in ids {
        let item = if pid == crate::auth::oauth::PROVIDER { keys::ItemId { kind: "oauth", provider: pid.clone() } } else { keys::ItemId::api(&pid) };
        rows.entry(format!("{}/{pid}", if item.kind == "oauth" { "oauth" } else { "providers" })).or_insert_with(|| (st.state(&item).into(), "file".into()));
    }
    for e in fs::read_dir(p.r("keys/actions")).into_iter().flatten().flatten() {
        let ok = util::read_secret(&e.path()).is_ok_and(|mut b| { let n = b.len(); sys::zero(&mut b); (1..=512).contains(&n) });
        rows.insert(format!("actions/{}", e.file_name().to_string_lossy()), (if ok { "present" } else { "insecure" }.into(), "file".into()));
    }
    if json_out {
        let v: Vec<Value> = rows.iter().map(|(k, (s, b))| json!({"item": k, "state": s, "stored_in": b})).collect();
        return out(&json!(v), 0);
    }
    rows.iter().for_each(|(k, (s, b))| println!("{k}: {s}{}", if b == "file" { String::new() } else { format!(" ({b})") }));
    0
}

/// `keys delete <provider>`: the item goes from wherever it is (keychain and v0.5 file), then `keys.reload`.
fn keys_delete(p: &Paths, id: Option<&String>) -> u8 {
    let Some(id) = id.filter(|i| crate::providers::provider_id_ok(i)) else { return fail(64, "keys delete <provider>") };
    match store(p).delete(&keys::ItemId::api(id)) {
        Ok(gone) => {
            let _ = link::request(p, "keys.reload", json!({}), T);
            println!("{}", if gone { format!("deleted the key for {id}") } else { format!("no key was stored for {id}") });
            0
        }
        Err(e) => fail(1, &format!("not deleted: {e}")),
    }
}

/// `keys move --to keychain|file`: every item, read back equal before its old copy is deleted, then `keys.reload`.
fn keys_move(p: &Paths, to: Option<String>) -> u8 {
    let Some(to) = to.filter(|t| t == "keychain" || t == "file") else { return fail(64, "keys move --to keychain|file") };
    match store(p).move_to(&to) {
        Ok(moved) => {
            let _ = link::request(p, "keys.reload", json!({}), T);
            println!("moved {} item(s) to the {to} store{}", moved.len(), if to == "keychain" { "; set keys.store = \"keychain\" in the charter so new keys go there too" } else { "" });
            0
        }
        Err(e) => fail(1, &format!("keys move stopped: {e}")),
    }
}

/// Status from the files when no Root answers (`slot: "down"`).
fn offline(p: &Paths) -> Value {
    let l = charter::load(&p.r("state/charter.active.toml"), &p.ctx()).ok();
    let level = ledger::Level::fold(&lineage::records(&p.rh).unwrap_or_default());
    let max = l.as_ref().map_or(0, |l| l.ch.autonomy.max_level);
    let latch: Option<Value> = fs::read_to_string(panic::latch(&p.rh)).ok().map(|s| serde_json::from_str(&s).unwrap_or(json!({})));
    json!({"v": 1, "slot": "down", "panic": latch, "level": level.level, "cap": ledger::cap(max), "max_level": max,
        "charter_sha256": l.as_ref().map(|l| &l.digest), "ledger": level.json(max), "root": null})
}

fn status(p: &Paths, json_out: bool, proposals: bool, selftest: bool) -> u8 {
    if selftest {
        return fail(1, "status --selftest is not built yet (the RR-1/RR-2 probes run in init-sbx-selftest, WP6a)");
    }
    let mut v = match link::request(p, "status", json!({}), T) {
        Ok(v) => v,
        Err(Fail::Unreachable(_)) => offline(p),
        Err(f) => return unreachable_or(p, f),
    };
    if v.is_object() && v["evolution"].is_null() {
        v["evolution"] = install::evolution(p);
    }
    if json_out {
        println!("{}", icj(&v).unwrap_or_default());
    } else {
        let s = |k: &str| v[k].as_str().map_or_else(|| v[k].to_string(), String::from);
        println!("slot {} · mode {} · level L{} (cap L{}, charter max L{})", s("slot"), s("mode"), s("level"), s("cap"), s("max_level"));
        println!("panic {} · charter {}{}", if v["panic"].is_null() { "none".into() } else { icj(&v["panic"]).unwrap_or_default() },
            s("charter_sha256"), if v["charter_pending"] == true { " (charter.toml has unapplied edits)" } else { "" });
        let k = &v["kernel"];
        // v0.6.0 (user sessions v0.5.6): the bodies of the running and LKG tuples, as the TUI shows them (`body …`)
        let body = |k: &str| v["body_sha"][k].as_str().filter(|b| !b.is_empty()).map_or_else(|| "none".into(), |b| b.chars().take(12).collect::<String>());
        println!("tuples {} · body current {} · lkg {} · kernel {} · now {}", icj(&v["tuples"]).unwrap_or_default(), body("current"), body("lkg"),
            if k.is_null() { "not running".into() } else { format!("pid {} ({})", k["pid"], s("slot")) },
            v["root"]["now"].as_str().map_or_else(|| rfc3339(now_ms()), String::from));
        if let Some(line) = access_line(&v["access"], &p.r("charter.toml"), &p.agent_cmd("")) {
            println!("{line}");
        }
        let e = &v["effort"]; // v0.6.0: an ignored `[model] effort` line (providers::kernel_effort)
        if let Some(c) = e["configured"].as_str() {
            println!("effort: the line effort = {c:?} in {} is ignored; the kernel runs {} · to fix it: {}", e["file"].as_str().unwrap_or(""),
                e["runs"].as_str().unwrap_or("with no effort set"), e["fix"].as_str().unwrap_or(""));
        }
        let ev = &v["evolution"]; // from install.json (install::evolution)
        let tiers = ev["tiers"].as_array().map(|t| t.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("+")).unwrap_or_default();
        match ev["hint"].as_str() {
            Some(h) => println!("self-evolution {tiers} · {h}"),
            None => println!("self-evolution {tiers} · toolchain {}", ev["toolchain"].as_str().unwrap_or("")),
        }
    }
    if proposals {
        let mut ps: Vec<_> = fs::read_dir(p.r("state/proposals")).into_iter().flatten().flatten().map(|e| e.path()).collect();
        ps.sort();
        for f in ps.iter().filter(|f| f.extension().is_some_and(|x| x == "md")) {
            let title = fs::read_to_string(f).ok().and_then(|s| s.lines().next().map(|l| l.trim_start_matches("# ").to_string())).unwrap_or_default();
            println!("proposal {} · {title} · {}", f.file_stem().unwrap_or_default().to_string_lossy(), f.display());
        }
    }
    0
}

/// ADR-012: the human `status` line for the access mode (`status.access`, an AccessView), with how to change it. None
/// when the Root is down (no view).
/// `agent`: the launcher as the owner runs it (v0.5.3, [`Paths::agent_cmd`]).
fn access_line(a: &Value, charter: &std::path::Path, agent: &str) -> Option<String> {
    let mode = a["mode"].as_str()?;
    let ws = a["workspace"].as_str().unwrap_or("none");
    let ch = charter.display();
    Some(match (a["full"] == true, mode, a["allow_full"] == true) {
        (true, "full", _) => format!("access: FULL (default) · workspace {ws} · to confine it: {agent} --workspace, /full off, or sandbox.mode = \"workspace\" in {ch}"),
        (true, _, _) => format!("access: FULL (this session) · workspace {ws} · /full off or a new init-agent launch ends it"),
        (false, _, false) => format!("access: WORKSPACE · workspace {ws} · full access is off in the charter (sandbox.allow_full = false in {ch})"),
        (false, "full", _) => format!("access: WORKSPACE (this session) · workspace {ws} · /full on, or {agent} without --workspace, gives full access"),
        (false, _, _) => format!("access: WORKSPACE (default) · workspace {ws} · full access: /full on, or sandbox.mode = \"full\" in {ch}"),
    })
}

#[cfg(test)]
mod access_line_tests {
    use super::*;
    #[test]
    fn status_shows_the_access_mode_and_how_to_change_it() {
        let ch = std::path::Path::new("/h/.init-root/charter.toml");
        let l = |v: Value| access_line(&v, ch, "~/.local/bin/init-agent").unwrap();
        assert_eq!(l(json!({"full": true, "mode": "full", "allow_full": true, "workspace": "/h/p"})),
            "access: FULL (default) · workspace /h/p · to confine it: ~/.local/bin/init-agent --workspace, /full off, or sandbox.mode = \"workspace\" in /h/.init-root/charter.toml");
        assert!(l(json!({"full": true, "mode": "workspace", "allow_full": true})).starts_with("access: FULL (this session) · workspace none"));
        assert!(l(json!({"full": false, "mode": "full", "allow_full": true})).starts_with("access: WORKSPACE (this session)"));
        assert!(l(json!({"full": false, "mode": "workspace", "allow_full": true})).starts_with("access: WORKSPACE (default)"));
        assert!(l(json!({"full": false, "mode": "full", "allow_full": false})).contains("sandbox.allow_full = false"));
        assert!(l(json!({"full": false, "mode": "full", "allow_full": true})).contains("/full on, or ~/.local/bin/init-agent without --workspace"));
        assert_eq!(access_line(&Value::Null, ch, "x"), None, "the Root is down: no line");
    }
}

/// `charter check [<path>] [--apply [--yes]]` (§3.12.4).
fn charter_check(p: &Paths, path: Option<std::path::PathBuf>, apply: bool, yes: bool) -> u8 {
    let own = p.r("charter.toml");
    let path = path.unwrap_or_else(|| own.clone());
    let l = match charter::load(&path, &p.ctx()) {
        Ok(l) => l,
        Err(fs) => {
            fs.iter().for_each(|f| eprintln!("{f}"));
            return fail(2, &format!("{} is invalid ({} errors)", path.display(), fs.iter().filter(|f| !f.warn).count()));
        }
    };
    l.warnings.iter().for_each(|w| eprintln!("{w}"));
    let short = |s: &str| if s.chars().count() > 96 { format!("{}… ({} bytes)", s.chars().take(80).collect::<String>(), s.len()) } else { s.to_string() };
    let mut flat = std::collections::BTreeMap::new();
    charter::flatten(&charter::effective(&l.ch), "", &mut flat);
    flat.iter().for_each(|(k, v)| println!("{k} = {}", short(v)));
    let active = charter::load(&p.r("state/charter.active.toml"), &p.ctx()).ok();
    let d = charter::diff(active.as_ref().map(|a| charter::effective(&a.ch)).as_ref(), &charter::effective(&l.ch));
    println!("charter_sha256 = {}\n{} change(s) against the active charter:", l.digest, d.len());
    for (k, old, new) in &d {
        println!("  {k}: {} → {}", short(old.as_deref().unwrap_or("(unset)")), short(new.as_deref().unwrap_or("(unset)")));
    }
    if !apply {
        return 0;
    }
    if path != own {
        return fail(2, "--apply applies ROOT_HOME/charter.toml only (the Root re-reads its own file)");
    }
    if d.is_empty() {
        println!("nothing to apply");
        return 0;
    }
    if !yes {
        if !sys::isatty(0) {
            return fail(2, "not a TTY: pass --yes to apply");
        }
        eprint!("apply? [y/N] ");
        let mut ans = String::new();
        if io::stdin().read_line(&mut ans).is_err() || !matches!(ans.trim(), "y" | "Y" | "yes") {
            return fail(1, "not applied");
        }
    }
    match apply_own_charter(p) {
        Ok(v) => out(&v, 0),
        Err((code, m)) => fail(code, &m),
    }
}

/// `charter.apply` of ROOT_HOME/charter.toml: through the running Root, else in this process under the Root's own
/// lock with the same code (also `providers add`, UX-KEYMODEL).
pub(crate) fn apply_own_charter(p: &Paths) -> Result<Value, (u8, String)> {
    match link::request(p, "charter.apply", json!({}), T) {
        Err(Fail::Unreachable(_)) => match take_lock(p) {
            Ok(Some(_lock)) => Root::boot(p.clone()).map_err(|e| e.to_string()).and_then(|r| r.apply_charter().map_err(|(_, m)| m)).map_err(|m| (2, m)),
            _ => Err((1, "owner.sock is unreachable but a Root holds run/root.lock".into())),
        },
        Err(Fail::Refused(_, m)) => Err((2, m)),
        Err(Fail::Protocol(m)) => Err((76, format!("protocol error: {m}"))),
        Ok(v) => Ok(v),
    }
}

#[cfg(test)]
mod tests {
    use super::Assembler;

    fn run(lines: &[&str]) -> Vec<String> {
        let mut a = Assembler::default();
        let mut out: Vec<String> = lines.iter().flat_map(|l| a.push(l)).collect();
        out.extend(a.finish());
        out
    }

    #[test]
    fn plain_lines_are_one_message_each_and_blank_lines_are_not_sent() {
        assert_eq!(run(&["hello", "", "   ", "world"]), ["hello", "world"]);
        assert_eq!(run(&["/panic"]), ["/panic"]);
    }

    #[test]
    fn a_paste_across_three_lines_is_one_message() {
        assert_eq!(run(&["\x1b[200~first", "second", "third\x1b[201~", "after"]), ["first\nsecond\nthird", "after"]);
        // the closing marker alone on the next line (the paste ended with a newline)
        assert_eq!(run(&["\x1b[200~a", "b", "\x1b[201~"]), ["a\nb"]);
        // a backslash inside a paste is literal
        assert_eq!(run(&["\x1b[200~x \\", "y\x1b[201~"]), ["x \\\ny"]);
    }

    #[test]
    fn a_paste_may_start_and_end_mid_line() {
        assert_eq!(run(&["look: \x1b[200~one", "two\x1b[201~ thanks"]), ["look: one\ntwo thanks"]);
        assert_eq!(run(&["a\x1b[200~b\x1b[201~c\x1b[200~d\x1b[201~e"]), ["abcde"]);
        assert_eq!(run(&["\x1b[200~\x1b[201~"]), Vec::<String>::new(), "an empty paste sends nothing");
    }

    #[test]
    fn a_trailing_backslash_continues_the_message() {
        assert_eq!(run(&["one \\", "two\\", "three", "four"]), ["one \ntwo\nthree", "four"]);
        assert_eq!(run(&["literal \\\\", "next"]), ["literal \\\\", "next"]);
        assert_eq!(run(&["pasted \x1b[200~p\\\x1b[201~", "next"]), ["pasted p\\", "next"], "the `\\` came from the paste");
        assert_eq!(run(&["dangling \\"]), ["dangling "], "EOF ends a continuation");
    }

    #[test]
    fn eof_inside_a_paste_sends_it_as_one_message() {
        assert_eq!(run(&["\x1b[200~a", "b"]), ["a\nb"]);
        assert_eq!(run(&["\x1b[200~"]), Vec::<String>::new());
    }

    #[test]
    fn crlf_is_tolerated() {
        assert_eq!(run(&["hello\r", "\x1b[200~a\r", "b\r\nc\rd\x1b[201~\r", "x \\\r", "y\r"]), ["hello", "a\nb\nc\nd", "x \ny"]);
    }
}
