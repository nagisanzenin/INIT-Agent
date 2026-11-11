//! TUI-12 and TUI-13 through a pseudo-terminal (tests/pty_drive.py, stdlib only, `python3 -I`):
//! TTY mode end to end against the fixture owner socket, and the latency and load figures of
//! docs/tui.md §6. The pty driver's child (init-tui) is the only process it signals, by its pid.

mod common;

use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

struct Drive {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    pub pid: u32,
}

impl Drive {
    fn start(rh: &std::path::Path, args: &[&str]) -> Drive {
        Drive::start_in(rh, args, None)
    }
    /// The same with the TUI's cwd (the driver's) set to `cwd` (WIRE-009: the workspace).
    fn start_in(rh: &std::path::Path, args: &[&str], cwd: Option<&std::path::Path>) -> Drive {
        Drive::start_with(rh, args, cwd, &[])
    }
    /// The same with `INIT_*` variables for the TUI (the pty driver passes those on; v0.5.3).
    fn start_env(rh: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> Drive {
        Drive::start_with(rh, args, None, env)
    }
    fn start_with(rh: &std::path::Path, args: &[&str], cwd: Option<&std::path::Path>, env: &[(&str, &str)]) -> Drive {
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pty_drive.py");
        let mut cmd = Command::new("/usr/bin/python3");
        if let Some(c) = cwd {
            cmd.current_dir(c);
        }
        cmd.envs(env.iter().copied());
        let mut child = cmd
            .arg("-I")
            .arg(script)
            .arg(std::env::var("TUI13_BIN").unwrap_or_else(|_| BIN.to_string()))
            .arg(rh)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut l = String::new();
        out.read_line(&mut l).unwrap();
        let pid = l.trim().strip_prefix("pid ").unwrap().parse().unwrap();
        Drive { child, stdin, out, pid }
    }
    fn cmd(&mut self, c: Value) -> String {
        writeln!(self.stdin, "{c}").unwrap();
        let mut l = String::new();
        self.out.read_line(&mut l).unwrap();
        l.trim().to_string()
    }
    fn ok(&mut self, c: Value) {
        let r = self.cmd(c.clone());
        assert_eq!(r, "ok", "{c}: {r}");
    }
    fn exit(&mut self, secs: u64) -> Value {
        let r = self.cmd(json!(["exit", secs]));
        assert_eq!(r, "ok", "exit: {r}");
        let mut l = String::new();
        self.out.read_line(&mut l).unwrap();
        let _ = self.child.wait();
        serde_json::from_str(&l).unwrap()
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        let _ = self.child.kill(); // our own child (the driver), by its handle
        let _ = self.child.wait();
    }
}

/// `out` without its escape sequences (CSI `ESC [ … final`, OSC `ESC ] … ST`, and two-byte ones).
fn plain(out: &str) -> String {
    let mut s = String::new();
    let mut it = out.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\u{1b}' {
            s.push(c);
            continue;
        }
        match it.next() {
            Some('[') => while it.next().is_some_and(|c| !('\u{40}'..='\u{7e}').contains(&c)) {},
            Some(']') => while let Some(c) = it.next() {
                if c == '\u{7}' || (c == '\u{1b}' && it.next_if_eq(&'\\').is_some()) {
                    break;
                }
            },
            _ => {}
        }
    }
    s
}

/// The `--latency-report` lines from the TUI's output. v0.6.0 (U1): the first one shares its line with
/// the restore's escape sequences; it was dropped, so TUI-13's keystroke check passed on "".
fn report(out: &str) -> Vec<String> {
    let at = |l: &str| l.find("init-tui latency ").or_else(|| l.find("init-tui first_paint_ms"));
    out.split(['\r', '\n']).filter_map(|l| at(l).map(|i| l[i..].to_string())).collect()
}

fn field(line: &str, k: &str) -> u64 {
    line.split_whitespace().find_map(|w| w.strip_prefix(&format!("{k}="))).map(|v| v.trim_end_matches("us").parse::<i64>().unwrap_or(-1).max(0) as u64).unwrap_or(0)
}

#[test]
fn tui12_tty_session_through_a_pty() {
    let fx = Fixture::start("t12");
    fx.emit(json!({"boot_seq": 1, "kind": "text", "t": "display", "text": "earlier reply\n"}));
    let mut d = Drive::start(&fx.rh, &["--latency-report"]);
    d.ok(json!(["wait", "root ok", 10]));
    d.ok(json!(["wait", "earlier reply", 5]));
    // type and send; the echo and the reply stream in
    d.ok(json!(["mark"]));
    d.ok(json!(["typing", "hello", 0.02]));
    d.ok(json!(["type", "\r"]));
    d.ok(json!(["wait", "fx: hello", 10]));
    // a tool call, then the transcript view: expand it, leave
    fx.emit(json!({"boot_seq": 1, "call_id": "c1", "kind": "tool_start", "name": "bash", "t": "display", "text": "cat SELF.md"}));
    fx.emit(json!({"boot_seq": 1, "call_id": "c1", "detail": "line 1 of the output", "kind": "tool_end", "name": "bash", "ok": true, "t": "display", "text": "exit 0, 96 lines"}));
    d.ok(json!(["wait", "exit 0, 96 lines", 5]));
    d.ok(json!(["mark"]));
    d.ok(json!(["type", "\u{f}"]));
    d.ok(json!(["wait", "\u{1b}[?1049h", 5]));
    d.ok(json!(["wait", "transcript", 5]));
    d.ok(json!(["type", "\r"]));
    d.ok(json!(["wait", "line 1 of the output", 5]));
    d.ok(json!(["type", "q"]));
    d.ok(json!(["wait", "\u{1b}[?1049l", 5]));
    // resize 80 → 120 → 60
    d.ok(json!(["resize", 40, 120]));
    d.ok(json!(["sleep", 0.3]));
    d.ok(json!(["resize", 24, 60]));
    d.ok(json!(["sleep", 0.3]));
    d.ok(json!(["mark"]));
    // Ctrl-C: interrupt; again within 2 s: quit, the terminal restored
    d.ok(json!(["type", "\u{3}"]));
    d.ok(json!(["wait", "interrupt sent", 5]));
    fx.wait_for(5, "interrupt", |s| s.received.iter().any(|r| r.frame["t"] == "interrupt"));
    d.ok(json!(["type", "\u{3}"]));
    let s = d.exit(10);
    assert_eq!(s["exit"], 0, "{}", s["output"]);
    assert_eq!(s["termios_same"], true, "the terminal modes are restored");
    let out = s["output"].as_str().unwrap();
    assert!(out.contains("\u{1b}[?2004h") && out.contains("\u{1b}[?2004l"), "bracketed paste on, then off");
    assert_eq!(fx.attach_frames("detach").len(), 1);
    assert_eq!(fx.attach_frames("interrupt").len(), 1);
    assert_eq!(fx.received().iter().filter(|r| r.frame["t"] == "line").count(), 1);
    for l in report(out) {
        eprintln!("TUI-12 {l}");
    }
    cleanup(&fx.dir);
}

/// STEER: the kernel's `state` frame with the steer lists (supervise.md §4.6).
fn steer_state(busy: bool, pending: &[u64], seen: &[u64], retracted: &[u64]) -> Value {
    json!({"busy": busy, "level": 0, "members": 0, "mode": "normal", "queued": pending.len(), "sha12": "3f9c0a1b2c4d", "slot": "running",
        "steer_pending": pending, "steer_retracted": retracted, "steer_seen": seen, "t": "state"})
}

/// Waits until the fixture received a frame matching `f`.
fn got(fx: &Fixture, what: &str, f: impl Fn(&Value) -> bool) {
    fx.wait_for(10, what, |s| s.received.iter().any(|r| f(&r.frame)));
}

/// STEER (tui.md §3.7.1) end to end through a pty, the test playing the kernel behind the fixture
/// owner socket: a line typed during a long bash call waits in the tray with "after bash: …" and the
/// running call is NOT marked `? no result`; the body's ack moves it into the transcript as `· seen`;
/// Tab queues the box as `/later` (the next task); Up takes back a line not yet read (its text returns
/// to the box); Esc with a steer pending sends `interrupt{then:"continue"}`, Esc with none a plain one.
#[test]
fn steer_tray_seen_tab_retract_and_esc_through_a_pty() {
    let fx = Fixture::start("steer");
    fx.state().auto_echo = false;
    let mut d = Drive::start(&fx.rh, &[]);
    d.ok(json!(["wait", "root ok", 10]));
    fx.emit(steer_state(false, &[], &[], &[]));

    // the run starts with a long bash call
    d.ok(json!(["typing", "fix the flaky test", 0.005]));
    d.ok(json!(["type", "\r"]));
    got(&fx, "line 1", |f| f["t"] == "line" && f["text"] == "fix the flaky test");
    fx.emit(json!({"seq": 1, "t": "echo", "text": "fix the flaky test"}));
    fx.emit(steer_state(true, &[1], &[], &[]));
    fx.emit(steer_state(true, &[], &[1], &[]));
    fx.emit(json!({"boot_seq": 1, "call_id": "c1", "kind": "tool_start", "name": "bash", "t": "display", "text": "cargo test -p init-root"}));
    d.ok(json!(["wait", "cargo test -p init-root", 5]));

    // a steer typed while it runs: the tray says when it will be read; the call keeps running
    d.ok(json!(["mark"]));
    d.ok(json!(["typing", "rename the test too", 0.005]));
    d.ok(json!(["type", "\r"]));
    got(&fx, "the steer", |f| f["t"] == "line" && f["text"] == "rename the test too");
    fx.emit(json!({"seq": 2, "t": "echo", "text": "rename the test too"}));
    fx.emit(steer_state(true, &[2], &[1], &[]));
    d.ok(json!(["wait", "after bash: cargo test", 5]));
    d.ok(json!(["sleep", 0.3]));
    // the batch ends, the body acks seq 2: the steer is in the transcript, marked seen
    d.ok(json!(["mark"]));
    fx.emit(json!({"boot_seq": 1, "call_id": "c1", "kind": "tool_end", "name": "bash", "ok": true, "t": "display", "text": "exit 0, 214 passed"}));
    fx.emit(steer_state(true, &[], &[1, 2], &[]));
    d.ok(json!(["wait", "· seen", 5])); // `rename the test too` then the dim suffix

    // Tab: the box goes out as `/later`, shown as the next task
    d.ok(json!(["mark"]));
    d.ok(json!(["typing", "then update the changelog", 0.005]));
    d.ok(json!(["type", "\t"]));
    got(&fx, "the follow-up", |f| f["t"] == "line" && f["text"] == "/later then update the changelog");
    fx.emit(json!({"seq": 3, "t": "echo", "text": "then update the changelog"}));
    fx.emit(steer_state(true, &[3], &[1, 2], &[]));
    d.ok(json!(["wait", "next task", 5]));

    // Up on the empty box: take it back (the kernel still holds it); its text returns to the box
    d.ok(json!(["mark"]));
    d.ok(json!(["type", "\u{1b}[A"]));
    got(&fx, "the retract", |f| f["t"] == "retract" && f["seq"] == 3);
    fx.emit(steer_state(true, &[], &[1, 2], &[3]));
    fx.emit(json!({"level": "info", "t": "notice", "text": "[kernel] taken back: message 3 will not be read", "ts": "x"}));
    d.ok(json!(["wait", "taken back: it was not read", 5]));
    d.ok(json!(["type", "\u{15}"])); // Ctrl-U clears the restored text

    // Esc with a steer pending: interrupt and steer
    d.ok(json!(["mark"]));
    fx.emit(json!({"boot_seq": 1, "call_id": "c2", "kind": "tool_start", "name": "bash", "t": "display", "text": "sleep 600"}));
    d.ok(json!(["typing", "stop, use nextest instead", 0.005]));
    d.ok(json!(["type", "\r"]));
    got(&fx, "the urgent steer", |f| f["t"] == "line" && f["text"] == "stop, use nextest instead");
    fx.emit(json!({"seq": 4, "t": "echo", "text": "stop, use nextest instead"}));
    fx.emit(steer_state(true, &[4], &[1, 2], &[3]));
    d.ok(json!(["wait", "after bash: sleep 600", 5]));
    d.ok(json!(["type", "\u{1b}"]));
    got(&fx, "interrupt then continue", |f| f["t"] == "interrupt" && f["then"] == "continue");
    d.ok(json!(["wait", "your note goes in now", 5]));
    // the body aborts the call, then reads the steer and continues
    fx.emit(json!({"boot_seq": 1, "call_id": "c2", "kind": "tool_end", "name": "bash", "ok": false, "t": "display", "text": "aborted after 3 s; process group killed"}));
    fx.emit(json!({"boot_seq": 1, "kind": "info", "t": "display", "text": "interrupted · continuing with your note"}));
    fx.emit(steer_state(true, &[], &[1, 2, 4], &[3]));
    d.ok(json!(["wait", "· seen", 5]));
    // Esc with nothing pending: a plain interrupt
    d.ok(json!(["sleep", 1.1]));
    d.ok(json!(["type", "\u{1b}"]));
    fx.wait_for(10, "a plain interrupt", |s| s.received.iter().filter(|r| r.frame["t"] == "interrupt").count() == 2);
    fx.emit(steer_state(false, &[], &[1, 2, 4], &[3]));

    d.ok(json!(["type", "\u{3}"]));
    d.ok(json!(["type", "\u{3}"]));
    let s = d.exit(10);
    assert_eq!(s["exit"], 0, "{}", s["output"]);
    let out = s["output"].as_str().unwrap();
    assert!(!out.contains("no result"), "a steer never marks a running call `? no result`");
    let ints: Vec<Value> = fx.received().into_iter().filter(|r| r.frame["t"] == "interrupt").map(|r| r.frame).collect();
    assert_eq!(ints[..2], [json!({"t": "interrupt", "then": "continue"}), json!({"t": "interrupt"})], "Esc with a steer, then Esc with none (then the Ctrl-C that quits)");
    let lines: Vec<String> = fx.received().iter().filter(|r| r.frame["t"] == "line").map(|r| r.frame["text"].as_str().unwrap().to_string()).collect();
    assert_eq!(lines, ["fix the flaky test", "rename the test too", "/later then update the changelog", "stop, use nextest instead"]);
    cleanup(&fx.dir);
}

/// STEER in line mode (`--plain`, no animation): a line echoed while the agent works prints
/// `[steer queued] …`, then `[steer seen] …` once the kernel reports the body's ack; a taken-back
/// line prints `[steer retracted] …`.
#[test]
fn steer_lines_in_line_mode() {
    let fx = Fixture::start("steer-line");
    fx.state().auto_echo = false;
    let st = fx.st.clone();
    let kernel = std::thread::spawn(move || {
        let wait = |text: &str| {
            let t = Instant::now();
            while !lock(&st).received.iter().any(|r| r.frame["t"] == "line" && r.frame["text"] == text) {
                assert!(t.elapsed() < Duration::from_secs(10), "no line {text}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait("first");
        emit(&mut lock(&st), json!({"seq": 1, "t": "echo", "text": "first"}));
        emit(&mut lock(&st), steer_state(true, &[], &[1], &[]));
        wait("second");
        emit(&mut lock(&st), json!({"seq": 2, "t": "echo", "text": "second"}));
        emit(&mut lock(&st), json!({"seq": 3, "t": "echo", "text": "third"}));
        emit(&mut lock(&st), steer_state(true, &[2, 3], &[1], &[]));
        emit(&mut lock(&st), steer_state(true, &[2], &[1], &[3]));
        emit(&mut lock(&st), steer_state(true, &[], &[1, 2], &[3]));
        emit(&mut lock(&st), json!({"boot_seq": 1, "kind": "text", "t": "display", "text": "ok, both\n"}));
        emit(&mut lock(&st), steer_state(false, &[], &[1, 2], &[3]));
    });
    let o = run(&fx.rh, &["--plain", "--wait-idle", "--timeout", "20"], "first\nsecond\n/later third\n", 30);
    kernel.join().unwrap();
    let out = text(&o);
    let lines: Vec<&str> = out.lines().collect();
    let at = |s: &str| lines.iter().position(|l| *l == s).unwrap_or_else(|| panic!("no line {s:?} in:\n{out}"));
    assert!(at("> first") < at("[steer queued] second"), "{out}");
    assert!(at("[next task queued] third") < at("[steer retracted] third"), "{out}");
    assert!(at("[steer retracted] third") < at("[steer seen] second"), "{out}");
    assert!(at("[steer seen] second") < at("ok, both"), "{out}");
    cleanup(&fx.dir);
}

/// WIRE-009 in TTY mode: the workspace in the status bar, `/undo` and `/full on` with the Root's
/// typed confirmation (the hint names the phrase, the next Enter answers it), then `FULL`.
#[test]
fn wire9_tty_undo_and_full_with_confirmations() {
    let fx = Fixture::start("w9-tty");
    fx.state().access = Some(access_view(None, false));
    let proj = fx.dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let mut d = Drive::start_in(&fx.rh, &[], Some(&proj));
    d.ok(json!(["wait", "root ok", 10]));
    fx.wait_for(10, "workspace.set", |s| s.access.as_ref().is_some_and(|a| a["workspace"].is_string()));
    d.ok(json!(["wait", "/proj", 10])); // the workspace in the status bar
    d.ok(json!(["mark"]));
    d.ok(json!(["typing", "/undo", 0.01]));
    d.ok(json!(["type", "\r"]));
    d.ok(json!(["wait", "type confirm and press Enter", 10]));
    d.ok(json!(["typing", "confirm", 0.01]));
    d.ok(json!(["type", "\r"]));
    d.ok(json!(["wait", "/undo: restored snapshot s1", 10]));
    d.ok(json!(["mark"]));
    d.ok(json!(["typing", "/full on", 0.01]));
    d.ok(json!(["type", "\r"]));
    d.ok(json!(["wait", "type confirm and press Enter", 10]));
    d.ok(json!(["typing", "confirm", 0.01]));
    d.ok(json!(["type", "\r"]));
    d.ok(json!(["wait", "FULL", 10]));
    d.ok(json!(["type", "\u{3}"]));
    d.ok(json!(["type", "\u{3}"]));
    let s = d.exit(10);
    assert_eq!(s["exit"], 0, "{}", s["output"]);
    let undos: Vec<_> = fx.received().iter().filter(|r| r.frame["cmd"] == "undo").map(|r| r.frame["args"].clone()).collect();
    assert_eq!(undos, [json!({}), json!({"confirm": "confirm"})]);
    assert_eq!(fx.state().access.as_ref().unwrap()["full"], true);
    assert_eq!(fx.received().iter().filter(|r| r.frame["t"] == "line").count(), 0, "no access line reached the attach channel");
    cleanup(&fx.dir);
}

fn flood(fx: &Fixture, per_sec: u64, secs: f64, label: &str) -> u64 {
    let n = (per_sec as f64 * secs) as u64;
    let start = Instant::now();
    for i in 0..n {
        let due = start + Duration::from_secs_f64(i as f64 / per_sec as f64);
        if let Some(w) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(w);
        }
        let text = if i % 20 == 19 { format!("{label}{i}\n") } else { format!("{label}{i} ") };
        fx.emit(json!({"boot_seq": 1, "kind": "text", "t": "display", "text": text}));
    }
    n
}

/// The TUI under the driver's shell (`pgrep -P`, read-only).
fn tui_pid(shell: u32) -> u32 {
    let t = Instant::now();
    loop {
        let o = Command::new("/usr/bin/pgrep").args(["-P", &shell.to_string()]).output().unwrap();
        if let Some(p) = String::from_utf8_lossy(&o.stdout).split_whitespace().next().and_then(|p| p.parse().ok()) {
            return p;
        }
        assert!(t.elapsed() < Duration::from_secs(5), "no init-tui under the shell {shell}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn cpu_secs(pid: u32) -> f64 {
    // read-only: `ps` sends no signal
    let o = Command::new("/bin/ps").args(["-o", "time=", "-p", &pid.to_string()]).output().unwrap();
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    let (m, sec) = s.split_once(':').unwrap_or(("0", "0"));
    m.parse::<f64>().unwrap_or(0.0) * 60.0 + sec.parse::<f64>().unwrap_or(0.0)
}

fn rss_kib(pid: u32) -> u64 {
    let o = Command::new("/bin/ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(0)
}

/// One TUI session against a fresh fixture: `body` drives it; returns the `--latency-report` lines.
fn session(name: &str, prefill: usize, body: impl FnOnce(&Fixture, &mut Drive)) -> Vec<String> {
    let fx = Fixture::start(name);
    if prefill > 0 {
        let mut st = fx.state();
        let pad = "x".repeat(100);
        while st.ring.iter().map(String::len).sum::<usize>() < prefill && st.ring.len() < 2000 {
            let i = st.ring.len();
            emit(&mut st, json!({"boot_seq": 1, "kind": "text", "t": "display", "text": format!("replay {i} {pad}\n")}));
        }
    }
    let mut d = Drive::start(&fx.rh, &["--latency-report"]);
    d.ok(json!(["wait", "root ok", 10]));
    body(&fx, &mut d);
    d.ok(json!(["sleep", 0.5]));
    d.ok(json!(["type", "\u{3}"]));
    d.ok(json!(["type", "\u{3}"]));
    let s = d.exit(20);
    assert_eq!(s["exit"], 0);
    let r = report(s["output"].as_str().unwrap());
    let attaches = fx.attach_frames("attach").len();
    assert_eq!(attaches, 1, "{name}: one attach, no reconnect");
    cleanup(&fx.dir);
    r
}

fn line_of<'a>(r: &'a [String], k: &str) -> &'a str {
    r.iter().find(|l| l.contains(k)).map(String::as_str).unwrap_or("")
}

/// TUI-13 (full tier): `cargo test --offline --test tty -- --ignored`. Prints the measurements and
/// checks them against docs/tui.md §6, times `TUI13_SLACK` (default 1.0; a debug build or a loaded
/// machine may need more). `TUI13_BIN` picks the binary (e.g. target/release/init-tui).
#[test]
#[ignore]
fn tui13_latency_and_load() {
    let slack: f64 = std::env::var("TUI13_SLACK").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let ms = |us: u64| us as f64 / 1000.0;
    let mut fails = Vec::new();
    let mut check = |ok: bool, what: String| {
        eprintln!("TUI-13 {} {what}", if ok { "PASS" } else { "MISS" });
        if !ok {
            fails.push(what);
        }
    };
    // A: keystrokes every 40 ms while a reply streams at 200 frames/s
    let a = session("t13a", 0, |fx, d| {
        std::thread::scope(|s| {
            let h = s.spawn(|| flood(fx, 200, 3.0, "a"));
            d.ok(json!(["typing", "the quick brown fox jumps over the lazy dog", 0.04]));
            h.join().unwrap();
        });
    });
    let (k, f) = (line_of(&a, "keystroke->flush"), line_of(&a, "frame->flush"));
    check(!k.is_empty() && ms(field(k, "p50")) <= 4.0 * slack && ms(field(k, "p99")) <= 16.0 * slack, format!("keystroke p50 ≤ 4 ms, p99 ≤ 16 ms: {k}"));
    check(!f.is_empty() && ms(field(f, "p99")) <= 16.0 * slack, format!("frame p99 ≤ 16 ms at 200 frames/s: {f}"));
    // B: 2,000 frames/s
    let b = session("t13b", 0, |fx, _| {
        flood(fx, 2000, 3.0, "b");
    });
    let f = line_of(&b, "frame->flush");
    check(ms(field(f, "p99")) <= 33.0 * slack, format!("frame p99 ≤ 33 ms at 2,000 frames/s: {f}"));
    // C: first paint with a full 256 KiB replay; idle CPU; 50,000 blocks
    let mut idle = 0.0;
    let mut rss = 0;
    let c = session("t13c", 256 * 1024 - 200, |fx, d| {
        d.ok(json!(["sleep", 1.0]));
        let pid = tui_pid(d.pid);
        let c0 = cpu_secs(pid);
        d.ok(json!(["sleep", 5.0]));
        idle = (cpu_secs(pid) - c0) / 5.0 * 100.0;
        for i in 0..50_000u64 {
            let mut st = fx.state();
            emit(&mut st, json!({"boot_seq": 1, "kind": "info", "t": "display", "text": format!("block {i}")}));
        }
        d.ok(json!(["sleep", 3.0]));
        rss = rss_kib(pid);
    });
    let sum = line_of(&c, "first_paint_ms");
    check(field(sum, "first_paint_ms") as f64 <= 150.0 * slack, format!("first paint ≤ 150 ms with a full replay: {sum}"));
    check(idle < 0.5, format!("idle CPU < 0.5% of a core: {idle:.2}%"));
    check(rss / 1024 <= 64, format!("RSS ≤ 64 MiB with 50,000 blocks: {} MiB", rss / 1024));
    // D: 5,000 frames/s for 10 s (the doc's 60 s run is the same loop, longer)
    let secs: f64 = std::env::var("TUI13_FLOOD_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let dd = session("t13d", 0, |fx, _| {
        flood(fx, 5000, secs, "d");
    });
    let sum = line_of(&dd, "first_paint_ms");
    check(field(sum, "disconnects") == 0, format!("0 disconnects at 5,000 frames/s for {secs} s: {sum}; {}", line_of(&dd, "frame->flush")));
    assert!(fails.is_empty(), "TUI-13 misses: {fails:#?}");
}

/// v0.5.3 (the v0.5.2 post-release review, finding 4): the quit line said "run init-agent to come back",
/// a bare command that a fresh Mac does not find (~/.local/bin is not on its PATH). It names the
/// launcher by its path (the launcher passes it in INIT_AGENT_LAUNCHER), as `~/…` under HOME, with
/// INIT_ROOT_HOME= in front for a ROOT_HOME that is not ~/.init-root.
#[test]
fn the_quit_line_names_the_launcher_by_its_path() {
    let fx = Fixture::start("quit-path");
    let home = fx.rh.parent().unwrap(); // the pty driver's HOME
    let launcher = home.join("apps/bin/init-agent"); // not install.sh's default: the TUI must print the one it was given
    let mut d = Drive::start_env(&fx.rh, &[], &[("INIT_AGENT_LAUNCHER", launcher.to_str().unwrap())]);
    d.ok(json!(["wait", "root ok", 10]));
    d.ok(json!(["type", "\u{4}"])); // Ctrl-D on an empty box: quit
    let s = d.exit(10);
    assert_eq!(s["exit"], 0, "{}", s["output"]);
    let out = s["output"].as_str().unwrap();
    let flat = plain(out).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("init-agent closed."), "{out}");
    // the TUI quotes a path that needs it (app.rs `shq`): the main checkout's path holds a space ("INIT Agent")
    let rh = fx.rh.display().to_string();
    let rh = if rh.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._+-,:@%=".contains(&c)) { rh } else { format!("'{}'", rh.replace('\'', "'\\''")) };
    assert!(flat.contains(&format!("run INIT_ROOT_HOME={rh} ~/apps/bin/init-agent to come back")), "{flat}");
    assert!(!flat.contains("run init-agent"), "{flat}");
    cleanup(&fx.dir);
}

// ---------------------------------------------------------------------------------------------
// v0.6.0 (U1, the v0.5.6 user session): an init-tui left after its terminal closed ran at 100 % CPU
// for days and ignored SIGTERM until SIGKILL. crossterm 0.29's reader retries a read that gives 0 or
// EIO for ever (term.rs `wait_tty`), and SIGTERM and SIGHUP only queued an event for a main loop that
// could be stuck. Every way out is now bounded (term.rs `exit_within`).
// ---------------------------------------------------------------------------------------------

/// Whether `pid` is still an init-tui (`ps`, read-only); a zombie has ended.
fn tui_alive(pid: u32) -> bool {
    let o = Command::new("/bin/ps").args(["-o", "stat=,comm=", "-p", &pid.to_string()]).output().unwrap();
    let s = String::from_utf8_lossy(&o.stdout);
    let s = s.trim();
    !s.is_empty() && !s.starts_with('Z') && s.contains("init-tui")
}

/// Kills, on drop, the TUI `pid` if it is still there: our own process (the pty driver's shell
/// started it), by its held pid, checked to still be an init-tui. A failing test leaves no process.
struct Reap(u32);

impl Drop for Reap {
    fn drop(&mut self) {
        if tui_alive(self.0) {
            let _ = Command::new("/bin/kill").args(["-s", "KILL", &self.0.to_string()]).status();
        }
    }
}

/// Our own TUI `pid`, sent `sig` (`TERM`, `HUP`) by its pid.
fn signal(pid: u32, sig: &str) {
    assert!(Command::new("/bin/kill").args(["-s", sig, &pid.to_string()]).status().unwrap().success());
}

/// Waits up to `secs` for the TUI `pid` to end: how long it took (None: it did not) and the CPU
/// seconds it used since the reading `c0` (its last reading before it ended).
fn ends_within(pid: u32, c0: f64, secs: f64) -> (Option<f64>, f64) {
    let t = Instant::now();
    let mut cpu = c0;
    while t.elapsed().as_secs_f64() < secs {
        if !tui_alive(pid) {
            return (Some(t.elapsed().as_secs_f64()), cpu - c0);
        }
        cpu = cpu.max(cpu_secs(pid));
        std::thread::sleep(Duration::from_millis(20));
    }
    (None, cpu - c0)
}

const SHELL_IGNORES_HUP: (&str, &str) = ("PTY_DRIVE_SHELL_IGNORES_HUP", "1");

/// A terminal that goes away ends the TUI within 3 s, with under 0.5 s of CPU on the way: it closes
/// (the shell, the session leader, dies of its SIGHUP; the kernel revokes the terminal and sends the
/// TUI SIGHUP); it closes and the shell lives on (no signal reaches the TUI, only the hang-up: before,
/// the input thread spun until a render failed, about 1.4 s); the shell is killed with the terminal
/// open (revoked, SIGHUP).
#[test]
fn a_terminal_that_goes_away_ends_the_tui_without_spinning() {
    for (name, action, env) in [("gone-close", "hangup", None), ("gone-quiet", "hangup", Some(SHELL_IGNORES_HUP)), ("gone-revoke", "revoke", None)] {
        let fx = Fixture::start(name);
        let mut d = Drive::start_env(&fx.rh, &[], env.as_slice());
        d.ok(json!(["wait", "root ok", 10]));
        let pid = tui_pid(d.pid);
        let _reap = Reap(pid);
        let c0 = cpu_secs(pid);
        d.ok(json!([action]));
        let (took, cpu) = ends_within(pid, c0, 3.0);
        eprintln!("U1 {name}: ended after {took:?} s with {cpu:.2} s of CPU");
        assert!(took.is_some(), "{name}: the TUI outlived its terminal by 3 s ({cpu:.2} s of CPU)");
        assert!(cpu < 0.5, "{name}: {cpu:.2} s of CPU on the way out: it spun");
        let _ = d.exit(5);
        assert_eq!(fx.attach_frames("detach").len(), 1, "{name}: it detached");
        cleanup(&fx.dir);
    }
}

/// The v0.5.6 case itself, reproduced: a resize sends the cursor-position query and the main loop
/// waits in crossterm's reader for the answer (`App::resize`); the terminal closes first. Before, the
/// main loop then spun in crossterm's read loop for ever, holding its event lock (`sample`:
/// App::resize → cursor::position → try_read → read), and never handled the SIGHUP or the SIGTERM
/// queued for it: 3 s of CPU in 3 s, still there 7 s after SIGTERM. Now the hang-up is seen without
/// crossterm and `exit_now` ends the process after `GONE_GRACE`: with the shell living on (no signal at
/// all); with the shell gone and SIGTERM sent at once (the owner's orphan, parent launchd); and with
/// SIGTERM first, whose longer `QUIT_GRACE` must not delay the hang-up's (a mutation check found that).
#[test]
fn a_terminal_closed_during_the_cursor_query_ends_the_tui() {
    for (name, env, term) in [("cq-quiet", Some(SHELL_IGNORES_HUP), ""), ("cq-term", None, "after"), ("cq-term-first", None, "before")] {
        let fx = Fixture::start(name);
        let mut d = Drive::start_env(&fx.rh, &[], env.as_slice());
        d.ok(json!(["wait", "root ok", 10]));
        let pid = tui_pid(d.pid);
        let _reap = Reap(pid);
        d.ok(json!(["cpr", false]));
        d.ok(json!(["mark"]));
        d.ok(json!(["resize", 30, 100]));
        d.ok(json!(["wait", "\u{1b}[6n", 5])); // the main loop now waits for the answer
        if term == "before" {
            signal(pid, "TERM");
        }
        d.ok(json!(["sleep", 0.2]));
        let c0 = cpu_secs(pid);
        d.ok(json!(["hangup"]));
        if term == "after" {
            signal(pid, "TERM");
        }
        let (took, cpu) = ends_within(pid, c0, 3.0);
        eprintln!("U1 {name}: ended after {took:?} s with {cpu:.2} s of CPU");
        assert!(took.is_some(), "{name}: the TUI outlived its terminal by 3 s ({cpu:.2} s of CPU)");
        assert!(cpu < 0.5, "{name}: {cpu:.2} s of CPU on the way out: it spun");
        let _ = d.exit(5);
        cleanup(&fx.dir);
    }
}

/// SIGTERM and SIGHUP with the terminal still there: the goodbye line, `detach`, exit 0 and the
/// terminal modes as before (docs/tui.md §4.2, §5), within 3 s.
#[test]
fn sigterm_and_sighup_restore_the_terminal_and_exit_0() {
    for sig in ["TERM", "HUP"] {
        let fx = Fixture::start(&format!("sig-{sig}"));
        let mut d = Drive::start(&fx.rh, &[]);
        d.ok(json!(["wait", "root ok", 10]));
        let pid = tui_pid(d.pid);
        let _reap = Reap(pid);
        signal(pid, sig);
        let s = d.exit(3);
        assert_eq!(s["exit"], 0, "SIG{sig}: {}", s["output"]);
        assert_eq!(s["termios_same"], true, "SIG{sig}: the terminal modes are restored");
        let out = s["output"].as_str().unwrap();
        assert!(plain(out).contains("init-agent closed."), "SIG{sig}: the goodbye line: {out}");
        assert!(out.contains("\u{1b}[?2004l"), "SIG{sig}: bracketed paste off");
        assert_eq!(fx.attach_frames("detach").len(), 1, "SIG{sig}: it detached");
        cleanup(&fx.dir);
    }
}

/// A terminal that stops reading (a hung terminal app): the TUI's writes block once the line's buffer
/// is full, with the main loop inside one. Before, SIGTERM then waited for the terminal for ever (it
/// took SIGKILL); now the process ends after `QUIT_GRACE` plus `exit_now`'s 300 ms with the terminal
/// modes put back (the escape sequences cannot be written: the terminal does not read them).
#[test]
fn sigterm_ends_the_tui_when_its_terminal_stops_reading() {
    let fx = Fixture::start("sig-stall");
    let mut d = Drive::start(&fx.rh, &[]);
    d.ok(json!(["wait", "root ok", 10]));
    let pid = tui_pid(d.pid);
    let _reap = Reap(pid);
    d.ok(json!(["stall", true]));
    let pad = "y".repeat(100);
    for i in 0..3000 {
        fx.emit(json!({"boot_seq": 1, "kind": "text", "t": "display", "text": format!("line {i} {pad}\n")}));
    }
    d.ok(json!(["sleep", 1.0])); // the main loop is now blocked in a write
    assert!(tui_alive(pid));
    signal(pid, "TERM");
    let (took, _) = ends_within(pid, 0.0, 3.0);
    eprintln!("U1 sig-stall: ended after {took:?} s");
    assert!(took.is_some(), "SIGTERM did not end a TUI whose terminal stopped reading");
    let s = d.exit(5); // the terminal reads again: the shell's line after the TUI
    assert_eq!(s["exit"], 0, "{}", s["shell_exit"]);
    assert_eq!(s["termios_same"], true, "the terminal modes are restored");
    cleanup(&fx.dir);
}

/// Line mode (`--plain`) on a terminal ends on SIGTERM and SIGHUP (detach, exit 0) and on a terminal
/// that hangs up (stdin EOF, the shell living on), within 3 s and without spinning.
#[test]
fn line_mode_ends_on_sigterm_sighup_and_a_hang_up() {
    for (name, how, env) in [("line-term", "TERM", None), ("line-hup", "HUP", None), ("line-gone", "hangup", Some(SHELL_IGNORES_HUP))] {
        let fx = Fixture::start(name);
        let mut d = Drive::start_env(&fx.rh, &["--plain"], env.as_slice());
        fx.wait_for(10, "attached", |s| !s.clients.is_empty());
        let pid = tui_pid(d.pid);
        let _reap = Reap(pid);
        let c0 = cpu_secs(pid);
        if how == "hangup" {
            d.ok(json!(["hangup"]));
        } else {
            signal(pid, how);
        }
        let (took, cpu) = ends_within(pid, c0, 3.0);
        assert!(took.is_some(), "{name}: line mode did not end within 3 s");
        assert!(cpu < 0.5, "{name}: {cpu:.2} s of CPU on the way out");
        let s = d.exit(5);
        if how != "hangup" {
            assert_eq!(s["exit"], 0, "{name}: {}", s["output"]);
        }
        assert_eq!(fx.attach_frames("detach").len(), 1, "{name}: it detached");
        cleanup(&fx.dir);
    }
}
