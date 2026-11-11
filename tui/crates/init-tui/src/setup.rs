//! UX-KEYMODEL (v0.2.0-preview): the first-run setup, `/key`, `/model` and `/setup`, from the owner's side. The
//! Root owns keys and the charter (root `providers.rs`): this flow only asks and sends `providers.list`,
//! `providers.add`, `keys.set` and `model.use` on its own request connections, never on the attach connection,
//! never to the kernel or the agent.
//!
//! First run: when `providers.list` says the selected model has no usable key, the owner picks a provider, its URL
//! when it needs one, the key (hidden input) and a model; then the Root applies it and restarts the agent. A Root
//! that does not know `providers.list` (older) answers `root.unknown_cmd`, and nothing changes.
//!
//! A pure state machine like `access.rs`: lines, secrets and answers in, [`Out`]s for the front end. The secret is
//! handed back in [`Out::SendKey`] for the front end to frame, send and zero; it is never in an `Info` text.
//!
//! TUI-PICKER (docs/tui.md §3.7.2): in TTY mode ([`Flow::with_pickers`]) every list choice (the provider, the
//! model, `/model`, `/key`'s provider) is an [`Out::Pick`]: the owner moves with the arrow keys and presses Enter,
//! and the front end hands the choice back with [`Flow::on_pick`]. Line mode keeps the numbered prompts, so
//! scripts and pipes work as before. Free-text fields (the URL, the model id, the price, the hidden key) stay
//! text inputs.
//!
//! v0.6.0 (the reasoning effort per model): `/model`'s chosen model opens a second picker with the effort values the
//! Root's `providers.list` gives for it (the Root's one table; none for a gateway or local model, or from an older
//! Root), the current one, and the cost note. Line mode and `/model <n|provider/model> [effort]` name it after the
//! model. A value the model does not take is refused here before any request, and again by the Root.

use crate::conn::ReqErr;
use crate::render::picker::{Opt, Picker, Who};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    List,
    Add,
    Use,
    Key,
    /// Providers v2 (PV-17, §4.4): the catalog's models, the owner's default, sign-in and sign-out.
    Models,
    Select,
    Login,
    Logout,
    /// Lane AUTH §5.2: background use of a plan (`login.consent{provider, background, confirm?}`).
    Consent,
}

impl Op {
    pub fn cmd(&self) -> &'static str {
        match self {
            Op::List => "providers.list",
            Op::Add => "providers.add",
            Op::Use => "model.use",
            Op::Key => "keys.set",
            Op::Models => "models.list",
            Op::Select => "model.select",
            Op::Login => "login.start",
            Op::Logout => "logout",
            Op::Consent => "login.consent",
        }
    }
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(if matches!(self, Op::List | Op::Models) { 10 } else { 60 })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Req {
    pub op: Op,
    pub args: Value,
}

#[derive(Debug, PartialEq)]
pub enum Out {
    Send(Req),
    /// `keys.set{provider, secret}`: the front end builds the frame, sends it, and zeroes every copy.
    SendKey { provider: String, secret: Vec<u8> },
    Info(String),
    /// The §4.3 review (S3): an address or command to copy, shown alone with no prefix ([`crate::model::Kind::Copy`]).
    Copy(String),
    Warn(String),
    Error(String),
    /// Secret input on (the box shows only a mask) or off.
    Secret(bool),
    /// TUI-PICKER: open this picker; its choice comes back through [`Flow::on_pick`], Esc through [`Flow::cancel`].
    Pick(Picker),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    FirstRun,
    Setup,
    Model,
    Key,
    /// `/providers`, `/login`, `/logout` (providers v2).
    Providers,
    Login,
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Idle,
    Provider,
    Url,
    Key,
    Model,
    ModelId,
    Price,
    /// `/model` showed its numbered list; the next line picks.
    Pick(Vec<(String, String)>),
    /// v0.6.0: `/model`'s second picker, the chosen model's effort values.
    Effort { provider: String, model: String, values: Vec<String> },
    /// TUI-PICKER: `/key` with no provider and several configured: the picker chooses whose key.
    KeyWho(Vec<String>),
    /// Lane AUTH §5.2: the Root asked its consent question; the next line answers it (only its phrase allows).
    Consent { provider: String, phrase: String },
}

#[derive(Clone, Debug, Default)]
struct Choice {
    preset: String,
    display: String,
    alias: String,
    tested: bool,
    url: Option<String>,
    default_url: Option<String>,
    needs_key: bool,
    models: Vec<String>,
    /// The catalog's prices of `models`, for the model picker's descriptions.
    model_desc: Vec<String>,
    model: Option<String>,
    price: Option<String>,
}

#[derive(Debug)]
pub struct Flow {
    /// The key field can be hidden: TTY mode, or line mode reading a pipe (nothing echoes it). Line mode on a
    /// terminal cannot hide it, so the owner stores the key with `init-root keys set` instead.
    can_hide: bool,
    /// This install's `init-root` as the owner types it ([`crate::app::root_cmd`]): it is not on PATH.
    root: String,
    checked: bool,
    step: Step,
    inflight: Option<(Op, Why)>,
    why: Why,
    arg: Option<String>,
    ch: Choice,
    /// `/key`'s provider (standalone, not in the first-run flow).
    key_only: Option<String>,
    catalog: Vec<Value>,
    /// TUI-PICKER: list choices are pickers (TTY mode), not numbered prompts (line mode).
    pickers: bool,
    /// v0.5.3: `init-agent` as the owner types it ([`crate::app::agent_cmd`]): it may not be on PATH.
    agent: String,
    /// v0.5.4 (user session: the charter's hash changed after setup and nothing had said why): this setup's
    /// `providers.add` wrote the provider into charter.toml (its answer's `changed`), so "Setup done." says so.
    charter_changed: bool,
    /// v0.6.0: `/model`'s rows from `providers.list` (each with its `effort` values) and the selection's effort.
    models: Vec<Value>,
    effort: Option<String>,
    /// Providers v2: `/model`'s rows came from `models.list`, so the choice goes out as `model.select`.
    v2: bool,
    /// The provider of the `login.consent` in flight (its typed confirmation names it).
    consent_for: Option<String>,
    /// The §4.3 review (S1): the provider whose sign-in this TUI started (`/login <provider>`). Only that TUI asks
    /// the background-consent question when the Root's `login` notice comes; every attached TUI gets the notice.
    login_from: Option<String>,
}

fn err_text(e: &ReqErr) -> String {
    match e {
        ReqErr::Unreachable(e) => format!("the Root is unreachable ({e})"),
        ReqErr::Proto(m) => m.clone(),
        ReqErr::Refused(c, m, _) => format!("{c}: {m}"),
    }
}

fn exp(tested: &str) -> &'static str {
    if tested == "live" { "live-tested" } else { "experimental (not live-tested)" }
}

/// v0.6.0: a `providers.list` model row's effort values (none from an older Root, or for a model INIT has no table
/// for) and its default.
fn efforts(x: &Value) -> (Vec<String>, Option<String>) {
    (x["effort"].as_array().into_iter().flatten().filter_map(|e| e.as_str().map(String::from)).collect(), x["default_effort"].as_str().map(String::from))
}

/// v0.6.0 (docs/tui.md §3.7.2): `/model`'s second picker for the model `what`: its effort `values`, `current` tagged
/// (the selected model's) or else the default, the focus on `keep` (what runs if the owner just presses Enter, as the
/// Root keeps it), and the cost note in the question.
pub fn effort_picker(what: &str, values: &[String], default: Option<&str>, current: Option<&str>, keep: Option<&str>) -> Picker {
    let opts = values.iter().enumerate().map(|(i, v)| {
        let o = Opt::new(i, v.as_str());
        if Some(v.as_str()) == current { o.tag("current") } else if Some(v.as_str()) == default { o.tag("default") } else { o }
    }).collect();
    let title = format!("Reasoning effort for {what} (higher effort = more reasoning tokens, billed as output: more spend)");
    let focus = values.iter().position(|v| Some(v.as_str()) == keep).unwrap_or(0);
    Picker::new(Who::Tui, "effort", title, opts).focus_id(focus).esc("change nothing")
}

/// `<n|provider/model> [effort]`: the model word and the effort, or None for more words.
fn model_and_effort(t: &str) -> Option<(&str, Option<String>)> {
    let mut w = t.split_whitespace();
    let r = (w.next().unwrap_or(""), w.next().map(String::from));
    w.next().is_none().then_some(r)
}

/// A catalog preset's model ids. v0.5.3: a live-tested provider can list a model that is not (OpenAI's gpt-6-astra
/// beside the qualified gpt-6.1-sol), so such a model is marked.
fn model_ids(c: &Value) -> Vec<String> {
    let live = c["tested"] == "live";
    c["models"].as_array().into_iter().flatten().filter_map(|m| {
        let id = m["id"].as_str()?;
        let experimental = m.get("tested").and_then(Value::as_str).is_some_and(|t| t != "live");
        Some(if live && experimental { format!("{id} (experimental)") } else { id.to_string() })
    }).collect()
}

impl Flow {
    /// `root_home` and `home` (HOME): which `init-root` the key-setup texts name ([`crate::app::root_cmd`]).
    pub fn new(can_hide: bool, root_home: &std::path::Path, home: Option<&str>) -> Flow {
        Flow { can_hide, root: crate::app::root_cmd(root_home, home, ""), checked: false, step: Step::Idle, inflight: None, why: Why::FirstRun, arg: None, ch: Choice::default(), key_only: None, catalog: vec![], pickers: false, agent: crate::app::DEFAULT_AGENT.into(), charter_changed: false,
            models: vec![], effort: None, v2: false, consent_for: None, login_from: None }
    }

    /// TTY mode: list choices are pickers ([`Out::Pick`]).
    pub fn with_pickers(mut self) -> Flow {
        self.pickers = true;
        self
    }

    /// `init-agent` as the owner types it, for the text that tells them to run it (v0.5.3).
    pub fn with_agent(mut self, agent: &str) -> Flow {
        self.agent = agent.to_string();
        self
    }

    /// TUI-PICKER: the owner chose the option `id` in the picker this flow opened (the same as typing its
    /// number in line mode).
    pub fn on_pick(&mut self, id: usize) -> Vec<Out> {
        if self.inflight.is_some() {
            return vec![];
        }
        match self.step.clone() {
            Step::KeyWho(list) => {
                let Some(p) = list.get(id).cloned() else { return vec![] };
                self.step = Step::Idle;
                self.key_only = Some(p);
                self.ask_key()
            }
            Step::Provider | Step::Model | Step::Pick(_) => self.answer(&(id + 1).to_string()),
            Step::Effort { provider, model, values } => {
                let Some(e) = values.get(id).cloned() else { return vec![] };
                self.step = Step::Idle;
                vec![self.send(self.model_op(), Why::Model, json!({"provider": provider, "model": model, "effort": e}))]
            }
            _ => vec![],
        }
    }

    /// The next owner line belongs to this flow (or waits for its answer).
    #[cfg(test)]
    pub fn holds_lines(&self) -> bool {
        self.step != Step::Idle || self.inflight.is_some()
    }
    pub fn secret_mode(&self) -> bool {
        self.step == Step::Key
    }
    pub fn busy(&self) -> bool {
        self.inflight.is_some()
    }
    /// The Root's background-consent question waits for its answer: (provider, phrase).
    pub fn awaiting(&self) -> Option<(&str, &str)> {
        match &self.step {
            Step::Consent { provider, phrase } => Some((provider, phrase)),
            _ => None,
        }
    }
    /// The §4.3 review (S1): the consent question came while another question waits for the owner's answer, so it is
    /// not asked now; background use stays off.
    pub fn consent_not_now(&mut self) -> Vec<Out> {
        let Step::Consent { provider, .. } = std::mem::replace(&mut self.step, Step::Idle) else { return vec![] };
        vec![Out::Info(format!("{provider}: background use of the plan stays off. The Root's question was not asked now, as another question waits for your answer; /login {provider} background on asks it again"))]
    }
    #[cfg(test)]
    pub fn inflight_op(&self) -> Option<Op> {
        self.inflight.map(|(op, _)| op)
    }

    fn send(&mut self, op: Op, why: Why, args: Value) -> Out {
        if op == Op::Consent {
            self.consent_for = args["provider"].as_str().map(String::from);
        }
        self.inflight = Some((op, why));
        Out::Send(Req { op, args })
    }

    /// After the first attach: one `providers.list` to decide on the first run.
    pub fn on_attached(&mut self) -> Vec<Out> {
        if self.checked {
            return vec![];
        }
        self.checked = true;
        vec![self.send(Op::List, Why::FirstRun, json!({}))]
    }

    /// Lane AUTH §5.2: the Root's `notice{code:"login", data:{provider, ok, error?, background}}`. A sign-in that worked
    /// without background consent asks for it once (the Root's own question and phrase); a failed one says why.
    pub fn on_login_notice(&mut self, d: &Value) -> Vec<Out> {
        let p = d["provider"].as_str().unwrap_or("").to_string();
        let ours = !p.is_empty() && self.login_from.as_deref() == Some(p.as_str());
        if ours {
            self.login_from = None;
        }
        match (d["ok"].as_bool(), d["background"].as_bool()) {
            _ if p.is_empty() => vec![],
            // the §4.3 review (S1): a sign-in another TUI or a terminal started is that one's to ask about
            (Some(true), Some(false)) if !ours => vec![Out::Info(format!("{p}: signed in; background use of the plan is off (/login {p} background on asks)"))],
            _ if self.inflight.is_some() || self.step != Step::Idle => vec![],
            (Some(true), Some(false)) => vec![self.send(Op::Consent, Why::Login, json!({"provider": p, "background": true}))],
            (Some(false), _) => vec![Out::Warn(format!("{p}: sign-in did not complete ({}); /login {p} tries again", d["error"].as_str().unwrap_or("no reason given")))],
            _ => vec![],
        }
    }

    /// `/key [provider]`, `/model [n|provider/model]`, `/setup`, and every line while the flow asks. None: not ours.
    pub fn on_line(&mut self, text: &str) -> Option<Vec<Out>> {
        let t = text.trim();
        if self.inflight.is_some() {
            return Some(vec![Out::Warn("waiting for the Root; your line was not sent".into())]);
        }
        if self.step != Step::Idle {
            if matches!(t, "/skip" | "/cancel") {
                return Some(self.cancel());
            }
            return Some(self.answer(t));
        }
        let (word, rest) = t.split_once(char::is_whitespace).map_or((t, ""), |(w, r)| (w, r.trim()));
        let arg = (!rest.is_empty()).then(|| rest.to_string());
        let why = match word {
            "/key" => Why::Key,
            "/model" => Why::Model,
            "/setup" if arg.is_none() => Why::Setup,
            "/providers" if arg.is_none() => Why::Providers,
            // Providers v2 (§3.4.3): the Root signs in (it opens the browser) and signs out; the TUI only asks.
            "/login" | "/logout" => {
                let words: Vec<&str> = arg.as_deref().unwrap_or("").split_whitespace().collect();
                // `/login <provider> background on|off`: the plan's background use (lane AUTH §5.2)
                if let (["/login"], [p, "background", v @ ("on" | "off")]) = ([word], words.as_slice()) {
                    return Some(vec![self.send(Op::Consent, Why::Login, json!({"provider": p, "background": *v == "on"}))]);
                }
                let Some(p) = arg.filter(|a| !a.contains(char::is_whitespace)) else {
                    return Some(vec![Out::Warn(format!("{word} <provider> (Sign in with ChatGPT: {word} openai-chatgpt)"))]);
                };
                let op = if word == "/login" { Op::Login } else { Op::Logout };
                self.login_from = (op == Op::Login).then(|| p.clone());
                return Some(vec![self.send(op, Why::Login, json!({"provider": p}))]);
            }
            _ => return None,
        };
        self.arg = arg;
        Some(vec![self.send(Op::List, why, json!({}))])
    }

    /// Esc or `/cancel`: leave the flow; nothing more is sent.
    pub fn cancel(&mut self) -> Vec<Out> {
        let was_key = self.step == Step::Key;
        let was = std::mem::replace(&mut self.step, Step::Idle);
        self.key_only = None;
        let mut o = vec![];
        if was_key {
            o.push(Out::Secret(false));
        }
        o.push(Out::Info(match was {
            Step::Pick(_) | Step::Effort { .. } => "model unchanged".into(),
            Step::KeyWho(_) => "no key changed".into(),
            Step::Consent { provider, .. } => format!("{provider}: background use stays off"),
            _ => "setup left; /setup starts it again, /key sets a key, /model picks a model".into(),
        }));
        o
    }

    /// The owner pressed Enter in the hidden field. The bytes are moved into the request, never kept here.
    pub fn on_secret(&mut self, secret: Vec<u8>) -> Vec<Out> {
        if self.step != Step::Key {
            return vec![];
        }
        if secret.trim_ascii() == b"/cancel" || secret.trim_ascii() == b"/skip" {
            return self.cancel();
        }
        if secret.trim_ascii().is_empty() {
            return vec![Out::Warn("no key typed; paste it and press Enter, or Esc to leave".into())];
        }
        let provider = self.key_only.clone().unwrap_or_else(|| self.ch.alias.clone());
        self.step = Step::Idle;
        self.inflight = Some((Op::Key, if self.key_only.is_some() { Why::Key } else { self.why }));
        vec![Out::Secret(false), Out::SendKey { provider, secret }]
    }

    fn menu(&mut self, list: &Value) -> Vec<Out> {
        self.catalog = list["catalog"].as_array().cloned().unwrap_or_default();
        self.step = Step::Provider;
        if self.pickers {
            // the first live-tested provider is the recommended one, listed first
            let rec = self.catalog.iter().position(|c| c["tested"] == "live");
            let mut opts: Vec<Opt> = self.catalog.iter().enumerate().map(|(i, c)| {
                let ms = model_ids(c);
                let ms = if ms.is_empty() { String::new() } else { format!("{} · ", ms.join(", ")) };
                let o = Opt::new(i, c["display"].as_str().unwrap_or("")).desc(format!("{ms}{}", exp(c["tested"].as_str().unwrap_or(""))));
                if Some(i) == rec { o.tag("recommended") } else { o }
            }).collect();
            if let Some(r) = rec {
                let o = opts.remove(r);
                opts.insert(0, o);
            }
            return vec![Out::Pick(Picker::new(Who::Tui, "provider", "Choose a model provider", opts).esc("leave setup"))];
        }
        let mut o = vec![Out::Info("Choose a model provider (type a number and press Enter; Enter = 1):".into())];
        for (i, c) in self.catalog.iter().enumerate() {
            let ms = model_ids(c);
            let ms = if ms.is_empty() { String::new() } else { format!(" · {}", ms.join(", ")) };
            o.push(Out::Info(format!("  {}  {}{ms} · {}", i + 1, c["display"].as_str().unwrap_or(""), exp(c["tested"].as_str().unwrap_or("")))));
        }
        o.push(Out::Info("  /skip leaves setup (/setup starts it again)".into()));
        o
    }

    fn ask_key(&mut self) -> Vec<Out> {
        if !self.can_hide {
            self.step = Step::Idle;
            let a = self.key_only.take().unwrap_or_else(|| self.ch.alias.clone());
            let mut o = vec![Out::Warn(format!("this terminal would show the key: store it with `{} keys set {a}` (hidden input) in a terminal, or run {} without --plain", self.root, self.agent))];
            if self.why != Why::Key {
                o.extend(self.ask_model());
            }
            return o;
        }
        self.step = Step::Key;
        let who = if self.key_only.is_some() { self.key_only.clone().unwrap_or_default() } else { self.ch.display.clone() };
        vec![Out::Secret(true), Out::Info(format!("Paste the {who} API key and press Enter. It is hidden, goes only to the Root (stored 0600), never to the agent. Esc leaves."))]
    }

    fn ask_model(&mut self) -> Vec<Out> {
        if self.ch.models.is_empty() {
            self.step = Step::ModelId;
            return vec![Out::Info("Model id, exactly as the server names it (for example qwen3-coder or vendor/model):".into())];
        }
        self.step = Step::Model;
        if self.pickers {
            let opts = self.ch.models.iter().enumerate().map(|(i, m)| {
                let o = Opt::new(i, m.as_str()).desc(self.ch.model_desc.get(i).cloned().unwrap_or_default());
                if i == 0 && self.ch.tested { o.tag("recommended") } else { o }
            }).collect();
            return vec![Out::Pick(Picker::new(Who::Tui, "model", format!("Choose a {} model", self.ch.display), opts).esc("leave setup"))];
        }
        let mut o = vec![Out::Info("Choose a model (Enter = 1):".into())];
        for (i, m) in self.ch.models.iter().enumerate() {
            o.push(Out::Info(format!("  {}  {m}", i + 1)));
        }
        o
    }

    fn apply(&mut self) -> Vec<Out> {
        self.step = Step::Idle;
        self.charter_changed = false;
        let args = json!({"preset": self.ch.preset, "base_url": self.ch.url, "model": self.ch.model, "price": self.ch.price});
        vec![Out::Info(format!("applying: {} · {}…", self.ch.display, self.ch.model.as_deref().unwrap_or(""))), self.send(Op::Add, self.why, args)]
    }

    fn answer(&mut self, t: &str) -> Vec<Out> {
        match self.step.clone() {
            Step::Provider => {
                let n = if t.is_empty() { 1 } else { t.parse::<usize>().unwrap_or(0) };
                let Some(c) = n.checked_sub(1).and_then(|i| self.catalog.get(i)).cloned() else {
                    return vec![Out::Warn(format!("type a number from 1 to {}, or /skip", self.catalog.len()))];
                };
                let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
                self.ch = Choice { preset: s("preset"), display: s("display"), alias: s("preset"), tested: c["tested"] == "live",
                    default_url: c["default_url"].as_str().map(String::from), needs_key: c["needs_key"] != false,
                    models: c["models"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect(),
                    model_desc: c["models"].as_array().into_iter().flatten().filter(|m| m["id"].is_string()).map(price).collect(), ..Choice::default() };
                let mut o = vec![];
                if !self.ch.tested {
                    o.push(Out::Warn(format!("{} is experimental: it is not live-tested with INIT yet", self.ch.display)));
                }
                if c["needs_url"] == true {
                    self.step = Step::Url;
                    o.push(Out::Info(match &self.ch.default_url {
                        Some(d) => format!("Server URL (Enter = {d}):"),
                        None => "Base URL, https://host/path (for example https://openrouter.ai/api/v1):".into(),
                    }));
                    return o;
                }
                o.extend(if self.ch.needs_key { self.ask_key() } else { self.ask_model() });
                o
            }
            Step::Url => {
                let url = if t.is_empty() { self.ch.default_url.clone() } else { Some(t.to_string()) };
                let Some(url) = url else { return vec![Out::Warn("type the base URL, or /skip".into())] };
                let ok = if self.ch.default_url.is_some() { url.starts_with("http://") } else { url.starts_with("https://") };
                if !ok {
                    return vec![Out::Warn(if self.ch.default_url.is_some() { "a local server URL starts with http://127.0.0.1:PORT" } else { "the URL must start with https://" }.into())];
                }
                self.ch.url = Some(url);
                if self.ch.needs_key { self.ask_key() } else { self.ask_model() }
            }
            Step::Model => {
                let n = if t.is_empty() { 1 } else { t.parse::<usize>().unwrap_or(0) };
                let Some(m) = n.checked_sub(1).and_then(|i| self.ch.models.get(i)).cloned() else {
                    return vec![Out::Warn(format!("type a number from 1 to {}", self.ch.models.len()))];
                };
                self.ch.model = Some(m);
                self.apply()
            }
            Step::ModelId => {
                if t.is_empty() || t.contains(char::is_whitespace) {
                    return vec![Out::Warn("type the model id (no spaces), or /skip".into())];
                }
                self.ch.model = Some(t.to_string());
                if self.ch.preset == "local" {
                    return self.apply();
                }
                self.step = Step::Price;
                vec![Out::Info(format!("Its price in USD per 1M tokens as IN,CACHED,OUT (for example 0.50,0.05,1.50); Enter = unknown (spend then shows {}):", crate::render::usd(0)))]
            }
            Step::Price => {
                if !t.is_empty() {
                    let ok = t.split(',').count() >= 2 && t.split(',').all(|x| !x.trim().is_empty() && x.trim().bytes().all(|c| c.is_ascii_digit() || c == b'.'));
                    if !ok {
                        return vec![Out::Warn("like 0.50,0.05,1.50 (IN,CACHED,OUT) or 0.50,1.50 (IN,OUT); Enter = unknown".into())];
                    }
                    self.ch.price = Some(t.to_string());
                }
                self.apply()
            }
            Step::Pick(choices) => {
                if t.is_empty() {
                    self.step = Step::Idle;
                    return vec![Out::Info("model unchanged".into())];
                }
                self.step = Step::Idle;
                match model_and_effort(t).and_then(|(w, e)| Some((pick(&choices, w)?, e))) {
                    Some(((p, m), e)) => self.use_model(p, m, e, self.pickers),
                    None => vec![Out::Warn(format!("{t:?} is not in the list; /model shows it again"))],
                }
            }
            Step::Effort { provider, model, values } => match values.iter().find(|v| v.as_str() == t) {
                Some(e) => {
                    self.step = Step::Idle;
                    vec![self.send(self.model_op(), Why::Model, json!({"provider": provider, "model": model, "effort": e}))]
                }
                None => vec![Out::Warn(format!("choose one of: {}", values.join(", ")))],
            },
            Step::Consent { provider, phrase } => {
                self.step = Step::Idle;
                if t == phrase {
                    vec![self.send(Op::Consent, Why::Login, json!({"provider": provider, "background": true, "confirm": phrase}))]
                } else {
                    vec![Out::Info(format!("{provider}: background use stays off; the plan is for your own turns (/login {provider} background on asks again)"))]
                }
            }
            Step::KeyWho(list) => {
                // line mode never opens this step; a typed provider id or number still works
                let p = t.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| list.get(i).cloned())
                    .or_else(|| list.iter().find(|p| p.as_str() == t).cloned());
                match p {
                    Some(p) => {
                        self.step = Step::Idle;
                        self.key_only = Some(p);
                        self.ask_key()
                    }
                    None => vec![Out::Warn(format!("choose one of: {}", list.join(", ")))],
                }
            }
            Step::Key | Step::Idle => vec![],
        }
    }

    pub fn on_answer(&mut self, op: Op, r: Result<Value, ReqErr>) -> Vec<Out> {
        let Some((_, why)) = self.inflight.take().filter(|x| x.0 == op) else { return vec![] };
        if op == Op::Login && r.is_err() {
            self.login_from = None; // no sign-in started
        }
        let v = match r {
            Ok(v) => v,
            Err(ReqErr::Refused(c, _, _)) if matches!(op, Op::Login | Op::Logout) && c == "root.unknown_cmd" => {
                return vec![Out::Warn(format!("this Root has no in-app sign-in; in a terminal, use `{} {}`", self.root, if op == Op::Login { "login <provider>" } else { "logout <provider>" }))];
            }
            // Lane AUTH §5.2: the consent is the Root's own typed confirmation; the TUI only shows its question.
            Err(ReqErr::Refused(c, m, data)) if op == Op::Consent && c == "root.confirm" => {
                let phrase = data["phrase"].as_str().unwrap_or("").trim().to_string();
                if phrase.is_empty() {
                    return vec![Out::Error("login.consent: the Root asked for a confirmation without a phrase".into())];
                }
                let question = data["question"].as_str().map(String::from).unwrap_or(m);
                let provider = self.consent_for.take().unwrap_or_default();
                self.step = Step::Consent { provider, phrase: phrase.clone() };
                return vec![Out::Info(question), Out::Info(format!("Type `{phrase}` and press Enter to allow; anything else keeps it off."))];
            }
            Err(ReqErr::Refused(c, m, _)) if matches!(op, Op::Login | Op::Logout | Op::Select | Op::Consent) => {
                return vec![Out::Error(format!("{}: {c}: {m}", op.cmd()))];
            }
            Err(ReqErr::Refused(c, _, _)) if op == Op::List && c == "root.unknown_cmd" => {
                return if why == Why::FirstRun { vec![] } else { vec![Out::Warn(format!("this Root does not support in-app provider setup; in a terminal, use `{0} providers add` and `{0} keys set`", self.root))] };
            }
            Err(e) if op == Op::Key => {
                // stay on the key: a refused key (test mode, format) can be typed again
                let mut o = vec![Out::Error(format!("key not stored: {}", err_text(&e)))];
                o.extend(self.ask_key());
                return o;
            }
            Err(e) => {
                self.step = Step::Idle;
                return if why == Why::FirstRun && op == Op::List { vec![] } else {
                    vec![Out::Error(format!("{}: {}", op.cmd(), err_text(&e))), Out::Info("/setup starts the setup again".into())]
                };
            }
        };
        match op {
            Op::List => self.on_list(why, &v),
            Op::Models => self.on_models(&v),
            Op::Select => {
                let d = &v["default"];
                let at = d["effort"].as_str().map(|e| format!(" (effort {e})")).unwrap_or_default();
                vec![Out::Info(format!("✓ model {}/{}{at}: the agent switches to it at its next idle point",
                    d["provider"].as_str().unwrap_or(""), d["model"].as_str().unwrap_or("")))]
            }
            Op::Login => {
                let mins = v["expires_in_s"].as_u64().map(|s| format!(" within {} min", s.div_ceil(60))).unwrap_or_default();
                // the §4.3 review (S3): the address alone, so a copy is one piece; and the Root only tries to open it (it
                // cannot know that a browser came up: none on a Linux without a display, or under a service)
                vec![Out::Info(format!("Sign in in your browser{mins}. The Root tries to open this address; if no browser opened, open it yourself (the result shows here):")),
                    Out::Copy(v["url"].as_str().unwrap_or("?").to_string())]
            }
            Op::Consent => {
                let on = v["background"] == true;
                vec![Out::Info(format!("✓ {}: background use of the plan is {}", v["provider"].as_str().unwrap_or(""), if on { "allowed" } else { "off: the plan is for your own turns" }))]
            }
            Op::Logout => {
                let r = if v["revoked"] == false { " (the provider did not confirm the revocation; the local tokens are deleted)" } else { "" };
                vec![Out::Info(format!("✓ signed out{r}"))]
            }
            Op::Key if why == Why::Key => {
                vec![Out::Info(format!("✓ key stored for {} (never shown; the Root keeps it)", v["provider"].as_str().unwrap_or("")))]
            }
            Op::Key => {
                let mut o = vec![Out::Info(format!("✓ key stored for {}", v["provider"].as_str().unwrap_or("")))];
                o.extend(self.ask_model());
                o
            }
            Op::Add => {
                let alias = v["provider"].as_str().unwrap_or(&self.ch.alias).to_string();
                let model = v["model"].as_str().unwrap_or("").to_string();
                self.charter_changed = v["changed"] == true;
                let mut o = vec![];
                if v["unpriced"] == true {
                    // TUI-FIX2: the amount as every surface prints it (`render::usd`), not a stale `$0.00`
                    o.push(Out::Warn(format!("no price given: this model's spend shows as {} (unknown)", crate::render::usd(0))));
                }
                o.push(self.send(Op::Use, why, json!({"provider": alias, "model": model})));
                o
            }
            Op::Use => {
                let at = v["effort"].as_str().map(|e| format!(" (effort {e})")).unwrap_or_default();
                let what = format!("{}/{}{at}", v["provider"].as_str().unwrap_or(""), v["model"].as_str().unwrap_or(""));
                let tail = match (v["changed"] == true, v["restart"].as_str()) {
                    (false, _) => "already selected",
                    (true, Some("now")) => "selected; the agent restarts with it",
                    _ => "selected; it takes effect when the agent starts",
                };
                let mut o = vec![Out::Info(format!("✓ model {what}: {tail}"))];
                if why != Why::Model {
                    let charter = if std::mem::take(&mut self.charter_changed) { " (your charter, charter.toml, now lists this provider and model)" } else { "" };
                    o.push(Out::Info(format!("Setup done{charter}. Type a message to start. (/model switches models, /key replaces a key, /setup runs this again)")));
                }
                o
            }
        }
    }

    fn on_list(&mut self, why: Why, v: &Value) -> Vec<Out> {
        let sel = format!("{}/{}", v["selected"]["provider"].as_str().unwrap_or(""), v["selected"]["model"].as_str().unwrap_or(""));
        self.why = why;
        match why {
            Why::Providers | Why::Login => {
                let mut o = vec![Out::Info("Providers (the charter's; /setup adds one, /key sets a key):".into())];
                for p in v["providers"].as_array().into_iter().flatten() {
                    let key = match p["key"].as_str() { Some("present") => "key stored", Some("not_required") => "no key needed", _ => "no key yet (/key)" };
                    o.push(Out::Info(format!("  {}  {} · {key} · {}", p["id"].as_str().unwrap_or(""), p["api"].as_str().unwrap_or(""), exp(p["tested"].as_str().unwrap_or("")))));
                }
                o
            }
            Why::FirstRun if v["ready"] == true => vec![],
            Why::FirstRun | Why::Setup => {
                let mut o = vec![];
                if why == Why::FirstRun {
                    o.push(Out::Info(format!("Welcome to INIT. The selected model {sel} has no usable key yet, so let's set one up.")));
                }
                o.extend(self.menu(v));
                o
            }
            Why::Key => {
                // TUI-PICKER: no provider named and several configured that take a key: the picker asks whose
                let keyed: Vec<&Value> = v["providers"].as_array().into_iter().flatten().filter(|x| x["key"] != "not_required" && x["id"].is_string()).collect();
                if self.pickers && self.arg.is_none() && keyed.len() > 1 {
                    let sel = v["selected"]["provider"].as_str().unwrap_or("");
                    let ids: Vec<String> = keyed.iter().map(|x| x["id"].as_str().unwrap_or("").to_string()).collect();
                    let mut opts: Vec<Opt> = keyed.iter().enumerate().map(|(i, x)| {
                        let st = match x["key"].as_str() { Some("present") => "a key is stored", _ => "no key yet" };
                        let o = Opt::new(i, x["id"].as_str().unwrap_or("")).desc(st);
                        if x["id"] == sel { o.tag("current") } else { o }
                    }).collect();
                    if let Some(c) = opts.iter().position(|o| o.tag.is_some()) {
                        let o = opts.remove(c);
                        opts.insert(0, o);
                    }
                    self.step = Step::KeyWho(ids);
                    return vec![Out::Pick(Picker::new(Who::Tui, "key", "Set the API key of", opts).esc("cancel"))];
                }
                let p = self.arg.take().unwrap_or_else(|| v["selected"]["provider"].as_str().unwrap_or("").to_string());
                let known = v["providers"].as_array().into_iter().flatten().find(|x| x["id"] == p.as_str()).cloned();
                match known {
                    Some(k) if k["key"] == "not_required" => vec![Out::Info(format!("{p} is a local server: it needs no key"))],
                    _ if p.is_empty() => vec![Out::Warn("/key <provider>".into())],
                    k => {
                        let mut o = vec![];
                        if k.is_none() {
                            o.push(Out::Warn(format!("{p} is not a configured provider; the key is stored, and used once you add it (/setup)")));
                        }
                        self.key_only = Some(p);
                        o.extend(self.ask_key());
                        o
                    }
                }
            }
            // Providers v2 (UX-07): a Root that has `models.list` says so in `providers.list`; an older one keeps
            // v0.5's `/model` (this list, then `model.use`).
            Why::Model if v["models_list"] == true => vec![self.send(Op::Models, Why::Model, json!({}))],
            Why::Model => {
                self.v2 = false;
                let choices: Vec<(String, String, Value)> = v["models"].as_array().into_iter().flatten()
                    .map(|m| (m["provider"].as_str().unwrap_or("").to_string(), m["model"].as_str().unwrap_or("").to_string(), m.clone())).collect();
                let pairs: Vec<(String, String)> = choices.iter().map(|c| (c.0.clone(), c.1.clone())).collect();
                self.models = choices.iter().map(|c| c.2.clone()).collect();
                self.effort = v["selected"]["effort"].as_str().map(String::from);
                if let Some(a) = self.arg.take() {
                    return match model_and_effort(&a).and_then(|(w, e)| Some((pick(&pairs, w)?, e))) {
                        Some(((p, m), e)) => self.use_model(p, m, e, false),
                        None => vec![Out::Warn(format!("{a:?} is not configured; /model lists the models, /setup adds a provider"))],
                    };
                }
                if self.pickers {
                    let mut opts: Vec<Opt> = choices.iter().enumerate().map(|(i, (p, m, x))| {
                        let key = match x["key"].as_str() { Some("present" | "not_required") => "", _ => " · no key (/key)" };
                        let t = if x["tested"] == "live" { "" } else { " · experimental (not live-tested)" };
                        let o = Opt::new(i, format!("{p}/{m}")).desc(format!("{}{key}{t}", billed_price(x)));
                        if x["selected"] == true { o.tag("current") } else { o }
                    }).collect();
                    if let Some(c) = opts.iter().position(|o| o.tag.is_some()) {
                        let o = opts.remove(c);
                        opts.insert(0, o);
                    }
                    self.step = Step::Pick(pairs);
                    return vec![Out::Pick(Picker::new(Who::Tui, "model", "Switch model (/setup adds a provider)", opts).esc("keep the current model"))];
                }
                let mut o = vec![Out::Info("Models (* = selected):".into())];
                for (i, (p, m, x)) in choices.iter().enumerate() {
                    let star = if x["selected"] == true { "*" } else { " " };
                    let key = match x["key"].as_str() { Some("present" | "not_required") => "", _ => " · no key (/key)" };
                    let t = if x["tested"] == "live" { "" } else { " · experimental (not live-tested)" };
                    let (vals, _) = efforts(x);
                    let e = self.keeps(x).map(|k| format!(" · effort {k} ({})", vals.join(", "))).unwrap_or_default();
                    o.push(Out::Info(format!("{star} {}  {p}/{m}  {}{e}{key}{t}", i + 1, billed_price(x))));
                }
                let e = if self.models.iter().any(|x| !efforts(x).0.is_empty()) { ", or a number and an effort (`2 max`)" } else { "" };
                o.push(Out::Info(format!("Type a number to switch (Enter keeps {sel}){e}; /setup adds a provider.")));
                self.step = Step::Pick(pairs);
                o
            }
        }
    }
}

impl Flow {
    /// v0.6.0: the effort the model row `x` runs at when chosen without naming one, as the Root keeps it: the
    /// selection's effort if the model takes it, else the model's default. None: the model has no effort values.
    fn keeps(&self, x: &Value) -> Option<String> {
        let (vals, d) = efforts(x);
        if vals.is_empty() {
            return None;
        }
        self.effort.clone().filter(|e| vals.contains(e)).or(d)
    }

    /// v0.6.0: switch to `p/m`. A named effort the model does not take is refused here, before any request; with none
    /// named, `ask` (the picker) opens the effort picker when the model has more than one value, else the Root keeps
    /// the effort as `keeps` says.
    fn use_model(&mut self, p: String, m: String, effort: Option<String>, ask: bool) -> Vec<Out> {
        let row = self.models.iter().find(|x| x["provider"] == p.as_str() && x["model"] == m.as_str()).cloned().unwrap_or_default();
        let (vals, default) = efforts(&row);
        match effort {
            Some(e) if !vals.contains(&e) => {
                let takes = if vals.is_empty() { "has no effort setting".to_string() } else { format!("takes effort {}", vals.join(", ")) };
                vec![Out::Warn(format!("{p}/{m} {takes}; nothing was changed"))]
            }
            _ if self.v2 && row["selectable"] == false => {
                vec![Out::Warn(format!("{p}/{m} cannot be the default: {}; nothing was changed", row["why_not"].as_str().unwrap_or("not selectable")))]
            }
            Some(e) => vec![self.send(self.model_op(), Why::Model, json!({"provider": p, "model": m, "effort": e}))],
            None if ask && vals.len() > 1 => {
                let current = if row["selected"] == true { self.effort.clone() } else { None };
                let keep = self.keeps(&row);
                let k = effort_picker(&format!("{p}/{m}"), &vals, default.as_deref(), current.as_deref(), keep.as_deref());
                self.step = Step::Effort { provider: p, model: m, values: vals };
                vec![Out::Pick(k)]
            }
            None => vec![self.send(self.model_op(), Why::Model, json!({"provider": p, "model": m}))],
        }
    }

    /// v0.5's `model.use`, or providers v2's `model.select` when the list came from `models.list`.
    fn model_op(&self) -> Op {
        if self.v2 { Op::Select } else { Op::Use }
    }

    /// Providers v2 (§3.7, UX-04): `/model` from `models.list`: every row the charter routes, the current one tagged
    /// and first, the rows that cannot be chosen muted with their reason; the effort picker and the choice as before.
    fn on_models(&mut self, v: &Value) -> Vec<Out> {
        self.why = Why::Model;
        self.v2 = true;
        let d = &v["default"];
        self.effort = d["effort"].as_str().map(String::from);
        self.models = v["models"].as_array().into_iter().flatten().map(|r| {
            let mut r = r.clone();
            r["selected"] = json!(r["provider"] == d["provider"] && r["model"] == d["model"]);
            r
        }).collect();
        let pairs: Vec<(String, String)> = self.models.iter().map(|r| (r["provider"].as_str().unwrap_or("").to_string(), r["model"].as_str().unwrap_or("").to_string())).collect();
        if let Some(a) = self.arg.take() {
            return match model_and_effort(&a).and_then(|(w, e)| Some((pick(&pairs, w)?, e))) {
                Some(((p, m), e)) => self.use_model(p, m, e, false),
                None => vec![Out::Warn(format!("{a:?} is not a model the charter routes; /model lists them, /setup adds a provider"))],
            };
        }
        let title = format!("Default model (catalog {}; ● key stored, ○ none)", v["catalog_version"].as_str().unwrap_or("?"));
        if self.pickers {
            let mut opts: Vec<Opt> = self.models.iter().enumerate().map(|(i, r)| {
                let o = Opt::new(i, format!("{}/{}", r["provider"].as_str().unwrap_or(""), r["model"].as_str().unwrap_or(""))).desc(model_desc(r)).off(r["selectable"] == false);
                if r["selected"] == true { o.tag("current") } else { o }
            }).collect();
            if let Some(c) = opts.iter().position(|o| o.tag.is_some()) {
                let o = opts.remove(c);
                opts.insert(0, o);
            }
            self.step = Step::Pick(pairs);
            return vec![Out::Pick(Picker::new(Who::Tui, "model", title, opts).esc("keep the current model"))];
        }
        let mut o = vec![Out::Info(format!("{title}; * = the default, - = cannot be chosen now:"))];
        for (i, r) in self.models.iter().enumerate() {
            let mark = if r["selected"] == true { "*" } else if r["selectable"] == false { "-" } else { " " };
            o.push(Out::Info(format!("{mark} {}  {}/{}  {}", i + 1, r["provider"].as_str().unwrap_or(""), r["model"].as_str().unwrap_or(""), model_desc(r))));
        }
        o.push(Out::Info("Type a number to choose (Enter keeps the default), or a number and an effort (`2 max`).".into()));
        self.step = Step::Pick(pairs);
        o
    }
}

/// A price in µUSD per million tokens as the catalog writes it: `$0.15`, `$0.006`, `$10.00` (at least the cents, no
/// trailing zeros beyond them). Not an amount spent, so not [`crate::render::usd`]'s rounding.
fn per_mtok(musd: i64) -> String {
    let m = musd.max(0);
    let frac = format!("{:06}", m % 1_000_000);
    let keep = frac.trim_end_matches('0').len().max(2);
    format!("${}.{}", m / 1_000_000, &frac[..keep])
}

/// Providers v2 (§3.7): one `models.list` row for the picker: the key dot, the context, the price in the window now
/// (or `plan`, `local`), `not live-tested`, a dated price change or a promotion's end, and why it cannot be chosen.
pub fn model_desc(r: &Value) -> String {
    let mut parts = vec![if r["ready"] == true { "●".to_string() } else { "○".to_string() }];
    if let Some(c) = r["context"].as_u64() {
        parts.push(if c >= 1_000_000 && c % 1_000_000 < 50_000 { format!("{}M context", c / 1_000_000) } else { format!("{}K context", c / 1000) });
    }
    let p = &r["price"];
    match (r["billing"].as_str(), p["input_musd"].as_i64(), p["output_musd"].as_i64()) {
        (Some("plan"), ..) => parts.push("your ChatGPT plan".into()),
        (Some("local"), ..) => parts.push("local".into()),
        (_, Some(i), Some(o)) => {
            let w = p["window"].as_str().filter(|w| *w != "standard").map(|w| format!(" ({w} now)")).unwrap_or_default();
            parts.push(format!("{} in / {} out per MTok{w}", per_mtok(i), per_mtok(o)));
        }
        _ => parts.push("unpriced".into()),
    }
    if r["wire_verified"] != "live" {
        parts.push("not live-tested".into());
    }
    if let Some(d) = r["changes"].as_array().and_then(|c| c.first()).and_then(Value::as_str) {
        parts.push(format!("price changes {d}"));
    }
    if let Some(d) = r["valid_until"].as_str() {
        parts.push(format!("ends {d}"));
    }
    if let Some(w) = r["why_not"].as_str() {
        parts.push(format!("cannot be chosen: {w}"));
    }
    parts.join(" · ")
}

/// v0.5.4 (user session v0.5.3-new, finding 8: an owner who checked the bill by hand missed by the cache reads): a
/// configured model's prices as the Root's meter bills them, `$0.30 in · $0.006 cache read · $1.20 out per 1M tokens`.
/// The Root sends `cache_read_usd` from the charter it bills with; an older Root sends none, and none is shown.
fn billed_price(x: &Value) -> String {
    let (i, o) = (x["input_usd"].as_str().unwrap_or("?"), x["output_usd"].as_str().unwrap_or("?"));
    match x["cache_read_usd"].as_str() {
        Some(c) => format!("${i} in · ${c} cache read · ${o} out per 1M tokens"),
        None => format!("${i} in · ${o} out per 1M tokens"),
    }
}

/// A catalog model's price, for the model picker: `$0.30 in · $0.006 cache read · $1.20 out per 1M tokens`. v0.6.0 (U2;
/// user session v0.5.6-new: the first-run picker showed no cache-read price): as [`billed_price`], with the cache-read
/// price `providers add` writes for it, from a Root that sends it.
fn price(m: &Value) -> String {
    match (m["input_usd"].as_str(), m["output_usd"].as_str()) {
        (Some(_), Some(_)) => billed_price(m),
        _ => String::new(),
    }
}

/// A number from the list, or `provider/model` as listed.
fn pick(choices: &[(String, String)], t: &str) -> Option<(String, String)> {
    if let Ok(n) = t.parse::<usize>() {
        return n.checked_sub(1).and_then(|i| choices.get(i)).cloned();
    }
    let (p, m) = t.split_once('/')?;
    choices.iter().find(|c| c.0 == p && c.1 == m).cloned()
}

/// `keys.set` as one request frame, built in a preallocated buffer the caller zeroes after writing it. The secret is
/// UTF-8 without control characters (checked here), JSON-escaped by hand so no intermediate `String` holds it.
pub fn key_frame(provider: &str, secret: &[u8]) -> Option<Vec<u8>> {
    let s = std::str::from_utf8(secret.trim_ascii()).ok()?;
    if s.is_empty() || s.len() > 512 || s.chars().any(char::is_control) {
        return None;
    }
    let mut f = Vec::with_capacity(2048);
    f.extend_from_slice(b"{\"args\":{\"provider\":");
    f.extend_from_slice(serde_json::to_string(provider).ok()?.as_bytes());
    f.extend_from_slice(b",\"secret\":\"");
    for b in s.bytes() {
        if b == b'"' || b == b'\\' {
            f.push(b'\\');
        }
        f.push(b);
    }
    f.extend_from_slice(b"\"},\"cmd\":\"keys.set\",\"id\":\"t-1\",\"v\":1}\n");
    Some(f)
}

/// Overwrites a buffer with zeros so the compiler keeps the stores (docs/ux-v1.md §3.4.5).
pub fn zero(b: &mut [u8]) {
    for x in b.iter_mut() {
        *x = 0;
    }
    std::hint::black_box(b);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The default install's ROOT_HOME for HOME /Users/o.
    const RH: &str = "/Users/o/.init-root";

    fn list(ready: bool) -> Value {
        json!({"ready": ready, "selected": {"provider": "deepseek", "model": "deepseek-flash"},
            "providers": [{"id": "deepseek", "key": if ready { "present" } else { "missing" }, "tested": "live"}],
            "models": [{"provider": "deepseek", "model": "deepseek-flash", "selected": true, "tested": "live", "key": "present", "input_usd": "0.30",
                        "cache_read_usd": "0.006", "output_usd": "1.20"},
                       {"provider": "deepseek", "model": "deepseek-v4-pro", "selected": false, "tested": "live", "key": "present", "input_usd": "1.32", "output_usd": "3.96"}],
            "catalog": [{"preset": "deepseek", "display": "DeepSeek", "tested": "live", "needs_url": false, "needs_key": true, "default_url": null,
                         "models": [{"id": "deepseek-flash"}, {"id": "deepseek-v4-pro"}]},
                        {"preset": "gateway", "display": "OpenAI-compatible gateway", "tested": "experimental", "needs_url": true, "needs_key": true, "default_url": null, "models": []},
                        {"preset": "local", "display": "Local server", "tested": "experimental", "needs_url": true, "needs_key": false,
                         "default_url": "http://127.0.0.1:11434/v1", "models": []}]})
    }

    fn sent(o: &[Out]) -> Vec<(Op, Value)> {
        o.iter().filter_map(|x| if let Out::Send(r) = x { Some((r.op, r.args.clone())) } else { None }).collect()
    }

    fn texts(o: &[Out]) -> String {
        o.iter().filter_map(|x| match x { Out::Info(t) | Out::Copy(t) | Out::Warn(t) | Out::Error(t) => Some(t.as_str()), _ => None }).collect::<Vec<_>>().join("\n")
    }

    /// Providers v2 (§4.4): a `models.list` answer, as the Root's tests/models.rs gets one, plus a plan row and a row
    /// of a provider without a key.
    pub(crate) fn models_answer() -> Value {
        let row = |p: &str, m: &str, extra: Value| {
            let mut r = json!({"billing": "tokens", "context": 1_000_000, "default_effort": "high", "effort": ["low", "medium", "high", "xhigh", "max"],
                "max_out": 393_216, "min_level": 0, "model": m, "provider": p, "ready": true, "selectable": true, "status": "current", "tier": "cheap",
                "wire_verified": "live", "price": {"cached_musd": 3000, "input_musd": 150_000, "output_musd": 600_000, "window": "offpeak"}});
            for (k, v) in extra.as_object().unwrap() {
                r[k] = v.clone();
            }
            r
        };
        json!({"catalog_version": "2026.11.03.1", "default": {"effort": "high", "model": "deepseek-flash", "provider": "deepseek"}, "level": 0, "models": [
            row("deepseek", "deepseek-flash", json!({})),
            row("deepseek", "deepseek-v4-pro", json!({"min_level": 1, "selectable": false, "why_not": "level 1"})),
            row("openai-chatgpt", "gpt-6.1-sol", json!({"billing": "plan", "context": 922_000, "default_effort": "medium", "price": null, "wire_verified": "docs"})),
            row("google", "gemini-4-argon", json!({"changes": ["2026-12-01"], "context": 1_048_576, "effort": ["low", "medium", "high"], "ready": false,
                "selectable": false, "why_not": "no key (missing)", "wire_verified": "docs",
                "price": {"cached_musd": 100_000, "input_musd": 2_000_000, "output_musd": 10_000_000, "window": "standard"}})),
        ]})
    }

    fn v2_list() -> Value {
        let mut l = list(true);
        l["models_list"] = json!(true);
        l
    }

    /// UX-04 (line mode), UX-07: a v2 Root's `/model` lists the catalog's rows with their reasons and sends
    /// `model.select`; a row that cannot be chosen is refused here with its reason; an older Root keeps `model.use`.
    #[test]
    fn ux04_ux07_model_from_the_catalog() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        assert_eq!(sent(&f.on_line("/model").unwrap()), vec![(Op::List, json!({}))]);
        assert_eq!(sent(&f.on_answer(Op::List, Ok(v2_list()))), vec![(Op::Models, json!({}))], "a v2 Root: the catalog's list");
        let o = f.on_answer(Op::Models, Ok(models_answer()));
        let t = texts(&o);
        assert!(t.contains("* 1  deepseek/deepseek-flash  ● · 1M context · $0.15 in / $0.60 out per MTok (offpeak now)"), "{t}");
        assert!(t.contains("- 2  deepseek/deepseek-v4-pro") && t.contains("cannot be chosen: level 1"), "{t}");
        assert!(t.contains("  3  openai-chatgpt/gpt-6.1-sol  ● · 922K context · your ChatGPT plan · not live-tested"), "{t}");
        assert!(t.contains("- 4  google/gemini-4-argon  ○ · 1M context · $2.00 in / $10.00 out per MTok · not live-tested · price changes 2026-12-01 · cannot be chosen: no key (missing)"), "{t}");
        let o = f.on_line("2").unwrap();
        assert!(sent(&o).is_empty() && texts(&o).contains("deepseek/deepseek-v4-pro cannot be the default: level 1"), "{}", texts(&o));
        f.on_line("/model").unwrap();
        f.on_answer(Op::List, Ok(v2_list()));
        f.on_answer(Op::Models, Ok(models_answer()));
        assert_eq!(sent(&f.on_line("3").unwrap()), vec![(Op::Select, json!({"provider": "openai-chatgpt", "model": "gpt-6.1-sol"}))]);
        let o = f.on_answer(Op::Select, Ok(json!({"applies": "next_idle", "default": {"effort": "medium", "model": "gpt-6.1-sol", "provider": "openai-chatgpt"}})));
        assert_eq!(texts(&o), "✓ model openai-chatgpt/gpt-6.1-sol (effort medium): the agent switches to it at its next idle point");
        // Named on the line, with an effort; an effort the model does not take is refused before any request.
        f.on_line("/model deepseek/deepseek-flash max").unwrap();
        f.on_answer(Op::List, Ok(v2_list()));
        assert_eq!(sent(&f.on_answer(Op::Models, Ok(models_answer()))), vec![(Op::Select, json!({"provider": "deepseek", "model": "deepseek-flash", "effort": "max"}))]);
        f.on_answer(Op::Select, Ok(json!({"default": {}})));
        f.on_line("/model google/gemini-4-argon").unwrap();
        f.on_answer(Op::List, Ok(v2_list()));
        let o = f.on_answer(Op::Models, Ok(models_answer()));
        assert!(sent(&o).is_empty() && texts(&o).contains("no key (missing)"));
        // The Root's refusal is shown as it is.
        f.on_line("/model deepseek/deepseek-flash").unwrap();
        f.on_answer(Op::List, Ok(v2_list()));
        f.on_answer(Op::Models, Ok(models_answer()));
        let o = f.on_answer(Op::Select, Err(ReqErr::Refused("model.not_ready".into(), "no key".into(), Value::Null)));
        assert_eq!(texts(&o), "model.select: model.not_ready: no key");
        // UX-07: an older Root's providers.list (no `models_list`): v0.5's list and model.use, unchanged.
        let mut old = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        old.on_line("/model").unwrap();
        old.on_answer(Op::List, Ok(list(true)));
        assert_eq!(sent(&old.on_line("2").unwrap()), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-v4-pro"}))]);
    }

    /// UX-04 (TTY mode): the picker's rows: the default first and tagged, the rows that cannot be chosen muted.
    #[test]
    fn ux04_model_picker_rows() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o")).with_pickers();
        f.on_line("/model").unwrap();
        f.on_answer(Op::List, Ok(v2_list()));
        let o = f.on_answer(Op::Models, Ok(models_answer()));
        let Some(Out::Pick(p)) = o.first() else { panic!("{o:?}") };
        let rows: Vec<(&str, Option<&str>, bool)> = p.opts.iter().map(|o| (o.label.as_str(), o.tag, o.off)).collect();
        assert_eq!(rows, [("deepseek/deepseek-flash", Some("current"), false), ("deepseek/deepseek-v4-pro", None, true),
            ("openai-chatgpt/gpt-6.1-sol", None, false), ("google/gemini-4-argon", None, true)]);
        // The plan row has effort values: the effort picker, then model.select.
        let o = f.on_pick(2);
        assert!(matches!(o.first(), Some(Out::Pick(k)) if k.key == "effort"), "{o:?}");
        assert_eq!(sent(&f.on_pick(1)), vec![(Op::Select, json!({"provider": "openai-chatgpt", "model": "gpt-6.1-sol", "effort": "medium"}))]);
    }

    /// Lane AUTH §5.2: after a sign-in without consent the TUI asks the Root's own question; only its phrase allows.
    #[test]
    fn plan_consent_is_the_root_s_typed_confirmation() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        let login = |f: &mut Flow| {
            f.on_line("/login openai-chatgpt").unwrap();
            f.on_answer(Op::Login, Ok(json!({"url": "https://auth.example/authorize", "expires_in_s": 600})));
        };
        // the §4.3 review (S1): a sign-in this TUI did not start (another TUI's, or `init-root login`'s) is not its to ask
        let o = f.on_login_notice(&json!({"background": false, "ok": true, "provider": "openai-chatgpt"}));
        assert!(sent(&o).is_empty() && texts(&o).contains("background use of the plan is off"), "{}", texts(&o));
        login(&mut f);
        let o = f.on_login_notice(&json!({"background": false, "ok": true, "provider": "openai-chatgpt"}));
        assert_eq!(sent(&o), vec![(Op::Consent, json!({"provider": "openai-chatgpt", "background": true}))]);
        let q = "May INIT also use your ChatGPT plan for background work? Type `allow background` to allow.";
        let o = f.on_answer(Op::Consent, Err(ReqErr::Refused("root.confirm".into(), "confirm".into(), json!({"phrase": "allow background", "question": q}))));
        assert!(texts(&o).starts_with(q) && texts(&o).contains("Type `allow background` and press Enter to allow"), "{}", texts(&o));
        assert!(f.holds_lines());
        let o = f.on_line("yes").unwrap();
        assert!(sent(&o).is_empty() && texts(&o).contains("background use stays off"), "anything but the phrase keeps it off");
        login(&mut f);
        f.on_login_notice(&json!({"background": false, "ok": true, "provider": "openai-chatgpt"}));
        f.on_answer(Op::Consent, Err(ReqErr::Refused("root.confirm".into(), "confirm".into(), json!({"phrase": "allow background", "question": q}))));
        assert_eq!(sent(&f.on_line("allow background").unwrap()), vec![(Op::Consent, json!({"provider": "openai-chatgpt", "background": true, "confirm": "allow background"}))]);
        let o = f.on_answer(Op::Consent, Ok(json!({"background": true, "provider": "openai-chatgpt"})));
        assert_eq!(texts(&o), "✓ openai-chatgpt: background use of the plan is allowed");
        // Consent already given, or a failed sign-in: no question; the line form turns it off without one.
        assert!(f.on_login_notice(&json!({"background": true, "ok": true, "provider": "openai-chatgpt"})).is_empty());
        assert!(texts(&f.on_login_notice(&json!({"error": "login.state", "ok": false, "provider": "openai-chatgpt"}))).contains("did not complete (login.state)"));
        assert_eq!(sent(&f.on_line("/login openai-chatgpt background off").unwrap()), vec![(Op::Consent, json!({"provider": "openai-chatgpt", "background": false}))]);
    }

    /// UX-06 and `/providers`: `/login` sends `login.start` and shows the Root's URL; an older Root, a missing provider
    /// and `/logout` say what to do; the TUI never handles a token.
    #[test]
    fn ux06_login_logout_and_providers() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        assert!(texts(&f.on_line("/login").unwrap()).contains("/login <provider>"));
        assert_eq!(sent(&f.on_line("/login openai-chatgpt").unwrap()), vec![(Op::Login, json!({"provider": "openai-chatgpt"}))]);
        let o = f.on_answer(Op::Login, Ok(json!({"expires_in_s": 300, "url": "https://auth.openai.com/api/accounts/authorize?x=1"})));
        assert_eq!(o, vec![Out::Info("Sign in in your browser within 5 min. The Root tries to open this address; if no browser opened, open it yourself \
            (the result shows here):".into()), Out::Copy("https://auth.openai.com/api/accounts/authorize?x=1".into())]);
        f.on_line("/login openai-chatgpt").unwrap();
        let o = f.on_answer(Op::Login, Err(ReqErr::Refused("root.unknown_cmd".into(), "x".into(), Value::Null)));
        assert!(texts(&o).contains("`~/.init-root/bin/init-root login <provider>`"), "{}", texts(&o));
        f.on_line("/login openai-chatgpt").unwrap();
        let o = f.on_answer(Op::Login, Err(ReqErr::Refused("login.busy".into(), "a sign-in is under way".into(), Value::Null)));
        assert_eq!(texts(&o), "login.start: login.busy: a sign-in is under way");
        assert_eq!(sent(&f.on_line("/logout openai-chatgpt").unwrap()), vec![(Op::Logout, json!({"provider": "openai-chatgpt"}))]);
        assert!(texts(&f.on_answer(Op::Logout, Ok(json!({"revoked": false})))).contains("did not confirm the revocation"));
        assert_eq!(sent(&f.on_line("/providers").unwrap()), vec![(Op::List, json!({}))]);
        let o = f.on_answer(Op::List, Ok(list(true)));
        assert!(texts(&o).contains("deepseek") && texts(&o).contains("key stored"), "{}", texts(&o));
    }

    #[test]
    fn ready_owner_sees_nothing() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        assert_eq!(sent(&f.on_attached()), vec![(Op::List, json!({}))]);
        assert!(f.on_answer(Op::List, Ok(list(true))).is_empty(), "an existing DeepSeek user: no change");
        assert!(!f.holds_lines());
        assert!(f.on_line("hello").is_none());
        assert!(f.on_attached().is_empty(), "once per process");
        // an older Root: no first run, no noise
        let mut g = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        g.on_attached();
        assert!(g.on_answer(Op::List, Err(ReqErr::Refused("root.unknown_cmd".into(), "x".into(), Value::Null))).is_empty());
    }

    #[test]
    fn first_run_deepseek_provider_key_model() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        f.on_attached();
        let o = f.on_answer(Op::List, Ok(list(false)));
        assert!(texts(&o).contains("1  DeepSeek · deepseek-flash, deepseek-v4-pro · live-tested"), "{}", texts(&o));
        assert!(texts(&o).contains("2  OpenAI-compatible gateway · experimental (not live-tested)"));
        assert!(f.holds_lines());
        let o = f.on_line("").unwrap(); // Enter = DeepSeek
        assert!(o.contains(&Out::Secret(true)) && f.secret_mode());
        let o = f.on_secret(b"test-abc".to_vec());
        assert_eq!(o, vec![Out::Secret(false), Out::SendKey { provider: "deepseek".into(), secret: b"test-abc".to_vec() }]);
        assert!(f.on_line("x").unwrap().iter().any(|x| matches!(x, Out::Warn(_))), "lines wait for the answer");
        let o = f.on_answer(Op::Key, Ok(json!({"provider": "deepseek", "stored": true})));
        assert!(texts(&o).contains("1  deepseek-flash") && !texts(&o).contains("test-abc"));
        let o = f.on_line("2").unwrap();
        assert_eq!(sent(&o), vec![(Op::Add, json!({"preset": "deepseek", "base_url": null, "model": "deepseek-v4-pro", "price": null}))]);
        let o = f.on_answer(Op::Add, Ok(json!({"provider": "deepseek", "model": "deepseek-v4-pro", "changed": true})));
        assert_eq!(sent(&o), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-v4-pro"}))]);
        let o = f.on_answer(Op::Use, Ok(json!({"provider": "deepseek", "model": "deepseek-v4-pro", "changed": true, "restart": "now"})));
        assert!(texts(&o).contains("✓ model deepseek/deepseek-v4-pro: selected; the agent restarts with it"));
        // v0.5.4 (user session: the charter's hash changed and nothing had said why): the add wrote the charter
        assert!(texts(&o).contains("Setup done (your charter, charter.toml, now lists this provider and model). Type a message"), "{}", texts(&o));
        assert!(!f.holds_lines());
        // /setup again with the same provider and model: the Root's add changes nothing, and the line says nothing of it
        f.on_line("/setup").unwrap();
        f.on_answer(Op::List, Ok(list(false)));
        f.on_line("").unwrap();
        f.on_secret(b"test-abc".to_vec());
        f.on_answer(Op::Key, Ok(json!({"provider": "deepseek", "stored": true})));
        f.on_line("2").unwrap();
        f.on_answer(Op::Add, Ok(json!({"provider": "deepseek", "model": "deepseek-v4-pro", "changed": false})));
        let o = f.on_answer(Op::Use, Ok(json!({"provider": "deepseek", "model": "deepseek-v4-pro", "changed": false})));
        assert!(texts(&o).contains("Setup done. Type a message") && !texts(&o).contains("charter"), "{}", texts(&o));
    }

    /// v0.5.3: OpenAI's preset is live-tested (gpt-6.1-sol, 2026-10-29) while gpt-6-astra is not: the menu marks that
    /// model, and a live provider whose models are all live (DeepSeek) is listed as before.
    #[test]
    fn a_live_provider_marks_its_experimental_models() {
        let mut l = list(false);
        l["catalog"].as_array_mut().unwrap().insert(1, json!({"preset": "openai", "display": "OpenAI (Responses API)", "tested": "live",
            "needs_url": false, "needs_key": true, "default_url": null,
            "models": [{"id": "gpt-6.1-sol", "tested": "live"}, {"id": "gpt-6-astra", "tested": "experimental"}]}));
        l["catalog"][0]["models"] = json!([{"id": "deepseek-flash", "tested": "live"}, {"id": "deepseek-v4-pro", "tested": "live"}]);
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        f.on_attached();
        let o = texts(&f.on_answer(Op::List, Ok(l)));
        assert!(o.contains("1  DeepSeek · deepseek-flash, deepseek-v4-pro · live-tested"), "{o}");
        assert!(o.contains("2  OpenAI (Responses API) · gpt-6.1-sol, gpt-6-astra (experimental) · live-tested"), "{o}");
    }

    #[test]
    fn gateway_and_local_ask_for_url_model_and_price() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        f.on_attached();
        f.on_answer(Op::List, Ok(list(false)));
        let o = f.on_line("2").unwrap();
        assert!(texts(&o).contains("experimental"));
        assert!(f.on_line("http://gw.example").unwrap().iter().any(|x| matches!(x, Out::Warn(_))), "https only");
        assert!(f.on_line("https://gw.example/api/v1").unwrap().contains(&Out::Secret(true)));
        f.on_secret(b"k".to_vec());
        f.on_answer(Op::Key, Ok(json!({"provider": "gateway"})));
        f.on_line("vendor/model-x").unwrap();
        let o = f.on_line("0.5,1.5").unwrap();
        assert_eq!(sent(&o)[0].1, json!({"preset": "gateway", "base_url": "https://gw.example/api/v1", "model": "vendor/model-x", "price": "0.5,1.5"}));
        // local: no key, the default URL
        let mut g = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        g.on_attached();
        g.on_answer(Op::List, Ok(list(false)));
        g.on_line("3").unwrap();
        let o = g.on_line("").unwrap();
        assert!(!o.contains(&Out::Secret(true)), "a local server needs no key");
        let o = g.on_line("qwen3").unwrap();
        assert_eq!(sent(&o)[0].1["base_url"], "http://127.0.0.1:11434/v1");
    }

    /// TUI-FIX2 (v0.5.1 review): an unpriced model's spend was said to show as `$0.00`, but every surface
    /// prints `$0.000` (`render::usd`); the texts now say exactly what the screen shows.
    #[test]
    fn an_unpriced_model_is_said_to_show_what_the_screen_shows() {
        let zero = crate::render::usd(0);
        assert_eq!(zero, "$0.000");
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        f.on_attached();
        f.on_answer(Op::List, Ok(list(false)));
        f.on_line("2").unwrap();
        f.on_line("https://gw.example/api/v1").unwrap();
        f.on_secret(b"k".to_vec());
        f.on_answer(Op::Key, Ok(json!({"provider": "gateway"})));
        let o = f.on_line("vendor/model-x").unwrap();
        assert!(texts(&o).contains(&format!("Enter = unknown (spend then shows {zero})")), "{}", texts(&o));
        let o = f.on_line("").unwrap();
        assert_eq!(sent(&o)[0].1["price"], Value::Null);
        let o = f.on_answer(Op::Add, Ok(json!({"provider": "gateway", "model": "vendor/model-x", "changed": true, "unpriced": true})));
        assert!(texts(&o).contains(&format!("no price given: this model's spend shows as {zero} (unknown)")), "{}", texts(&o));
    }

    #[test]
    fn key_cannot_be_hidden_in_line_mode_on_a_terminal() {
        let mut f = Flow::new(false, std::path::Path::new(RH), Some("/Users/o"));
        f.on_attached();
        f.on_answer(Op::List, Ok(list(false)));
        let o = f.on_line("1").unwrap();
        assert!(!o.contains(&Out::Secret(true)));
        assert!(texts(&o).contains("`~/.init-root/bin/init-root keys set deepseek`"));
        assert!(texts(&o).contains("Choose a model"), "the setup goes on with the model");
        let mut g = Flow::new(false, std::path::Path::new(RH), Some("/Users/o"));
        assert!(texts(&g.on_line("/key").map(|_| g.on_answer(Op::List, Ok(list(true)))).unwrap()).contains("`~/.init-root/bin/init-root keys set deepseek`"));
        // v0.5.3 (finding 4): the other way names the launcher by its path, not a bare `init-agent`
        assert!(texts(&o).contains("or run ~/.local/bin/init-agent without --plain") && !texts(&o).contains("run init-agent"), "{}", texts(&o));
        let mut h = Flow::new(false, std::path::Path::new(RH), Some("/Users/o")).with_agent("'/opt/my bin/init-agent'");
        h.on_attached();
        h.on_answer(Op::List, Ok(list(false)));
        assert!(texts(&h.on_line("1").unwrap()).contains("or run '/opt/my bin/init-agent' without --plain"));
    }

    /// The `init-root …` commands in `t` that a terminal would not find: `init-root` with no path before it.
    fn bare(t: &str) -> Vec<&str> {
        t.match_indices("init-root ").filter(|&(i, _)| i == 0 || !b"/-_.".contains(&t.as_bytes()[i - 1])).map(|(i, _)| &t[i..]).collect()
    }

    /// v0.5.1 (docs/user-sessions/v0.5.0-returning.md, "zsh: command not found: init-root"): the two key-setup
    /// texts name this install's `init-root` in the form the Root prints (util::root_cmd), which runs as printed;
    /// never a bare `init-root`, which is not on the owner's PATH.
    #[test]
    fn key_setup_texts_name_an_init_root_that_runs_as_printed() {
        for (rh, want) in [("/Users/o/.init-root", "~/.init-root/bin/init-root"),
            ("/private/tmp/i5 int/r", "INIT_ROOT_HOME='/private/tmp/i5 int/r' '/private/tmp/i5 int/r/bin/init-root'")] {
            assert_eq!(crate::app::root_cmd(std::path::Path::new(rh), Some("/Users/o"), ""), want);
            // line mode on a terminal cannot hide the key
            let mut f = Flow::new(false, std::path::Path::new(rh), Some("/Users/o"));
            f.on_attached();
            f.on_answer(Op::List, Ok(list(false)));
            let t = texts(&f.on_line("1").unwrap());
            assert!(t.contains(&format!("`{want} keys set deepseek` (hidden input)")) && bare(&t).is_empty(), "{t}");
            // a Root without in-app provider setup, asked by /model
            let mut g = Flow::new(true, std::path::Path::new(rh), Some("/Users/o"));
            g.on_line("/model").unwrap();
            let t = texts(&g.on_answer(Op::List, Err(ReqErr::Refused("root.unknown_cmd".into(), "x".into(), Value::Null))));
            assert!(t.contains(&format!("`{want} providers add`")) && t.contains(&format!("`{want} keys set`")) && bare(&t).is_empty(), "{t}");
        }
        assert_eq!(bare("use init-root keys set x"), ["init-root keys set x"]);
        assert!(bare("~/.init-root/bin/init-root keys set x").is_empty());
    }

    #[test]
    fn model_lists_and_picks() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        assert_eq!(sent(&f.on_line("/model").unwrap()), vec![(Op::List, json!({}))]);
        let o = f.on_answer(Op::List, Ok(list(true)));
        // v0.5.4 (user session v0.5.3-new, finding 8): the cache-read price the Root bills with; an older Root sends none
        assert!(texts(&o).contains("* 1  deepseek/deepseek-flash  $0.30 in · $0.006 cache read · $1.20 out per 1M tokens"), "{}", texts(&o));
        assert!(texts(&o).contains("  2  deepseek/deepseek-v4-pro  $1.32 in · $3.96 out per 1M tokens"), "{}", texts(&o));
        let mut p = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        p.pickers = true;
        p.on_line("/model").unwrap();
        let o = p.on_answer(Op::List, Ok(list(true)));
        let Some(Out::Pick(k)) = o.iter().find(|x| matches!(x, Out::Pick(_))) else { panic!("a picker") };
        assert!(format!("{k:?}").contains("$0.30 in · $0.006 cache read · $1.20 out per 1M tokens"), "{k:?}");
        assert_eq!(sent(&f.on_line("2").unwrap()), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-v4-pro"}))]);
        let mut g = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        g.on_line("/model deepseek/deepseek-v4-pro").unwrap();
        assert_eq!(sent(&g.on_answer(Op::List, Ok(list(true)))), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-v4-pro"}))]);
        let mut h = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        h.on_line("/model").unwrap();
        h.on_answer(Op::List, Ok(list(true)));
        assert!(texts(&h.on_line("").unwrap()).contains("unchanged"));
        assert!(h.on_line("/models").is_none(), "only the exact commands");
    }

    /// `providers.list` as a v0.6.0 Root answers it: each DeepSeek model with its effort values, the selection at
    /// `cur`, and a gateway model with none.
    fn list_effort(cur: &str) -> Value {
        let mut l = list(true);
        l["selected"]["effort"] = json!(cur);
        for m in l["models"].as_array_mut().unwrap() {
            m["effort"] = json!(["low", "high", "max"]);
            m["default_effort"] = json!("high");
        }
        l["models"].as_array_mut().unwrap().push(json!({"provider": "gw", "model": "m-x", "selected": false, "tested": "experimental",
            "key": "present", "input_usd": "1.00", "output_usd": "2.00", "effort": [], "default_effort": null}));
        l
    }

    /// v0.6.0 (the reasoning effort per model): `/model`'s chosen model opens the effort picker with its values, the
    /// current one tagged, the effort that runs on Enter focused and the cost note; the choice goes out in `model.use`.
    /// A model with no values (or an older Root's list) switches as before. Line mode and `/model <n|p/m> [effort]`
    /// name the effort after the model, and a value the model does not take is refused before any request.
    #[test]
    fn model_then_effort() {
        let mut p = Flow::new(true, std::path::Path::new(RH), Some("/Users/o")).with_pickers();
        p.on_line("/model").unwrap();
        p.on_answer(Op::List, Ok(list_effort("max")));
        // the selected model: its current effort tagged and focused
        let o = p.on_pick(0);
        let Some(Out::Pick(k)) = o.first() else { panic!("an effort picker: {o:?}") };
        assert_eq!((k.key.as_str(), k.title.as_str()), ("effort",
            "Reasoning effort for deepseek/deepseek-flash (higher effort = more reasoning tokens, billed as output: more spend)"));
        assert_eq!(k.opts.iter().map(|o| (o.label.as_str(), o.tag)).collect::<Vec<_>>(),
            vec![("low", None), ("high", Some("default")), ("max", Some("current"))]);
        assert!(format!("{k:?}").contains("focus: 2,"), "max is focused: {k:?}");
        assert!(sent(&o).is_empty(), "nothing is sent before the effort is chosen");
        assert_eq!(sent(&p.on_pick(0)), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-flash", "effort": "low"}))]);
        let o = p.on_answer(Op::Use, Ok(json!({"provider": "deepseek", "model": "deepseek-flash", "effort": "low", "changed": true, "restart": "now"})));
        assert_eq!(texts(&o), "✓ model deepseek/deepseek-flash (effort low): selected; the agent restarts with it");
        // another model: no `current`; Enter keeps the selection's effort when it takes it; Esc keeps the model
        p.on_line("/model").unwrap();
        p.on_answer(Op::List, Ok(list_effort("max")));
        let o = p.on_pick(1);
        let Some(Out::Pick(k)) = o.first() else { panic!("{o:?}") };
        assert!(k.opts.iter().all(|o| o.tag != Some("current")) && format!("{k:?}").contains("focus: 2,"), "{k:?}");
        assert_eq!(p.cancel(), vec![Out::Info("model unchanged".into())]);
        assert!(!p.holds_lines());
        // a model with no effort values, and an older Root's list: no second picker, `model.use` as before
        p.on_line("/model").unwrap();
        p.on_answer(Op::List, Ok(list_effort("high")));
        assert_eq!(sent(&p.on_pick(2)), vec![(Op::Use, json!({"provider": "gw", "model": "m-x"}))]);
        let mut old = Flow::new(true, std::path::Path::new(RH), Some("/Users/o")).with_pickers();
        old.on_line("/model").unwrap();
        old.on_answer(Op::List, Ok(list(true)));
        assert_eq!(sent(&old.on_pick(1)), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-v4-pro"}))]);
        // line mode: each row's effort (what runs if picked) and its values; a number and an effort set both
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        f.on_line("/model").unwrap();
        let t = texts(&f.on_answer(Op::List, Ok(list_effort("max"))));
        assert!(t.contains("* 1  deepseek/deepseek-flash  $0.30 in · $0.006 cache read · $1.20 out per 1M tokens · effort max (low, high, max)")
            && t.contains("  3  gw/m-x  $1.00 in · $2.00 out per 1M tokens · experimental") && t.ends_with("Type a number to switch (Enter keeps deepseek/deepseek-flash), or a number and an effort (`2 max`); /setup adds a provider."), "{t}");
        assert_eq!(sent(&f.on_line("2 low").unwrap()), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-v4-pro", "effort": "low"}))]);
        // refused here, before any request: a value the model does not take, an effort for a model with none
        for (line, says) in [("2 medium", "deepseek/deepseek-v4-pro takes effort low, high, max; nothing was changed"),
            ("3 high", "gw/m-x has no effort setting; nothing was changed")] {
            let mut g = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
            g.on_line("/model").unwrap();
            g.on_answer(Op::List, Ok(list_effort("high")));
            let o = g.on_line(line).unwrap();
            assert!(sent(&o).is_empty() && texts(&o) == says && !g.holds_lines(), "{line}: {o:?}");
        }
        let mut g = Flow::new(true, std::path::Path::new(RH), Some("/Users/o")).with_pickers();
        g.on_line("/model deepseek/deepseek-v4-pro max").unwrap();
        assert_eq!(sent(&g.on_answer(Op::List, Ok(list_effort("high")))), vec![(Op::Use, json!({"provider": "deepseek", "model": "deepseek-v4-pro", "effort": "max"}))]);
        g.on_answer(Op::Use, Ok(json!({"provider": "deepseek", "model": "deepseek-v4-pro", "effort": "max", "changed": true})));
        g.on_line("/model 2 xhigh").unwrap();
        assert!(sent(&g.on_answer(Op::List, Ok(list_effort("high")))).is_empty(), "refused before any request");
    }

    #[test]
    fn key_command_and_escape() {
        let mut f = Flow::new(true, std::path::Path::new(RH), Some("/Users/o"));
        f.on_line("/key").unwrap();
        let o = f.on_answer(Op::List, Ok(list(true)));
        assert!(o.contains(&Out::Secret(true)));
        assert_eq!(f.cancel(), vec![Out::Secret(false), Out::Info("setup left; /setup starts it again, /key sets a key, /model picks a model".into())]);
        f.on_line("/key deepseek").unwrap();
        f.on_answer(Op::List, Ok(list(true)));
        assert_eq!(f.on_secret(b"  ".to_vec()).len(), 1, "empty: asked again");
        let o = f.on_secret(b"test-x".to_vec());
        assert!(matches!(&o[1], Out::SendKey { provider, .. } if provider == "deepseek"));
        // a refused key: asked again, in the hidden field
        let o = f.on_answer(Op::Key, Err(ReqErr::Refused("keys.test_mode".into(), "only test-".into(), Value::Null)));
        assert!(o.contains(&Out::Secret(true)) && f.secret_mode());
    }

    #[test]
    fn key_frame_is_valid_json_and_escaped() {
        let f = key_frame("deepseek", b" sk-a\"b\\c \n").unwrap();
        let v: Value = serde_json::from_slice(&f).unwrap();
        assert_eq!(v, json!({"args": {"provider": "deepseek", "secret": "sk-a\"b\\c"}, "cmd": "keys.set", "id": "t-1", "v": 1}));
        assert!(key_frame("deepseek", b"a\x01b").is_none() && key_frame("deepseek", b"").is_none() && key_frame("x", &[b'a'; 513]).is_none());
        let mut b = f;
        zero(&mut b);
        assert!(b.iter().all(|x| *x == 0));
    }
}
