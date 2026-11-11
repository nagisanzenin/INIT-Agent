//! TUI-FIX (v0.5.1): the defects the two v0.5.0 user sessions found (docs/user-sessions/), each
//! driven through the real `App` on one end of a socket pair: the frames it sends are read back from
//! the other end, and nothing reaches a Root (the Root home does not exist).

use crate::app::{App, Opts, PANIC_ASK, PANIC_HINT, panic_ask_text};
use crate::app::pick::DISMISSED_HINT;
use crate::conn::Ev;
use crate::model::Kind;
use crate::render::live::{self, Ui};
use crate::setup::Op;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::num::NonZeroU16;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// An App attached to one end of a socket pair, before `replay_end`.
fn attached() -> (App, BufReader<UnixStream>, mpsc::Receiver<Ev>) {
    let (a, r, rx, _prx) = attached_poll();
    (a, r, rx)
}

/// `attached`, with the poller's end: the requests the App asks of the Root.
fn attached_poll() -> (App, BufReader<UnixStream>, mpsc::Receiver<Ev>, mpsc::Receiver<crate::conn::PollCmd>) {
    let (tx, rx) = mpsc::channel();
    let (ptx, prx) = mpsc::channel();
    let o = Opts { root_home: PathBuf::from("/nonexistent/i5-tui-fix"), replay: true, verbose: false, latency: false, no_color: false,
        cwd: None, full: false, workspace: false };
    let mut a = App::new(o, tx, ptx, 100, 30);
    let (w, r) = UnixStream::pair().unwrap();
    r.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    a.handle(Ev::Attached { cn: 0, writer: w, epoch: None, started_at: None });
    // the first providers.list said "ready": no first-run setup
    a.handle(Ev::Setup { op: Op::List, result: Ok(json!({"ready": true, "selected": {"provider": "deepseek", "model": "deepseek-flash"},
        "providers": [{"id": "deepseek", "key": "present", "tested": "live"}],
        "models": [{"provider": "deepseek", "model": "deepseek-flash", "selected": true, "tested": "live", "key": "present", "input_usd": "0.30", "output_usd": "1.20"}],
        "catalog": []})) });
    assert!(!a.setup.busy());
    (a, BufReader::new(r), rx, prx)
}

/// Attached, the replay over, the greeting seen: the attach connection is live.
fn live() -> (App, BufReader<UnixStream>, mpsc::Receiver<Ev>) {
    let (mut a, r, rx) = attached();
    frame(&mut a, json!({"t": "replay_end"}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "text": "[root] attached: slot running, level L0, 0 queued.", "ts": "x"}));
    assert!(a.feed.is_live());
    (a, r, rx)
}

fn frame(a: &mut App, v: Value) {
    a.handle(Ev::Frame { cn: 0, raw: v.to_string(), v, at: Instant::now() });
}
fn key(a: &mut App, c: KeyCode) {
    a.handle(Ev::Key(KeyEvent::new(c, KeyModifiers::NONE), Instant::now()));
}
fn typed(a: &mut App, s: &str) {
    for c in s.chars() {
        key(a, KeyCode::Char(c));
    }
}
fn enter(a: &mut App, s: &str) {
    typed(a, s);
    key(a, KeyCode::Enter);
}
/// The frames the App wrote on the attach connection since the last call.
fn sent(r: &mut BufReader<UnixStream>) -> Vec<Value> {
    let mut v = Vec::new();
    let mut l = String::new();
    while r.read_line(&mut l).is_ok_and(|n| n > 0) {
        v.push(serde_json::from_str(&l).unwrap());
        l.clear();
    }
    v
}
fn blocks(a: &App) -> Vec<String> {
    a.t.blocks.iter().map(|b| match &b.kind {
        Kind::Owner { text, .. } => format!("› {text}"),
        Kind::Info(t) => format!("· {t}"),
        Kind::Notice { text, .. } => format!("! {text}"),
        k => format!("{k:?}").chars().take(40).collect(),
    }).collect()
}
fn screen(a: &App) -> String {
    let now = Instant::now();
    let ui = Ui { t: &a.t, tray: &a.tray, ed: &a.ed, info: &a.info, verbose: false, overlay: false, hint: None, now, now_ms: 0, no_color: false, spin: 0 };
    live::region(&ui, 100, 30).rows.iter().map(|l| l.text()).collect::<Vec<_>>().join("\n")
}
/// What a terminal shows after the App's bytes (vt100, 100×30).
fn terminal(bytes: &[u8]) -> String {
    let mut p = vt100::Parser::new(NonZeroU16::new(30).unwrap(), NonZeroU16::new(100).unwrap(), 0);
    p.process(bytes);
    p.screen().contents()
}

/// User session v0.5.0-new, blocker 3: `/` then Tab completed to `/panic`, which then ran with no
/// confirmation. Tab now lands on a safe command, and `/panic` says what it does and waits for the
/// word `panic`; Esc, or any other line, cancels and sends nothing.
#[test]
fn panic_asks_first_and_tab_never_lands_on_it() {
    let (mut a, mut r, _rx) = live();
    typed(&mut a, "/");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.ed.text(), "/usage", "Tab on a bare / is a safe command");
    a.ed.clear();
    // /panic: nothing is sent yet; the screen says what it does, how to confirm and how to cancel
    enter(&mut a, "/panic");
    assert!(sent(&mut r).is_empty(), "no panic frame before the confirmation");
    assert!(a.panic_ask);
    let b = blocks(&a);
    assert_eq!(b[b.len() - 2..], ["› /panic".to_string(), format!("! {PANIC_ASK}")]);
    // us-new2: plain names for the versions (no "good"), and the task an interrupted agent carries on after /resume
    for want in ["stops the agent and all model spend now", "autonomy level one step", "the last version INIT checked in full",
                 "the agent may carry on the task the panic interrupted, without waiting for you", "Type panic and press Enter", "Esc or any other line cancels"] {
        assert!(PANIC_ASK.contains(want), "{want}");
    }
    let mut out = Vec::new();
    a.render(&mut out).unwrap();
    assert!(terminal(&out).contains(PANIC_HINT), "the hint line asks: {}", terminal(&out));
    // Esc cancels
    key(&mut a, KeyCode::Esc);
    assert!(!a.panic_ask && sent(&mut r).is_empty());
    assert_eq!(blocks(&a).last().unwrap(), "· /panic cancelled: nothing was stopped");
    // any other line cancels, is not sent, and comes back to the box
    enter(&mut a, "/panic");
    enter(&mut a, "hello");
    assert!(!a.panic_ask && sent(&mut r).is_empty(), "neither a panic nor the line");
    assert_eq!(a.ed.text(), "hello");
    a.ed.clear();
    // Enter twice is not a confirmation: an empty box sends nothing and keeps asking
    enter(&mut a, "/panic");
    key(&mut a, KeyCode::Enter);
    assert!(a.panic_ask && sent(&mut r).is_empty());
    // the word confirms: exactly one panic frame, never a line
    enter(&mut a, "panic");
    assert_eq!(sent(&mut r), vec![json!({"t": "panic"})]);
    assert!(!a.panic_ask);
}

/// Pre-release review of v0.5.1 (HIGH): an agent `ask` that arrived while `/panic` waited for its word
/// cancelled the confirmation and took the keys, so the owner typing `panic` ended up in the agent's
/// picker and nothing stopped. The agent can ask at any time; its question now waits until the
/// confirmation is over, sent or cancelled, then shows. Setup's answers (a picker, the hidden key
/// field) and a reconnect do not take the box from it either.
#[test]
fn nothing_preempts_a_pending_panic_confirmation() {
    let (mut a, mut r, _rx) = live();
    enter(&mut a, "/panic");
    typed(&mut a, "pan");
    frame(&mut a, ask()); // the agent asks while the owner types the word
    assert!(a.panic_ask, "the confirmation still waits");
    assert!(a.ed.picker.is_none(), "the question waits for it");
    assert_eq!(a.ed.text(), "pan");
    let mut out = Vec::new();
    a.render(&mut out).unwrap();
    assert!(terminal(&out).contains(PANIC_HINT), "{}", terminal(&out));
    typed(&mut a, "ic");
    key(&mut a, KeyCode::Enter);
    assert_eq!(sent(&mut r), vec![json!({"t": "panic"})], "the stop goes out");
    assert!(!a.panic_ask);
    assert_eq!(a.ed.picker.as_ref().map(|p| p.key.as_str()), Some("Run it?"), "then the question shows");
    key(&mut a, KeyCode::Esc);
    // a setup answer that arrives meanwhile (`/model`'s list) waits too; then its picker, then the question
    enter(&mut a, "/model");
    assert!(a.setup.busy());
    enter(&mut a, "/panic");
    frame(&mut a, ask());
    a.handle(Ev::Setup { op: Op::List, result: Ok(json!({"ready": true, "selected": {"provider": "deepseek", "model": "deepseek-flash"},
        "providers": [{"id": "deepseek", "key": "present", "tested": "live"}],
        "models": [{"provider": "deepseek", "model": "deepseek-flash", "selected": true, "tested": "live", "key": "present", "input_usd": "0.30", "output_usd": "1.20"},
                   {"provider": "deepseek", "model": "deepseek-v4-pro", "selected": false, "tested": "live", "key": "present", "input_usd": "1.32", "output_usd": "3.96"}],
        "catalog": []})) });
    assert!(a.panic_ask && a.ed.picker.is_none() && a.secret.is_none());
    enter(&mut a, "panic");
    assert_eq!(sent(&mut r), vec![json!({"t": "panic"})]);
    assert_eq!(a.ed.picker.as_ref().map(|p| p.key.as_str()), Some("model"), "setup's picker first");
    key(&mut a, KeyCode::Esc);
    assert_eq!(a.ed.picker.as_ref().map(|p| p.key.as_str()), Some("Run it?"), "then the agent's question");
    key(&mut a, KeyCode::Esc);
    // cancelled: the question shows then; a reconnect meanwhile does not open it
    enter(&mut a, "/panic");
    frame(&mut a, ask());
    let (w, r2) = UnixStream::pair().unwrap();
    r2.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let cn = a.cn;
    a.handle(Ev::Attached { cn, writer: w, epoch: None, started_at: None });
    assert!(a.panic_ask && a.ed.picker.is_none(), "a reconnect does not pre-empt it");
    key(&mut a, KeyCode::Esc);
    assert!(!a.panic_ask);
    assert_eq!(a.ed.picker.as_ref().map(|p| p.key.as_str()), Some("Run it?"));
    let mut r2 = BufReader::new(r2);
    assert!(sent(&mut r2).is_empty() && sent(&mut r).is_empty(), "nothing was stopped or sent");
}

/// Pre-release review of v0.5.1 (MEDIUM): only `panic` confirmed. `/panic` again, or Up+Enter from
/// the history, cancelled and put `/panic` back in the box, where Enter asked again, without end.
/// `panic` and `/panic`, trimmed and in any case, confirm; any other line still cancels.
#[test]
fn panic_again_confirms_the_panic() {
    let (mut a, mut r, _rx) = live();
    enter(&mut a, "/panic");
    key(&mut a, KeyCode::Up); // the history recalls the /panic just typed
    assert_eq!(a.ed.text(), "/panic");
    key(&mut a, KeyCode::Enter);
    assert_eq!(sent(&mut r), vec![json!({"t": "panic"})]);
    assert!(!a.panic_ask && a.ed.is_empty());
    for word in ["/panic", " /PANIC ", "PANIC", "  Panic "] {
        enter(&mut a, "/panic");
        enter(&mut a, word);
        assert_eq!(sent(&mut r), vec![json!({"t": "panic"})], "{word:?}");
        assert!(!a.panic_ask && a.ed.is_empty(), "{word:?}");
    }
    for other in ["panic now", "/panic!", "pan"] {
        enter(&mut a, "/panic");
        enter(&mut a, other);
        assert!(sent(&mut r).is_empty() && !a.panic_ask, "{other:?}");
        assert_eq!(a.ed.text(), other);
        a.ed.clear();
    }
    assert!(crate::app::panic_confirms("panic\n") && !crate::app::panic_confirms("/panic panic"));
}

fn ask() -> Value {
    json!({"t": "display", "kind": "info", "src": "kernel", "boot_seq": 1, "text": "The agent asks: Run it?",
        "ask": {"question": "Write hello.py and run it?", "header": "Run it?", "multi": false,
            "options": [{"label": "Write it and run it", "recommended": true}, {"label": "Just write it"}]}})
}

/// User session v0.5.0-new: after a relaunch the replay re-opened the already-answered "agent asks ·
/// Run it?" picker, and "waiting on you" stayed after Esc. A question answered in the replay stays
/// answered; one still unanswered still opens; Esc ends the waiting state and says what it did.
#[test]
fn an_answered_question_stays_answered_after_a_relaunch() {
    // the relaunch: the attach replay holds the question, its answer (the kernel's echo) and the work after it
    let (mut a, _r, _rx) = attached();
    frame(&mut a, ask());
    frame(&mut a, json!({"t": "display", "kind": "turn_end", "src": "kernel", "boot_seq": 1, "text": "tokens: in 900 (cached 800), out 20"}));
    frame(&mut a, json!({"t": "echo", "src": "kernel", "text": "Write it and run it", "seq": 3}));
    frame(&mut a, json!({"t": "display", "kind": "text", "src": "kernel", "boot_seq": 1, "text": "Done: hello.py is written."}));
    frame(&mut a, json!({"t": "replay_end"}));
    assert!(a.ed.picker.is_none(), "the answered question does not come back");
    assert!(a.ed.waiting.is_none());
    assert!(!screen(&a).contains("waiting on you"), "{}", screen(&a));
    let b = blocks(&a);
    let q = b.iter().position(|x| x == "· agent asked · Run it?: Write hello.py and run it? · answered").unwrap_or_else(|| panic!("{b:#?}"));
    assert_eq!(b[q + 1], "› Write it and run it");
    // a question with no answer in the replay is still waiting, so it opens
    let (mut a, _r, _rx) = attached();
    frame(&mut a, ask());
    frame(&mut a, json!({"t": "replay_end"}));
    assert!(a.ed.picker.is_some() && screen(&a).contains("waiting on you"));
    // Esc dismisses it, and the waiting state with it; the hint says once what that means
    key(&mut a, KeyCode::Esc);
    assert!(a.ed.picker.is_none() && a.ed.waiting.is_none());
    assert!(!screen(&a).contains("waiting on you"), "{}", screen(&a));
    assert_eq!(a.hint.as_ref().map(|h| h.0.as_str()), Some(DISMISSED_HINT));
    assert!(blocks(&a).last().unwrap().ends_with("· dismissed"));
}

/// User session v0.5.0-new: "Ctrl-D quit silently and left half an input box drawn in my terminal". On
/// the way out the live region is erased and one line says what keeps running and how to come back.
#[test]
fn quitting_leaves_no_input_box_and_says_what_keeps_running() {
    let (mut a, mut r, _rx) = live();
    a.info.on_egress(json!({"money": {"enforced": false, "policy": "observe", "total_spent_musd": 45_850, "day_spent_musd": 45_850}}));
    a.info.on_status(json!({"slot": "running", "mode": "normal", "level": 0, "kernel": {"ready": true}}), Instant::now());
    frame(&mut a, json!({"t": "display", "kind": "text", "src": "kernel", "boot_seq": 1, "text": "Hello from the agent.\n"}));
    typed(&mut a, "half a thought");
    let mut out = Vec::new();
    a.render(&mut out).unwrap();
    let before = terminal(&out);
    assert!(before.contains('┌') && before.contains("half a thought"), "{before}");
    a.ed.clear();
    a.handle(Ev::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), Instant::now()));
    assert_eq!(a.exit, Some(0));
    assert_eq!(sent(&mut r), vec![json!({"t": "detach"})], "quitting only detaches");
    a.leave(&mut out).unwrap();
    let after = terminal(&out);
    for gone in ['┌', '└', '│'] {
        assert!(!after.contains(gone), "no part of the input box is left: {after}");
    }
    assert!(!after.contains("live total est") && !after.contains("Enter send"), "no status bar or hint line left: {after}");
    assert!(after.contains("Hello from the agent."), "the conversation stays: {after}");
    assert!(after.contains("init-agent closed. The agent keeps running under the Root"), "{after}");
    // the wrap point moves with the test binary's path (the command names it), so match across line breaks
    let flat = after.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("to come back") && flat.contains("$0.046 in all"), "{after}");
}

/// User session v0.5.0-returning: the Root-unreachable line said to run `init-root start`, which is not
/// on the owner's PATH ("zsh: command not found: init-root"). It names the binary where it is.
#[test]
fn the_start_hint_names_the_root_binary_by_its_path() {
    let h = crate::app::start_hint(std::path::Path::new("/Users/o/.init-root"), Some("/Users/o"));
    assert!(h.contains("`~/.init-root/bin/init-root start`"), "{h}");
    let h = crate::app::start_hint(std::path::Path::new("/private/tmp/i5 us2/r"), Some("/Users/o"));
    assert!(h.contains("`INIT_ROOT_HOME='/private/tmp/i5 us2/r' '/private/tmp/i5 us2/r/bin/init-root' start`"), "{h}");
    assert!(!h.contains("`init-root start`"));
}

/// TUI-FIX2 (v0.5.1 review): the start hint said "its launchd job" on Linux too, where the Root's
/// service is a systemd user unit (init-root's install.rs `service_path`).
#[test]
fn the_start_hint_names_this_platforms_service() {
    use crate::app::start_hint_on;
    let rh = std::path::Path::new("/home/o/.init-root");
    let linux = start_hint_on(rh, Some("/home/o"), "linux");
    assert!(linux.contains("through its systemd user unit init-root.service, if one is installed") && !linux.contains("launchd"), "{linux}");
    let mac = start_hint_on(rh, Some("/home/o"), "macos");
    assert!(mac.contains("through its launchd job, if one is installed") && !mac.contains("systemd"), "{mac}");
    assert_eq!(crate::app::start_hint(rh, Some("/home/o")), start_hint_on(rh, Some("/home/o"), std::env::consts::OS));
}

/// v0.5.1: the App's key-setup texts name this App's own ROOT_HOME (here not the default one, so with
/// `INIT_ROOT_HOME=` in front), never a bare `init-root`.
#[test]
fn the_apps_setup_names_its_own_root_home() {
    let (mut a, _r, _rx) = attached();
    a.setup.on_line("/model");
    let o = a.setup.on_answer(Op::List, Err(crate::conn::ReqErr::Refused("root.unknown_cmd".into(), "x".into(), Value::Null)));
    let t = format!("{o:?}");
    let exe = "INIT_ROOT_HOME=/nonexistent/i5-tui-fix /nonexistent/i5-tui-fix/bin/init-root";
    assert!(t.contains(&format!("`{exe} providers add`")) && t.contains(&format!("`{exe} keys set`")), "{t}");
}

/// v0.5.1: the TUI prints `init-root` in the Root's own form: these are the cases of the Root's
/// util.rs `root_cmd_runs_as_printed`, so the two cannot drift apart unnoticed.
#[test]
fn root_cmd_is_the_roots_form() {
    use crate::app::root_cmd;
    use std::path::Path;
    let h = Some("/Users/o");
    assert_eq!(root_cmd(Path::new("/Users/o/.init-root"), h, "resume"), "~/.init-root/bin/init-root resume");
    assert_eq!(root_cmd(Path::new("/Users/o/.init-root"), h, ""), "~/.init-root/bin/init-root");
    assert_eq!(root_cmd(Path::new("/private/tmp/i5/r"), h, "start --foreground"),
        "INIT_ROOT_HOME=/private/tmp/i5/r /private/tmp/i5/r/bin/init-root start --foreground");
    assert_eq!(root_cmd(Path::new("/Users/o/.init-root"), None, "stop"),
        "INIT_ROOT_HOME=/Users/o/.init-root /Users/o/.init-root/bin/init-root stop", "no HOME: the absolute form");
    assert_eq!(root_cmd(Path::new("/Users/o/My Root"), h, "status"), "INIT_ROOT_HOME='/Users/o/My Root' '/Users/o/My Root/bin/init-root' status");
    assert_eq!(root_cmd(Path::new("/Users/o/it's"), h, ""), "INIT_ROOT_HOME='/Users/o/it'\\''s' '/Users/o/it'\\''s/bin/init-root'");
}

// ---------------------------------------------------------------------------------------------
// v0.5.2 (R-TUI): docs/user-sessions/v0.5.1-new.md and v0.5.1-returning.md
// ---------------------------------------------------------------------------------------------

fn bar_text(a: &App) -> String {
    crate::render::status::bar(&a.info, 240, Instant::now(), 0, 0, false).text()
}
fn status(slot: &str, inst: &str, current: &str, audited: &str) -> Value {
    json!({"slot": slot, "mode": "normal", "level": 0, "cap": 0, "queued": 0, "kernel": {"instance": inst, "ready": slot == "running", "boot_seq": 1},
        "tuples": {"current": current, "lkg": "t06f78dd675f4", "audited": audited}, "panic": if slot == "panicked" { json!({"at": "2026-10-28T11:20:00Z", "channel": "owner_socket"}) } else { Value::Null }})
}

/// v0.5.1-new, item 3: `/undo list` went to the model as a chat message and was billed. An unknown
/// `/command` is refused locally and stays in the box; `/help` lists the commands; `//` sends a line
/// beginning with `/` as a message; R-UNDO's `/undo list` and `/undo <id>` go to the Root as lines.
#[test]
fn unknown_commands_are_refused_locally() {
    let (mut a, mut r, _rx) = live();
    enter(&mut a, "/undo-list");
    assert!(sent(&mut r).is_empty(), "nothing reaches the model");
    assert_eq!(a.ed.text(), "/undo-list", "the line stays in the box");
    assert_eq!(blocks(&a).last().unwrap(), "· /undo-list: did you mean /undo list? — /help lists the commands; start the line with // to send \
        it as a message (nothing was sent)");
    a.ed.clear();
    enter(&mut a, "/help");
    assert!(sent(&mut r).is_empty());
    assert!(matches!(&a.t.blocks.back().unwrap().kind, Kind::Table { rows, .. } if rows.iter().any(|(c, _)| c == "/undo list")));
    enter(&mut a, "//undo list is what I typed");
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": "//undo list is what I typed"})]);
    for l in ["/undo list", "/undo 20261028T111910.728Z-project", "/undo 20261028T111910.728Z-project confirm", "/new", "/usr/bin/env is missing"] {
        enter(&mut a, l);
        assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": l})], "{l}");
    }
    // completion offers R-UNDO's lines
    typed(&mut a, "/undo");
    let c: Vec<&str> = a.ed.completions().iter().map(|c| c.0).collect();
    assert!(c.contains(&"/undo list") && c.contains(&"/undo "), "{c:?}");
}

/// v0.5.1-new, item 2: after `/panic` then `/resume` the status bar still said "body 9aa7d39624ce"
/// while `/status` said "sha 4c332dd485ce"; the resume printed `✕`; and `/panic` never said that the
/// kept change would stop running.
#[test]
fn panic_and_resume_tell_the_truth() {
    let (mut a, mut r, _rx) = live();
    a.handle(Ev::Status(status("running", "k1", "t06f78dd675f4", "tb75a7fb288b4")));
    frame(&mut a, json!({"t": "state", "busy": false, "mode": "normal", "sha12": "9aa7d39624ce", "src": "kernel"}));
    assert!(bar_text(&a).contains("body 9aa7d39624ce"), "{}", bar_text(&a));
    // /panic says what /resume will drop
    enter(&mut a, "/panic");
    let ask = blocks(&a).last().unwrap().clone();
    assert!(ask.contains("What you lose: this agent runs your last kept change t06f78dd675f4, newer than the last version INIT checked in full \
        tb75a7fb288b4, so after /resume the self-changes kept since tb75a7fb288b4 stop running (they stay in the lineage, and /rollback lkg after \
        /resume brings your last kept change back"), "{ask}");
    assert!(ask.ends_with("Type panic and press Enter to stop everything now; Esc or any other line cancels."), "{ask}");
    enter(&mut a, "panic");
    assert_eq!(sent(&mut r), vec![json!({"t": "panic"})]);
    frame(&mut a, json!({"t": "notice", "level": "alert", "code": "panic", "src": "root", "text": "PANIC at 2026-10-28T11:20:00Z via owner_socket: killed 2 processes in 2 instances; egress closed; level 0→0", "ts": "x"}));
    a.handle(Ev::Status(status("panicked", "k1", "t06f78dd675f4", "tb75a7fb288b4")));
    assert!(!bar_text(&a).contains("9aa7d39624ce"), "no body runs while panicked: {}", bar_text(&a));
    // the resume: a success, never ✕
    frame(&mut a, json!({"t": "notice", "level": "alert", "code": "resume", "src": "root", "text": "[root] resumed after panic at level L0; the zone restarts on the audited-good tuple", "ts": "x"}));
    // v0.5.4 (round 8): a plain [tui] line follows the Root's resume line
    let notice = a.t.blocks.iter().rev().find(|b| !matches!(b.kind, Kind::Info(_))).unwrap();
    let rows: Vec<String> = live::block_rows(&notice.kind, 100, Instant::now(), &live::RowOpts { verbose: false, expanded: false, spin: 0, first: false })
        .iter().map(|l| l.text()).collect();
    assert!(rows[0].starts_with("✓ [root] resumed after panic") && !rows.iter().any(|l| l.contains('✕')), "{rows:#?}");
    a.handle(Ev::Status(status("running", "k2", "tb75a7fb288b4", "tb75a7fb288b4")));
    assert!(!bar_text(&a).contains("9aa7d39624ce"), "the dropped body is not shown: {}", bar_text(&a));
    // the kernel's /status line names the body that runs: the bar follows it
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "x",
        "text": "slot running · mode normal · busy false · sha 4c332dd485ce · lkg 9aa7d39624ce · level L0 · queued 0"}));
    assert!(bar_text(&a).contains("body 4c332dd485ce"), "{}", bar_text(&a));
    // and a fresh state frame from the new kernel too
    frame(&mut a, json!({"t": "state", "busy": false, "mode": "normal", "sha12": "4c332dd485ce", "src": "kernel"}));
    assert!(bar_text(&a).contains("body 4c332dd485ce"), "{}", bar_text(&a));
}

/// v0.5.4 (user session v0.5.4 A): after /panic ("killed 3 processes in 3 instances") and /resume the self-change
/// panel kept counting at 32:44, 33:20, 34:47. The panic killed the kernel that ran the checks; the panel says so.
#[test]
fn a_panic_stops_the_self_change_in_flight() {
    let (mut a, _r, _rx) = live();
    let sha = "9aa7d39624ce0011";
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-30T08:00:00Z", "text": "[kernel] gate started",
        "data": {"kind": "gate_start", "gate_id": "j-1", "sha": sha, "scope": "t2", "steps": ["G0", "G1", "G2", "G3", "handoff", "G4"]}}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-30T08:00:05Z", "text": "[kernel] building the dependencies",
        "data": {"kind": "gate_deps", "gate_id": "j-1", "sha": sha}}));
    assert!(a.t.gates.in_flight());
    frame(&mut a, json!({"t": "notice", "level": "alert", "src": "root", "code": "panic", "ts": "2026-10-30T08:32:44Z",
        "text": "PANIC at 2026-10-30T08:32:44Z via owner_socket: killed 3 processes in 3 instances; egress closed; level 0→0"}));
    assert!(!a.t.gates.in_flight(), "nothing counts on after the panic");
    let gate = a.t.blocks.iter().rev().find_map(|b| if let Kind::Gate(r) = &b.kind { Some(r.clone()) } else { None }).expect("the change's line");
    let line = crate::render::gates::committed_rows(&gate, 200, false)[0].text();
    assert!(line.starts_with("■ stopped by /panic 9aa7d39624ce") && line.contains("32 min 44 s"), "{line}");
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "code": "resume", "ts": "2026-10-30T08:33:20Z",
        "text": "✓ [root] resumed after panic at level L0"}));
    assert!(!a.t.gates.in_flight());
    // a change still in flight at a resume (its panic not seen here) ran in the kernel the resume replaced
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-30T08:40:00Z", "text": "[kernel] gate started",
        "data": {"kind": "gate_start", "gate_id": "j-2", "sha": "1111111111112222", "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"]}}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "code": "resume", "ts": "2026-10-30T08:41:00Z",
        "text": "✓ [root] resumed after panic at level L0"}));
    assert!(!a.t.gates.in_flight());
    let gate = a.t.blocks.iter().rev().find_map(|b| if let Kind::Gate(r) = &b.kind { Some(r.clone()) } else { None }).unwrap();
    assert!(crate::render::gates::committed_rows(&gate, 200, false)[0].text().starts_with("■ stopped when the agent restarted 111111111111"));
}

/// v0.5.4 (round 8, user session v0.5.4 A): the Root's PANIC and resume lines are relayed word for word ("via
/// owner_socket", "held-only build", "audited-good tuple"); one plain line follows each. `/details` points to the earlier
/// activities. (Round 9: the bare-`confirm` rewrite after `/undo <id>` is removed: the Root's answer reaches every client
/// and replays, so it was not this TUI's own.)
#[test]
fn round_8_plain_lines_and_details_hint() {
    use crate::app::{DETAILS_EARLIER, PANIC_PLAIN, resume_plain, rollback_plain};
    let infos = |a: &App| a.t.blocks.iter().filter_map(|b| if let Kind::Info(t) = &b.kind { Some(t.clone()) } else { None }).collect::<Vec<_>>();
    let (mut a, _r, _rx) = live();
    frame(&mut a, json!({"t": "notice", "level": "alert", "src": "root", "code": "panic", "ts": "2026-10-30T08:32:13Z",
        "text": "PANIC at 2026-10-30T08:32:13Z via owner_socket: killed 3 processes in 3 instances; egress closed; level 0→0. To restart: type \
        /resume in init-agent, or run ~/.init-root/bin/init-root resume. (held-only build: a process that left its group is reported, not killed)"}));
    assert_eq!(infos(&a).last().map(String::as_str), Some(PANIC_PLAIN));
    // v0.6.0 (PANICHOLD): the plain line follows every Root PANIC line: a v0.6.0 Root's macOS note, and its Linux line,
    // which has no note (nothing that left a group survives there); it promises nothing it cannot keep, in plain words
    for text in ["PANIC at 2026-11-10 21:30:15 via owner_socket: killed 3 processes in 3 instances; egress closed; level 0→0. To \
        restart: type /resume in init-agent, or run ~/.init-root/bin/init-root resume. (a program outside the process groups INIT holds is reported, not killed)",
        "PANIC at 2026-11-10 21:30:15 via owner_socket: killed 2 processes in 2 instances; egress closed; level 0→0. To restart: type \
        /resume in init-agent, or run ~/.init-root/bin/init-root resume."] {
        let n = infos(&a).len();
        frame(&mut a, json!({"t": "notice", "level": "alert", "src": "root", "code": "panic", "ts": "2026-11-10T14:30:15Z", "text": text}));
        assert_eq!((infos(&a).len(), infos(&a).last().map(String::as_str)), (n + 1, Some(PANIC_PLAIN)), "{text}");
    }
    for jargon in ["owner_socket", "held-only", "zone", "tuple", "escapee", "egress", "instance", "every process", "its tools", "closed its network",
        "every program it started", "left its"] {
        assert!(!PANIC_PLAIN.contains(jargon), "{jargon:?} in {PANIC_PLAIN:?}");
    }
    assert!(PANIC_PLAIN.contains("sandbox"), "scoped to the sandbox (REV-J J2-S3): {PANIC_PLAIN}");
    #[cfg(target_os = "macos")]
    assert!(PANIC_PLAIN.contains("if INIT still finds one in the agent's sandbox 2 seconds later, it reports it and does not kill it")
        && PANIC_PLAIN.contains("the command to stop it"), "{PANIC_PLAIN}");
    // REV-J J2-N3: a latch found at the Root's start stopped nothing in this run: no plain line after it
    let n = infos(&a).len();
    frame(&mut a, json!({"t": "notice", "level": "alert", "src": "root", "code": "panic", "ts": "2026-11-11T08:00:00Z",
        "text": "PANIC (latched at 2026-11-11 07:59:00 +07:00, via owner_socket) found at Root start. To restart: type /resume in init-agent"}));
    assert_eq!(infos(&a).len(), n, "no plain line after the latch found at start");
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "code": "resume", "ts": "2026-10-30T08:32:48Z",
        "text": "[root] resumed after panic at level L0; the zone restarts on the audited-good tuple"}));
    assert_eq!(infos(&a).last().map(String::as_str), Some(resume_plain("", None).as_str()));
    // REV-L: a halted resume starts nothing: no plain line
    let n = infos(&a).len();
    frame(&mut a, json!({"t": "notice", "level": "alert", "src": "root", "code": "resume", "ts": "2026-10-30T08:33:00Z",
        "text": "[root] resumed after panic at level L0; no version verifies, so the zone stays halted (no_tuple)"}));
    assert_eq!(infos(&a).len(), n, "no plain line when nothing restarts");
    // us-new2: what runs after /resume, what stops and the one command back, only when true; the carried-on task; one name
    // per version, never "good"
    let st = |lkg: &str| json!({"tuples": {"current": "t0e2ade8741cb", "lkg": lkg, "audited": "t391898991a63"},
        "resume": {"tuple": "t391898991a63", "pointer": "audited"}});
    let line = |lkg: Option<&str>| format!("[root] resumed after panic at level L0; the zone restarts on the audited-good tuple t391898991a63 \
        (body 3bd0c11dcb7d){}", lkg.map(|l| format!(". The last-known-good tuple {l} (body 53d260b2ff66) no longer runs; /rollback lkg runs it again")).unwrap_or_default());
    assert_eq!(resume_plain(&line(Some("t0e2ade8741cb")), Some(&st("t0e2ade8741cb"))), "in plain words: the agent restarts on the last version INIT checked in full \
        t391898991a63; your last kept change t0e2ade8741cb stops running until you type /rollback lkg (your files are not touched); the agent \
        may carry on the task the panic interrupted, without waiting for you (Esc pauses it)");
    assert_eq!(resume_plain(&line(None), Some(&st("t391898991a63"))), "in plain words: the agent restarts on the last version INIT checked in full \
        t391898991a63, and nothing you kept stops running; the agent may carry on the task the panic interrupted, without waiting for you \
        (Esc pauses it)");
    let free = json!({"tuples": {"current": "tB", "lkg": "tB"}, "resume": {"tuple": "tA", "pointer": "settled"}});
    let fl = "[root] resumed after panic at level L0; the zone restarts on the settled tuple tA. The last-known-good tuple tB no longer runs; /rollback lkg runs it again";
    assert!(resume_plain(fl, Some(&free)).starts_with("in plain words: the agent restarts on the last settled version tA; your last kept change tB"));
    // REV-L L-S3: the ids are the Root line's; with no status, still the line's; a stale cached status that names another
    // target gives the wording without ids
    assert_eq!(resume_plain(&line(Some("t0e2ade8741cb")), None), resume_plain(&line(Some("t0e2ade8741cb")), Some(&st("t0e2ade8741cb"))));
    let stale = json!({"tuples": {"current": "t5555", "lkg": "t5555", "audited": "t4444"}, "resume": {"tuple": "t4444", "pointer": "audited"}});
    let s = resume_plain(&line(Some("t0e2ade8741cb")), Some(&stale));
    assert!(s == resume_plain("", None) && !s.contains("t4444") && !s.contains("t5555"), "{s}");
    for l in [resume_plain("", None), resume_plain(&line(Some("t0e2ade8741cb")), Some(&st("t0e2ade8741cb"))), crate::app::panic_ask_text(Some(&st("t0e2ade8741cb")))] {
        assert!(!l.contains("good"), "{l}");
    }
    // us-new2 (`/rollback lkg` "showed no result"): the Root's line, then what now runs, in plain words
    let n = infos(&a).len();
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "ts": "2026-11-10T18:06:06Z",
        "text": "[root] rolling the whole system back to the lkg tuple t0e2ade8741cb (body 53d260b2ff66)"}));
    assert_eq!((infos(&a).len(), infos(&a).last().map(String::as_str)), (n + 1,
        Some("in plain words: the agent restarts now on the newest kept version t0e2ade8741cb; /root status shows what runs once it is up")));
    assert_eq!(rollback_plain("[root] rolling the whole system back to the twin tuple t9\u{1b}[2J"), None, "an id that is not plain is not shown");
    // a kernel look-alike gets no plain line
    let n = infos(&a).len();
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "text": "PANIC at x (held-only build: …)"}));
    assert_eq!(infos(&a).len(), n);
    // /details: one activity, no hint; two, the hint
    let act = |a: &mut App, id: &str| {
        frame(a, json!({"t": "state", "busy": true, "src": "kernel"}));
        frame(a, json!({"t": "display", "kind": "tool_start", "call_id": id, "name": "bash", "text": "ls", "boot_seq": 1, "src": "kernel"}));
        frame(a, json!({"t": "display", "kind": "tool_end", "call_id": id, "name": "bash", "text": "exit 0, 1 line", "ok": true, "boot_seq": 1, "src": "kernel"}));
        frame(a, json!({"t": "display", "kind": "text", "text": "done", "boot_seq": 1, "src": "kernel"}));
        frame(a, json!({"t": "state", "busy": false, "src": "kernel"}));
    };
    act(&mut a, "c1");
    enter(&mut a, "/details");
    assert!(!infos(&a).iter().any(|t| t == DETAILS_EARLIER), "one activity: nothing earlier");
    act(&mut a, "c2");
    enter(&mut a, "/details");
    assert_eq!(infos(&a).last().map(String::as_str), Some(DETAILS_EARLIER));
    assert!(DETAILS_EARLIER.contains("Ctrl-O") && DETAILS_EARLIER.contains("j/k") && DETAILS_EARLIER.contains("Enter"));
}

/// v0.5.4 (round 6): `/root stop` (or `init-root stop`) stops the kernel with no notice about the change it was checking;
/// the Root's status then says the slot is `stopped`. A kernel crash loop is the Root's `kernel_crash_loop` alert. Either
/// ends the change in flight. A status that repeats a down slot never ends a change started after it.
#[test]
fn a_stopped_agent_stops_the_self_change_in_flight() {
    let status = |slot: &str| Ev::Status(json!({"slot": slot, "mode": "normal", "level": 0, "kernel": {"ready": slot == "running", "instance": "k-1"}}));
    let start = |a: &mut App, sha: &str, at: &str| {
        frame(a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": at, "text": "[kernel] gate started",
            "data": {"kind": "gate_start", "gate_id": "j-1", "sha": sha, "scope": "t2", "steps": ["G0", "G1", "G2", "G3", "handoff", "G4"]}}));
    };
    let last = |a: &App| {
        let r = a.t.blocks.iter().rev().find_map(|b| if let Kind::Gate(r) = &b.kind { Some(r.clone()) } else { None }).expect("a change's line");
        crate::render::gates::committed_rows(&r, 200, false)[0].text()
    };
    let (mut a, _r, _rx) = live();
    a.handle(status("running"));
    start(&mut a, "9aa7d39624ce0011", "2026-10-30T08:00:00Z");
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "ts": "2026-10-30T08:10:00Z",
        "text": "[root] stopping the agent (the Root keeps running); type /resume to start it again"}));
    a.handle(status("stopping"));
    assert!(a.t.gates.in_flight(), "still stopping: the kernel may yet answer");
    a.handle(status("stopped"));
    assert!(!a.t.gates.in_flight());
    assert!(last(&a).starts_with("■ stopped when the agent stopped 9aa7d39624ce"), "{}", last(&a));
    // a later answer that still says `stopped` does not end a change that started after it
    start(&mut a, "1111111111112222", "2026-10-30T08:20:00Z");
    a.handle(status("stopped"));
    assert!(a.t.gates.in_flight(), "no new transition");
    // the Root's crash-loop alert
    a.handle(status("running"));
    frame(&mut a, json!({"t": "notice", "level": "alert", "src": "root", "code": "kernel_crash_loop", "ts": "2026-10-30T08:30:00Z",
        "text": "[root] kernel crash loop: rolling back to the LKG tuple"}));
    assert!(!a.t.gates.in_flight());
    assert!(last(&a).starts_with("■ stopped when the agent restarted 111111111111"), "{}", last(&a));
}

/// v0.5.4 (the release review): every attach's replay was labelled "before this launch", so after a Root restart or a
/// dropped socket while this TUI was open, the requests and tools of this launch read "not counted: replayed from
/// before this launch" and "$? before this launch". Only the first attach's replay is from before this launch; a
/// reconnect's is this TUI's, with its cost and times still unknown here ("while disconnected").
#[test]
fn a_reconnects_replay_is_this_launchs() {
    let money = |m: i64| Ev::Egress(json!({"money": {"enforced": false, "policy": "observe", "total_spent_musd": m, "day_spent_musd": m}}));
    let (mut a, _r, _rx) = live();
    a.handle(money(48_518));
    // the socket drops and the TUI attaches again; the Root replays the turn that ran meanwhile
    a.feed.on_disconnect();
    a.feed.on_attach(None, None);
    frame(&mut a, json!({"t": "state", "busy": true, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "tool_start", "call_id": "c1", "name": "bash", "text": "ls", "boot_seq": 1, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "tool_end", "call_id": "c1", "name": "bash", "text": "exit 0, 1 line", "ok": true, "boot_seq": 1, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "turn_end", "text": "tokens: in 16000 (cached 11776), out 110", "boot_seq": 1, "src": "kernel"}));
    frame(&mut a, json!({"t": "state", "busy": false, "src": "kernel"}));
    frame(&mut a, json!({"t": "replay_end"}));
    a.handle(money(48_518));
    let b = bar_text(&a);
    assert!(b.contains("$? while disconnected") && !b.contains("before this launch") && b.contains("session cache"), "{b}");
    let (_, rows) = crate::render::status::usage_rows(&a.info);
    let row = |k: &str| rows.iter().find(|(r, _)| r == k).unwrap().1.clone();
    assert!(row("this TUI").starts_with("1 request since it attached: input 16000 (11776 cached), output 110") && !row("this TUI").contains("replayed"),
        "{}", row("this TUI"));
    assert!(row("last turn").contains("while this TUI was disconnected from the Root") && !row("last turn").contains("before"), "{}", row("last turn"));
    let Some(Kind::Activity(act)) = a.t.blocks.iter().rev().map(|b| &b.kind).find(|k| matches!(k, Kind::Activity(_))) else { panic!("an activity") };
    let opts = live::RowOpts { verbose: false, expanded: true, spin: 0, first: false };
    let text: Vec<String> = live::activity_rows(act, 100, Instant::now(), &opts).iter().map(|l| l.text()).collect();
    let text = text.join("\n");
    assert!(text.contains("while disconnected") && !text.contains("before this launch"), "{text}");
}

/// v0.5.1-new and -returning, item 4: after a relaunch the replayed turn read "$0.000" (and once
/// "$0.000 incl. checks"); a T1 turn read "incl. checks" though no check had spent yet.
#[test]
fn a_replayed_turn_is_never_free_and_checks_are_only_named_when_they_ran() {
    let money = |m: i64| Ev::Egress(json!({"money": {"enforced": false, "policy": "observe", "total_spent_musd": m, "day_spent_musd": m}}));
    let (mut a, _r, _rx) = attached();
    a.handle(money(48_518));
    // the replay: a kept self-change, then the owner's turn after it (1,342 µUSD at the time)
    let sha = "9aa7d39624ce0011";
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-28T10:43:24Z", "text": "[kernel] gate started",
        "data": {"kind": "gate_start", "gate_id": "j-1", "sha": sha, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"]}}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-28T11:16:21Z", "text": "[kernel] lkg", "data": {"kind": "lkg", "sha": sha}}));
    frame(&mut a, json!({"t": "echo", "text": "use your new tool", "seq": 9, "src": "kernel"}));
    frame(&mut a, json!({"t": "state", "busy": true, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "turn_end", "text": "tokens: in 16000 (cached 15000), out 110", "boot_seq": 1, "src": "kernel"}));
    frame(&mut a, json!({"t": "state", "busy": false, "src": "kernel"}));
    frame(&mut a, json!({"t": "replay_end"}));
    a.handle(money(48_518)); // the poll after the run's end: the ledger did not move while it replayed
    let b = bar_text(&a);
    // v0.5.4 (user session: `$? before this launch` read as "the cost is unknown"): the bar draws no turn segment
    // for a turn seen only in the replay; the Root's total stays, and /usage says what the turn was
    assert!(!b.contains("before this launch") && !b.contains("turn in") && !b.contains("$0.000 ") && !b.contains("incl. checks"), "{b}");
    assert!(b.contains("$0.049 live total est"), "{b}");
    let (_, rows) = crate::render::status::usage_rows(&a.info);
    let last = &rows.iter().find(|(k, _)| k == "last turn").unwrap().1;
    assert!(last.contains("$? before this launch") && last.contains("before this TUI attached"), "{last}");
    let sc = &rows.iter().find(|(k, _)| k == "self-changes").unwrap().1;
    assert!(sc.starts_with("a self-change ran before this TUI attached") && !sc.contains("$0.000"), "{sc}");
    // live: a turn during which a self-change only builds (G0) is not "incl. checks"…
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "text": "[root] attached: slot running, level L0, 0 queued.", "ts": "x"}));
    frame(&mut a, json!({"t": "state", "busy": true, "src": "kernel"}));
    let sha2 = "1111111111112222";
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-28T12:00:00Z", "text": "[kernel] gate started",
        "data": {"kind": "gate_start", "gate_id": "j-2", "sha": sha2, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"]}}));
    frame(&mut a, json!({"t": "display", "kind": "turn_end", "text": "tokens: in 1000 (cached 0), out 10", "boot_seq": 1, "src": "kernel"}));
    a.handle(money(53_874));
    frame(&mut a, json!({"t": "state", "busy": false, "src": "kernel"}));
    a.handle(money(53_874));
    let b = bar_text(&a);
    assert!(b.contains("· $0.005 ") && !b.contains("incl. checks") && !b.contains("before this launch"), "{b}");
    // …one during which its probes run (G2) is
    let gate = |stage: &str| json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-28T12:20:00Z", "text": "[kernel] gate",
        "data": {"kind": "gate", "gate_kind": "promote", "gate_id": "j-2", "sha": sha2, "stage": stage, "pass": true, "reason": null, "score": null, "spent_musd": 0, "wall_ms": 1000, "cache_permille": null}});
    frame(&mut a, gate("G0"));
    frame(&mut a, gate("G1"));
    frame(&mut a, json!({"t": "state", "busy": true, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "turn_end", "text": "tokens: in 1000 (cached 0), out 10", "boot_seq": 1, "src": "kernel"}));
    a.handle(money(60_000));
    assert!(bar_text(&a).contains("$0.006 incl. checks"), "{}", bar_text(&a));
}

// ---------------------------------------------------------------------------------------------
// v0.5.3 (lane B): build/status/REL-052.md §7.5, the v0.5.2 post-release review, findings 4 and 10
// ---------------------------------------------------------------------------------------------

/// Finding 10: the fixed command list refused `/tmp is full` (a one-segment path) and every command an
/// evolved body adds, while a built-in with a wrong argument (`/stop now`, `/panic now`) went to the
/// model. Now a path goes out at once; a built-in with an argument its fixed grammar refuses, or in
/// another case, or joined with `-`, is refused with the right form; any other `/word` is held once
/// ("did you mean …?") and the same line again sends it. A first Enter never sends what the owner
/// may not have meant.
#[test]
fn slash_lines_paths_typos_and_the_bodys_own_commands() {
    let (mut a, mut r, _rx) = live();
    // a path, one segment or more, goes out at once
    for l in ["/tmp is full", "/Users/x/file.go:12 panics"] {
        enter(&mut a, l);
        assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": l})], "{l}");
    }
    // a built-in with an argument its grammar refuses: never sent, the line stays, the right form named
    for (l, want) in [("/stop now", "/stop takes no argument"), ("/panic now", "/panic takes no argument"), ("/help me", "/help takes no argument"),
        ("/full of", "did you mean /full off?"), ("/root stauts", "did you mean /root status?"), ("/undo lst", "did you mean /undo list?"),
        ("/accept", "/accept takes"), ("/later", "/later takes"), ("/undo-list", "did you mean /undo list?"), ("/Help", "did you mean /help?")] {
        enter(&mut a, l);
        assert!(sent(&mut r).is_empty(), "{l}: nothing is sent");
        assert_eq!(a.ed.text(), l, "{l}: the line stays in the box");
        let b = blocks(&a).last().unwrap().clone();
        assert!(b.contains(want) && b.contains("start the line with // to send it as a message") && b.ends_with("(nothing was sent)"), "{l}: {b}");
        key(&mut a, KeyCode::Enter);
        assert!(sent(&mut r).is_empty(), "{l}: a second Enter does not send a refused line either");
        a.ed.clear();
    }
    // a `/word` the TUI does not know: held once, with the nearest built-in; the second Enter sends it
    enter(&mut a, "/hepl");
    assert!(sent(&mut r).is_empty(), "the first Enter sends nothing");
    assert_eq!(a.ed.text(), "/hepl", "the line stays in the box");
    let b = blocks(&a).last().unwrap().clone();
    assert!(b.contains("did you mean /help?") && b.contains("Enter again to send it to the model as text") && b.ends_with("(nothing was sent)"), "{b}");
    key(&mut a, KeyCode::Enter);
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": "/hepl"})], "the second Enter sends it as it is");
    // a command an evolved body added, next to a built-in or not: the same
    for (l, near) in [("/stats", Some("/status")), ("/labels e1", Some("/label")), ("/myskill run", None)] {
        enter(&mut a, l);
        assert!(sent(&mut r).is_empty(), "{l}");
        let b = blocks(&a).last().unwrap().clone();
        assert_eq!(b.contains("did you mean"), near.is_some(), "{l}: {b}");
        assert!(near.is_none_or(|n| b.contains(&format!("did you mean {n}?"))), "{l}: {b}");
        key(&mut a, KeyCode::Enter);
        assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": l})], "{l}");
    }
    // an edited line is asked again, and so is one after any other line
    enter(&mut a, "/stats");
    typed(&mut a, " now");
    key(&mut a, KeyCode::Enter);
    assert!(sent(&mut r).is_empty(), "an edited line is asked again");
    key(&mut a, KeyCode::Enter);
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": "/stats now"})]);
    enter(&mut a, "/stats");
    a.ed.clear();
    enter(&mut a, "hello");
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": "hello"})]);
    enter(&mut a, "/stats");
    assert!(sent(&mut r).is_empty(), "another line in between: asked again");
    // the body's own words and the Root's claim-all ones still go out at once, arguments and all
    a.ed.clear();
    for l in ["/new", "/compact the tests", "/branch e1 try again", "/goal stop", "/twin", "/undo list", "/root status", "/full on confirm", "//stop now"] {
        enter(&mut a, l);
        assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": l})], "{l}");
    }
}

/// Finding 4: `init-agent` as the owner types it in a new terminal. The launcher's path (`~/…` under
/// HOME, quoted when it needs it), INIT_ROOT_HOME= in front for a Root elsewhere; an INIT_AGENT_LAUNCHER
/// that is relative or unprintable falls back to the TUI's own directory, then to ~/.local/bin.
#[test]
fn agent_cmd_names_the_launcher_by_its_path() {
    use crate::app::agent_cmd;
    use std::path::Path;
    let (h, rh) = (Some("/Users/o"), Path::new("/Users/o/.init-root"));
    assert_eq!(agent_cmd(Some("/Users/o/.local/bin/init-agent"), None, h, rh), "~/.local/bin/init-agent");
    assert_eq!(agent_cmd(Some("/Users/o/my bin/init-agent"), None, h, rh), "~/'my bin/init-agent'");
    assert_eq!(agent_cmd(Some("/Users/o/.local/bin/init-agent"), None, Some("/Users/o/"), rh), "~/.local/bin/init-agent");
    assert_eq!(agent_cmd(Some("/Users/other/bin/init-agent"), None, h, rh), "/Users/other/bin/init-agent", "not under HOME");
    assert_eq!(agent_cmd(Some("/Users/oo/bin/init-agent"), None, h, rh), "/Users/oo/bin/init-agent", "a longer name is not under HOME");
    assert_eq!(agent_cmd(Some("/opt/it's/init-agent"), None, h, rh), "'/opt/it'\\''s/init-agent'");
    assert_eq!(agent_cmd(Some("/Users/o/.local/bin/init-agent"), None, h, Path::new("/Users/o/r h")),
        "INIT_ROOT_HOME='/Users/o/r h' ~/.local/bin/init-agent", "a Root elsewhere");
    assert_eq!(agent_cmd(Some("/Users/o/.local/bin/init-agent"), None, None, rh),
        "INIT_ROOT_HOME=/Users/o/.init-root /Users/o/.local/bin/init-agent", "no HOME: the long form");
    assert_eq!(agent_cmd(Some("/b/init-agent"), None, Some("/"), Path::new("/.init-root")), "/b/init-agent", "HOME / is no prefix");
    // a bad INIT_AGENT_LAUNCHER: the TUI's own directory, then the default
    let exe = Path::new("/Users/o/.local/bin/init-tui");
    for bad in ["init-agent", "", "./init-agent", "/x/\u{1b}[2Jinit-agent", "/x/a\nb"] {
        assert_eq!(agent_cmd(Some(bad), Some(exe), h, rh), "~/.local/bin/init-agent", "{bad:?}");
    }
    assert_eq!(agent_cmd(None, Some(Path::new("/opt/i5/init-tui")), h, rh), "/opt/i5/init-agent");
    assert_eq!(agent_cmd(Some("rel"), Some(Path::new("rel/init-tui")), h, rh), "~/.local/bin/init-agent");
    assert_eq!(agent_cmd(None, None, h, rh), "~/.local/bin/init-agent");
}

/// The coordinator's shared rule (v0.5.3): a TUI started without the launcher takes its own directory,
/// except ROOT_HOME/bin (no launcher there), then INIT_BIN_DIR's launcher, then ~/.local/bin's.
#[test]
fn agent_sources_without_the_launcher() {
    use crate::app::{agent_cmd, agent_sources};
    use std::path::{Path, PathBuf};
    let (h, rh) = (Some("/Users/o"), Path::new("/Users/o/.init-root"));
    let cmd = |l: Option<&str>, b: Option<&str>, e: Option<&str>| {
        let (l, e) = agent_sources(l.map(Into::into), b.map(Into::into), || e.map(PathBuf::from), rh);
        agent_cmd(l.as_deref(), e.as_deref(), h, rh)
    };
    assert_eq!(cmd(Some("/Users/o/apps/init-agent"), Some("/opt/b"), Some("/Users/o/.local/bin/init-tui")), "~/apps/init-agent");
    assert_eq!(cmd(None, Some("/opt/b"), Some("/Users/o/x/init-tui")), "~/x/init-agent", "beside init-tui");
    assert_eq!(cmd(None, Some("/opt/b/"), Some("/Users/o/.init-root/bin/init-tui")), "/opt/b/init-agent", "not ROOT_HOME/bin");
    assert_eq!(cmd(Some("rel/init-agent"), Some("bin"), Some("/Users/o/.init-root/bin/init-tui")), "~/.local/bin/init-agent");
    assert_eq!(cmd(None, None, None), "~/.local/bin/init-agent");
}

/// Finding 4: the quit line and the no-workspace notice name the launcher by its path, never a bare
/// `init-agent`; the App passes its own (`Info::agent`) to the access flow.
#[test]
fn quit_and_no_workspace_lines_name_the_launcher() {
    let (mut a, _r, _rx) = live();
    assert!(a.info.agent.contains("/init-agent"), "the path, never a bare init-agent: {}", a.info.agent);
    a.handle(Ev::Access { op: crate::access::Op::Workspace, result: Ok(json!({"access": {"access": "full", "full": true, "workspace": null,
        "mode": "full", "read_home": true, "allow_full": true, "restart_pending": false, "snapshot": null}})) });
    let notice = blocks(&a).into_iter().find(|b| b.contains("To let it edit a project")).unwrap_or_else(|| panic!("{:?}", blocks(&a)));
    assert!(notice.contains(&format!("cd into one and run {} again.", a.info.agent)), "{notice}");
    a.info.agent = crate::app::agent_cmd(Some("/Users/o/.local/bin/init-agent"), None, Some("/Users/o"), std::path::Path::new("/Users/o/.init-root"));
    let rows = live::goodbye(&a.info, 400, true);
    let text: String = rows.iter().map(|l| l.text()).collect::<Vec<_>>().join(" ");
    assert!(text.contains("run ~/.local/bin/init-agent to come back;") && !text.contains("run init-agent"), "{text}");
}

/// v0.5.3 (REL-052 §7.5 finding 3): `/panic`'s warning names what `/resume` drops by the Root's own pick of the resume
/// target (`status.resume`), not by audited-good. On the free path that is `settled`, then LKG: with LKG the running
/// tuple, nothing is dropped and the warning says nothing of a loss (v0.5.2 compared with audited-good and did).
#[test]
fn panic_names_what_the_resume_really_drops() {
    let ask = |resume: Value| {
        let mut st = status("running", "k1", "t06f78dd675f4", "tb75a7fb288b4");
        st["resume"] = resume;
        panic_ask_text(Some(&st))
    };
    let none = ask(json!({"pointer": "lkg", "tuple": "t06f78dd675f4"}));
    assert_eq!(none, PANIC_ASK, "the running tuple: nothing is lost");
    assert!(PANIC_ASK.contains("in free mode, the last settled one, else the newest kept version"), "where /resume goes on the free path: {PANIC_ASK}");
    let settled = ask(json!({"pointer": "settled", "tuple": "t5e77ed000001"}));
    assert!(settled.contains("What you lose: this agent runs your last kept change t06f78dd675f4, newer than the last settled version \
        t5e77ed000001, so after /resume the self-changes kept since t5e77ed000001 stop running"), "{settled}");
    assert!(!settled.contains("tb75a7fb288b4"), "{settled}");
    // a Root before v0.5.3 (no `resume` block): audited-good, as before
    let old = panic_ask_text(Some(&status("running", "k1", "t06f78dd675f4", "tb75a7fb288b4")));
    assert!(old.contains("newer than the last version INIT checked in full tb75a7fb288b4"), "{old}");
}

/// v0.5.4 (lane K, user session v0.5.4 A): a kernel that starts again (an ordinary crash, a `/root stop` and start, a
/// resume) marks the change's job `failed`, `kernel_restart`, and now says so: the owner event `gate_stopped` (init-kernel
/// serve.rs, `supervisor::restart_event`). The frames are the kernel's own, as the Root relays them (`src` stamped
/// `kernel`). Live, and in the replay of a TUI that attaches later, the change ends "when the agent restarted" and
/// nothing counts; a change a panic already ended gets no second line; one this TUI never saw is a plain notice.
#[test]
fn a_restarted_kernel_stops_the_self_change_live_and_in_a_replay() {
    let sha = "9aa7d39624ce0011";
    let start = |a: &mut App, sha: &str, id: &str, at: &str| {
        frame(a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": at, "text": format!("[kernel] gate started for {}: G0 G1 G2 G3 handoff G4 (t2)", &sha[..12]),
            "data": {"kind": "gate_start", "gate_id": id, "gate_kind": "promote", "sha": sha, "parent": "3f9c0a1b2c4d5e6f", "scope": "t2",
                "steps": ["G0", "G1", "G2", "G3", "handoff", "G4"]}}));
    };
    let deps = |a: &mut App, sha: &str, id: &str, at: &str| {
        frame(a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": at,
            "text": format!("[kernel] building the dependencies for {} (not cached yet): 15–21 min on a busy M2, once", &sha[..12]),
            "data": {"kind": "gate_deps", "gate_id": id, "sha": sha}}));
    };
    let stopped = |a: &mut App, sha: &str, id: &str, kind: &str, at: &str| {
        let what = if kind == "g4" { "G4 of" } else { "the checks of self-change" };
        frame(a, json!({"t": "notice", "level": "warn", "src": "kernel", "ts": at,
            "text": format!("[kernel] {what} {} ({id}) stopped when the kernel restarted; it will not continue", &sha[..12]),
            "data": {"kind": "gate_stopped", "gate_id": id, "gate_kind": kind, "reason": "kernel_restart", "sha": sha, "stage": "build"}}));
    };
    let gates = |a: &App| -> Vec<String> {
        a.t.blocks.iter().filter_map(|b| if let Kind::Gate(r) = &b.kind { Some(crate::render::gates::committed_rows(r, 200, false)[0].text()) } else { None }).collect()
    };
    let notices = |a: &App| -> Vec<String> {
        a.t.blocks.iter().filter_map(|b| if let Kind::Notice { text, .. } = &b.kind { Some(text.clone()) } else { None }).collect()
    };
    // live: the kernel crashed 20 min into the dependency build and started again
    let (mut a, _r, _rx) = live();
    start(&mut a, sha, "j-000001", "2026-10-30T08:00:00Z");
    deps(&mut a, sha, "j-000001", "2026-10-30T08:00:05Z");
    assert!(a.t.gates.in_flight());
    stopped(&mut a, sha, "j-000001", "promote", "2026-10-30T08:20:00Z");
    assert!(!a.t.gates.in_flight(), "nothing counts on after the restart");
    assert_eq!(gates(&a).len(), 1);
    let line = &gates(&a)[0];
    assert!(line.starts_with("■ stopped when the agent restarted 9aa7d39624ce") && line.contains("did not go live and will not continue")
        && line.contains("20 min"), "{line}");
    assert!(!notices(&a).iter().any(|t| t.contains("stopped when the kernel restarted")), "one line, not a notice too");
    // a G4 that the restart ended, after the change went live
    let sha2 = "1111222233334444";
    start(&mut a, sha2, "j-000002", "2026-10-30T09:00:00Z");
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-30T09:20:00Z", "text": "[kernel] promoted",
        "data": {"kind": "promoted", "sha": sha2, "handoff": true, "handoff_ms": 900}}));
    assert!(a.t.gates.in_flight(), "G4 runs");
    stopped(&mut a, sha2, "j-000003", "g4", "2026-10-30T09:25:00Z");
    assert!(!a.t.gates.in_flight());
    assert!(gates(&a)[1].contains("it had gone live; /root status shows which version runs now"), "{}", gates(&a)[1]);

    // a TUI that attaches after the restart: the Root's ring replays the old kernel's notices and the new one's event
    let (mut a, _r, _rx) = attached();
    start(&mut a, sha, "j-000001", "2026-10-30T08:00:00Z");
    deps(&mut a, sha, "j-000001", "2026-10-30T08:00:05Z");
    stopped(&mut a, sha, "j-000001", "promote", "2026-10-30T08:20:00Z");
    frame(&mut a, json!({"t": "replay_end"}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "text": "[root] attached: slot running, level L0, 0 queued.", "ts": "x"}));
    assert!(a.feed.is_live());
    assert!(!a.t.gates.in_flight(), "the replayed change is not counting");
    assert_eq!(gates(&a).len(), 1);
    assert!(gates(&a)[0].starts_with("■ stopped when the agent restarted 9aa7d39624ce") && gates(&a)[0].contains("20 min"), "{}", gates(&a)[0]);

    // a panic ended it first: the restarted kernel's event adds no second line
    let (mut a, _r, _rx) = attached();
    start(&mut a, sha, "j-000001", "2026-10-30T08:00:00Z");
    frame(&mut a, json!({"t": "notice", "level": "alert", "src": "root", "code": "panic", "ts": "2026-10-30T08:32:44Z",
        "text": "PANIC at 2026-10-30T08:32:44Z via owner_socket: killed 3 processes in 3 instances; egress closed; level 0→0"}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "code": "resume", "ts": "2026-10-30T08:33:20Z",
        "text": "✓ [root] resumed after panic at level L0"}));
    stopped(&mut a, sha, "j-000001", "promote", "2026-10-30T08:33:25Z");
    frame(&mut a, json!({"t": "replay_end"}));
    assert_eq!(gates(&a).len(), 1, "{:?}", gates(&a));
    assert!(gates(&a)[0].starts_with("■ stopped by /panic"), "{}", gates(&a)[0]);
    assert!(!notices(&a).iter().any(|t| t.contains("stopped when the kernel restarted")));
    // a change this TUI never saw start (the Root's ring lost it): the kernel's line, as a notice
    stopped(&mut a, "5555666677778888", "j-000009", "promote", "2026-10-30T08:40:00Z");
    assert!(notices(&a).iter().any(|t| t.contains("555566667777 (j-000009) stopped when the kernel restarted")), "{:?}", notices(&a));
    assert!(!a.t.gates.in_flight() && gates(&a).len() == 1);
}

/// Round 2 (review SF1): the kernel died inside the handoff's commit, after `main` moved and before its `promoted`
/// notice; the cold start finished the handoff, so the candidate runs. The kernel's `gate_stopped` then says `live`, and
/// the line says the change went live instead of "did not go live".
#[test]
fn a_change_the_restart_put_live_says_so() {
    let sha = "9aa7d39624ce0011";
    let (mut a, _r, _rx) = live();
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-10-30T08:00:00Z", "text": "[kernel] gate started for 9aa7d39624ce: G0 G1 G2 G3 handoff G4 (t2)",
        "data": {"kind": "gate_start", "gate_id": "j-000001", "gate_kind": "promote", "sha": sha, "parent": "3f9c0a1b2c4d5e6f", "scope": "t2",
            "steps": ["G0", "G1", "G2", "G3", "handoff", "G4"]}}));
    for (i, st) in ["G0", "G1", "G2", "G3"].iter().enumerate() {
        frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": format!("2026-10-30T08:0{}:00Z", i + 1), "text": format!("[kernel] gate {st} pass"),
            "data": {"kind": "gate", "gate_kind": "promote", "gate_id": "j-000001", "sha": sha, "stage": st, "pass": true, "reason": null, "score": null,
                "spent_musd": 0, "wall_ms": 1000, "cache_permille": null}}));
    }
    frame(&mut a, json!({"t": "notice", "level": "warn", "src": "kernel", "ts": "2026-10-30T08:06:00Z",
        "text": "[kernel] self-change 9aa7d39624ce (j-000001) went live while the kernel restarted; its job ended with the restart",
        "data": {"kind": "gate_stopped", "gate_id": "j-000001", "gate_kind": "promote", "live": true, "reason": "kernel_restart", "sha": sha, "stage": "handoff"}}));
    assert!(!a.t.gates.in_flight());
    let gate = a.t.blocks.iter().rev().find_map(|b| if let Kind::Gate(r) = &b.kind { Some(r.clone()) } else { None }).expect("the change's line");
    let line = crate::render::gates::committed_rows(&gate, 200, false)[0].text();
    assert!(line.starts_with("■ stopped when the agent restarted 9aa7d39624ce") && line.contains("it had gone live; /root status shows which version runs now")
        && !line.contains("did not go live"), "{line}");
}

// v0.6.0 (lane U3): user session v0.5.6-new (build/status/REL-056.md, session C; its lineage seq 2–24), finding 2, and
// v0.5.5-new finding 2. The frames as the TUI got them: the genesis body 0f2dc45c1088 (tuple t3d78df0047bb), the T1 change
// 748f7cafcf3c kept as tuple t561da949c62e, then /panic, /resume (rollback to audited-good) and /status.
const C_GEN: &str = "t3d78df0047bb";
const C_KEPT: &str = "t561da949c62e";
const C_GEN_BODY: &str = "0f2dc45c10884b57fe96da2defa7537c35545d88";
const C_KEPT_BODY: &str = "748f7cafcf3c3705921fb4162168e4d13504021e";

/// Session C's Root status (v0.6.0: `body_sha`, `last_rollback`): `current`, `lkg`, `audited`, and the rollback that put
/// `current` where it is.
fn c_status(slot: &str, inst: &str, current: &str, lkg: &str, rollback: Value) -> Value {
    let body = |t: &str| if t == C_GEN { C_GEN_BODY } else { C_KEPT_BODY };
    json!({"slot": slot, "mode": "normal", "level": 0, "cap": 0, "queued": 0, "kernel": {"instance": inst, "ready": slot == "running", "boot_seq": 1},
        "tuples": {"current": current, "lkg": lkg, "audited": C_GEN, "settled": null, "twin": null},
        "body_sha": {"current": body(current), "lkg": body(lkg), "audited": C_GEN_BODY},
        "resume": {"pointer": "audited", "tuple": C_GEN}, "last_rollback": rollback,
        "panic": if slot == "panicked" { json!({"at": "2026-11-01T16:32:18.919Z", "channel": "owner_socket"}) } else { Value::Null }})
}

fn knotice(a: &mut App, ts: &str, text: &str, data: Value) {
    frame(a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": ts, "text": text, "data": data}));
}

/// Session C's kept change, j-000001 (T1, data-only, no restart) then j-000002 (G4, nothing to score), as the kernel's
/// gate notices; no `state` frame follows them (the kernel sends one only when the body goes busy or idle).
fn c_kept(a: &mut App) {
    knotice(a, "2026-11-01T15:55:41.300Z", "[kernel] gate started for 748f7cafcf3c: G0 G1 G2 G3 live G4 (t1)", json!({"kind": "gate_start",
        "gate_id": "j-000001", "gate_kind": "promote", "sha": C_KEPT_BODY, "parent": C_GEN_BODY, "scope": "t1", "steps": ["G0", "G1", "G2", "G3", "live", "G4"]}));
    for (st, ts, wall) in [("G0", "2026-11-01T16:11:13.300Z", 132_000), ("G1", "2026-11-01T16:11:15.100Z", 1_800), ("G2", "2026-11-01T16:11:36.900Z", 21_800),
        ("G3", "2026-11-01T16:19:44.200Z", 486_000)] {
        knotice(a, ts, &format!("[kernel] gate {st} pass"), json!({"kind": "gate", "gate_kind": "promote", "gate_id": "j-000001", "sha": C_KEPT_BODY,
            "stage": st, "pass": true, "reason": null, "score": null, "spent_musd": 0, "wall_ms": wall, "cache_permille": null}));
    }
    knotice(a, "2026-11-01T16:19:44.278Z", "[kernel] promoted", json!({"kind": "promoted", "sha": C_KEPT_BODY, "handoff": false}));
    knotice(a, "2026-11-01T16:19:44.499Z", "[kernel] gate G4 pass for 748f7cafcf3c: gate.g4.no_instrument", json!({"kind": "gate", "gate_kind": "g4",
        "gate_id": "j-000002", "sha": C_KEPT_BODY, "stage": "G4", "pass": true, "reason": "gate.g4.no_instrument", "score": null, "spent_musd": 0,
        "wall_ms": 0, "cache_permille": null}));
    knotice(a, "2026-11-01T16:19:44.663Z", "[kernel] lkg", json!({"kind": "lkg", "sha": C_KEPT_BODY}));
}

/// Item 3a: the status bar said "body 0f2dc45c1088 lkg" for 10 minutes after "✓ kept 748f7cafcf3c" (30 captures, until
/// the next message), while the Root's lineage had moved LKG to the kept tuple. The bar's body came from the kernel's
/// last `state` frame, which no self-change refreshes, and its `lkg` tag from the Root's tuples, which had moved: two
/// sources, two versions. The body now follows the kernel's gate notices, the Root's status is asked for at once, and
/// the tag is shown only beside the LKG tuple's own body.
#[test]
fn the_bar_follows_a_kept_change_without_a_message() {
    let (mut a, _r, _rx, prx) = attached_poll();
    frame(&mut a, json!({"t": "replay_end"}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "text": "[root] attached: slot running, level L0, 0 queued.", "ts": "x"}));
    a.handle(Ev::Status(c_status("running", "k1", C_GEN, C_GEN, Value::Null)));
    frame(&mut a, json!({"t": "state", "busy": false, "mode": "normal", "sha12": "0f2dc45c1088", "src": "kernel"}));
    assert!(bar_text(&a).contains("body 0f2dc45c1088 lkg"), "{}", bar_text(&a));
    while prx.try_recv().is_ok() {}
    c_kept(&mut a);
    let rows = blocks(&a);
    assert!(a.t.blocks.iter().any(|b| matches!(&b.kind, Kind::Gate(r) if r.outcome == Some(crate::render::gates::Outcome::Kept))), "{rows:#?}");
    // no message, no `state` frame: the bar names the kept body at once, without the old tuple's `lkg` tag
    let bar = bar_text(&a);
    assert!(bar.contains("body 748f7cafcf3c") && !bar.contains("0f2dc45c1088") && !bar.contains("body 748f7cafcf3c lkg"), "{bar}");
    assert!(std::iter::from_fn(|| prx.try_recv().ok()).any(|c| matches!(c, crate::conn::PollCmd::Status)), "the Root's status is asked for now");
    // the Root's answer (tuple t561da949c62e formed, LKG): the tag
    a.handle(Ev::Status(c_status("running", "k1", C_KEPT, C_KEPT, Value::Null)));
    assert!(bar_text(&a).contains("body 748f7cafcf3c lkg"), "{}", bar_text(&a));

    // a TUI that saw none of the notices (an old `state` frame only) never puts the new tuple's tag beside the old body
    let (mut b, _r2, _rx2) = live();
    b.handle(Ev::Status(c_status("running", "k1", C_KEPT, C_KEPT, Value::Null)));
    frame(&mut b, json!({"t": "state", "busy": false, "mode": "normal", "sha12": "0f2dc45c1088", "src": "kernel"}));
    let bar = bar_text(&b);
    assert!(bar.contains("body 0f2dc45c1088") && !bar.contains("0f2dc45c1088 lkg"), "{bar}");
}

/// Item 3b: after /panic and /resume, `/status` said "sha 0f2dc45c1088 · lkg 748f7cafcf3c" and nothing said how to get
/// the dropped change back. The panic is the owner's stop, not a failed check, so the Root keeps LKG on the kept tuple
/// (root/root.md §3.7.2), and `/rollback lkg` runs it again (tests/x3.rs in init-root). `/panic` says so before it asks,
/// and under the kernel's `/status` line the TUI says which version runs, since when and why, and the way back.
#[test]
fn after_panic_and_resume_status_says_how_to_get_the_kept_change_back() {
    let (mut a, mut r, _rx) = live();
    a.handle(Ev::Status(c_status("running", "k1", C_GEN, C_GEN, Value::Null)));
    frame(&mut a, json!({"t": "state", "busy": false, "mode": "normal", "sha12": "0f2dc45c1088", "src": "kernel"}));
    c_kept(&mut a);
    a.handle(Ev::Status(c_status("running", "k1", C_KEPT, C_KEPT, Value::Null)));
    // the kernel's own /status line names the running body as LKG; the Root's line under it agrees, with the version id
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-11-01T16:25:00Z",
        "text": "slot running · mode normal · busy false · sha 748f7cafcf3c · lkg 748f7cafcf3c · level L0 · queued 0"}));
    assert_eq!(blocks(&a).last().map(String::as_str),
        Some("· The agent runs version t561da949c62e (body 748f7cafcf3c), the newest kept version (the Root's last-known-good)."));
    // /panic: each version with its body, and the way back
    enter(&mut a, "/panic");
    let ask = blocks(&a).last().unwrap().clone();
    assert!(ask.contains("What you lose: this agent runs your last kept change t561da949c62e (body 748f7cafcf3c), newer than the last \
        version INIT checked in full t3d78df0047bb (body 0f2dc45c1088), so after /resume the self-changes kept since t3d78df0047bb stop running \
        (they stay in the lineage, and /rollback lkg after /resume brings your last kept change back; your files are not touched)."), "{ask}");
    enter(&mut a, "panic");
    assert_eq!(sent(&mut r), vec![json!({"t": "panic"})]);
    frame(&mut a, json!({"t": "notice", "level": "alert", "code": "panic", "src": "root", "ts": "2026-11-01T16:32:18.919Z",
        "text": "PANIC at 2026-11-01T16:32:18.919Z via owner_socket: killed 2 processes in 2 instances; egress closed; level 0→0."}));
    a.handle(Ev::Status(c_status("panicked", "k1", C_KEPT, C_KEPT, Value::Null)));
    frame(&mut a, json!({"t": "notice", "level": "alert", "code": "resume", "src": "root", "ts": "2026-11-01T16:32:29.533Z",
        "text": "[root] resumed after panic at level L0; the zone restarts on the audited-good tuple t3d78df0047bb (body 0f2dc45c1088). \
            The last-known-good tuple t561da949c62e (body 748f7cafcf3c) no longer runs; /rollback lkg runs it again"}));
    let rb = json!({"at": "2026-11-01T16:32:29.519Z", "from": C_KEPT, "reason": "panic", "target": "audited", "to": C_GEN});
    a.handle(Ev::Status(c_status("running", "k2", C_GEN, C_KEPT, rb)));
    // the resumed kernel's first `state` frame: the running body, and no `lkg` tag (the Root's LKG is the kept change)
    frame(&mut a, json!({"t": "state", "busy": false, "mode": "normal", "sha12": "0f2dc45c1088", "src": "kernel"}));
    let bar = bar_text(&a);
    assert!(bar.contains("body 0f2dc45c1088") && !bar.contains(" lkg"), "{bar}");
    // /status after the resume (v0.6.0's kernel: its own LKG is the tuple's body after a rollback, lkg.json's)
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-11-01T16:33:00Z",
        "text": "slot running · mode normal · busy false · sha 0f2dc45c1088 · lkg 0f2dc45c1088 · level L0 · queued 0"}));
    assert_eq!(blocks(&a).last().map(String::as_str), Some("· The agent runs version t3d78df0047bb (body 0f2dc45c1088), the version INIT \
        last checked in full, since /resume after /panic at 16:32:29Z. Your last kept change t561da949c62e (body 748f7cafcf3c), the Root's \
        last-known-good, does not run; /rollback lkg brings it back."));
    // a /status line in the attach replay (an earlier launch's) gets no line from today's status
    let (mut b, _r2, _rx2) = attached();
    b.handle(Ev::Status(c_status("running", "k2", C_GEN, C_KEPT, json!({"at": "2026-11-01T16:32:29.519Z", "from": C_KEPT, "reason": "panic",
        "target": "audited", "to": C_GEN}))));
    frame(&mut b, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-11-01T16:20:00Z",
        "text": "slot running · mode normal · busy false · sha 748f7cafcf3c · lkg 748f7cafcf3c · level L0 · queued 0"}));
    frame(&mut b, json!({"t": "replay_end"}));
    let rows = blocks(&b);
    assert!(rows.iter().any(|l| l.starts_with("! slot running")) && !rows.iter().any(|l| l.contains("The agent runs version")), "{rows:#?}");
}

/// v0.6.0 (U9b): a hand-edited `[model] effort` the selected model does not take runs at the model's default, and the
/// Root's status says so (`effort`). Under the kernel's `/status` line the Root's line names the ignored line, what runs
/// and the fix; a custom model's says it runs with no effort; a status without the field adds nothing.
#[test]
fn status_names_an_ignored_effort_line_and_the_fix() {
    let (mut a, _r, _rx) = live();
    let kstatus = |a: &mut App| frame(a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": "2026-11-03T10:00:00Z",
        "text": "slot running · mode normal · busy false · sha 748f7cafcf3c · lkg 748f7cafcf3c · level L0 · queued 0"}));
    let mut st = c_status("running", "k1", C_KEPT, C_KEPT, Value::Null);
    st["effort"] = json!({"configured": "medium", "file": "/Users/o/.init/kernel/config.toml",
        "fix": "~/.init-root/bin/init-root model use deepseek/deepseek-flash --effort high", "runs": "high"});
    a.handle(Ev::Status(st.clone()));
    kstatus(&mut a);
    assert_eq!(blocks(&a).last().map(String::as_str), Some("· The agent runs version t561da949c62e (body 748f7cafcf3c), the newest kept \
        version (the Root's last-known-good). The line effort = \"medium\" in /Users/o/.init/kernel/config.toml is ignored: the model runs at its default effort, \
        high. To fix it, run: ~/.init-root/bin/init-root model use deepseek/deepseek-flash --effort high"));
    st["effort"] = json!({"configured": "high", "file": "/Users/o/.init/kernel/config.toml",
        "fix": "~/.init-root/bin/init-root model use custom/custom-model", "runs": null});
    a.handle(Ev::Status(st));
    kstatus(&mut a);
    assert!(blocks(&a).last().unwrap().ends_with("The line effort = \"high\" in /Users/o/.init/kernel/config.toml is ignored: the model runs \
        with no effort set, at its own default. To fix it, run: ~/.init-root/bin/init-root model use custom/custom-model"), "{:?}", blocks(&a).last());
    a.handle(Ev::Status(c_status("running", "k1", C_KEPT, C_KEPT, Value::Null)));
    kstatus(&mut a);
    assert_eq!(blocks(&a).last().map(String::as_str), Some("· The agent runs version t561da949c62e (body 748f7cafcf3c), the newest kept version (the Root's last-known-good)."));
}

/// v0.6.0 (item 3a): the other gate notices that move the body. A rollback puts `to_sha` back; an older change kept
/// while a newer one runs provisionally (a chain in flight) moves nothing.
#[test]
fn the_bar_follows_a_rollback_but_not_an_older_kept_change() {
    let (mut a, _r, _rx) = live();
    let (x, y) = ("06be87a12345aaaabbbbccccddddeeeeffff0000", "1111222233334444555566667777888899990000");
    frame(&mut a, json!({"t": "state", "busy": false, "mode": "normal", "sha12": "3f9c0a1b2c4d", "src": "kernel"}));
    knotice(&mut a, "2026-11-01T10:00:00Z", "[kernel] promoted", json!({"kind": "promoted", "sha": x, "handoff": true, "handoff_ms": 4600}));
    assert!(bar_text(&a).contains("body 06be87a12345 provisional"), "{}", bar_text(&a));
    knotice(&mut a, "2026-11-01T10:05:00Z", "[kernel] promoted", json!({"kind": "promoted", "sha": y, "handoff": false}));
    knotice(&mut a, "2026-11-01T10:06:00Z", "[kernel] lkg", json!({"kind": "lkg", "sha": x}));
    assert!(bar_text(&a).contains("body 111122223333 provisional"), "the newer change still runs: {}", bar_text(&a));
    knotice(&mut a, "2026-11-01T10:07:00Z", "[kernel] rolled back 111122223333 → 06be87a12345 (LKG): gate.g4.score_inferior",
        json!({"kind": "rolled_back", "from_sha": y, "to_sha": x, "reason": "gate.g4.score_inferior", "to_lkg": true}));
    let bar = bar_text(&a);
    assert!(bar.contains("body 06be87a12345") && !bar.contains("provisional"), "{bar}");
}

// ---------------------------------------------------------------------------------------------
// v0.6.0 (U2): build/status/REL-056.md, user session C (v0.5.6-new), findings 1 and 5
// ---------------------------------------------------------------------------------------------

/// Session C's self-change as the kernel sent it, from the session's records (scratchpad us56/ev-c): job j-000001,
/// 15:55:41.300Z to the `lkg` at 16:19:44.693Z (seq 16), stages G0 932,107 ms (deps 13 min 17 s), G1 1,778, G2 21,799,
/// G3 486,255; a T1 change (`live`, then an unscored G4). `t0` moves the times, for a second change.
fn session_c_gate(a: &mut App, id: &str, sha: &str, t0: i64) {
    let ts = |ms: i64| crate::time::rfc3339_ms(t0 + ms);
    let n = |a: &mut App, at: i64, text: &str, data: Value| frame(a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": ts(at), "text": text, "data": data}));
    let g = |stage: &str, wall: u64| json!({"kind": "gate", "gate_kind": "promote", "gate_id": id, "sha": sha, "stage": stage, "pass": true,
        "reason": null, "score": null, "spent_musd": 0, "wall_ms": wall, "cache_permille": null});
    n(a, 9_000, "[kernel] building the dependencies", json!({"kind": "gate_deps", "gate_id": id, "sha": sha}));
    let mut g0 = g("G0", 60_000);
    (g0["build_ms"], g0["deps_ms"], g0["deps_mode"]) = (json!(872_107), json!(797_000), json!("stub"));
    n(a, 932_107, "[kernel] gate G0 pass", g0);
    n(a, 933_885, "[kernel] gate G1 pass", g("G1", 1_778));
    n(a, 955_684, "[kernel] gate G2 pass", g("G2", 21_799));
    n(a, 1_441_939, "[kernel] gate G3 pass", g("G3", 486_255));
    n(a, 1_442_978, "[kernel] promoted", json!({"kind": "promoted", "sha": sha, "handoff": false}));
    n(a, 1_443_199, "[kernel] gate G4 pass", json!({"kind": "gate", "gate_kind": "g4", "gate_id": "j-000002", "sha": sha, "stage": "G4", "pass": true,
        "reason": "gate.g4.no_instrument", "score": null, "spent_musd": 0, "wall_ms": 0, "cache_permille": null}));
    n(a, 1_443_393, "[kernel] lkg", json!({"kind": "lkg", "sha": sha}));
}
fn session_c_start(a: &mut App, id: &str, sha: &str, scope: &str, steps: &[&str], t0: i64) {
    session_c_start_est(a, id, sha, scope, steps, t0, Value::Null);
}
/// v0.6.0 (U2b): the same `gate_start`, with the kernel's estimate as `data.estimate` (lane L's contract) unless `est` is null.
fn session_c_start_est(a: &mut App, id: &str, sha: &str, scope: &str, steps: &[&str], t0: i64, est: Value) {
    let mut data = json!({"kind": "gate_start", "gate_id": id, "gate_kind": "promote", "sha": sha, "parent": "0f2dc45c10884b57fe96da2defa7537c35545d88",
        "scope": scope, "steps": steps});
    if !est.is_null() {
        data["estimate"] = est;
    }
    frame(a, json!({"t": "notice", "level": "info", "src": "kernel", "ts": crate::time::rfc3339_ms(t0), "text": "[kernel] gate started", "data": data}));
}
fn last_notice(a: &App) -> String {
    a.t.blocks.iter().rev().find_map(|b| if let Kind::Notice { text, .. } = &b.kind { Some(text.clone()) } else { None }).unwrap_or_default()
}
/// The Root's `egress.stats` money block: the live turns' 9,762 µUSD, and the gate scope's spend today.
fn ledger(gate: Option<i64>) -> Ev {
    let mut split = json!({"live": 9_762});
    if let Some(g) = gate {
        split["gate"] = json!(g);
    }
    Ev::Egress(json!({"money": {"enforced": false, "policy": "observe", "total_spent_musd": 9_762 + gate.unwrap_or(0),
        "day_spent_musd": 9_762 + gate.unwrap_or(0), "day_spent_by_scope_musd": split}}))
}
const T1: [&str; 6] = ["G0", "G1", "G2", "G3", "live", "G4"];
const C_T0: i64 = 1_793_548_541_300; // 2026-11-01T15:55:41.300Z, j-000001's created_at

/// Finding 1 (and v0.5.5-new's): the T1 gate took 24 min and 76 % of the session's spend, announced nowhere. When a
/// self-change's checks start (`gate_start`, before any step has run) the TUI says, in one line, how long they took and
/// what they spent the last time a change of that scope was kept here (the Root ledger's gate-scope spend, what /usage
/// shows as self-changes; never the gate record's own `spent_musd`), labelled an estimate; with no such change, the
/// documented range. Spending is metered, not capped, and the line says so instead of naming a cap.
#[test]
fn a_self_change_announces_its_time_and_spend_before_its_checks() {
    let (mut a, _r, _rx) = live();
    a.handle(ledger(None));
    let sha = "748f7cafcf3c3705921fb4162168e4d13504021e";
    let notices = |a: &App| a.t.blocks.iter().filter_map(|b| if let Kind::Notice { text, .. } = &b.kind { Some(text.clone()) } else { None }).collect::<Vec<_>>();
    // the first change here: no history, so the documented range, before the first step has run
    session_c_start(&mut a, "j-000001", sha, "t1", &T1, C_T0);
    let first = format!("◇ this self-change runs its checks now: {} (an estimate). {}", crate::render::gates::NO_HISTORY, crate::render::gates::METERED);
    assert_eq!(notices(&a).last(), Some(&first), "{:?}", notices(&a));
    assert!(first.contains("about 3–21 min (first build) (an estimate)") && first.contains("metered, not capped") && !first.contains("cap)"), "{first}");
    let r = a.t.gates.current().expect("in flight");
    assert!(!r.steps.iter().any(|s| s.end_ms.is_some()), "no step has ended yet: {r:?}");
    // the change runs to `lkg`; the ledger's gate scope moves by session C's 35,938 µUSD, and the gate record's own
    // `spent_musd` (12,469) is never read
    session_c_gate(&mut a, "j-000001", sha, C_T0);
    a.handle(ledger(Some(35_938)));
    assert!(!a.t.gates.in_flight());
    let last = a.t.gates.last.clone();
    assert_eq!(last.len(), 1);
    assert_eq!((last[0].scope.as_str(), last[0].took_ms, last[0].musd), ("t1", 1_443_393, Some(35_938)));
    // the next T1 change: the last one's time and spend, as an estimate
    let sha2 = "1111222233334444555566667777888899990000";
    session_c_start(&mut a, "j-000003", sha2, "t1", &T1, C_T0 + 3_600_000);
    assert_eq!(notices(&a).last().map(String::as_str), Some("◇ this self-change runs its checks now: about 24 min and $0.036 last time here \
        (an estimate). Their model requests are metered, not capped; /usage shows the spend."), "{:?}", notices(&a));
    // a change of another scope has no history of its own; one whose checks make no model request says so
    session_c_start(&mut a, "j-000005", "aaaa000011112222", "t0", &["G0", "G1", "live"], C_T0 + 3_700_000);
    assert_eq!(notices(&a).last().map(String::as_str), Some(format!("◇ this self-change runs its checks now: {} (an estimate). They make no model requests.",
        crate::render::gates::NO_HISTORY).as_str()));
}

/// The history survives a relaunch through the Root's replay (its notices carry their times), but a spend this TUI did
/// not watch is not claimed: the line then gives the time alone.
#[test]
fn a_replayed_self_change_gives_its_time_but_no_spend() {
    let (mut a, _r, _rx) = attached();
    a.handle(ledger(Some(35_938)));
    let sha = "748f7cafcf3c3705921fb4162168e4d13504021e";
    session_c_start(&mut a, "j-000001", sha, "t1", &T1, C_T0);
    session_c_gate(&mut a, "j-000001", sha, C_T0);
    frame(&mut a, json!({"t": "replay_end"}));
    // the §4.3 review (S2): a replayed start ran before this launch; it is never announced as running "now"
    assert!(!blocks(&a).iter().any(|b| b.contains("runs its checks now")), "{:?}", blocks(&a));
    a.handle(ledger(Some(35_938)));
    assert_eq!(a.t.gates.last[0].musd, None, "not watched: {:?}", a.t.gates.last);
    session_c_start(&mut a, "j-000003", "1111222233334444", "t1", &T1, C_T0 + 3_600_000);
    let text = a.t.blocks.iter().rev().find_map(|b| if let Kind::Notice { text, .. } = &b.kind { Some(text.clone()) } else { None }).unwrap();
    assert!(text.starts_with("◇ this self-change runs its checks now: about 24 min last time here (an estimate)."), "{text}");
}

/// v0.6.0 (U2b): lane L's estimate (build/status/lanes-060/L.md §6), sent in the `gate_start` as `data.estimate`. The
/// announcement shows its p50–p90 bands, "the band, not one number", and says in plain words what they come from, in place
/// of the TUI's own history of the last change kept here.
#[test]
fn the_kernels_estimate_is_announced_as_a_band() {
    let (mut a, _r, _rx) = live();
    a.handle(ledger(None));
    // session C's change first, so the TUI has a history of its own for t1 (24 min, $0.036): the kernel's estimate wins
    let sha = "748f7cafcf3c3705921fb4162168e4d13504021e";
    session_c_start(&mut a, "j-000001", sha, "t1", &T1, C_T0);
    session_c_gate(&mut a, "j-000001", sha, C_T0);
    a.handle(ledger(Some(35_938)));
    assert_eq!(a.t.gates.last[0].musd, Some(35_938));
    // from this machine's history, the dependencies cached: lane L's example
    session_c_start_est(&mut a, "j-000003", "1111222233334444555566667777888899990000", "t1", &T1, C_T0 + 3_600_000,
        json!({"eta_s": {"p50": 340, "p90": 520}, "cost_musd": {"p50": 21_000, "p90": 38_000}, "deps": "hit", "g3_template": "hit",
            "basis": "history:4", "load1": 9.8, "steps": [{"name": "deps", "eta_s": 0}, {"name": "G0", "eta_s": 130}]}));
    // the numbers audit: the kernel's `cost_musd` (its own window prices, about half the Root's bill) is never shown; the spend
    // is the Root ledger's for the last t1 change kept here
    assert_eq!(last_notice(&a), "◇ this self-change runs its checks now: about 6–9 min (the kernel's estimate from 4 earlier checks here; \
        dependencies cached); $0.036 last time here. Their model requests are metered, not capped; /usage shows the spend.");
    // from the release's priors, the dependencies not cached: session C's 24 min and $0.036 as the p50
    session_c_start_est(&mut a, "j-000005", "2222333344445555666677778888999900001111", "t1", &T1, C_T0 + 7_200_000,
        json!({"eta_s": {"p50": 1_443, "p90": 2_165}, "cost_musd": {"p50": 35_938, "p90": 53_907}, "deps": "miss", "g3_template": "miss",
            "basis": "prior:v0.6.0-macos-arm64", "load1": 2.1, "steps": []}));
    assert_eq!(last_notice(&a), "◇ this self-change runs its checks now: about 24–36 min (the kernel's estimate from times measured on v0.5.6 \
        on a busy M2, before any check ran here; dependencies not cached yet); $0.036 last time here. Their model requests are metered, not \
        capped; /usage shows the spend.");
    assert!(!last_notice(&a).contains("$0.054"), "no kernel-priced amount");
    // checks that make no model request: the time alone, whatever cost is sent; one earlier check; `deps` not said
    session_c_start_est(&mut a, "j-000007", "aaaa000011112222", "t0", &["G0", "G1", "live"], C_T0 + 7_300_000,
        json!({"eta_s": {"p50": 95, "p90": 160}, "cost_musd": {"p50": 0, "p90": 1_000}, "basis": "history:1"}));
    assert_eq!(last_notice(&a), "◇ this self-change runs its checks now: about 2–3 min (the kernel's estimate from 1 earlier check here). \
        They make no model requests.");
    // no cost sent: the time alone, still metered; a `basis` and a `deps` of other words (a control sequence among them)
    // name nothing, and no string of the estimate reaches the screen
    session_c_start_est(&mut a, "j-000009", "bbbb000011112222", "t1", &T1, C_T0 + 7_400_000,
        json!({"eta_s": {"p50": 45, "p90": 50}, "basis": "history:4\u{1b}[2J", "deps": "\u{1b}]0;x\u{7}"}));
    assert_eq!(last_notice(&a), "◇ this self-change runs its checks now: about 45–50 s (the kernel's estimate); $0.036 last time here. Their \
        model requests are metered, not capped; /usage shows the spend.");
}

/// U2b: an estimate not in lane L's shape is ignored, and the announcement is round 1's, unchanged: without a history,
/// the documented range; with one, the last kept change's time and spend.
#[test]
fn a_malformed_estimate_falls_back_to_the_tuis_own() {
    let good = |k: &str, v: Value| {
        let mut e = json!({"eta_s": {"p50": 340, "p90": 520}, "cost_musd": {"p50": 21_000, "p90": 38_000}, "deps": "hit", "basis": "history:4"});
        e[k] = v;
        e
    };
    let bad = [
        json!("about 6 min"),
        json!([340, 520]),
        good("eta_s", Value::Null),
        good("eta_s", json!(340)),
        good("eta_s", json!({"p90": 520})),
        good("eta_s", json!({"p50": 520, "p90": 340})),
        good("eta_s", json!({"p50": "340", "p90": "520"})),
        good("eta_s", json!({"p50": -1, "p90": 520})),
        good("eta_s", json!({"p50": 0, "p90": 0})),
        good("eta_s", json!({"p50": 340, "p90": 1e300})),
        good("cost_musd", json!("$0.02")),
        good("cost_musd", json!({"p50": 21_000})),
        good("cost_musd", json!({"p50": 38_000, "p90": 21_000})),
        good("cost_musd", json!({"p50": -21_000, "p90": 38_000})),
    ];
    let first = format!("◇ this self-change runs its checks now: {} (an estimate). {}", crate::render::gates::NO_HISTORY, crate::render::gates::METERED);
    let sha = "748f7cafcf3c3705921fb4162168e4d13504021e";
    for est in &bad {
        let (mut a, _r, _rx) = live();
        a.handle(ledger(None));
        session_c_start_est(&mut a, "j-000001", sha, "t1", &T1, C_T0, est.clone());
        assert_eq!(last_notice(&a), first, "{est}");
        assert_eq!(a.t.gates.current().map(|r| r.estimate.is_none()), Some(true), "{est}");
    }
    let (mut a, _r, _rx) = live();
    a.handle(ledger(None));
    session_c_start_est(&mut a, "j-000001", sha, "t1", &T1, C_T0, bad[5].clone());
    session_c_gate(&mut a, "j-000001", sha, C_T0);
    a.handle(ledger(Some(35_938)));
    session_c_start_est(&mut a, "j-000003", "1111222233334444", "t1", &T1, C_T0 + 3_600_000, bad[12].clone());
    assert_eq!(last_notice(&a), "◇ this self-change runs its checks now: about 24 min and $0.036 last time here (an estimate). Their model \
        requests are metered, not capped; /usage shows the spend.");
}

/// Finding 5, the screen items. `/quit` was not a command ("The message was fine and pointed me to /help; Ctrl-D is
/// listed under `?`"): `/quit` and `/exit` quit as Ctrl-D does, take no argument, and /help and `?` list them.
#[test]
fn quit_and_exit_are_commands() {
    for word in ["/quit", "/exit", " /quit "] {
        let (mut a, mut r, _rx) = live();
        enter(&mut a, word);
        assert_eq!(a.exit, Some(0), "{word}");
        assert_eq!(sent(&mut r), vec![json!({"t": "detach"})], "{word}: a detach, never a line to the model");
    }
    let (mut a, mut r, _rx) = live();
    enter(&mut a, "/quit now");
    assert!(a.exit.is_none() && sent(&mut r).is_empty());
    assert!(blocks(&a).last().unwrap().contains("/quit takes no argument"), "{:?}", blocks(&a));
    let (_, rows) = crate::proto::help_rows();
    assert!(rows.iter().any(|(c, d)| c == "/quit" && d.contains("/exit") && d.contains("Ctrl-D")), "{rows:?}");
    assert!(crate::keys::HELP.iter().any(|(k, _)| k.contains("Ctrl-D") && k.contains("/quit")));
    assert_eq!(crate::proto::slash("/exit", &|_| false), crate::proto::Slash::Pass);
}

/// "In the Ctrl-O view, the only line under my turn says 'earlier activities: Ctrl-O, then j/k to move…'. I was already
/// in Ctrl-O." The view draws /details' pointer as what to do there.
#[test]
fn the_transcript_view_does_not_say_to_press_ctrl_o() {
    use crate::app::{DETAILS_EARLIER, DETAILS_EARLIER_HERE};
    use crate::render::transcript::{ViewState, render};
    let (mut a, _r, _rx) = live();
    for id in ["c1", "c2"] {
        frame(&mut a, json!({"t": "state", "busy": true, "src": "kernel"}));
        frame(&mut a, json!({"t": "display", "kind": "tool_start", "call_id": id, "name": "bash", "text": "ls", "boot_seq": 1, "src": "kernel"}));
        frame(&mut a, json!({"t": "display", "kind": "tool_end", "call_id": id, "name": "bash", "text": "exit 0, 1 line", "ok": true, "boot_seq": 1, "src": "kernel"}));
        frame(&mut a, json!({"t": "state", "busy": false, "src": "kernel"}));
    }
    enter(&mut a, "/details");
    assert!(matches!(&a.t.blocks.back().unwrap().kind, Kind::Info(t) if t == DETAILS_EARLIER), "the main screen's line is unchanged");
    let last = a.t.len() - 1;
    let rows: Vec<String> = render(&a.t, &mut ViewState { sel: last, top: last }, 100, 40, false, Instant::now()).iter().map(|l| l.text()).collect();
    let row = rows.iter().find(|l| l.contains("earlier activities")).expect("the pointer");
    assert!(row.contains(DETAILS_EARLIER_HERE) && !row.contains("Ctrl-O"), "{rows:#?}");
}

/// "While a run was busy, the footer said 'busy 1 min' and the same screen said 'run 1 min 33 s'": every running time
/// on the screen (the footer, the liveness row's both sides, a call's row) uses one formatter.
#[test]
fn busy_and_run_times_agree() {
    let (mut a, _r, _rx) = live();
    frame(&mut a, json!({"t": "state", "busy": true, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "tool_start", "call_id": "c1", "name": "bash", "text": "cargo build", "boot_seq": 1, "src": "kernel"}));
    let later = Instant::now() + Duration::from_millis(93_400);
    let ui = Ui { t: &a.t, tray: &a.tray, ed: &a.ed, info: &a.info, verbose: false, overlay: false, hint: None, now: later, now_ms: 0, no_color: false, spin: 0 };
    let rows: Vec<String> = live::region(&ui, 200, 30).rows.iter().map(|l| l.text()).collect();
    let all = rows.join("\n");
    assert!(all.contains("running bash · 1 min 33 s") && all.contains("run 1 min 33 s") && all.contains("busy 1 min 33 s"), "{all}");
    assert!(!all.contains("busy 1 min ·") && !all.contains("· 1 min\n"), "{all}");
    assert_eq!(crate::time::dur(Duration::from_secs(93)), "1 min 33 s", "a call's own time too");
}

/// "The details and panic lines use UTC ('15:53:28Z', '16:32:18.897Z'), while /undo list and the agent's output use +07":
/// once the Root's status gives its offset (`root.utc_offset_s`, its local zone, the one /undo list uses), the times the
/// owner reads are local with the offset; an older Root's status leaves them UTC.
#[test]
fn times_are_local_once_the_root_gives_its_offset() {
    let (mut a, _r, _rx) = live();
    let mut st = status("running", "k1", "t1", "t1");
    st["root"] = json!({"utc_offset_s": 7 * 3600, "now": "2026-11-01T15:53:28Z"});
    a.handle(Ev::Status(st));
    frame(&mut a, json!({"t": "state", "busy": true, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "tool_start", "call_id": "c1", "name": "bash", "text": "ls", "boot_seq": 1, "src": "kernel"}));
    frame(&mut a, json!({"t": "display", "kind": "tool_end", "call_id": "c1", "name": "bash", "text": "exit 0, 1 line", "ok": true, "boot_seq": 1, "src": "kernel"}));
    frame(&mut a, json!({"t": "state", "busy": false, "src": "kernel"}));
    enter(&mut a, "/details");
    let Kind::Activity(act) = &a.t.blocks.iter().rev().find(|b| matches!(b.kind, Kind::Activity(_))).unwrap().kind else { unreachable!() };
    let o = crate::render::live::RowOpts { verbose: false, expanded: false, spin: 0, first: false };
    let all = live::activity_rows(act, 200, Instant::now(), &o).iter().map(|l| l.text()).collect::<Vec<_>>().join("\n");
    let want = crate::time::clock(act.start_ms);
    assert!(want.ends_with(" +07:00") && all.contains(&format!("started {want}")) && !all.contains("Z ·"), "{all}");
    // an older Root: no offset, so UTC with its Z
    let start = act.start_ms;
    a.handle(Ev::Status(status("running", "k1", "t1", "t1")));
    assert!(crate::time::clock(start).ends_with('Z'));
}

/// "The two /undo confirmations work differently. Plain /undo wants me to type `confirm`; `/undo <id>` wants me to type
/// `/undo <id> confirm`." Both take `confirm` as the next line now, and both keep the Root's own form.
#[test]
fn both_undo_forms_take_confirm() {
    let id = "20261101T163131.853Z-project";
    let ask = |id: &str| json!({"t": "notice", "level": "info", "src": "root", "code": "access", "ts": "2026-11-01T16:31:40Z",
        "text": format!("[root] /undo {id} restores /Users/o/proj to that snapshot, taken 2026-11-01 23:31:31 +07:00 before an /undo (the folder it \
            replaced). Everything changed in the folder since then, by you or the agent, is replaced; the folder as it is now is saved first, so \
            this can be undone. Type /undo {id} confirm to restore it.")});
    // `/undo <id>`, then `confirm`: the Root gets its line
    let (mut a, mut r, _rx) = live();
    enter(&mut a, &format!("/undo {id}"));
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": format!("/undo {id}")})]);
    frame(&mut a, ask(id));
    assert!(blocks(&a).last().unwrap().contains(&format!("to go ahead, type confirm and press Enter (or /undo {id} confirm, as the Root says)")), "{:?}", blocks(&a));
    enter(&mut a, "confirm");
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": format!("/undo {id} confirm")})]);
    // the Root's own form still works, and a line in between ends the question: `confirm` is then a message
    frame(&mut a, ask(id));
    enter(&mut a, &format!("/undo {id} confirm"));
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": format!("/undo {id} confirm")})]);
    enter(&mut a, "confirm");
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": "confirm"})]);
    // an ask seen only in a replay asks nothing
    let (mut a, mut r, _rx) = attached();
    frame(&mut a, ask(id));
    frame(&mut a, json!({"t": "replay_end"}));
    frame(&mut a, json!({"t": "notice", "level": "info", "src": "root", "text": "[root] attached: slot running, level L0, 0 queued.", "ts": "x"}));
    enter(&mut a, "confirm");
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": "confirm"})]);
    // a kernel notice that looks like the Root's asks nothing
    let (mut a, mut r, _rx) = live();
    let mut k = ask(id);
    k["src"] = json!("kernel");
    frame(&mut a, k);
    enter(&mut a, "confirm");
    assert_eq!(sent(&mut r), vec![json!({"t": "line", "text": "confirm"})]);
}

/// The Root's background-consent phrase, read from the Root's source (`auth::oauth::PHRASE`), so these tests use the
/// phrase the Root actually asks for and not a copy of it.
fn root_phrase() -> String {
    let src = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../root/crates/init-root/src/auth/oauth.rs")).unwrap();
    let l = src.lines().find(|l| l.starts_with("pub const PHRASE: &str = ")).expect("oauth.rs defines PHRASE");
    l.trim_start_matches("pub const PHRASE: &str = \"").trim_end_matches("\";").to_string()
}

/// A signed-in App whose `/login` started the sign-in, with the Root's question about to be asked.
const CONSENT_Q: &str = "May INIT also use your ChatGPT plan for background work (self-changes, gates and evolution runs)?";
fn consent_signed_in(a: &mut App) {
    let notice = json!({"t": "notice", "level": "info", "src": "root", "code": "login", "text": "[root] openai-chatgpt: signed in",
        "ts": "x", "data": {"provider": "openai-chatgpt", "ok": true, "background": false}});
    enter(a, "/login openai-chatgpt");
    a.handle(Ev::Setup { op: Op::Login, result: Ok(json!({"url": "https://auth.openai.com/oauth/authorize?state=x", "expires_in_s": 600})) });
    frame(a, notice);
    assert_eq!(a.setup.inflight_op(), Some(Op::Consent), "the TUI asks the Root for its question");
}
/// The Root's refusal of that request: its own question and phrase.
fn consent_asked(a: &mut App) {
    a.handle(Ev::Setup { op: Op::Consent, result: Err(crate::conn::ReqErr::Refused("root.confirm".into(),
        "confirm".into(), json!({"phrase": root_phrase(), "question": CONSENT_Q}))) });
}

/// REV-D-EDGE D7: the agent asks in its answer text ("Shall I go on? (yes/no)"), which is no picker and no "question
/// waiting" for the TUI. The sign-in then finishes and the Root's question shows with the box empty. The owner's `yes`
/// is for the agent: it must not turn background use on. The Root's phrase is not a chat reply, so it cannot.
#[test]
fn a_yes_to_the_agent_s_text_question_is_not_background_consent() {
    let phrase = root_phrase();
    let (mut a, mut r, _rx) = live();
    consent_signed_in(&mut a);
    frame(&mut a, json!({"t": "display", "kind": "text", "src": "kernel", "boot_seq": 1, "text": "I can also add the tests. Shall I go on? (yes/no)"}));
    frame(&mut a, json!({"t": "display", "kind": "turn_end", "src": "kernel", "boot_seq": 1, "text": "tokens: in 900 (cached 800), out 20"}));
    consent_asked(&mut a);
    assert_eq!(a.setup.awaiting(), Some(("openai-chatgpt", phrase.as_str())), "the Root's question waits, the box empty");
    assert!(a.ed.text().is_empty());
    enter(&mut a, "yes");
    assert_eq!((a.setup.inflight_op(), a.setup.awaiting()), (None, None), "no login.consent with confirm goes out");
    assert_eq!(a.ed.text(), "yes", "the reply is back in the box, for the agent");
    assert_eq!(sent(&mut r).into_iter().filter(|f| f["t"] == "line").count(), 0);
    // the Root's own phrase, typed after the question showed, allows it
    let (mut a, _r, _rx) = live();
    consent_signed_in(&mut a);
    consent_asked(&mut a);
    assert!(blocks(&a).iter().any(|b| b.contains(&format!("Type `{phrase}` and press Enter to allow"))), "{:?}", blocks(&a));
    enter(&mut a, &phrase);
    assert_eq!(a.setup.inflight_op(), Some(Op::Consent), "the typed phrase, as login.consent's confirm");
}

/// The §4.3 review (S1): the Root's background-consent question after a sign-in. The sign-in can finish in the browser
/// minutes after `/login`, while the agent talks or asks. So the question takes only its phrase typed in the TUI that
/// started the sign-in, after the question showed, with no other question waiting. Any other line ends it (background
/// use stays off) and is back in the box, unsent.
#[test]
fn background_consent_takes_only_the_phrase_typed_here_after_the_question_with_nothing_else_asked() {
    const Q: &str = CONSENT_Q;
    let phrase = root_phrase();
    let p = phrase.as_str();
    let notice = json!({"t": "notice", "level": "info", "src": "root", "code": "login", "text": "[root] openai-chatgpt: signed in",
        "ts": "x", "data": {"provider": "openai-chatgpt", "ok": true, "background": false}});
    let signed_in = consent_signed_in;
    let asked = consent_asked;
    let to_kernel = |r: &mut BufReader<UnixStream>| sent(r).into_iter().filter(|f| f["t"] == "line").collect::<Vec<_>>();

    // typed after the question showed, nothing else asked: the phrase goes to the Root
    let (mut a, mut r, _rx) = live();
    signed_in(&mut a);
    asked(&mut a);
    assert!(blocks(&a).iter().any(|b| b.contains(Q)) && a.setup.awaiting() == Some(("openai-chatgpt", p)), "{:?}", blocks(&a));
    enter(&mut a, p);
    assert_eq!(a.setup.inflight_op(), Some(Op::Consent), "the typed phrase, as login.consent's confirm");
    assert_eq!(to_kernel(&mut r), Vec::<Value>::new());

    // the agent asks while the Root's question waits: its picker is held back, and the phrase then is not consent
    let (mut a, mut r, _rx) = live();
    signed_in(&mut a);
    asked(&mut a);
    frame(&mut a, ask());
    assert!(a.ed.picker.is_none(), "the agent's picker waits");
    enter(&mut a, p);
    assert_eq!((a.setup.inflight_op(), a.setup.awaiting()), (None, None), "no consent; the question is over");
    assert_eq!(a.ed.text(), p, "the line is back in the box, unsent");
    assert!(a.ed.picker.is_some(), "the agent's question shows now");
    assert!(blocks(&a).iter().any(|b| b.contains("background use stays off")), "{:?}", blocks(&a));
    assert_eq!(to_kernel(&mut r), Vec::<Value>::new());

    // typed before the question showed (Enter just after the question came): not consent
    let (mut a, mut r, _rx) = live();
    signed_in(&mut a);
    typed(&mut a, p);
    asked(&mut a);
    key(&mut a, KeyCode::Enter);
    assert_eq!((a.setup.inflight_op(), a.setup.awaiting(), a.ed.text()), (None, None, p));
    assert_eq!(to_kernel(&mut r), Vec::<Value>::new());
    // emptied and typed again after the question: that one counts
    let (mut a, _r, _rx) = live();
    signed_in(&mut a);
    typed(&mut a, "al");
    asked(&mut a);
    key(&mut a, KeyCode::Backspace);
    key(&mut a, KeyCode::Backspace);
    enter(&mut a, p);
    assert_eq!(a.setup.inflight_op(), Some(Op::Consent));

    // any other line ends the question and is kept for the owner to send
    let (mut a, mut r, _rx) = live();
    signed_in(&mut a);
    asked(&mut a);
    enter(&mut a, "hello");
    assert_eq!((a.setup.inflight_op(), a.setup.awaiting(), a.ed.text()), (None, None, "hello"));
    assert_eq!(to_kernel(&mut r), Vec::<Value>::new());
    key(&mut a, KeyCode::Enter);
    assert_eq!(to_kernel(&mut r), vec![json!({"t": "line", "text": "hello"})], "Enter sends it");

    // another question already waits when the Root's comes: it is not asked
    let (mut a, _r, _rx) = live();
    signed_in(&mut a);
    frame(&mut a, ask());
    assert!(a.ed.picker.is_some());
    asked(&mut a);
    assert_eq!(a.setup.awaiting(), None);
    assert!(!blocks(&a).iter().any(|b| b.contains(Q)), "{:?}", blocks(&a));
    assert!(blocks(&a).iter().any(|b| b.contains("was not asked now")), "{:?}", blocks(&a));

    // an attached TUI that did not start the sign-in (another terminal's, or `init-root login`'s) asks nothing
    let (mut b, _r, _rx) = live();
    frame(&mut b, notice.clone());
    assert_eq!(b.setup.inflight_op(), None);
    assert!(blocks(&b).iter().any(|x| x.contains("background use of the plan is off")), "{:?}", blocks(&b));
}

/// The §4.3 review (S3): the sign-in address is several hundred characters. It was hard-wrapped inside an info line with
/// a 2-column indent on every row, so a copy carried newlines and spaces, and "the Root opened it" was often false (the
/// Root only tries: no browser on a Linux without a display, or under a service). Now the address goes up alone, as one
/// row the terminal wraps, so a copy is one piece; here exactly four rows' worth, the case where an erase after it would
/// take its last character.
#[test]
fn the_sign_in_address_goes_up_whole() {
    let (mut a, _r, _rx) = live();
    let head = "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_x&state=";
    let url = format!("{head}{}", "s".repeat(400 - head.len()));
    enter(&mut a, "/login openai-chatgpt");
    a.handle(Ev::Setup { op: Op::Login, result: Ok(json!({"url": url, "expires_in_s": 600})) });
    assert!(matches!(a.t.blocks.back().map(|b| &b.kind), Some(Kind::Copy(u)) if *u == url));
    let mut out = Vec::new();
    a.render(&mut out).unwrap();
    let screen = terminal(&out);
    assert!(screen.lines().any(|l| l == url), "{screen}");
    assert!(screen.contains("The Root tries to open this address") && !screen.contains("the Root opened it"), "{screen}");
    assert!(screen.contains('┌'), "the input box is drawn below it: {screen}");
}

/// The §4.3 review (S4): the fallback estimate's spend is the ledger's gate-scope split at the close minus the one at the
/// start. A new owner day in between resets the split; when the change then spends more than the split held at its
/// start, the difference passed for its spend (an under-count). The App now hands the track the ledger's
/// `money.day_starts_at`, and a change kept across a new day has no spend.
#[test]
fn a_change_kept_across_the_owner_day_has_no_spend() {
    let at = |gate: i64, day: &str| {
        let Ev::Egress(mut v) = ledger(Some(gate)) else { unreachable!() };
        v["money"]["day_starts_at"] = json!(day);
        Ev::Egress(v)
    };
    let sha = "748f7cafcf3c3705921fb4162168e4d13504021e";
    for (close, want) in [("2026-11-02T00:00:00+07:00", None), ("2026-11-01T00:00:00+07:00", Some(35_938))] {
        let (mut a, _r, _rx) = live();
        a.handle(at(40_000, "2026-11-01T00:00:00+07:00"));
        session_c_start(&mut a, "j-000001", sha, "t1", &T1, C_T0);
        session_c_gate(&mut a, "j-000001", sha, C_T0);
        a.handle(at(75_938, close));
        assert_eq!(a.t.gates.last[0].musd, want, "{close}");
    }
}
