//! TTY mode (docs/tui.md §3.2, §3.4–§3.11): the main loop owns the state, the write half of the
//! attach connection and the terminal. It renders at most once per 8 ms when something changed;
//! finished blocks are printed once into the main screen and only the live region is redrawn.

use crate::access::{self, Out};
use crate::conn::{self, Ev, PollCmd};
use crate::input::Editor;
use crate::keys::{self, Action, View};
use crate::model::{self, Conn, EchoOut, Echoes, Feed, FeedOut, Info, Kind, OwnerSt, Transcript, Tray, TrayOut};
use crate::notice::{self, Class};
use crate::proto::{self, Frame, LineKind, Slash};
use crate::render::live::{self, Ui};
use crate::render::transcript::{self, ViewState};
use crate::render::Line;
use crate::setup;
use crate::{term, time};
use crossterm::QueueableCommand;
use crossterm::cursor::{MoveTo, MoveToColumn, MoveToPreviousLine, Show};
use crossterm::event::{self, Event};
use crossterm::terminal::{self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen};
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod pick; // TUI-PICKER: the picker's wiring (app/pick.rs)
#[cfg(test)]
mod fix_tests; // TUI-FIX (v0.5.1): the user sessions' defects, through the real App

pub struct Opts {
    pub root_home: PathBuf,
    pub replay: bool,
    pub verbose: bool,
    pub latency: bool,
    pub no_color: bool,
    /// ADR-009: the cwd sent as the workspace at the first attach, and `--full`; ADR-012:
    /// `--workspace` confines this session to the workspace.
    pub cwd: Option<String>,
    pub full: bool,
    pub workspace: bool,
}

/// Latency samples (§6), in microseconds.
#[derive(Default, Debug)]
pub struct Latency {
    pub key: Vec<u32>,
    pub frame: Vec<u32>,
    pub first_paint_ms: Option<u64>,
    pub disconnects: u32,
    pub renders: u64,
}

fn pct(v: &mut [u32], p: f64) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v[i.min(v.len() - 1)]
}

impl Latency {
    pub(crate) fn push(v: &mut Vec<u32>, d: Duration) {
        if v.len() < 1_000_000 {
            v.push(d.as_micros().min(u32::MAX as u128) as u32);
        }
    }
    pub fn report(&mut self) -> String {
        let mut s = String::new();
        for (name, v) in [("keystroke->flush", &mut self.key), ("frame->flush", &mut self.frame)] {
            let n = v.len();
            let (p50, p90, p99, max) = (pct(v, 0.5), pct(v, 0.9), pct(v, 0.99), pct(v, 1.0));
            s.push_str(&format!("init-tui latency {name}: n={n} p50={p50}us p90={p90}us p99={p99}us max={max}us\n"));
        }
        s.push_str(&format!("init-tui first_paint_ms={} disconnects={} renders={}\n", self.first_paint_ms.map_or(-1, |v| v as i64), self.disconnects, self.renders));
        s
    }
}

pub struct App {
    pub o: Opts,
    tx: Sender<Ev>,
    poll: Sender<PollCmd>,
    cn: u64,
    writer: Option<UnixStream>,
    attempt: u32,
    retry_at: Option<Instant>,
    connecting: bool,
    pub feed: Feed,
    pub echoes: Echoes,
    pub t: Transcript,
    /// STEER: lines typed while the agent works, until the body reads them (§3.7.1).
    pub tray: Tray,
    /// STEER: the last Esc that interrupted and steered (a second Esc within 1 s just stops).
    esc_steer_at: Option<Instant>,
    pub ed: Editor,
    pub info: Info,
    pub verbose: bool,
    overlay: bool,
    view: Option<ViewState>,
    hint: Option<(String, Instant)>,
    ctrl_c_at: Option<Instant>,
    t0: Instant,
    pub w: u16,
    pub h: u16,
    prev: Vec<Line>,
    prev_cursor_row: usize,
    need_full: bool,
    dirty: bool,
    last_render: Option<Instant>,
    pub lat: Latency,
    pending_keys: Vec<Instant>,
    pending_frames: Vec<Instant>,
    malformed_at: Option<Instant>,
    pub exit: Option<i32>,
    unreachable_told: bool,
    ever_attached: bool,
    need_first_paint: bool,
    pub acc: access::Flow,
    /// UX-KEYMODEL: the first-run setup, `/key`, `/model` (crate::setup).
    pub setup: setup::Flow,
    /// The hidden key field: preallocated, never in the editor, the history or the transcript; zeroed.
    secret: Option<Vec<u8>>,
    /// TUI-OBSERVE: the transcript view's lineage panel (the Root's `lineage.tail`).
    lineage: crate::render::lineage::Panel,
    /// TUI-FIX (v0.5.1): `/panic` was typed; the next line must be `panic` to send it (§3.8).
    pub panic_ask: bool,
    /// TUI-FIX2: setup answers that arrived while `/panic` waited for its word; they run after it.
    panic_held: Vec<(setup::Op, Result<serde_json::Value, conn::ReqErr>)>,
    /// v0.5.3: the line whose `/word` the TUI did not know, held once ([`Slash::Ask`]); Enter on the
    /// same line again sends it.
    slash_asked: Option<String>,
    /// The §4.3 review (S1): the box was empty at some point after the Root's background-consent question showed, so
    /// a line in it now was typed after the question, not before (a `yes` meant for the agent).
    consent_fresh: bool,
}

/// One row that goes up into the scrollback. The §4.3 review (S3): a row wider than the terminal (a `Kind::Copy`: an
/// address or command to copy) is written whole, for the terminal to wrap, so a copy is one piece. What it covers below
/// is cleared first (the live region, redrawn in full after a commit), and nothing is cleared after it: at a width's
/// multiple the cursor waits on the last column, where an erase would take the last character.
fn write_up<W: Write>(out: &mut W, l: &Line, w: usize, no_color: bool) -> io::Result<()> {
    let whole = l.width() > w;
    if whole {
        out.queue(Clear(ClearType::FromCursorDown))?;
    }
    term::write_line(out, l, no_color)?;
    if !whole {
        out.queue(Clear(ClearType::UntilNewLine))?;
    }
    out.write_all(b"\r\n")
}

/// v0.5.1: `init-root <args>` as the owner types it in a terminal, the same form the Root prints
/// (`util::root_cmd_for`, root/crates/init-root/src/util.rs). `init-root` is not on the owner's PATH (only
/// `init-agent` is), so a bare `init-root …` fails with "zsh: command not found: init-root". The default
/// install (`$HOME/.init-root`) prints as `~/.init-root/bin/init-root <args>`; any other ROOT_HOME prints its
/// absolute binary with `INIT_ROOT_HOME=` in front, quoted when the path needs it.
pub fn root_cmd(root_home: &std::path::Path, home: Option<&str>, args: &str) -> String {
    let exe = if home.is_some_and(|h| root_home == std::path::Path::new(h).join(".init-root")) {
        "~/.init-root/bin/init-root".to_string()
    } else {
        format!("INIT_ROOT_HOME={} {}", shq(&root_home.display().to_string()), shq(&root_home.join("bin/init-root").display().to_string()))
    };
    if args.is_empty() { exe } else { format!("{exe} {args}") }
}

/// A word as the shell reads it back: as it is when plain, else in single quotes (the scripts' `shq`).
fn shq(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._+-,:@%=".contains(&c)) { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// Where install.sh puts the launcher by default (INIT_BIN_DIR, ~/.local/bin), for a TUI told nothing else.
pub const DEFAULT_AGENT: &str = "~/.local/bin/init-agent";

/// v0.5.3 (the v0.5.2 post-release review, finding 4): `init-agent` as the owner types it in a new
/// terminal. A bare `init-agent` fails on a fresh Mac, whose PATH lacks ~/.local/bin. The path is the
/// launcher's own (`launcher`: the `INIT_AGENT_LAUNCHER` scripts/init-agent sets when it starts the TUI)
/// when it is absolute and printable, else `init-agent` next to this binary (`exe`: install.sh puts
/// `init-tui` beside the launcher), else [`DEFAULT_AGENT`]; written `~/…` under HOME, with
/// `INIT_ROOT_HOME=` in front when the Root's home is not ~/.init-root ([`root_cmd`]'s rule, and
/// get.sh's `up_agent`).
pub fn agent_cmd(launcher: Option<&str>, exe: Option<&std::path::Path>, home: Option<&str>, root_home: &std::path::Path) -> String {
    let path = launcher.filter(|l| printable_abs(l)).map(str::to_string).or_else(|| {
        exe.and_then(std::path::Path::parent).and_then(|d| d.join("init-agent").to_str().map(str::to_string)).filter(|p| printable_abs(p))
    });
    let h = home.map(|h| h.trim_end_matches('/')).filter(|h| !h.is_empty());
    let shown = match (path, h) {
        (None, _) => DEFAULT_AGENT.to_string(),
        (Some(p), Some(h)) => match p.strip_prefix(h).and_then(|r| r.strip_prefix('/')).filter(|r| !r.is_empty()) {
            Some(rest) => format!("~/{}", shq(rest)),
            None => shq(&p),
        },
        (Some(p), None) => shq(&p),
    };
    if home.is_some_and(|h| root_home == std::path::Path::new(h).join(".init-root")) {
        shown
    } else {
        format!("INIT_ROOT_HOME={} {shown}", shq(&root_home.display().to_string()))
    }
}

fn printable_abs(p: &str) -> bool {
    p.starts_with('/') && !p.chars().any(char::is_control)
}

/// [`agent_cmd`] for this process, read once at startup ([`agent_sources`] of its environment and binary).
pub fn agent_cmd_here(home: Option<&str>, root_home: &std::path::Path) -> String {
    let (launcher, exe) = agent_sources(
        std::env::var("INIT_AGENT_LAUNCHER").ok(),
        std::env::var("INIT_BIN_DIR").ok(),
        || std::env::current_exe().ok(),
        root_home,
    );
    agent_cmd(launcher.as_deref(), exe.as_deref(), home, root_home)
}

/// Where [`agent_cmd`] takes the launcher's path from: `INIT_AGENT_LAUNCHER` (the launcher's own); for a
/// TUI started by hand, its own directory, except `ROOT_HOME/bin` (the TUI's last lookup place, where
/// install.sh puts no launcher); else `INIT_BIN_DIR`'s launcher (the installer's rule, shared with the Root's
/// lines); else nothing, and [`DEFAULT_AGENT`].
pub fn agent_sources(
    launcher: Option<String>,
    bin_dir: Option<String>,
    exe: impl FnOnce() -> Option<std::path::PathBuf>,
    root_home: &std::path::Path,
) -> (Option<String>, Option<std::path::PathBuf>) {
    if let Some(l) = launcher.filter(|l| printable_abs(l)) {
        return (Some(l), None);
    }
    if let Some(e) = exe().filter(|e| e.parent() != Some(root_home.join("bin").as_path())) {
        return (None, Some(e));
    }
    (bin_dir.filter(|d| printable_abs(d)).map(|d| format!("{}/init-agent", d.trim_end_matches('/'))), None)
}

/// TUI-FIX (v0.5.1 user session: "zsh: command not found: init-root"): how to start the Root, with
/// the binary where it really is ([`root_cmd`]).
pub fn start_hint(root_home: &std::path::Path, home: Option<&str>) -> String {
    start_hint_on(root_home, home, std::env::consts::OS)
}

/// [`start_hint`] for one OS (`std::env::consts::OS`): the Root's service is a launchd job on macOS and
/// a systemd user unit elsewhere (Linux; init-root's install.rs `service_path`).
pub(crate) fn start_hint_on(root_home: &std::path::Path, home: Option<&str>, os: &str) -> String {
    let service = if os == "macos" { "its launchd job" } else { "its systemd user unit init-root.service" };
    format!(
        "start it in another terminal with `{}` and leave that terminal open (or through {service}, if one is installed)",
        root_cmd(root_home, home, "start")
    )
}

/// TUI-FIX (v0.5.1 user session): `/panic` asks first, in TTY mode. What it does, how to confirm,
/// how to cancel; the Root's own semantics are unchanged (root/root.md §3.9).
/// v0.5.4 (round 8): what the Root's PANIC line means, in plain words. v0.6.0 (PANICHOLD): true in every state. On macOS
/// the Root stops what it holds, and a program the agent started outside those process groups can outlive the panic (a
/// body built before v0.6.0 runs each tool call so; any body's `setsid` or background job): the Root reports it, with the
/// command to stop it, and never kills it. "its tools and its builds, closed its network" was more than that. On Linux
/// each instance's pid namespace ends with it, and every program the agent started with it.
/// REV-J J2-S3: both are scoped to the sandbox: under full access a program the agent handed to a service outside it
/// (a tmux server, Docker, sshd) is neither stopped nor reported.
#[cfg(target_os = "macos")]
pub const PANIC_PLAIN: &str = "in plain words: INIT stopped the agent and cut its connection to the model. A program that runs \
    outside the process groups INIT holds can keep running: if INIT still finds one in the agent's sandbox 2 seconds later, it \
    reports it and does not kill it, and the alert gives the command to stop it";
#[cfg(not(target_os = "macos"))]
pub const PANIC_PLAIN: &str = "in plain words: INIT stopped the agent and every program running in its sandbox, and cut its \
    connection to the model";
pub const DETAILS_EARLIER: &str = "earlier activities: Ctrl-O, then j/k to move and Enter to open one";
/// v0.6.0 (U2; user session v0.5.6-new: inside Ctrl-O, the only line under the turn said to press Ctrl-O): the same line as
/// the transcript view draws it.
pub const DETAILS_EARLIER_HERE: &str = "earlier activities are above: k moves up to one, Enter opens it";
/// v0.6.0 (user sessions v0.6.0-new and us-new2: "audited-good", "recorded as good" and "last-known-good" on one screen for
/// two versions; the kept change silently stopped after /panic and /resume): the plain names the TUI gives the Root's
/// pointers, one per version: `audited` (the newest tuple that passed a sealed audit; genesis by definition until one
/// does), `settled` (the free path), `lkg` (the newest kept version), `genesis`.
fn version_name(pointer: Option<&str>) -> &'static str {
    match pointer {
        Some("audited") => "the last version INIT checked in full",
        Some("settled") => "the last settled version",
        Some("lkg") => "your last kept change",
        Some("genesis") => "the version INIT was installed with",
        _ => "the version /resume picks",
    }
}

/// PAUSEFIX (seed loop `serve`, `has_pending_work`, f1cc8501) and REV-K K-S2: a body the panic stopped in the middle of a
/// tool call or a model reply carries the task on at boot with no owner line; not a paused or ended task, and a request in
/// flight may end as a reported failure first (the panic closes the model connection just before it kills the agent), and
/// then the agent waits. So a possibility the owner must expect, not a rule.
pub const RESUME_CARRIES_ON: &str = "the agent may carry on the task the panic interrupted, without waiting for you (Esc pauses it)";

/// `/resume`'s plain line: what runs after it (the Root's own pick, `status.resume`, else `audited`), whether the newest
/// kept version stops running and the one command that brings it back (only when it is not what runs), and the carried-on
/// task. Without a Root status, what is true in every state.
pub fn resume_plain(text: &str, status: Option<&serde_json::Value>) -> String {
    // REV-L L-S3: the ids come from the Root's own resume line (the one these words follow), not from a cached status that
    // a poll may not have refreshed; a cached status that names another resume target makes the line give no id at all
    let word = |s: &str| s.split(|c: char| c.is_whitespace() || c == '.' || c == ';').next().filter(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric())).map(str::to_string);
    let target = text.split_once("restarts on the ").and_then(|(_, r)| r.split_once(" tuple ")).and_then(|(p, r)| Some((p.to_string(), word(r)?)));
    let lkg = text.split_once("The last-known-good tuple ").and_then(|(_, r)| word(r));
    let cached = status.map(|s| &s["resume"]).filter(|r| r.is_object()).and_then(|r| r["tuple"].as_str())
        .or_else(|| status.and_then(|s| s["tuples"]["audited"].as_str()));
    let agrees = |to: &str| cached.is_none_or(|c| c == to);
    match target {
        Some((p, to)) if agrees(&to) => {
            let name = version_name(Some(match p.as_str() {
                "audited-good" => "audited",
                "settled" => "settled",
                "last-known-good" => "lkg",
                "genesis" | "first" => "genesis",
                _ => "",
            }));
            match lkg.filter(|l| *l != to) {
                Some(l) => format!("in plain words: the agent restarts on {name} {to}; your last kept change {l} stops running until you type \
                    /rollback lkg (your files are not touched); {RESUME_CARRIES_ON}"),
                None => format!("in plain words: the agent restarts on {name} {to}, and nothing you kept stops running; {RESUME_CARRIES_ON}"),
            }
        }
        _ => format!("in plain words: the agent restarts on the last version INIT checked in full (on a fresh install, the one it was \
            installed with; in free mode, the last settled one, else the newest kept version); {RESUME_CARRIES_ON}"),
    }
}

/// us-new2 (`/rollback lkg` "showed no result"): under the Root's `rolling the whole system back to the <name> tuple <id>`,
/// what now runs, in plain words (an owner's rollback is its choice, and nothing here calls it anything else).
pub fn rollback_plain(text: &str) -> Option<String> {
    let rest = text.strip_prefix("[root] rolling the whole system back to the ")?;
    let (name, rest) = rest.split_once(" tuple ")?;
    let id = rest.split_whitespace().next().filter(|i| i.chars().all(|c| c.is_ascii_alphanumeric()))?;
    let what = match name {
        "lkg" => "the newest kept version",
        "settled" => "the last settled version",
        "twin" => "the twin",
        _ => return None,
    };
    Some(format!("in plain words: the agent restarts now on {what} {id}; /root status shows what runs once it is up"))
}

pub const PANIC_ASK: &str = "[tui] /panic is the emergency stop: it stops the agent and all model spend now, \
    lowers the agent's autonomy level one step (when it is above L0), and /resume later restarts it on the last version \
    INIT checked in full (on a fresh install, the one it was installed with; in free mode, the last settled one, else the \
    newest kept version); after /resume the agent may carry on the task the panic interrupted, without waiting for you \
    (Esc pauses it). \
    To stop only the current run use /stop; to stop the agent without a demotion, /root stop. \
    Type panic and press Enter to stop everything now; Esc or any other line cancels.";

/// v0.5.2 (user session v0.5.1-new: "Panic quietly threw away my new tool"): `/panic`'s question,
/// with what `/resume` will drop when the running version is not the one it rolls back to: the
/// self-changes kept since that one stop running. v0.5.3 (REL-052 §7.5 finding 3): that version is
/// the Root's own pick, `status.resume` (`settled`, else LKG, in free mode), not audited-good, which
/// a Root before v0.5.3 gives instead.
pub fn panic_ask_text(status: Option<&serde_json::Value>) -> String {
    let t = status.map(|s| &s["tuples"]);
    let cur = t.and_then(|t| t["current"].as_str());
    let (to, name) = match status.map(|s| &s["resume"]).filter(|r| r.is_object()) {
        Some(r) => (r["tuple"].as_str(), version_name(r["pointer"].as_str())),
        None => (t.and_then(|t| t["audited"].as_str()), version_name(Some("audited"))),
    };
    match (cur, to) {
        (Some(c), Some(a)) if c != a => {
            // v0.6.0 (user sessions v0.5.6: "four different IDs"; nothing said how to get a dropped change back): each
            // version with its body, the commit the status bar shows (`body_sha`, from a v0.6.0 Root), and the way back
            let body = |id: &str| {
                let b = status.and_then(|s| ["current", "lkg", "audited"].into_iter().find(|k| t.is_some_and(|t| t[*k] == id))
                    .and_then(|k| s["body_sha"][k].as_str())).filter(|b| !b.is_empty());
                b.map(|b| format!(" (body {})", crate::render::sanitize::plain(&b.chars().take(12).collect::<String>(), 0))).unwrap_or_default()
            };
            let (bc, ba) = (body(c), body(a));
            let kept = t.is_some_and(|t| t["lkg"] == c);
            let back = if kept { ", and /rollback lkg after /resume brings your last kept change back" } else { "" };
            let who = if kept { "your last kept change" } else { "version" };
            let (c, a) = (crate::render::sanitize::plain(c, 0), crate::render::sanitize::plain(a, 0));
            let cut = PANIC_ASK.find(" Type panic").unwrap_or(PANIC_ASK.len());
            format!(
                "{} What you lose: this agent runs {who} {c}{bc}, newer than {name} {a}{ba}, so after /resume the \
                 self-changes kept since {a} stop running (they stay in the lineage{back}; your files are not touched).{}",
                &PANIC_ASK[..cut],
                &PANIC_ASK[cut..]
            )
        }
        _ => PANIC_ASK.to_string(),
    }
}
/// The hint line while `/panic` waits for its confirmation.
pub const PANIC_HINT: &str = "type panic and press Enter to stop everything now · Esc or any other line cancels";
/// The word that confirms `/panic`.
pub const PANIC_WORD: &str = "panic";

/// TUI-FIX2 (v0.5.1 review): the lines that confirm `/panic`: the word, or `/panic` again (Up+Enter
/// recalls it), trimmed and in any case. Before, `/panic` again cancelled and came back to the box,
/// where Enter asked again, without end.
pub fn panic_confirms(line: &str) -> bool {
    let t = line.trim();
    t.eq_ignore_ascii_case(PANIC_WORD) || t.eq_ignore_ascii_case("/panic")
}

impl App {
    pub fn new(o: Opts, tx: Sender<Ev>, poll: Sender<PollCmd>, w: u16, h: u16) -> App {
        let verbose = o.verbose;
        let mut info = Info::default();
        info.home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
        info.agent = agent_cmd_here(info.home.as_deref(), &o.root_home);
        let acc = access::Flow::new(o.cwd.clone(), o.full, o.workspace).with_agent(&info.agent);
        let setup = setup::Flow::new(true, &o.root_home, info.home.as_deref()).with_pickers().with_agent(&info.agent);
        App {
            o,
            tx,
            poll,
            cn: 0,
            writer: None,
            attempt: 0,
            retry_at: Some(Instant::now()),
            connecting: false,
            feed: Feed::new(),
            echoes: Echoes::default(),
            t: Transcript::default(),
            tray: Tray::default(),
            esc_steer_at: None,
            ed: Editor::default(),
            info,
            verbose,
            overlay: false,
            view: None,
            hint: None,
            ctrl_c_at: None,
            t0: Instant::now(),
            w,
            h,
            prev: Vec::new(),
            prev_cursor_row: 0,
            need_full: true,
            dirty: true,
            last_render: None,
            lat: Latency::default(),
            pending_keys: Vec::new(),
            pending_frames: Vec::new(),
            malformed_at: None,
            exit: None,
            unreachable_told: false,
            ever_attached: false,
            need_first_paint: false,
            acc,
            setup,
            secret: None,
            lineage: Default::default(),
            panic_ask: false,
            panic_held: Vec::new(),
            slash_asked: None,
            consent_fresh: false,
        }
    }

    fn now_ms() -> i64 {
        time::unix_ms()
    }

    fn set_hint(&mut self, s: impl Into<String>, secs: u64) {
        self.hint = Some((s.into(), Instant::now() + Duration::from_secs(secs)));
        self.dirty = true;
    }

    fn info_block(&mut self, text: impl Into<String>) {
        self.t.push(Kind::Info(text.into()), Self::now_ms());
    }

    /// v0.5.4 (round 8, user session v0.5.4 A): a Root notice relayed word for word, then, where its wording is the
    /// Root's own jargon, one plain line.
    fn root_notice_plain(&mut self, text: &str) {
        if text.starts_with("PANIC at") {
            // root panic.rs: the Root signals only the pids and process groups it holds; zone.rs reports any
            // process outside them that still matches the sweep rule as an `escapee` alert, and never kills it.
            // v0.6.0 (PANICHOLD): every Root PANIC line: a v0.6.0 Root's note ("… is reported, not killed") is macOS-only.
            // REV-J J2-N3: not after "PANIC (latched at …) found at Root start", where this run stopped nothing
            self.info_block(PANIC_PLAIN);
        }
        // REV-L: only when the Root says the zone restarts (a halted resume starts nothing)
        if text.starts_with("[root] resumed after panic") && (text.contains("the zone restarts on the ") || text.contains("starts as a first start does")) {
            let line = resume_plain(text, self.info.status.as_ref());
            self.info_block(line);
        }
        if let Some(line) = rollback_plain(text) {
            self.info_block(line);
        }
    }

    // ---------------------------------------------------------------------------------------
    // Connection
    // ---------------------------------------------------------------------------------------

    fn start_attach(&mut self) {
        self.cn += 1;
        self.connecting = true;
        self.retry_at = None;
        let replay = self.o.replay || self.feed.attaches > 0;
        conn::spawn_attach(self.cn, conn::sock(&self.o.root_home), replay, self.feed.since(), self.tx.clone());
    }

    fn schedule_retry(&mut self) {
        let d = conn::backoff(self.attempt);
        self.attempt = self.attempt.saturating_add(1);
        let at = Instant::now() + d;
        self.retry_at = Some(at);
        self.connecting = false;
        self.info.conn = Conn::Down { retry_at: at };
        self.dirty = true;
    }

    fn drop_conn(&mut self) {
        if let Some(w) = self.writer.take() {
            let _ = w.shutdown(std::net::Shutdown::Both);
        }
        self.feed.on_disconnect();
    }

    fn send_frame(&mut self, frame: &str) -> bool {
        let Some(w) = self.writer.as_mut() else { return false };
        if conn::send(w, frame).is_err() {
            self.drop_conn();
            self.lat.disconnects += 1;
            self.schedule_retry();
            return false;
        }
        true
    }

    // ---------------------------------------------------------------------------------------
    // Events
    // ---------------------------------------------------------------------------------------

    pub fn handle(&mut self, ev: Ev) {
        let now = Instant::now();
        match ev {
            Ev::Attached { cn, writer, epoch, started_at } if cn == self.cn => {
                self.writer = Some(writer);
                self.connecting = false;
                self.attempt = 0;
                self.feed.on_attach(epoch, started_at);
                self.info.conn = Conn::Live;
                self.ever_attached = true;
                let outs = self.acc.on_attached();
                self.access_outs(outs);
                let outs = self.setup.on_attached();
                self.setup_outs(outs);
                let _ = self.poll.send(PollCmd::Egress);
                self.dirty = true;
            }
            Ev::AttachFailed { cn, unreachable, msg } if cn == self.cn => {
                if !unreachable && !self.ever_attached {
                    self.info_block(format!("the socket did not answer like a Root ({msg})"));
                    self.exit = Some(76);
                    return;
                }
                if !self.unreachable_told {
                    self.unreachable_told = true;
                    let s = conn::sock(&self.o.root_home);
                    self.info_block(format!("the Root is not reachable at {} ({msg}); {}. Retrying.", s.display(), start_hint(&self.o.root_home, self.info.home.as_deref())));
                }
                self.schedule_retry();
            }
            Ev::Disconnected { cn } if cn == self.cn => {
                self.drop_conn();
                self.lat.disconnects += 1;
                self.schedule_retry();
            }
            Ev::Malformed { cn } if cn == self.cn => {
                if !self.ever_attached || self.feed.attaches == 0 && !self.feed.is_live() && self.t.is_empty() {
                    // the first frames are not an attach exchange
                    self.exit = Some(76);
                    return;
                }
                if self.malformed_at.is_none_or(|t| now.duration_since(t) > Duration::from_secs(60)) {
                    self.malformed_at = Some(now);
                    self.info_block("[tui] malformed frame ignored");
                }
            }
            Ev::Frame { cn, raw, v, at } if cn == self.cn => {
                if self.feed.attaches == 0 && !self.feed.is_live() && matches!(proto::classify(&v), Frame::Answer(_)) {
                    self.info_block("the socket answered the attach with a request answer: not a Root owner channel");
                    self.exit = Some(76);
                    return;
                }
                let was_first = self.feed.attaches == 0;
                // v0.5.2: what a replay brings ran while this TUI was not watching (its turn costs are unknown). v0.5.4:
                // only the first attach's replay is from before this launch; a reconnect's ran during it
                self.info.replaying = self.feed.replaying();
                self.t.replaying = self.info.replaying;
                self.t.gates.replaying = self.info.replaying;
                self.info.replay_reconnect = !was_first;
                self.t.replay_reconnect = !was_first;
                for out in self.feed.on_frame(&raw, v) {
                    self.feed_out(out, at, now);
                }
                self.info.replaying = false;
                self.t.replaying = false;
                self.t.gates.replaying = false;
                if was_first && self.feed.attaches == 1 && self.lat.first_paint_ms.is_none() {
                    self.need_first_paint = true;
                }
                self.dirty = true;
            }
            Ev::Status(v) => {
                // v0.5.4 (round 6): the Root's slot going down (`/root stop` or `init-root stop`, a panic, a halt) means no
                // kernel runs, so a self-change still in flight has stopped. Only a change of slot counts: an answer
                // that repeats a down slot never ends a change that started after it.
                let down = |s: Option<&str>| match s {
                    Some("stopped") => Some("when the agent stopped"),
                    Some("panicked") => Some("by /panic"),
                    Some("halted") => Some("by a halt"),
                    _ => None,
                };
                let was = self.info.status.as_ref().and_then(|s| s["slot"].as_str().map(str::to_string));
                let by = down(v["slot"].as_str()).filter(|_| down(was.as_deref()).is_none());
                time::set_utc_offset(v["root"]["utc_offset_s"].as_i64()); // v0.6.0 (U2): the owner's clock
                self.info.on_status(v, now);
                if let Some(by) = by {
                    let now_ms = Self::now_ms();
                    for r in self.t.gates.stop_all(by, now_ms) {
                        self.t.push(Kind::Gate(Box::new(r)), now_ms);
                    }
                    self.info.on_gate(self.t.gates.in_flight(), self.t.gates.spending(), now);
                }
                let queued = self.info.status.as_ref().and_then(|s| s["queued"].as_u64());
                for id in self.echoes.sweep(now, self.info.ready_since, queued) {
                    self.t.set_owner(id, OwnerSt::Unconfirmed);
                }
                self.dirty = true;
            }
            Ev::Egress(v) => {
                self.info.on_egress(v);
                self.t.gates.on_ledger(self.info.gate_day_musd().map(|m| (m, self.info.day_starts_at()))); // v0.6.0 (U2): a kept change's spend
                for s in self.info.ceiling_notices(Self::now_ms()) {
                    self.t.push(Kind::Notice { class: Class::Ceiling, level: "alert".into(), text: s, src: Some("tui".into()) }, Self::now_ms());
                }
                self.dirty = true;
            }
            Ev::Access { op, result } => {
                let outs = self.acc.on_answer(op, result);
                self.access_outs(outs);
                let _ = self.poll.send(PollCmd::Status);
                self.dirty = true;
            }
            // TUI-FIX2: nothing takes the box from a pending `/panic` confirmation (a setup picker or the
            // hidden key field would take its keys): the answer runs when the confirmation is over
            Ev::Setup { op, result } if self.panic_ask => self.panic_held.push((op, result)),
            Ev::Setup { op, result } => {
                let asked = self.setup.awaiting().is_some();
                let mut outs = self.setup.on_answer(op, result);
                if !asked && self.setup.awaiting().is_some() {
                    // the §4.3 review (S1): the Root's background-consent question, asked only with no other question
                    // waiting for the owner, and answered only by a line typed after it showed
                    if self.prompt_pending() {
                        outs = self.setup.consent_not_now();
                    }
                    self.consent_fresh = self.ed.is_empty();
                }
                self.setup_outs(outs);
                let _ = self.poll.send(PollCmd::Status);
            }
            Ev::ReqFailed { cmd } => {
                if cmd == "egress.stats" {
                    self.info.egress_failed = true;
                    self.dirty = true;
                }
            }
            Ev::Lineage(r) => {
                self.lineage.on_answer(r);
                self.dirty = true;
            }
            Ev::PanicDone(r) => {
                match r {
                    Ok(m) => self.info_block(format!("/panic: {m}")),
                    Err(e) => {
                        self.t.push(Kind::Error(format!("/panic failed: {e}")), Self::now_ms());
                    }
                };
                let _ = self.poll.send(PollCmd::Status);
            }
            Ev::Key(k, at) => {
                self.pending_keys.push(at);
                self.key(k);
                self.dirty = true;
            }
            Ev::Paste(s, at) => {
                self.pending_keys.push(at);
                if self.secret.is_some() {
                    self.secret_input(s.trim());
                } else if self.ed.picker.is_some() {
                    self.picker_paste(&s); // TUI-PICKER
                } else if self.view.is_none() {
                    self.ed.paste(&s);
                }
                self.dirty = true;
            }
            Ev::Resize(w, h) => self.resize(w, h),
            Ev::Signal(sig) => match sig {
                signal_hook::consts::SIGINT => self.ctrl_c(),
                _ => self.quit(),
            },
            Ev::Line(_) | Ev::StdinEof => {}
            _ => {} // events of an old connection
        }
    }

    fn feed_out(&mut self, out: FeedOut, at: Instant, now: Instant) {
        let now_ms = Self::now_ms();
        match out {
            FeedOut::Divider(d) => {
                self.t.push(Kind::Divider(d), now_ms);
            }
            FeedOut::Greeting(v) => {
                let text = v["text"].as_str().unwrap_or("");
                // TUI-BRAND: who is here, once: INIT, its version, the level, the Root's state
                let level = self.info.status.as_ref().and_then(|s| s["level"].as_i64()).or_else(|| crate::render::live::greeting_level(text));
                self.t.push(Kind::Identity { level }, now_ms);
                self.t.notice("info", text, proto::src(&v), None, now_ms);
            }
            FeedOut::Reconnected => self.info.reconnected_at = Some(now),
            FeedOut::Frame(v) => match proto::classify(&v) {
                Frame::Display(d) => {
                    self.pending_frames.push(at);
                    if self.on_ask(&v, now) {
                        return; // TUI-PICKER: the agent's question opens a picker
                    }
                    let turn_end = d.kind == proto::DisplayKind::TurnEnd;
                    self.t.display(&d, now, now_ms);
                    if turn_end {
                        self.info.on_tokens(&d.text);
                        let _ = self.poll.send(PollCmd::Egress);
                    }
                }
                Frame::Echo { text, qid, seq } => {
                    let r = self.echoes.on_echo(&text, qid.as_deref(), seq, now);
                    let new_session = text.trim() == "/new";
                    if seq.is_some() && proto::line_kind(&text, false) == LineKind::Input {
                        self.info.on_owner_delivered();
                        self.on_owner_input(); // TUI-PICKER: an answered question stays answered
                    }
                    match r {
                        EchoOut::Update(id, st) if self.tray.has(id) => {
                            if let Some(o) = self.tray.on_echo(id, st, seq) {
                                self.tray_out(o);
                            }
                        }
                        EchoOut::Update(id, st) => {
                            self.t.set_owner(id, st);
                            if new_session && st == OwnerSt::Delivered {
                                self.t.push(Kind::Divider("new session".into()), now_ms);
                            }
                        }
                        EchoOut::New(id, st) => {
                            self.t.push(Kind::Owner { id, text, st }, now_ms);
                            if new_session && st == OwnerSt::Delivered {
                                self.t.push(Kind::Divider("new session".into()), now_ms);
                            }
                        }
                        EchoOut::Absorbed(_) => {}
                    }
                }
                Frame::Notice { level, text, code, ts, data } => {
                    let src = proto::src(&v);
                    // Lane AUTH §5.2: the Root's sign-in result; a sign-in without background consent asks for it once
                    if src == Some("root")
                        && code.as_deref() == Some("login")
                        && !self.info.replaying
                        && let Some(d) = &data
                    {
                        let outs = self.setup.on_login_notice(d);
                        self.setup_outs(outs);
                    }
                    // TUI-OBSERVE: a kernel notice with data about a self-change goes to the gate track
                    // (§3.10a); a change that ended becomes one line. Never data the Root stamped.
                    if src != Some("root")
                        && let Some(d) = &data
                    {
                        // v0.6.0: a hand-off, a kept change or a rollback moved the body that runs: the status bar's
                        // body follows, and the Root's tuples (its `lkg` tag) are asked for now, not at the next poll
                        if self.info.on_body_notice(d) {
                            let _ = self.poll.send(PollCmd::Status);
                        }
                        let at = ts.as_deref().and_then(time::parse_rfc3339).unwrap_or(now_ms);
                        if let Some(done) = self.t.gates.on_notice(d, at) {
                            // v0.6.0 (U2): before the first step runs, how long the checks take and what they spend.
                            // Never for a replayed start (the §4.3 review, S2): that change ran before, it is not "now"
                            if d["kind"] == "gate_start"
                                && !self.info.replaying
                                && let Some(text) = d["sha"].as_str().and_then(|s| self.t.gates.announcement(s))
                            {
                                self.t.notice("info", &text, Some("tui"), None, now_ms);
                            }
                            for r in done {
                                self.t.push(Kind::Gate(Box::new(r)), now_ms);
                            }
                            // TUI-FIX: the ledger's spend while a self-change is in flight (/usage)
                            self.info.on_gate(self.t.gates.in_flight(), self.t.gates.spending(), now);
                            let _ = self.poll.send(PollCmd::Egress);
                            self.t.dirty = true;
                            return;
                        }
                    }
                    if notice::is_queue_full(&text, src)
                        && let Some(id) = self.echoes.queue_full()
                    {
                        match self.tray.remove(id) {
                            Some(it) => {
                                self.t.push(Kind::Owner { id, text: it.text, st: OwnerSt::NotQueued }, now_ms);
                            }
                            None => self.t.set_owner(id, OwnerSt::NotQueued),
                        }
                    }
                    // STEER: the kernel's answer to a retract is a hint, not a transcript line
                    if src != Some("root")
                        && let Some((taken, seq)) = model::retract_notice(&text)
                    {
                        if !taken && self.tray.retract_refused(seq) {
                            self.set_hint("not taken back: the agent already read it", 4);
                        }
                        return;
                    }
                    // v0.5.2: the status bar's body follows a panic, a resume or a restart, and the
                    // kernel's own `/status` line
                    let mut status_line = false;
                    if src == Some("kernel") {
                        status_line = self.info.on_kernel_status_line(&text);
                    } else if crate::notice::restarts_agent(&text, src, code.as_deref()) {
                        self.info.on_root_restart_notice();
                        // v0.5.4 (user session v0.5.4 A): a panic or a halt killed the kernel that ran the checks, and a
                        // resume starts a new kernel, which marks the job failed (`kernel_restart`) without a notice: a
                        // self-change in flight ends here instead of counting on
                        let by = match crate::notice::classify(&text, src, code.as_deref()) {
                            crate::notice::Class::Panic => Some("by /panic"),
                            crate::notice::Class::Halt => Some("by a halt"),
                            crate::notice::Class::Resumed => Some("when the agent restarted"),
                            // round 6: the kernel could not run (a crash loop, a failed start): the Root rolls back
                            _ if code.as_deref() == Some("kernel_crash_loop") => Some("when the agent restarted"),
                            _ => None,
                        };
                        if let Some(by) = by {
                            let at = ts.as_deref().and_then(time::parse_rfc3339).unwrap_or(now_ms);
                            for r in self.t.gates.stop_all(by, at) {
                                self.t.push(Kind::Gate(Box::new(r)), now_ms);
                            }
                            self.info.on_gate(self.t.gates.in_flight(), self.t.gates.spending(), now);
                        }
                    }
                    self.t.notice(&level, &text, src, code.as_deref(), now_ms);
                    if src == Some("root") {
                        self.root_notice_plain(&text);
                        if !self.info.replaying {
                            let outs = self.acc.on_root_notice(&text); // v0.6.0 (U2): `/undo <id>` takes `confirm` too
                            self.access_outs(outs);
                        }
                    }
                    // v0.6.0 (user session v0.5.6-new, finding 2): under the kernel's `/status` line, the Root's view in
                    // plain words: the version that runs, its body, why, and the way back to a kept change it left
                    if status_line
                        && !self.info.replaying
                        && let Some(l) = crate::render::status::version_line(self.info.status.as_ref())
                    {
                        self.info_block(l);
                    }
                    if src != Some("kernel") && (text.starts_with("[root]") || text.starts_with("PANIC")) {
                        let _ = self.poll.send(PollCmd::Status);
                    }
                    if code.as_deref() == Some("ceiling_hit") {
                        let _ = self.poll.send(PollCmd::Egress);
                    }
                    if matches!(code.as_deref(), Some("access" | "snapshot")) {
                        let _ = self.poll.send(PollCmd::Status); // the workspace and FULL (ADR-009)
                    }
                }
                Frame::State(s) => {
                    let was = self.info.busy();
                    let outs = self.tray.on_state(&s);
                    self.info.on_state(s, now);
                    for o in outs {
                        self.tray_out(o);
                    }
                    if was && !self.info.busy() {
                        let _ = self.poll.send(PollCmd::Egress); // TUI-FIX: closes the turn's cost
                        self.t.end_activity(now); // the run ended: the activity freezes to its summary
                        for o in self.tray.flush_untracked() {
                            self.tray_out(o);
                        }
                    }
                }
                Frame::ReplayEnd { .. } | Frame::Answer(_) | Frame::Unknown => {}
            },
        }
    }

    /// STEER: a line leaves the tray: read (into the transcript, marked seen), delivered (an older
    /// kernel), or taken back (its text returns to the box when the box is empty).
    fn tray_out(&mut self, o: TrayOut) {
        let now_ms = Self::now_ms();
        match o {
            TrayOut::Seen(it) => {
                let st = if it.follow_up { OwnerSt::Delivered } else { OwnerSt::Seen };
                self.t.push(Kind::Owner { id: it.id, text: it.text, st }, now_ms);
            }
            TrayOut::Delivered(it) => {
                self.t.push(Kind::Owner { id: it.id, text: it.text, st: OwnerSt::Delivered }, now_ms);
            }
            TrayOut::Retracted(it) => {
                if self.ed.is_empty() {
                    self.ed.set(&it.text);
                    self.set_hint("taken back: it was not read · edit it, Enter sends it again", 4);
                } else {
                    self.ed.push_history(&it.text);
                    self.set_hint("taken back: it was not read (Up recalls it)", 4);
                }
            }
        }
        self.dirty = true;
    }

    /// Esc while busy: with a steer still pending, interrupt *and* steer (the body aborts, then
    /// continues the run with the steer); a second Esc within 1 s, or nothing pending: just stop.
    fn esc(&mut self) {
        let now = Instant::now();
        let again = self.esc_steer_at.is_some_and(|t| now.duration_since(t) <= Duration::from_secs(1));
        if self.tray.has_pending_steer() && !again {
            self.esc_steer_at = Some(now);
            self.send_frame(&proto::interrupt_steer());
            self.set_hint("interrupting · your note goes in now (Esc again: just stop)", 3);
        } else {
            self.esc_steer_at = None;
            self.send_frame(&proto::interrupt());
            self.set_hint("pausing · type to continue, or say what to do instead", 3);
        }
    }

    /// Up on an empty box with lines waiting: take back the newest one the body has not read.
    fn retract(&mut self) {
        match self.tray.retract_newest() {
            Ok(seq) => {
                if self.send_frame(&proto::retract(seq)) {
                    self.set_hint("taking back the newest line…", 3);
                } else {
                    self.tray.retract_refused(seq);
                    self.set_hint("the connection dropped: nothing was taken back", 4);
                }
            }
            Err(why) => self.set_hint(why, 4),
        }
    }

    fn ctrl_c(&mut self) {
        let now = Instant::now();
        if self.ctrl_c_at.is_some_and(|t| now.duration_since(t) <= Duration::from_secs(2)) {
            return self.quit();
        }
        self.ctrl_c_at = Some(now);
        self.send_frame(&proto::interrupt());
        let tail = if self.info.kernel_ready() { "" } else { " (no body is running)" };
        self.set_hint(format!("interrupt sent{tail} · Ctrl-C again within 2 s quits init-agent (the agent keeps running)"), 2);
    }

    fn quit(&mut self) {
        self.send_frame(&proto::detach());
        self.exit = Some(0);
    }

    fn key(&mut self, k: crossterm::event::KeyEvent) {
        if let Some(vs) = self.view.as_mut() {
            let page = transcript::page(self.h as usize);
            let last = self.t.len().saturating_sub(1);
            match keys::view(&k) {
                View::Close => self.leave_view(),
                View::Up => vs.sel = vs.sel.saturating_sub(1),
                View::Down => vs.sel = (vs.sel + 1).min(last),
                View::PageUp => vs.sel = vs.sel.saturating_sub(page),
                View::PageDown => vs.sel = (vs.sel + page).min(last),
                View::Top => vs.sel = self.t.base,
                View::Bottom => vs.sel = last,
                View::Toggle => {
                    let sel = vs.sel;
                    if let Some(b) = self.t.get_mut(sel) {
                        b.expanded = !b.expanded;
                    }
                }
                View::ExpandAll | View::CollapseAll => {
                    let e = keys::view(&k) == View::ExpandAll;
                    for b in self.t.blocks.iter_mut() {
                        b.expanded = e;
                    }
                }
                View::None => {}
            }
            return;
        }
        if self.panic_ask && k.kind != crossterm::event::KeyEventKind::Release {
            let ctrl_c = k.code == crossterm::event::KeyCode::Char('c') && k.modifiers.contains(crossterm::event::KeyModifiers::CONTROL);
            if k.code == crossterm::event::KeyCode::Esc {
                return self.panic_cancel();
            }
            if ctrl_c {
                self.panic_cancel();
                return self.ctrl_c();
            }
        }
        if self.ed.picker.is_some() && self.secret.is_none() {
            return self.picker_key(k); // TUI-PICKER
        }
        let cx = keys::Ctx { empty: self.ed.is_empty(), busy: self.info.busy(), popup: self.ed.popup_open(), overlay: self.overlay };
        let a = keys::map(&k, &cx);
        if self.secret.is_some() {
            return self.secret_key(&k, a);
        }
        if self.overlay && a != Action::None {
            self.overlay = false;
            if matches!(a, Action::ClosePopup | Action::Help) {
                return;
            }
        }
        match a {
            Action::Insert(c) => {
                let mut b = [0u8; 4];
                self.ed.insert(c.encode_utf8(&mut b));
            }
            Action::Newline => self.ed.newline(),
            Action::Submit => self.submit(),
            Action::Interrupt => self.ctrl_c(),
            Action::EscInterrupt => self.esc(),
            Action::QueueLater => self.submit_later(),
            Action::ClosePopup => self.ed.popup_dismissed = true,
            Action::Detach => self.quit(),
            Action::Backspace => self.ed.backspace(),
            Action::Delete => self.ed.delete(),
            Action::Left => self.ed.left(),
            Action::Right => self.ed.right(),
            Action::Home => self.ed.home(),
            Action::End => self.ed.end(),
            Action::WordLeft => self.ed.word_left(),
            Action::WordRight => self.ed.word_right(),
            Action::DeleteWord => self.ed.delete_word(),
            Action::KillToStart => self.ed.kill_to_start(),
            Action::KillToEnd => self.ed.kill_to_end(),
            Action::Up => {
                if self.ed.popup_open() {
                    self.ed.popup_move(false)
                } else if self.ed.is_empty() && !self.tray.is_empty() {
                    self.retract()
                } else {
                    self.ed.up()
                }
            }
            Action::Down => {
                if self.ed.popup_open() {
                    self.ed.popup_move(true)
                } else {
                    self.ed.down()
                }
            }
            Action::Complete => {
                self.ed.complete();
            }
            Action::Transcript => self.enter_view(),
            Action::ToggleThinking => {
                self.verbose = !self.verbose;
                self.set_hint(if self.verbose { "thinking shown" } else { "thinking hidden" }, 2);
            }
            Action::Redraw => self.need_full = true,
            Action::Help => self.overlay = true,
            Action::None => {}
        }
        if self.ed.is_empty() {
            self.consent_fresh = true; // S1: what the box holds from here on was typed after any question shown
        }
    }

    /// A question waits for the owner's answer: the agent's (open, held back, or answered in their own words), `/panic`'s
    /// word, the Root's `/undo` or access confirmation, or the hidden key field.
    fn prompt_pending(&self) -> bool {
        self.ed.picker.is_some() || self.ed.picker_next.is_some() || self.ed.waiting.is_some() || self.secret.is_some()
            || self.panic_ask || self.acc.holds_lines() || self.acc.awaiting().is_some()
    }

    /// The hidden key field (UX-KEYMODEL): typed and pasted bytes go to `secret`; the box shows only a mask.
    fn secret_key(&mut self, k: &crossterm::event::KeyEvent, a: Action) {
        match a {
            _ if k.code == crossterm::event::KeyCode::Esc => {
                let outs = self.setup.cancel();
                self.setup_outs(outs);
            }
            Action::Insert(c) => {
                let mut b = [0u8; 4];
                self.secret_input(c.encode_utf8(&mut b));
            }
            Action::Backspace => {
                if let Some(s) = self.secret.as_mut() {
                    while let Some(b) = s.pop() {
                        if b & 0xC0 != 0x80 {
                            break; // a whole UTF-8 character removed
                        }
                    }
                }
                self.mask();
            }
            Action::Submit => {
                let s = self.secret.take().unwrap_or_default();
                self.ed.clear();
                let outs = self.setup.on_secret(s);
                self.setup_outs(outs);
            }
            Action::Interrupt => {
                let outs = self.setup.cancel();
                self.setup_outs(outs);
                self.ctrl_c();
            }
            Action::Detach => {
                let outs = self.setup.cancel();
                self.setup_outs(outs);
                self.quit();
            }
            _ => {}
        }
    }

    fn secret_input(&mut self, s: &str) {
        if let Some(b) = self.secret.as_mut() {
            // never past the preallocated buffer, so it never reallocates and leaves no copy (ux-v1 §3.4.5)
            let room = b.capacity().saturating_sub(b.len());
            b.extend_from_slice(&s.as_bytes()[..s.len().min(room)]);
        }
        self.mask();
    }

    fn mask(&mut self) {
        let n = self.secret.as_ref().map_or(0, |b| String::from_utf8_lossy(b).chars().count());
        self.ed.set(&"•".repeat(n));
    }

    /// Carries out the setup flow's outputs (UX-KEYMODEL).
    fn setup_outs(&mut self, outs: Vec<setup::Out>) {
        let now_ms = Self::now_ms();
        for o in outs {
            match o {
                setup::Out::Send(req) => conn::spawn_setup(conn::sock(&self.o.root_home), req, self.tx.clone()),
                setup::Out::SendKey { provider, secret } => conn::spawn_key(conn::sock(&self.o.root_home), provider, secret, self.tx.clone()),
                setup::Out::Info(t) => self.info_block(format!("[setup] {t}")),
                setup::Out::Copy(t) => {
                    self.t.push(Kind::Copy(t), now_ms);
                }
                setup::Out::Warn(t) => self.t.notice("warn", &format!("[setup] {t}"), Some("tui"), None, now_ms),
                setup::Out::Error(t) => {
                    self.t.push(Kind::Error(format!("[setup] {t}")), now_ms);
                }
                setup::Out::Secret(true) => {
                    self.ed.clear();
                    self.secret = Some(Vec::with_capacity(1024));
                }
                setup::Out::Secret(false) => {
                    if let Some(mut b) = self.secret.take() {
                        setup::zero(&mut b);
                    }
                    self.ed.clear();
                }
                setup::Out::Pick(p) => self.open_picker(p), // TUI-PICKER
            }
        }
        if self.setup.secret_mode() && self.secret.is_none() {
            self.secret = Some(Vec::with_capacity(1024)); // asked again (an empty or refused key)
            self.ed.clear();
        }
        self.next_picker(); // TUI-PICKER: an agent question that waited for setup
        self.dirty = true;
    }

    fn submit(&mut self) {
        if self.ed.backslash_newline() {
            return;
        }
        let text = proto::canonical(self.ed.text());
        if text.trim().is_empty() {
            return;
        }
        // v0.5.3: a `/word` asked about is sent only on the very next Enter, on the same line
        let asked = self.slash_asked.take();
        if self.panic_ask {
            // TUI-FIX: the line after `/panic` answers its confirmation and is never sent as a line
            self.ed.clear();
            if panic_confirms(&text) {
                self.panic_now();
            } else {
                self.info_block("/panic cancelled: nothing was stopped; your line was not sent and is back in the box (Enter sends it)");
                self.ed.set(&text);
            }
            return self.panic_over();
        }
        if text.trim() == "/usage" {
            self.ed.push_history(&text);
            self.ed.clear();
            let (title, rows) = crate::render::status::usage_rows(&self.info);
            self.t.push(Kind::Table { title, rows }, Self::now_ms());
            return;
        }
        if text.trim() == "/details" {
            self.ed.push_history(&text);
            self.ed.clear();
            self.details();
            return;
        }
        if matches!(text.trim(), "/quit" | "/exit") {
            // v0.6.0 (U2; user session v0.5.6-new): Ctrl-D's quit, as a command
            self.ed.clear();
            return self.quit();
        }
        if text.trim() == "/help" {
            // v0.5.2: the commands, locally (the unknown-command answer points here)
            self.ed.push_history(&text);
            self.ed.clear();
            let (title, rows) = proto::help_rows();
            self.t.push(Kind::Table { title, rows }, Self::now_ms());
            return;
        }
        // v0.6.0 (U2): `confirm` after the Root asked to confirm `/undo <id>` is that line's confirm form
        let text = self.acc.undo_line(&text).unwrap_or(text);
        let kind = proto::line_kind(&text, self.info.rootish());
        let now = Instant::now();
        if kind != LineKind::Panic && self.acc.holds_lines() {
            self.set_hint("waiting for the Root (workspace or access request); your text is kept", 3);
            return;
        }
        if kind != LineKind::Panic
            && let Some(outs) = self.acc.on_line(&text)
        {
            let id = self.echoes.new_id();
            self.t.push(Kind::Owner { id, text: text.clone(), st: OwnerSt::Command }, Self::now_ms());
            self.ed.push_history(&text);
            self.ed.clear();
            self.hint = None;
            self.access_outs(outs);
            return;
        }
        if kind != LineKind::Panic && self.setup.busy() {
            self.set_hint("waiting for the Root (setup request); your text is kept", 3);
            return;
        }
        // the §4.3 review (S1): the Root's background-consent question takes only its phrase, typed after the question
        // showed, with no other question waiting. Any other line ends it (background use stays off) and is back in the
        // box, unsent: the owner may have meant it for the agent.
        if kind != LineKind::Panic
            && let Some((p, phrase)) = self.setup.awaiting()
            && !matches!(text.trim(), "/cancel" | "/skip")
            && !(self.consent_fresh && !self.prompt_pending() && text.trim() == phrase)
        {
            let p = p.to_string();
            let outs = self.setup.cancel();
            self.ed.set(&text);
            self.setup_outs(outs);
            self.info_block(format!("[setup] your line was not sent and is back in the box (Enter sends it); /login {p} background on asks again"));
            return;
        }
        if kind != LineKind::Panic
            && let Some(outs) = self.setup.on_line(&text)
        {
            let id = self.echoes.new_id();
            self.t.push(Kind::Owner { id, text: text.clone(), st: OwnerSt::Command }, Self::now_ms());
            self.ed.push_history(&text);
            self.ed.clear();
            self.hint = None;
            self.setup_outs(outs);
            return;
        }
        if kind == LineKind::Panic {
            // TUI-FIX (v0.5.1): never one keystroke from a completion: say what it does, then ask
            self.ed.push_history(&text);
            self.ed.clear();
            let id = self.echoes.new_id();
            self.t.push(Kind::Owner { id, text: "/panic".into(), st: OwnerSt::Command }, Self::now_ms());
            let ask = panic_ask_text(self.info.status.as_ref());
            self.t.notice("warn", &ask, Some("tui"), None, Self::now_ms());
            self.panic_ask = true;
            return;
        }
        // v0.5.2 (user session v0.5.1-new: `/undo list` went to the model and was billed): a `/word`
        // line that may not be what the owner meant is not sent, and stays in the box. v0.5.3 (the
        // v0.5.2 post-release review, finding 10): a path goes out, and a `/word` the TUI does not know
        // (a typo, or a command an evolved body added) is held once: the same line again sends it.
        let confirmed = match proto::slash(&text, &proto::path_exists) {
            Slash::Pass => false,
            Slash::Ask { .. } if asked.as_deref() == Some(text.trim()) => true,
            s => {
                self.info_block(format!("{} (nothing was sent)", s.text(false).unwrap_or_default()));
                if matches!(s, Slash::Ask { .. }) {
                    self.slash_asked = Some(text.trim().to_string());
                    self.set_hint("not sent · Enter again sends the line to the model as text · /help lists the commands", 5);
                } else {
                    self.set_hint("not sent · // at the start sends the line as a message", 5);
                }
                return;
            }
        };
        let frame = proto::line(&text);
        if frame.len() > proto::LINE_MAX {
            self.set_hint(format!("too long to send ({} KiB > 900 KiB); split it", frame.len() / 1024), 5);
            return;
        }
        // a line the owner already confirmed and that could not go out is not asked about again
        if self.writer.is_none() {
            self.slash_asked = asked.filter(|_| confirmed);
            self.set_hint("not connected to the Root: nothing was sent; your text is kept", 4);
            return;
        }
        if !self.send_frame(&frame) {
            self.slash_asked = asked.filter(|_| confirmed);
            self.set_hint("the connection dropped: nothing was sent; your text is kept", 4);
            return;
        }
        let (id, st) = self.echoes.sent(&text, kind, now);
        if kind == LineKind::Input {
            self.ed.waiting = None; // TUI-PICKER: any message answers the agent's question
        }
        if kind == LineKind::Input && self.info.busy() {
            // STEER: a line typed while the agent works waits in the tray until the body reads it
            match text.trim().strip_prefix("/later ") {
                Some(rest) => self.tray.add(id, rest, true, now),
                None => self.tray.add(id, &text, false, now),
            }
        } else {
            self.t.push(Kind::Owner { id, text: text.clone(), st }, Self::now_ms());
        }
        self.ed.push_history(&text);
        self.ed.clear();
        if kind == LineKind::RootCommand {
            let _ = self.poll.send(PollCmd::Status);
        }
    }

    /// `/panic`, confirmed: the panic frame on the attach connection, or the request on a fresh one,
    /// or the Root's own `init-root panic` fallback (§3.8).
    fn panic_now(&mut self) {
        let id = self.echoes.new_id();
        self.t.push(Kind::Owner { id, text: PANIC_WORD.into(), st: OwnerSt::Command }, Self::now_ms());
        if !(self.feed.is_live() && self.send_frame(&proto::panic_frame())) {
            conn::panic_fallback(self.o.root_home.clone(), self.tx.clone());
            self.info_block("/panic: the attach connection is down; sending the panic request on a fresh connection");
        }
        let _ = self.poll.send(PollCmd::Status);
    }

    /// Esc or Ctrl-C while `/panic` waits for its confirmation: nothing is stopped.
    fn panic_cancel(&mut self) {
        self.info_block("/panic cancelled: nothing was stopped");
        self.panic_over();
    }

    /// TUI-FIX2: the confirmation is over (sent or cancelled). What waited for it runs now: setup's
    /// answers, then the agent's question.
    fn panic_over(&mut self) {
        self.panic_ask = false;
        for (op, result) in std::mem::take(&mut self.panic_held) {
            self.handle(Ev::Setup { op, result });
        }
        self.next_picker();
        self.dirty = true;
    }

    /// STEER: Tab while busy: the box goes out as `/later <text>`, the next task after this run.
    fn submit_later(&mut self) {
        let text = proto::canonical(self.ed.text());
        let body = text.trim();
        if body.is_empty() {
            return;
        }
        let line = format!("/later {body}");
        let frame = proto::line(&line);
        if frame.len() > proto::LINE_MAX {
            self.set_hint(format!("too long to send ({} KiB > 900 KiB); split it", frame.len() / 1024), 5);
            return;
        }
        if self.writer.is_none() || !self.send_frame(&frame) {
            self.set_hint("not connected to the Root: nothing was sent; your text is kept", 4);
            return;
        }
        let now = Instant::now();
        let (id, _) = self.echoes.sent(&line, LineKind::Input, now);
        self.tray.add(id, body, true, now);
        self.ed.push_history(&text);
        self.ed.clear();
        self.set_hint("queued as the next task", 2);
    }

    /// Carries out the access flow's outputs (ADR-009).
    fn access_outs(&mut self, outs: Vec<Out>) {
        let now_ms = Self::now_ms();
        for o in outs {
            match o {
                Out::Send(req) => conn::spawn_access(conn::sock(&self.o.root_home), req, self.tx.clone()),
                Out::Access(v) => self.info.on_access(v),
                Out::Notice(t) => self.t.notice("warn", &t, Some("tui"), None, now_ms),
                Out::Info(t) => self.info_block(t),
                Out::Warn(t) => self.t.notice("warn", &t, Some("tui"), None, now_ms),
                Out::Error(t) => {
                    self.t.push(Kind::Error(t), now_ms);
                }
                Out::Ask(t) => self.info_block(t),
            }
        }
        self.dirty = true;
    }

    /// `/details`: the last tool activity printed in full (§3.6).
    fn details(&mut self) {
        let earlier = self.t.blocks.iter().filter(|b| matches!(&b.kind, Kind::Activity(a) if !a.full)).count() > 1;
        match self.t.details(Self::now_ms()) {
            Err(e) => self.set_hint(e, 4),
            // v0.5.4 (round 8): /details prints only the latest activity; the transcript view reaches the others
            Ok(()) if earlier => self.info_block(DETAILS_EARLIER),
            Ok(()) => {}
        }
    }

    fn enter_view(&mut self) {
        let mut out = io::stdout();
        let _ = out.queue(EnterAlternateScreen);
        let _ = out.flush();
        term::set_alt(true);
        // Ctrl-O opens on the last tool activity, expanded (§3.6); otherwise on the newest block
        let sel = match self.t.last_activity() {
            Some(i) => {
                if let Some(b) = self.t.get_mut(i) {
                    b.expanded = true;
                }
                i
            }
            None => self.t.len().saturating_sub(1),
        };
        self.view = Some(ViewState { sel, top: sel });
        // TUI-OBSERVE: the lineage panel asks the Root afresh each time the view opens
        self.lineage.pending = true;
        crate::conn::spawn_lineage(conn::sock(&self.o.root_home), crate::render::lineage::ASK, self.tx.clone());
    }

    fn leave_view(&mut self) {
        let mut out = io::stdout();
        let _ = out.queue(LeaveAlternateScreen);
        let _ = out.flush();
        term::set_alt(false);
        self.view = None;
        self.need_full = true;
    }

    fn resize(&mut self, w: u16, h: u16) {
        let old_w = self.w.max(1) as usize;
        self.w = w;
        self.h = h;
        if self.view.is_some() {
            self.dirty = true;
            return;
        }
        // the rows above the caret, after the terminal's own reflow of the old live region
        let nw = (w as usize).max(1);
        let above: usize = self.prev.iter().take(self.prev_cursor_row).map(|l| if nw < old_w { l.width().div_ceil(nw).max(1) } else { 1 }).sum();
        let mut out = io::stdout();
        match crossterm::cursor::position() {
            Ok((_, cy)) => {
                let top = (cy as usize).saturating_sub(above) as u16;
                let _ = out.queue(MoveTo(0, top));
            }
            Err(_) => {
                let _ = out.queue(MoveToColumn(0));
                if above > 0 {
                    let _ = out.queue(MoveToPreviousLine(above.min(u16::MAX as usize) as u16));
                }
            }
        }
        let _ = out.queue(Clear(ClearType::FromCursorDown));
        let _ = out.flush();
        self.prev.clear();
        self.prev_cursor_row = 0;
        self.need_full = true;
        self.dirty = true;
    }

    // ---------------------------------------------------------------------------------------
    // Rendering
    // ---------------------------------------------------------------------------------------

    fn animating(&self) -> bool {
        self.info.busy() || self.t.activity_live() || self.t.gates.in_flight() || self.t.live().any(|(_, b)| matches!(&b.kind, Kind::Thinking { done: false, .. }))
    }

    pub fn render<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        let now = Instant::now();
        let now_ms = Self::now_ms();
        let (w, h) = (self.w.max(1) as usize, self.h.max(1) as usize);
        let spin = live::spin_at(self.t0, now);
        if self.hint.as_ref().is_some_and(|(_, until)| *until <= now) {
            self.hint = None;
        }
        if let Some(mut vs) = self.view {
            // TUI-OBSERVE: the lineage panel takes the foot of the view (at most a third of it)
            let panel = crate::render::lineage::rows(&self.lineage, w);
            let panel = if h >= 12 { panel.into_iter().take(h / 3).collect() } else { Vec::new() };
            let mut rows = transcript::render(&self.t, &mut vs, w, h - panel.len(), self.verbose, now);
            rows.resize(h - panel.len(), crate::render::Line::new());
            rows.extend(panel);
            self.view = Some(vs);
            out.queue(BeginSynchronizedUpdate)?;
            out.queue(MoveTo(0, 0))?;
            for (i, r) in rows.iter().enumerate() {
                term::write_line(out, r, self.o.no_color)?;
                out.queue(Clear(ClearType::UntilNewLine))?;
                if i + 1 < rows.len() {
                    out.write_all(b"\r\n")?;
                }
            }
            out.queue(Clear(ClearType::FromCursorDown))?;
            out.queue(EndSynchronizedUpdate)?;
            out.flush()?;
            self.after_flush(now);
            return Ok(());
        }
        let max_live = {
            let ui = Ui { t: &self.t, tray: &self.tray, ed: &self.ed, info: &self.info, verbose: self.verbose, overlay: self.overlay, hint: None, now, now_ms, no_color: self.o.no_color, spin };
            live::max_live(&ui, w, h)
        };
        let commits = live::commit(&mut self.t, w, max_live, self.verbose, now, spin);
        // while the Root waits for a typed confirmation, the hint says so (ADR-009)
        let hint = if self.panic_ask {
            Some(PANIC_HINT.to_string())
        } else {
            self.hint.as_ref().map(|(s, _)| s.clone()).or_else(|| self.acc.awaiting().map(|p| format!("type {p} and press Enter to confirm; anything else cancels")))
                .or_else(|| self.setup.awaiting().map(|(_, p)| format!("the Root asks (above): type `{p}` and press Enter to allow background use of the plan; anything else keeps it off")))
        };
        let ui = Ui { t: &self.t, tray: &self.tray, ed: &self.ed, info: &self.info, verbose: self.verbose, overlay: self.overlay, hint: hint.as_deref(), now, now_ms, no_color: self.o.no_color, spin };
        let region = live::region(&ui, w, h);
        out.queue(BeginSynchronizedUpdate)?;
        term::hide_cursor(out)?;
        if self.prev_cursor_row > 0 {
            out.queue(MoveToPreviousLine(self.prev_cursor_row as u16))?;
        } else {
            out.queue(MoveToColumn(0))?;
        }
        let full = self.need_full || !commits.is_empty();
        for l in &commits {
            write_up(out, l, w, self.o.no_color)?;
        }
        let n = region.rows.len();
        for (i, l) in region.rows.iter().enumerate() {
            // the last row is always rewritten: the cursor ends at its column 0 otherwise, and the
            // Clear(FromCursorDown) below would erase it (found by the vt100 property test, TUI-B2)
            if full || i + 1 == n || self.prev.get(i) != Some(l) {
                term::write_line(out, l, self.o.no_color)?;
                out.queue(Clear(ClearType::UntilNewLine))?;
            }
            if i + 1 < n {
                out.write_all(b"\r\n")?;
            }
        }
        out.queue(Clear(ClearType::FromCursorDown))?;
        let (cx, cy) = region.cursor.unwrap_or((0, n.saturating_sub(1)));
        let up = n.saturating_sub(1).saturating_sub(cy);
        if up > 0 {
            out.queue(MoveToPreviousLine(up as u16))?;
        }
        out.queue(MoveToColumn(cx as u16))?;
        out.queue(Show)?;
        out.queue(EndSynchronizedUpdate)?;
        out.flush()?;
        self.prev = region.rows;
        self.prev_cursor_row = cy.min(n.saturating_sub(1));
        self.need_full = false;
        self.after_flush(now);
        Ok(())
    }

    /// TUI-FIX (v0.5.1 user session: "Ctrl-D quit silently and left half an input box"): on the way
    /// out, the live region (input box, status bar, hint line) is erased, every block not yet printed
    /// goes up once, and one line says what keeps running and how to come back.
    pub fn leave<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        if self.view.take().is_some() {
            out.queue(LeaveAlternateScreen)?;
            term::set_alt(false);
        }
        let now = Instant::now();
        let w = self.w.max(1) as usize;
        let spin = live::spin_at(self.t0, now);
        out.queue(BeginSynchronizedUpdate)?;
        if self.prev_cursor_row > 0 {
            out.queue(MoveToPreviousLine(self.prev_cursor_row as u16))?;
        } else {
            out.queue(MoveToColumn(0))?;
        }
        out.queue(Clear(ClearType::FromCursorDown))?;
        let mut rows = live::commit(&mut self.t, w, 0, self.verbose, now, spin);
        rows.extend(live::live_rows(&self.t, w, self.verbose, now, spin));
        rows.extend(live::goodbye(&self.info, w, self.ever_attached && self.exit != Some(76)));
        for l in &rows {
            write_up(out, l, w, self.o.no_color)?;
        }
        out.queue(Show)?;
        out.queue(EndSynchronizedUpdate)?;
        out.flush()?;
        self.prev.clear();
        self.prev_cursor_row = 0;
        Ok(())
    }

    fn after_flush(&mut self, started: Instant) {
        let done = Instant::now();
        for at in self.pending_keys.drain(..) {
            Latency::push(&mut self.lat.key, done.duration_since(at));
        }
        for at in self.pending_frames.drain(..) {
            Latency::push(&mut self.lat.frame, done.duration_since(at));
        }
        if self.need_first_paint {
            self.need_first_paint = false;
            self.lat.first_paint_ms = Some(done.duration_since(self.t0).as_millis() as u64);
        }
        self.lat.renders += 1;
        self.last_render = Some(started);
        self.dirty = false;
        self.t.dirty = false;
    }

    /// When the loop should wake up next, if nothing arrives.
    fn next_wake(&self, now: Instant) -> Duration {
        let mut d = Duration::from_secs(1);
        if self.dirty || self.t.dirty {
            let since = self.last_render.map_or(Duration::MAX, |t| now.duration_since(t));
            d = d.min(Duration::from_millis(8).saturating_sub(since));
        }
        if self.animating() {
            d = d.min(Duration::from_millis(100));
        }
        if let Some(t) = self.retry_at {
            d = d.min(t.saturating_duration_since(now));
        }
        if let Some((_, t)) = &self.hint {
            d = d.min(t.saturating_duration_since(now));
        }
        if matches!(self.info.conn, Conn::Down { .. }) {
            d = d.min(Duration::from_millis(100));
        }
        d
    }

    /// The loop: wait, drain, render (at most once per 8 ms).
    pub fn run_loop<W: Write>(&mut self, rx: &Receiver<Ev>, out: &mut W) -> i32 {
        loop {
            let now = Instant::now();
            if self.retry_at.is_some_and(|t| t <= now) && !self.connecting && self.writer.is_none() {
                self.start_attach();
            }
            let wake = self.next_wake(now);
            match rx.recv_timeout(wake) {
                Ok(ev) => {
                    self.handle(ev);
                    let mut n = 0;
                    while let Ok(ev) = rx.try_recv() {
                        self.handle(ev);
                        n += 1;
                        if n > 10_000 || self.exit.is_some() {
                            break;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.animating() || matches!(self.info.conn, Conn::Down { .. }) {
                        self.dirty = true;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return 1,
            }
            if let Some(code) = self.exit {
                term::exit_within(term::QUIT_GRACE, code); // v0.6.0 (U1): `leave` cannot hold the exit up
                let _ = self.leave(out);
                return code;
            }
            let now = Instant::now();
            // frames are coalesced (one render per 8 ms); a keystroke renders at once (§6: p50 ≤ 4 ms)
            let due = self.last_render.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(8)) || !self.pending_keys.is_empty();
            if (self.dirty || self.t.dirty || self.need_full) && due && self.render(out).is_err() {
                return 1;
            }
        }
    }
}

/// The terminal went away: the main loop detaches and exits 0 (§5), and if it is stuck, `exit_now`
/// ends the process after `GONE_GRACE`.
fn hang_up(tx: &Sender<Ev>) {
    let _ = tx.send(Ev::Signal(signal_hook::consts::SIGHUP));
    term::exit_within(term::GONE_GRACE, 0);
}

/// The input thread: crossterm events, polled so that a cursor-position query can take the reader
/// in between (the resize path). v0.6.0 (U1): it waits on the terminal itself (`term::wait_tty`) and
/// asks crossterm only for what it holds or can read at once, so a terminal that hangs up is seen
/// here and does not reach crossterm's read loop, which would spin on it for ever.
fn spawn_input(tx: Sender<Ev>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        // up to 20 ms for the reader after the terminal said input is waiting (a cursor-position query
        // may hold it); no wait otherwise, which also picks up a resize within 20 ms
        let mut reader_wait = Duration::ZERO;
        while !stop.load(Ordering::SeqCst) {
            match event::poll(reader_wait) {
                Ok(true) => {}
                Ok(false) => {
                    reader_wait = match term::wait_tty(Duration::from_millis(20)) {
                        term::Tty::Gone => return hang_up(&tx),
                        term::Tty::Input => Duration::from_millis(20),
                        term::Tty::Quiet => Duration::ZERO,
                    };
                    continue;
                }
                Err(_) => return hang_up(&tx),
            }
            reader_wait = Duration::ZERO;
            let ev = match event::read() {
                Ok(Event::Key(k)) => Ev::Key(k, Instant::now()),
                Ok(Event::Paste(s)) => Ev::Paste(s, Instant::now()),
                Ok(Event::Resize(w, h)) => Ev::Resize(w, h),
                Ok(_) => continue,
                Err(_) => return hang_up(&tx),
            };
            if tx.send(ev).is_err() {
                return;
            }
        }
    });
}

/// v0.6.0 (U1): the backstop for a thread stuck in crossterm's reader (the input thread, or the main
/// loop in `resize`'s cursor-position query when the terminal hangs up during it): every 100 ms it
/// asks whether the terminal is gone, without crossterm, and if so hangs up.
fn spawn_watch(tx: Sender<Ev>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            if term::wait_tty(Duration::ZERO) == term::Tty::Gone {
                return hang_up(&tx);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

/// SIGINT goes to the main loop (Ctrl-C's rules); SIGTERM and SIGHUP too, and from v0.6.0 (U1) they
/// also bound the exit (`term::exit_within`): before, only the main loop acted on them, and a main
/// loop stuck in crossterm's reader ignored them until SIGKILL (the v0.5.6 user session).
pub fn spawn_signals(tx: Sender<Ev>) {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Ok(mut sigs) = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP]) else { return };
    std::thread::spawn(move || {
        for s in sigs.forever() {
            let sent = tx.send(Ev::Signal(s)).is_ok();
            if s != SIGINT {
                term::exit_within(term::QUIT_GRACE, 0);
            }
            if !sent {
                return;
            }
        }
    });
}

/// TTY mode. Returns the exit code.
pub fn run(o: Opts) -> i32 {
    let latency = o.latency;
    let (tx, rx) = mpsc::channel();
    let (ptx, prx) = mpsc::channel();
    term::install_panic_hook();
    if let Err(e) = term::enter() {
        term::restore();
        eprintln!("init-tui: cannot set up the terminal: {e}");
        return 1;
    }
    let (w, h) = terminal::size().unwrap_or((80, 24));
    let mut app = App::new(o, tx.clone(), ptx.clone(), w, h);
    conn::spawn_poller(conn::sock(&app.o.root_home), prx, tx.clone());
    let stop = Arc::new(AtomicBool::new(false));
    spawn_input(tx.clone(), stop.clone());
    spawn_watch(tx.clone(), stop.clone());
    spawn_signals(tx);
    let mut out = io::BufWriter::with_capacity(64 * 1024, io::stdout());
    let code = app.run_loop(&rx, &mut out);
    term::exit_within(term::QUIT_GRACE, code); // v0.6.0 (U1): also after a failed render
    let _ = out.flush();
    stop.store(true, Ordering::SeqCst);
    let _ = ptx.send(PollCmd::Stop);
    term::restore(); // the cursor is already below the goodbye line (`App::leave`)
    if latency {
        let _ = io::stderr().write_all(app.lat.report().as_bytes()); // `eprint!` panics on a terminal that is gone
    }
    code
}

