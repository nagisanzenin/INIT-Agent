//! ADR-009 from the owner's side (build/specs/ADR-009-spec.md; the Root's protocol is
//! build/status/SBX-009.md §A–§C): the TUI's cwd becomes the workspace right after the first
//! attach (`workspace.set`, before any owner line), `init --full` and `/full on|off` set full mode
//! (`full.set`), and `/undo` restores the workspace's last snapshot (`undo`). ADR-012: full access is
//! the charter's default; `init-agent --workspace` sends `workspace.set{cwd, mode:"workspace"}` to confine
//! this session to the workspace. The Root asks for a typed confirmation (`root.confirm` with
//! `data.phrase`) only when it wants one (`/full on` under a charter `sandbox.mode = "workspace"`,
//! `/undo`); the TUI shows its message, reads the owner's next line and resends the request with
//! `confirm` set to that line.
//!
//! A pure state machine: lines and answers in, [`Out`]s for the front end (TTY or line mode).
//! The requests go on their own connection (`conn::spawn_access`), never on the attach connection.

use crate::conn::ReqErr;
use serde_json::{Value, json};
use std::time::Duration;

/// The rule a workspace must meet (root/sandbox-profiles `validate_workspace`), in the owner's words.
pub const WORKSPACE_RULE: &str = "a workspace is a folder inside your home, not your home itself and not INIT's own folders";

/// TUI-FIX (v0.5.1 user sessions): with no workspace, the screen never said where the agent works,
/// and `/undo`'s advice ("cd into a project and run init-agent") sent the owner in a circle. This says
/// why there is none, where the agent works instead, what `/undo` can restore, and how to get one.
/// `refused` is the Root's `workspace.set` refusal (`code`, `message`); `full` the session's access.
/// `agent` is `init-agent` as the owner types it (v0.5.3, [`crate::app::agent_cmd`]).
pub fn no_workspace_text(cwd: Option<&str>, refused: Option<&(String, String)>, full: bool, agent: &str) -> String {
    let why = match (cwd, refused) {
        (Some(c), Some((_, m))) => format!("{c} is not one ({m})"),
        (Some(c), None) => format!("the Root set none for {c}"),
        (None, _) => "the current directory could not be read".to_string(),
    };
    let access = if full {
        "It has full access, so it can still change your files by their full path, but nothing it changes outside its own folder can be undone."
    } else {
        "This session is confined (workspace mode), so it can write only its own folder."
    };
    format!(
        "no workspace: {why}. The agent works in its own folder instead (INIT_HOME/work, ~/.init/work by default): \
         files it creates by name land there, not where you started init-agent. {access} /undo restores only a workspace's \
         snapshots, so it has nothing to restore in this session. To let it edit a project: {WORKSPACE_RULE}; cd into one \
         and run {agent} again."
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Workspace,
    Full(bool),
    Undo,
}

impl Op {
    pub fn cmd(&self) -> &'static str {
        match self {
            Op::Workspace => "workspace.set",
            Op::Full(_) => "full.set",
            Op::Undo => "undo",
        }
    }
    /// A workspace change and an undo clone the workspace (APFS clones, up to 2 GiB) before the
    /// Root answers, so the bound is generous.
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(120)
    }
    fn label(&self) -> &'static str {
        match self {
            Op::Workspace => "workspace",
            Op::Full(true) => "/full on",
            Op::Full(false) => "/full off",
            Op::Undo => "/undo",
        }
    }
}

/// One request: the op and its ICJ `args`.
#[derive(Clone, Debug, PartialEq)]
pub struct Req {
    pub op: Op,
    pub args: Value,
}

fn req(op: Op, confirm: Option<&str>) -> Req {
    let mut args = match op {
        Op::Full(on) => json!({"on": on}),
        _ => json!({}),
    };
    if let Some(c) = confirm {
        args["confirm"] = json!(c);
    }
    Req { op, args }
}

/// What the front end does.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// Send this request (`conn::spawn_access`).
    Send(Req),
    /// The Root's `AccessView` from an answer: the status bar's workspace and `FULL`.
    Access(Value),
    /// A warning-level notice from the TUI (the no-workspace notice).
    Notice(String),
    Info(String),
    Warn(String),
    Error(String),
    /// Ask the owner to type the phrase (the next line answers it).
    Ask(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ws {
    NotSent,
    InFlight,
    Done,
}

#[derive(Debug)]
pub struct Flow {
    /// The TUI's cwd as the OS gives it; None when it could not be read.
    cwd: Option<String>,
    want_full: bool,
    /// `init-agent --workspace` (ADR-012): this session is confined to the workspace.
    want_workspace: bool,
    ws: Ws,
    inflight: Option<Op>,
    confirm: Option<(Op, String)>,
    /// TUI-FIX (v0.5.1): the Root's refusal of the cwd as the workspace (`code`, `message`), for the
    /// no-workspace explanation and `/undo`'s advice.
    refused: Option<(String, String)>,
    /// v0.5.3: `init-agent` as the owner types it ([`crate::app::agent_cmd`]), for the texts that say to run it.
    agent: String,
    /// v0.6.0 (U2): the snapshot of an `/undo <id>` the Root asked to confirm ([`Flow::on_root_notice`]).
    undo_asked: Option<String>,
}

fn err_text(e: &ReqErr) -> String {
    match e {
        ReqErr::Unreachable(e) => format!("the Root is unreachable ({e})"),
        ReqErr::Proto(m) => m.clone(),
        ReqErr::Refused(c, m, _) => format!("{c}: {m}"),
    }
}

/// `~` for the home prefix (display only).
pub fn tilde(p: &str, home: Option<&str>) -> String {
    match home.filter(|h| h.len() > 1) {
        Some(h) if p == h => "~".into(),
        Some(h) => match p.strip_prefix(h).filter(|r| r.starts_with('/')) {
            Some(r) => format!("~{r}"),
            None => p.to_string(),
        },
        None => p.to_string(),
    }
}

impl Flow {
    /// `want_full` (`--full`) and `want_workspace` (`--workspace`) exclude each other (`main`
    /// refuses both); `want_full` wins if both are set.
    pub fn new(cwd: Option<String>, want_full: bool, want_workspace: bool) -> Flow {
        let want_workspace = want_workspace && !want_full;
        Flow { cwd, want_full, want_workspace, ws: Ws::NotSent, inflight: None, confirm: None, refused: None, agent: crate::app::DEFAULT_AGENT.into(),
            undo_asked: None }
    }

    /// `init-agent` as the owner types it, for the texts that tell them to run it (v0.5.3).
    pub fn with_agent(mut self, agent: &str) -> Flow {
        self.agent = agent.to_string();
        self
    }

    /// Owner lines wait while the workspace is being set (SBX-009 §A: before any owner line) and
    /// while an access request is in flight (its confirmation may need the next line).
    pub fn holds_lines(&self) -> bool {
        self.ws == Ws::InFlight || self.inflight.is_some()
    }

    /// An access request is in flight or the owner owes a confirmation.
    pub fn busy(&self) -> bool {
        self.holds_lines() || self.confirm.is_some()
    }

    /// The phrase the next line must equal, while a confirmation is pending.
    pub fn awaiting(&self) -> Option<&str> {
        self.confirm.as_ref().map(|(_, p)| p.as_str())
    }

    /// The first attach (later attaches send nothing: once per `init-agent` launch).
    pub fn on_attached(&mut self) -> Vec<Out> {
        if self.ws != Ws::NotSent {
            return vec![];
        }
        match self.cwd.clone() {
            Some(cwd) => {
                self.ws = Ws::InFlight;
                self.inflight = Some(Op::Workspace);
                let mut args = json!({"cwd": cwd});
                if self.want_workspace {
                    args["mode"] = json!("workspace");
                }
                vec![Out::Send(Req { op: Op::Workspace, args })]
            }
            None => {
                self.ws = Ws::Done;
                let mut out = vec![Out::Warn("cannot read the current directory, so there is no workspace".into())];
                out.extend(self.then_full());
                out
            }
        }
    }

    /// After the workspace answer: `--full` asks for full mode. `--workspace` without a cwd (no
    /// `workspace.set` was sent) turns full mode off instead.
    fn then_full(&mut self) -> Vec<Out> {
        let confine = std::mem::take(&mut self.want_workspace) && self.cwd.is_none();
        let on = std::mem::take(&mut self.want_full);
        if !on && !confine {
            return vec![];
        }
        self.inflight = Some(Op::Full(on));
        vec![Out::Send(req(Op::Full(on), None))]
    }

    /// v0.6.0 (U2; user session v0.5.6-new: plain `/undo` wanted `confirm`, `/undo <id>` wanted `/undo <id> confirm`): a
    /// Root notice, live. The Root's question for `/undo <id>` (`… Type /undo <id> confirm to restore it.`) lets the next
    /// line be `confirm` alone, as plain `/undo` takes it ([`Flow::undo_line`]); the TUI asks as it does for that one.
    pub fn on_root_notice(&mut self, text: &str) -> Vec<Out> {
        let id = text.strip_suffix(" confirm to restore it.").and_then(|r| r.rsplit_once("Type /undo ")).map(|(_, id)| id)
            .filter(|id| !id.is_empty() && !id.contains(char::is_whitespace) && text.starts_with(&format!("[root] /undo {id} restores ")));
        let Some(id) = id else { return vec![] };
        self.undo_asked = Some(id.to_string());
        // v0.6.0 (user session us-new2: "Type /undo <id> confirm" and then "type confirm and press Enter": two ways told
        // apart): both work, said once
        vec![Out::Ask(format!("to go ahead, type confirm and press Enter (or /undo {id} confirm, as the Root says); anything else cancels"))]
    }

    /// v0.6.0 (U2): the next line after the Root asked to confirm `/undo <id>`: `confirm` becomes `/undo <id> confirm`, the
    /// line the Root takes (it keeps no state between the two lines). Any line ends the question.
    pub fn undo_line(&mut self, text: &str) -> Option<String> {
        let id = self.undo_asked.take()?;
        (text.trim() == "confirm").then(|| format!("/undo {id} confirm"))
    }

    /// A line the owner submitted. `Some`: the access flow took it (a confirmation answer or an
    /// access command), so it is not sent as a line; `None`: an ordinary line.
    pub fn on_line(&mut self, text: &str) -> Option<Vec<Out>> {
        let t = text.trim();
        if let Some((op, phrase)) = self.confirm.take() {
            // v0.6.0 (U2): `/undo confirm`, the Root's own line for it, confirms plain /undo too
            if t == phrase || (op == Op::Undo && t.strip_prefix("/undo ").is_some_and(|c| c.trim() == phrase)) {
                self.inflight = Some(op);
                return Some(vec![Out::Send(req(op, Some(&phrase)))]);
            }
            return Some(vec![Out::Info(format!("{}: not confirmed; nothing changed", op.label()))]);
        }
        let op = match t {
            "/undo" => Op::Undo,
            "/full on" => Op::Full(true),
            "/full off" => Op::Full(false),
            _ => return None,
        };
        if self.inflight.is_some() {
            return Some(vec![Out::Warn(format!("{}: another access request is still running; try again in a moment", op.label()))]);
        }
        self.inflight = Some(op);
        Some(vec![Out::Send(req(op, None))])
    }

    /// `/undo` with no workspace (TUI-FIX, v0.5.1): what it can and cannot restore, and the real way
    /// to get a workspace, instead of "cd into a project and run init-agent" to someone who just did.
    fn undo_no_workspace(&self) -> String {
        let why = match (&self.cwd, &self.refused) {
            (Some(c), Some((_, m))) => format!(" ({c} is not one: {m})"),
            (Some(c), None) => format!(" (the Root set none for {c})"),
            (None, _) => String::new(),
        };
        format!(
            "/undo: nothing to restore. This session has no workspace{why}, and /undo restores only a workspace's snapshots: \
             what the agent wrote in its own folder (INIT_HOME/work) or elsewhere is not covered. To have /undo next time, \
             start {} in a project folder ({WORKSPACE_RULE}).",
            self.agent
        )
    }

    /// The Root's answer to `op`.
    pub fn on_answer(&mut self, op: Op, r: Result<Value, ReqErr>) -> Vec<Out> {
        if self.inflight == Some(op) {
            self.inflight = None;
        }
        let mut out = Vec::new();
        match (op, r) {
            (Op::Workspace, Ok(v)) => {
                self.ws = Ws::Done;
                out.push(Out::Access(v["access"].clone()));
                self.refused = v["refused"]["message"].as_str().map(|m| (v["refused"]["code"].as_str().unwrap_or("").to_string(), m.to_string()));
                // TUI-FIX (v0.5.1): with no workspace, the TUI says why, where the agent works, what
                // /undo can restore and how to get one; the Root's own one-liner (if any) does not
                if v["access"]["workspace"].is_null() {
                    let full = v["access"]["full"] == true;
                    out.push(Out::Notice(no_workspace_text(self.cwd.as_deref(), self.refused.as_ref(), full, &self.agent)));
                }
                out.extend(self.then_full());
            }
            (Op::Workspace, Err(e)) => {
                self.ws = Ws::Done;
                match &e {
                    // a Root that predates ADR-009: nothing changes for the owner (v0.1 access)
                    ReqErr::Refused(c, ..) if c == "root.unknown_cmd" => {}
                    _ => out.push(Out::Warn(format!("could not set the workspace: {}", err_text(&e)))),
                }
                out.extend(self.then_full());
            }
            (Op::Full(_), Ok(v)) => out.push(Out::Access(v["access"].clone())),
            (Op::Undo, Ok(v)) => {
                let r = &v["restored"];
                let s = |x: &Value, k: &str| x[k].as_str().unwrap_or("?").to_string();
                // v0.5.2 (user session v0.5.1-new: "/undo times are in UTC"): no raw `at` (UTC); the Root's
                // own `snapshot` notice for the restore gives the local time and the trigger. v0.5.3: plain
                // /undo never goes back to a state an /undo replaced, so the line names the one that does
                let saved = s(&v["saved"], "id");
                out.push(Out::Info(format!(
                    "/undo: restored snapshot {} of {}; the state before it is kept as snapshot {saved}, so /undo {saved} brings it back",
                    s(r, "id"),
                    s(r, "workspace")
                )));
            }
            (op, Err(ReqErr::Refused(code, msg, data))) if code == "root.confirm" => match data["phrase"].as_str().filter(|p| !p.trim().is_empty()) {
                Some(phrase) => {
                    let phrase = phrase.trim().to_string();
                    out.push(Out::Info(msg));
                    out.push(Out::Ask(format!("type {phrase} and press Enter to go ahead with {}; anything else cancels", op.label())));
                    self.confirm = Some((op, phrase));
                }
                None => out.push(Out::Error(format!("{}: the Root asked for a confirmation without a phrase", op.label()))),
            },
            (Op::Undo, Err(ReqErr::Refused(code, _, data))) if code == "root.mode" && data["reason"] == "no_workspace" => {
                out.push(Out::Warn(self.undo_no_workspace()))
            }
            (Op::Undo, Err(ReqErr::Refused(code, ..))) if code == "root.busy" => {
                out.push(Out::Warn("/undo: the agent is in the middle of a turn; try again when it is idle (Esc interrupts it)".into()))
            }
            // v0.5.2 (R-UNDO): the folder is the same as every snapshot: the Root says which and when; v0.5.3: or
            // the others hold only states an /undo replaced, and the Root names the `/undo <id>` that brings one back
            (Op::Undo, Err(ReqErr::Refused(code, msg, data))) if code == "root.not_found" && matches!(data["reason"].as_str(), Some("unchanged" | "replaced")) => {
                out.push(Out::Info(msg))
            }
            (Op::Undo, Err(ReqErr::Refused(code, ..))) if code == "root.not_found" => out.push(Out::Warn("/undo: there is no snapshot of this workspace to restore".into())),
            (Op::Full(_), Err(ReqErr::Refused(code, _, data))) if code == "root.mode" && data["reason"] == "charter" => {
                out.push(Out::Warn("full mode is disabled by the charter (sandbox.allow_full = false)".into()))
            }
            (op, Err(e)) => out.push(Out::Error(format!("{}: {}", op.label(), err_text(&e)))),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(code: &str, data: Value) -> Result<Value, ReqErr> {
        Err(ReqErr::Refused(code.into(), "msg".into(), data))
    }

    fn view(ws: Option<&str>, full: bool) -> Value {
        json!({"access": if full { "full" } else if ws.is_some() { "workspace" } else { "read_home" }, "allow_full": true, "full": full,
               "mode": "full", "read_home": true, "restart_pending": false, "snapshot": null, "workspace": ws})
    }

    #[test]
    fn workspace_first_then_lines() {
        let mut f = Flow::new(Some("/Users/o/proj".into()), false, false);
        assert!(!f.holds_lines());
        let out = f.on_attached();
        assert_eq!(out, [Out::Send(Req { op: Op::Workspace, args: json!({"cwd": "/Users/o/proj"}) })]);
        assert!(f.holds_lines(), "no owner line before the workspace answer");
        assert!(f.on_attached().is_empty(), "once per launch");
        let out = f.on_answer(Op::Workspace, Ok(json!({"access": view(Some("/Users/o/proj"), false), "changed": true, "refused": null})));
        assert_eq!(out, [Out::Access(view(Some("/Users/o/proj"), false))]);
        assert!(!f.holds_lines());
        assert_eq!(f.on_line("hello"), None);
    }

    /// TUI-FIX (v0.5.1 user sessions): with no workspace the screen says why, where the agent works
    /// instead, what /undo can restore and the rule for a workspace, in every case (the Root's own
    /// "no workspace" one-liner says none of that); a workspace gets no such notice.
    #[test]
    fn no_workspace_says_where_the_agent_works_and_what_undo_restores() {
        let mut f = Flow::new(Some("/private/tmp/demo".into()), false, false);
        f.on_attached();
        let out = f.on_answer(Op::Workspace, Ok(json!({"access": view(None, true), "changed": true,
            "refused": {"code": "outside_home", "message": "the launch directory is outside your home"}})));
        let Out::Notice(t) = &out[1] else { panic!("{out:?}") };
        for want in ["/private/tmp/demo is not one (the launch directory is outside your home)", "works in its own folder instead (INIT_HOME/work",
            "not where you started init-agent", "full access", "/undo restores only a workspace's snapshots", "a folder inside your home, not your home itself"] {
            assert!(t.contains(want), "missing {want:?} in {t}");
        }
        assert!(!t.contains("cd into a project and run init-agent to let me edit it"));
        // --workspace with no workspace: confined to its own folder
        let mut f = Flow::new(Some("/Users/o".into()), false, true);
        f.on_attached();
        let out = f.on_answer(Op::Workspace, Ok(json!({"access": view(None, false), "changed": false, "refused": {"code": "home", "message": "the launch directory is your home itself"}})));
        assert!(matches!(&out[1], Out::Notice(t) if t.contains("your home itself") && t.contains("can write only its own folder")), "{out:?}");
        // /undo then says what it cannot restore, not "cd into a project and run init-agent"
        f.on_line("/undo");
        let out = f.on_answer(Op::Undo, refused("root.mode", json!({"reason": "no_workspace"})));
        let Out::Warn(u) = &out[0] else { panic!("{out:?}") };
        assert!(u.starts_with("/undo: nothing to restore. This session has no workspace (/Users/o is not one: the launch directory is your home itself)"), "{u}");
        assert!(u.contains("not covered") && u.contains("a folder inside your home") && !u.contains("cd into a project and run"), "{u}");
        // a workspace: no notice
        let mut f = Flow::new(Some("/Users/o/proj".into()), false, false);
        f.on_attached();
        assert_eq!(f.on_answer(Op::Workspace, Ok(json!({"access": view(Some("/Users/o/proj"), false), "changed": true}))).len(), 1);
    }

    #[test]
    fn full_flag_follows_the_workspace_and_confirms() {
        let mut f = Flow::new(Some("/p".into()), true, false);
        f.on_attached();
        let out = f.on_answer(Op::Workspace, Ok(json!({"access": view(Some("/p"), false), "changed": false})));
        assert_eq!(out.last(), Some(&Out::Send(Req { op: Op::Full(true), args: json!({"on": true}) })));
        assert!(f.holds_lines());
        let out = f.on_answer(Op::Full(true), refused("root.confirm", json!({"phrase": "confirm"})));
        assert_eq!(out[0], Out::Info("msg".into()));
        assert!(matches!(&out[1], Out::Ask(a) if a.starts_with("type confirm ")));
        assert_eq!(f.awaiting(), Some("confirm"));
        assert!(f.busy() && !f.holds_lines(), "the next line is the answer");
        let out = f.on_line(" confirm ").unwrap();
        assert_eq!(out, [Out::Send(Req { op: Op::Full(true), args: json!({"confirm": "confirm", "on": true}) })]);
        let out = f.on_answer(Op::Full(true), Ok(json!({"access": view(Some("/p"), true), "changed": true, "snapshot": null})));
        assert_eq!(out, [Out::Access(view(Some("/p"), true))]);
        assert!(!f.busy());
    }

    /// ADR-012: `--workspace` confines the session in the `workspace.set` itself; `/full on` under a
    /// full-default charter is answered at once (no confirmation), and `--full` asks without one.
    #[test]
    fn workspace_flag_confines_and_full_needs_no_confirmation_by_default() {
        let mut f = Flow::new(Some("/p".into()), false, true);
        assert_eq!(f.on_attached(), [Out::Send(Req { op: Op::Workspace, args: json!({"cwd": "/p", "mode": "workspace"}) })]);
        let out = f.on_answer(Op::Workspace, Ok(json!({"access": view(Some("/p"), false), "changed": true})));
        assert_eq!(out, [Out::Access(view(Some("/p"), false))], "no full.set follows --workspace");
        assert!(!f.busy());
        assert_eq!(f.on_line("/full on").unwrap(), [Out::Send(Req { op: Op::Full(true), args: json!({"on": true}) })]);
        let out = f.on_answer(Op::Full(true), Ok(json!({"access": view(Some("/p"), true), "changed": true, "snapshot": null})));
        assert_eq!(out, [Out::Access(view(Some("/p"), true))]);
        assert!(!f.busy() && f.awaiting().is_none());
        // without a cwd there is no workspace.set, so --workspace turns full mode off directly
        let mut f = Flow::new(None, false, true);
        let out = f.on_attached();
        assert!(matches!(&out[0], Out::Warn(_)));
        assert_eq!(out[1], Out::Send(Req { op: Op::Full(false), args: json!({"on": false}) }));
        // the default launch sends no mode
        let mut f = Flow::new(Some("/p".into()), false, false);
        assert_eq!(f.on_attached(), [Out::Send(Req { op: Op::Workspace, args: json!({"cwd": "/p"}) })]);
        // --full wins over --workspace (main refuses both together)
        let mut f = Flow::new(Some("/p".into()), true, true);
        assert_eq!(f.on_attached(), [Out::Send(Req { op: Op::Workspace, args: json!({"cwd": "/p"}) })]);
    }

    /// v0.6.0 (U2; user session v0.5.6-new: plain /undo wanted `confirm`, `/undo <id>` wanted `/undo <id> confirm`): plain
    /// /undo also takes the Root's own `/undo confirm`; the Root's question for `/undo <id>` lets `confirm` stand for its
    /// `/undo <id> confirm`, for the next line only; a notice that is not that question asks nothing.
    #[test]
    fn both_undo_forms_take_the_same_answers() {
        let mut f = Flow::new(Some("/p".into()), false, false);
        f.on_attached();
        f.on_answer(Op::Workspace, Ok(json!({"access": view(Some("/p"), false), "changed": false})));
        f.on_line("/undo");
        f.on_answer(Op::Undo, refused("root.confirm", json!({"phrase": "confirm", "snapshot": {"id": "s1"}})));
        assert_eq!(f.on_line(" /undo confirm ").unwrap(), [Out::Send(Req { op: Op::Undo, args: json!({"confirm": "confirm"}) })]);
        let id = "20261101T163131.853Z-project";
        let q = format!("[root] /undo {id} restores /p to that snapshot, taken 2026-11-01 23:31:31 +07:00 at launch. Everything changed in the \
            folder since then, by you or the agent, is replaced; the folder as it is now is saved first, so this can be undone. Type /undo {id} confirm \
            to restore it.");
        assert_eq!(f.on_root_notice(&q), [Out::Ask(format!("to go ahead, type confirm and press Enter (or /undo {id} confirm, as the Root says); anything else cancels"))]);
        assert_eq!(f.undo_line(" confirm "), Some(format!("/undo {id} confirm")));
        assert_eq!(f.undo_line("confirm"), None, "the next line only");
        f.on_root_notice(&q);
        assert_eq!(f.undo_line("hello"), None);
        assert_eq!(f.undo_line("confirm"), None, "any line ends the question");
        for other in ["[root] /undo list: 2 snapshots", &q.replace(&format!("Type /undo {id}"), "Type /undo other"), &format!("[root] {id} Type /undo {id} confirm to restore it.")] {
            assert!(f.on_root_notice(other).is_empty(), "{other}");
            assert_eq!(f.undo_line("confirm"), None, "{other}");
        }
    }

    #[test]
    fn undo_asks_then_restores_or_cancels() {
        let mut f = Flow::new(Some("/p".into()), false, false);
        f.on_attached();
        f.on_answer(Op::Workspace, Ok(json!({"access": view(Some("/p"), false), "changed": false})));
        assert_eq!(f.on_line("/undo").unwrap(), [Out::Send(Req { op: Op::Undo, args: json!({}) })]);
        assert!(f.holds_lines(), "the confirmation may need the next line");
        f.on_answer(Op::Undo, refused("root.confirm", json!({"phrase": "yes", "snapshot": {"id": "s1"}})));
        // a wrong answer cancels, and is not sent as a line
        assert_eq!(f.on_line("no").unwrap(), [Out::Info("/undo: not confirmed; nothing changed".into())]);
        assert_eq!(f.awaiting(), None);
        f.on_line("/undo");
        f.on_answer(Op::Undo, refused("root.confirm", json!({"phrase": "yes"})));
        assert_eq!(f.on_line("yes").unwrap(), [Out::Send(Req { op: Op::Undo, args: json!({"confirm": "yes"}) })]);
        let done = json!({"restored": {"at": "2026-10-20T21:00:00Z", "id": "s1", "reason": "session", "workspace": "/p"},
                          "saved": {"at": "2026-10-20T21:05:00Z", "id": "s2", "reason": "pre_undo", "workspace": "/p"}});
        let out = f.on_answer(Op::Undo, Ok(done));
        assert!(matches!(&out[0], Out::Info(t) if t.starts_with("/undo: restored snapshot s1 of /p") && !t.contains("21:00:00Z") && t.contains("kept as snapshot s2")), "{out:?}");
        // v0.5.3: plain /undo never goes back to a state an /undo replaced, so the line names the one that does
        assert!(matches!(&out[0], Out::Info(t) if t.ends_with("kept as snapshot s2, so /undo s2 brings it back") && !t.contains("/undo again")), "{out:?}");
        // and the Root's own words when only replaced states differ from the folder
        f.on_line("/undo");
        let msg = "/undo has nothing to restore: ... /undo s2 brings back ...";
        let out = f.on_answer(Op::Undo, Err(ReqErr::Refused("root.not_found".into(), msg.into(), json!({"reason": "replaced"}))));
        assert_eq!(out, [Out::Info(msg.into())]);
    }

    #[test]
    fn refusals_and_old_roots() {
        let mut f = Flow::new(Some("/p".into()), true, false);
        f.on_attached();
        let out = f.on_answer(Op::Workspace, refused("root.unknown_cmd", Value::Null));
        assert!(matches!(&out[..], [Out::Send(Req { op: Op::Full(true), .. })]), "an older Root: silent; --full still asked: {out:?}");
        let out = f.on_answer(Op::Full(true), refused("root.mode", json!({"reason": "charter"})));
        assert!(matches!(&out[0], Out::Warn(t) if t.contains("allow_full")));
        f.on_line("/undo");
        assert!(matches!(&f.on_answer(Op::Undo, refused("root.mode", json!({"reason": "no_workspace"})))[0], Out::Warn(t) if t.contains("nothing to restore")));
        f.on_line("/undo");
        assert!(matches!(&f.on_answer(Op::Undo, refused("root.not_found", Value::Null))[0], Out::Warn(t) if t.contains("no snapshot")));
        f.on_line("/undo");
        assert!(matches!(&f.on_answer(Op::Undo, refused("root.busy", Value::Null))[0], Out::Warn(t) if t.contains("when it is idle")));
        f.on_line("/full off");
        assert!(matches!(&f.on_line("/undo").unwrap()[0], Out::Warn(t) if t.contains("still running")));
        assert_eq!(f.on_answer(Op::Full(false), Ok(json!({"access": view(Some("/p"), false)}))), [Out::Access(view(Some("/p"), false))]);
        let mut f = Flow::new(None, false, false);
        assert!(matches!(&f.on_attached()[0], Out::Warn(_)));
        assert!(!f.holds_lines());
    }

    #[test]
    fn tilde_paths() {
        assert_eq!(tilde("/Users/o/proj", Some("/Users/o")), "~/proj");
        assert_eq!(tilde("/Users/o", Some("/Users/o")), "~");
        assert_eq!(tilde("/Users/other/x", Some("/Users/o")), "/Users/other/x");
        assert_eq!(tilde("/x", None), "/x");
    }

    /// v0.5.2 (R-UNDO): plain `/undo` on a folder that equals every snapshot shows the Root's own
    /// message (which snapshot, when, and `/undo list`), not "there is no snapshot".
    #[test]
    fn undo_unchanged_shows_the_roots_message() {
        let mut f = Flow::new(Some("/Users/o/proj".into()), false, false);
        f.on_attached();
        f.on_answer(Op::Workspace, Ok(json!({"access": view(Some("/Users/o/proj"), false)})));
        f.on_line("/undo");
        let m = "/undo has nothing to restore: /Users/o/proj is the same as every snapshot of it, so nothing changed since the newest (20261028T111910.728Z-project, taken 2026-10-28 18:19:10 +07:00 at launch); /undo list shows them";
        let out = f.on_answer(Op::Undo, Err(ReqErr::Refused("root.not_found".into(), m.into(), json!({"reason": "unchanged"}))));
        assert_eq!(out, [Out::Info(m.into())]);
        f.on_line("/undo");
        let out = f.on_answer(Op::Undo, Err(ReqErr::Refused("root.not_found".into(), "x".into(), json!({}))));
        assert_eq!(out, [Out::Warn("/undo: there is no snapshot of this workspace to restore".into())]);
        // `/undo list` and `/undo <id>` are the Root's lines: the access flow does not take them
        assert_eq!(f.on_line("/undo list"), None);
        assert_eq!(f.on_line("/undo 20261028T111910.728Z-project confirm"), None);
    }

    /// v0.5.3 (the v0.5.2 post-release review, finding 4): the no-workspace texts told the owner to "run
    /// init-agent again", a bare command a fresh Mac does not find (~/.local/bin is not on its PATH). They
    /// name the launcher by its path.
    #[test]
    fn no_workspace_lines_name_the_launcher_by_its_path() {
        let mut f = Flow::new(Some("/Users/o".into()), false, true);
        f.on_attached();
        let out = f.on_answer(Op::Workspace, Ok(json!({"access": view(None, false), "refused": {"code": "home", "message": "the launch directory is your home itself"}})));
        let Out::Notice(t) = &out[1] else { panic!("{out:?}") };
        assert!(t.contains("cd into one and run ~/.local/bin/init-agent again.") && !t.contains("run init-agent"), "{t}");
        f.on_line("/undo");
        let out = f.on_answer(Op::Undo, refused("root.mode", json!({"reason": "no_workspace"})));
        let Out::Warn(u) = &out[0] else { panic!("{out:?}") };
        assert!(u.contains("start ~/.local/bin/init-agent in a project folder") && !u.contains("start init-agent"), "{u}");
        // the TUI's own launcher, as it prints it (crate::app::agent_cmd)
        let mut f = Flow::new(Some("/Users/o".into()), false, true).with_agent("INIT_ROOT_HOME=/rh '/opt/my bin/init-agent'");
        f.on_attached();
        let out = f.on_answer(Op::Workspace, Ok(json!({"access": view(None, false)})));
        assert!(matches!(&out[1], Out::Notice(t) if t.ends_with("cd into one and run INIT_ROOT_HOME=/rh '/opt/my bin/init-agent' again.")), "{out:?}");
        f.on_line("/undo");
        let out = f.on_answer(Op::Undo, refused("root.mode", json!({"reason": "no_workspace"})));
        assert!(matches!(&out[0], Out::Warn(u) if u.contains("start INIT_ROOT_HOME=/rh '/opt/my bin/init-agent' in a project folder")), "{out:?}");
    }
}
