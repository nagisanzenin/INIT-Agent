//! PV-07 (providers v2 §3.4.1, §3.4.5): how the Root authenticates an upstream request, after every class, policy and
//! money check, on its own TLS connection. Static header kinds take the store's key as it is; `aws_sigv4` signs with
//! the store's AWS credential (sigv4.rs); `google`, `azure_entra` and `command` take an access token the [`Tokens`]
//! cache fetches from a Root-internal auth destination (jwt.rs) or the owner's own program, and refreshes off the request
//! path. No token, key or form ever reaches the zone, a log, a URL or a record. `oauth_pkce` (Sign in with ChatGPT) is
//! oauth.rs (PV-08).

pub mod jwt;
pub mod oauth;
pub mod sigv4;

use crate::keys::{Secret, guard};
use crate::util::{self, now_ms, rfc3339};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Proc, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ureq::http::HeaderValue;

/// A provider's auth kind, by the catalog's names (catalog CAT rules; charter `auth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bearer,
    XApiKey,
    ApiKey,
    GoogApiKey,
    AwsSigv4,
    Google,
    AzureEntra,
    Command,
    OauthPkce,
    None,
}

const NAMES: [(&str, Kind); 10] = [("bearer", Kind::Bearer), ("x-api-key", Kind::XApiKey), ("api-key", Kind::ApiKey),
    ("goog-api-key", Kind::GoogApiKey), ("aws_sigv4", Kind::AwsSigv4), ("google", Kind::Google), ("azure_entra", Kind::AzureEntra),
    ("command", Kind::Command), ("oauth_pkce", Kind::OauthPkce), ("none", Kind::None)];

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        NAMES.iter().find(|n| n.0 == s).map(|n| n.1)
    }
    pub fn as_str(self) -> &'static str {
        NAMES.iter().find(|n| n.1 == self).map_or("none", |n| n.0)
    }
    /// The store item's kind this auth kind reads (`keys::check`).
    pub fn credential(self) -> &'static [&'static str] {
        match self {
            Kind::AwsSigv4 => &["aws"],
            Kind::Google => &["google_sa", "google_adc"],
            Kind::AzureEntra => &["azure_client"],
            Kind::OauthPkce => &["oauth_pkce"],
            Kind::Command | Kind::None => &[],
            _ => &["api_key"],
        }
    }
}

/// The Root-internal auth destinations (§3.4.5): used only by the Root's own token requests, never a zone class.
pub const INTERNAL: [&str; 3] = ["auth.openai.com:443", "oauth2.googleapis.com:443", "login.microsoftonline.com:443"];

pub fn internal(host: &str) -> bool {
    INTERNAL.contains(&host) || INTERNAL.iter().any(|h| h.strip_suffix(":443") == Some(host))
}

/// Why a request could not be authenticated (the egress refuses it `class.disabled`, with this alert).
#[derive(Debug)]
pub struct Fail {
    pub alert: &'static str,
    pub msg: String,
}

fn fail(alert: &'static str, msg: impl Into<String>) -> Fail {
    Fail { alert, msg: msg.into() }
}

/// The `command` kind (§3.4.5): the owner's program, from the charter only.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub argv: Vec<String>,
    /// `aws-credential-process`: stdout is AWS `credential_process` JSON and the request is SigV4-signed; else a token.
    pub aws: bool,
    pub refresh_s: i64,
    pub timeout_ms: u64,
}

/// PV-20 S4: a file or folder the owner's user cannot write, so neither can the agent with full access: root's, and
/// not group- or world-writable.
fn root_only(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0
}

/// One path as `lstat` sees it: a link (its target as it reads), or a file or folder (its owner and mode).
enum Node {
    Link(PathBuf),
    Other(u32, u32),
}

fn lstat(x: &Path) -> Option<Node> {
    let m = std::fs::symlink_metadata(x).ok()?;
    Some(if m.file_type().is_symlink() { Node::Link(std::fs::read_link(x).ok()?) } else { Node::Other(m.uid(), m.mode()) })
}

/// REV-D-ROOT RD-N4: the owner's user cannot change what `x` names, hop by hop: every folder above `x` and `x` itself are
/// root's and not group- or world-writable ([`root_only`]), and a link among them is followed to its target, as the link
/// names it, which is held to the same rule with its own folders, so no folder on any hop is the owner's. More than 40
/// links fail (a loop).
fn fixed(x: &Path, hops: u8, look: &dyn Fn(&Path) -> Option<Node>) -> bool {
    x.parent().is_none_or(|d| fixed(d, hops, look)) && match look(x) {
        Some(Node::Link(t)) => hops < 40 && fixed(&x.parent().unwrap_or(Path::new("/")).join(t), hops + 1, look),
        Some(Node::Other(uid, mode)) => root_only(uid, mode),
        None => false,
    }
}

impl Command {
    /// `{argv, format = "bearer"|"aws-credential-process", refresh_s = 3000, timeout_ms = 10000}`: syntax only; the
    /// program itself is checked by [`Command::check`] (rule C22) at charter check and again before every run.
    pub fn parse(v: &toml::Value) -> Result<Command, String> {
        let t = v.as_table().ok_or("command must be a table {argv, format, refresh_s, timeout_ms}")?;
        if let Some(k) = t.keys().find(|k| !["argv", "format", "refresh_s", "timeout_ms"].contains(&k.as_str())) {
            return Err(format!("command has no key {k:?}"));
        }
        let argv: Vec<String> = t.get("argv").and_then(toml::Value::as_array).into_iter().flatten().filter_map(|a| a.as_str().map(Into::into)).collect();
        let n = t.get("argv").and_then(toml::Value::as_array).map_or(0, Vec::len);
        if argv.is_empty() || argv.len() != n || n > 32 || argv.iter().any(|a| a.len() > 4096 || a.contains('\0')) || !argv[0].starts_with('/') {
            return Err("command.argv is 1–32 strings (no shell), the first an absolute path".into());
        }
        let aws = match t.get("format").map(|f| f.as_str()) {
            None | Some(Some("bearer")) => false,
            Some(Some("aws-credential-process")) => true,
            _ => return Err("command.format is \"bearer\" or \"aws-credential-process\"".into()),
        };
        let int = |k: &str, d: i64, lo: i64, hi: i64| match t.get(k) {
            None => Ok(d),
            Some(x) => x.as_integer().filter(|n| (lo..=hi).contains(n)).ok_or(format!("command.{k} is an integer {lo}–{hi}")),
        };
        Ok(Command { argv, aws, refresh_s: int("refresh_s", 3000, 60, 86_400)?, timeout_ms: int("timeout_ms", 10_000, 1000, 60_000)? as u64 })
    }

    /// C22: the program (and the file a link at its path names) is a regular file outside the home, INIT_HOME and
    /// ROOT_HOME, which the zone may write (ADR-009/012). PV-20 S4: with full access the agent runs as the owner and can
    /// write whatever the owner can, so the program and every folder above it, as named and as resolved, are owned by
    /// root and not group- or world-writable (RD-N4: every link on the way, each through its folder and its target, hop by
    /// hop: [`fixed`]).
    pub fn check(&self, home: &Path, init_home: &Path, root_home: &Path) -> Result<(), String> {
        let p = Path::new(&self.argv[0]);
        let real = std::fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let m = std::fs::metadata(&real).map_err(|e| format!("{}: {e}", real.display()))?;
        if [p, real.as_path()].iter().any(|x| [home, init_home, root_home].iter().any(|d| x.starts_with(d))) {
            return Err(format!("{} is inside the home, INIT_HOME or ROOT_HOME, which the agent may write", p.display()));
        }
        if !m.is_file() || !root_only(m.uid(), m.mode()) || !fixed(p, 0, &lstat) || !fixed(&real, 0, &lstat) {
            return Err(format!("{} must be a regular file owned by root and not group- or world-writable, in folders that are the same: \
                the agent runs as you and could replace anything you can write", real.display()));
        }
        Ok(())
    }

    /// Runs the program as the owner, outside every sandbox: no shell, a cleared environment (HOME, a fixed PATH, no
    /// Python user site), stdin closed, cwd `/`, killed after `timeout_ms`. Stdout is the secret (≤ 64 KiB), stderr
    /// (≤ 1 KiB) is kept only when it does not look like a credential.
    fn run(&self, home: &Path, paths: (&Path, &Path, &Path)) -> Result<Secret, Fail> {
        self.check(paths.0, paths.1, paths.2).map_err(|m| fail("auth_command", m))?;
        let mut c = Proc::new(&self.argv[0]);
        c.args(&self.argv[1..]).env_clear().env("HOME", home).env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("PYTHONNOUSERSITE", "1").env("PYTHONDONTWRITEBYTECODE", "1").current_dir("/")
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| fail("auth_command", format!("{}: {e}", self.argv[0])))?;
        let pipe = |r: Option<Box<dyn Read + Send>>, max: u64| std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.map(|r| r.take(max).read_to_end(&mut b));
            b
        });
        let (out, err) = (pipe(child.stdout.take().map(|x| Box::new(x) as _), 65_536), pipe(child.stderr.take().map(|x| Box::new(x) as _), 1024));
        let until = Instant::now() + Duration::from_millis(self.timeout_ms);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                _ => break None,
            }
        };
        if status.is_none() {
            let _ = child.kill(); // our own child, by its handle
            let _ = child.wait();
        }
        let (mut out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
        let err = String::from_utf8_lossy(&err).trim().to_string();
        let err = if guard::shaped(&err) || guard::holds(err.as_bytes(), out.trim_ascii()) { "[stderr withheld: it looked like a credential]".into() } else { err };
        match status {
            Some(s) if s.success() && !out.trim_ascii().is_empty() => {
                let t = out.trim_ascii().to_vec();
                crate::sys::zero(&mut out);
                Ok(Secret::new(t))
            }
            st => {
                crate::sys::zero(&mut out);
                let why = st.map_or(format!("timed out after {} ms", self.timeout_ms), |s| format!("exited {s}"));
                Err(fail("auth_command", format!("{} {why}: {err}", self.argv[0])))
            }
        }
    }
}

/// The provider-table parameters an auth kind needs (schema-1 `[actions.<class>.providers.<id>]`; the registry's
/// `[providers.<id>]` in PV-05).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Params {
    pub region: Option<String>,
    pub service: Option<String>,
    pub command: Option<Command>,
    /// PV-08: the plan's `requests_per_day` (`oauth_pkce` only; default [`oauth::REQUESTS_PER_DAY`]).
    pub requests_per_day: Option<u64>,
}

impl Params {
    /// `region` and `service` are 1–32 of `a-z 0-9 -`, so neither can change a host or a path, and both are required
    /// with `aws_sigv4` (or a `command` of format aws-credential-process); `command` goes with `auth = "command"` only.
    pub fn parse(t: &toml::Table, kind: Option<Kind>) -> Result<Params, String> {
        let name = |k: &str| match t.get(k) {
            None => Ok(None),
            Some(v) => v.as_str().filter(|s| (1..=32).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'))
                .map(|s| Some(s.to_string())).ok_or(format!("{k} is 1–32 of a-z, 0-9 and -")),
        };
        let (region, service) = (name("region")?, name("service")?);
        let command = t.get("command").map(Command::parse).transpose()?;
        if (kind == Some(Kind::AwsSigv4) || command.as_ref().is_some_and(|c| c.aws)) && (region.is_none() || service.is_none()) {
            return Err("SigV4 needs region and service".into());
        }
        if command.is_some() != (kind == Some(Kind::Command)) {
            return Err("command goes with auth = \"command\", and only with it".into());
        }
        let requests_per_day = match t.get("requests_per_day") {
            None => None,
            Some(v) => Some(v.as_integer().filter(|n| (1..=1_000_000).contains(n) && kind == Some(Kind::OauthPkce))
                .ok_or("requests_per_day is an integer 1–1000000, for auth = \"oauth_pkce\" only")? as u64),
        };
        Ok(Params { region, service, command, requests_per_day })
    }
}

/// One request to authenticate.
pub struct Req<'a> {
    pub provider: &'a str,
    pub kind: Kind,
    pub region: Option<&'a str>,
    pub service: Option<&'a str>,
    pub command: Option<&'a Command>,
    pub method: &'a str,
    pub url: &'a str,
    pub body: &'a [u8],
    /// The `content-type` the request is sent with (SigV4 signs it, PV-15a).
    pub content_type: Option<&'a str>,
    pub now_ms: i64,
}

/// A fetched token (or `credential_process` JSON) and when it stops being usable.
struct Tok {
    value: Arc<Secret>,
    exp_ms: i64,
    kind: Kind,
    cred: Arc<Secret>,
    command: Option<Command>,
}

/// The token cache (§3.4.5): one entry per provider; [`Tokens::refresh_due`] renews an entry 300 s before it expires,
/// off the request path; a request fetches inline only when no unexpired token exists. Fetches are serialized.
pub struct Tokens {
    rh: PathBuf,
    home: PathBuf,
    ih: PathBuf,
    test_mode: bool,
    agent: ureq::Agent,
    cache: Mutex<BTreeMap<String, Tok>>,
    fetching: Mutex<()>,
    /// PV-08: the Sign in with ChatGPT session and the plan policy.
    pub oauth: oauth::Oauth,
    /// Tests only: replaces `https://<internal host>` so the mocks on loopback stand in for the real endpoints.
    #[cfg(test)]
    pub base: Option<String>,
}

const MARGIN_MS: i64 = 300_000;

impl Tokens {
    pub fn new(rh: &Path, ih: &Path, home: &Path, test_mode: bool) -> Tokens {
        let agent = ureq::Agent::config_builder().proxy(None).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false)
            .user_agent(format!("init-root/{}", crate::install::VERSION)).timeout_global(Some(Duration::from_secs(20))).build().into();
        Tokens { rh: rh.into(), home: home.into(), ih: ih.into(), test_mode, agent, cache: Mutex::new(BTreeMap::new()), fetching: Mutex::new(()),
            oauth: oauth::Oauth::new(rh, test_mode),
            #[cfg(test)]
            base: None }
    }

    /// The line guard (PV-20 S5): a token this cache fetched (Google, Entra, a `command`'s, its secret fields too) or
    /// the plan's occurs in `text`.
    pub fn holds(&self, text: &[u8]) -> bool {
        crate::link::lock(&self.cache).values().any(|t| guard::holds_stored(text, t.value.bytes())) || self.oauth.holds(text)
    }

    /// The bearer token (or AWS credential JSON) for `r`, fetched now only when none is unexpired.
    fn get(&self, r: &Req, cred: &Arc<Secret>) -> Result<Arc<Secret>, Fail> {
        // a re-set credential (another value) invalidates the entry
        let live = |c: &BTreeMap<String, Tok>| c.get(r.provider).filter(|t| t.exp_ms > r.now_ms && t.cred.bytes() == cred.bytes()).map(|t| t.value.clone());
        if let Some(v) = live(&crate::link::lock(&self.cache)) {
            return Ok(v);
        }
        let _one = crate::link::lock(&self.fetching);
        if let Some(v) = live(&crate::link::lock(&self.cache)) {
            return Ok(v);
        }
        let (v, exp) = self.fetch(r.provider, r.kind, cred, r.command, r.now_ms)?;
        let v = Arc::new(v);
        crate::link::lock(&self.cache).insert(r.provider.into(), Tok { value: v.clone(), exp_ms: exp, kind: r.kind, cred: cred.clone(), command: r.command.cloned() });
        Ok(v)
    }

    /// Renews every entry that expires within 300 s (the egress's minute thread calls it). A failure keeps the old
    /// token until it expires; the next request then fetches inline and reports the failure.
    pub fn refresh_due(&self, now: i64) {
        self.oauth.refresh_due(now);
        let due: Vec<(String, Kind, Arc<Secret>, Option<Command>)> = crate::link::lock(&self.cache).iter().filter(|(_, t)| t.exp_ms - now < MARGIN_MS)
            .map(|(p, t)| (p.clone(), t.kind, t.cred.clone(), t.command.clone())).collect();
        for (p, kind, cred, cmd) in due {
            let _one = crate::link::lock(&self.fetching);
            if let Ok((v, exp)) = self.fetch(&p, kind, &cred, cmd.as_ref(), now) {
                crate::link::lock(&self.cache).insert(p, Tok { value: Arc::new(v), exp_ms: exp, kind, cred, command: cmd });
            }
        }
    }

    fn fetch(&self, provider: &str, kind: Kind, cred: &Secret, cmd: Option<&Command>, now: i64) -> Result<(Secret, i64), Fail> {
        let json = || serde_json::from_slice::<Value>(cred.bytes()).map_err(|_| fail("key_unavailable", format!("the credential for {provider} is not JSON")));
        let (url, form) = match kind {
            Kind::Command => {
                let c = cmd.ok_or_else(|| fail("auth_command", format!("{provider}: auth = \"command\" needs [command]")))?;
                let v = c.run(&self.home, (&self.home, &self.ih, &self.rh))?;
                let exp = if c.aws { aws_expiry(v.bytes()).unwrap_or(now + c.refresh_s * 1000) } else { now + c.refresh_s * 1000 };
                return Ok((v, exp.min(now + c.refresh_s * 1000)));
            }
            Kind::Google => jwt::google_request(&json()?, now / 1000),
            Kind::AzureEntra => jwt::azure_request(&json()?),
            k => return Err(fail("auth_failed", format!("{provider}: {} takes no token", k.as_str()))),
        }.map_err(|m| fail("auth_failed", format!("{provider}: {m}")))?;
        let url = self.endpoint(&url).ok_or_else(|| fail("auth_failed", format!("{provider}: the token endpoint {url} is not a Root-internal auth destination")))?;
        let req = ureq::http::Request::builder().method("POST").uri(url.as_str()).header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json").body(form.bytes().to_vec()).map_err(|e| fail("auth_failed", e.to_string()))?;
        let res = self.agent.run(req);
        let status = res.as_ref().map_or(0, |r| r.status().as_u16());
        let path = url.split_once("://").map_or("", |x| x.1).split('?').next().unwrap_or("");
        let _ = util::append_line(&self.rh.join("egress/auth.jsonl"), &json!({"at": rfc3339(now_ms()), "endpoint": path, "provider": provider, "status": status, "v": 1}));
        let mut body = Vec::new();
        res.map_err(|e| fail("auth_failed", format!("{provider}: the token request failed ({e})")))?.into_body().into_reader().take(65_536).read_to_end(&mut body)
            .map_err(|e| fail("auth_failed", e.to_string()))?;
        let r = if (200..300).contains(&status) { jwt::token(&body).map(|(t, s)| (t, now + s * 1000)) } else { Err(format!("HTTP {status}")) };
        crate::sys::zero(&mut body);
        r.map_err(|m| fail("auth_failed", format!("{provider}: the token endpoint refused ({m})")))
    }

    /// `url` when it is `https://` on a Root-internal destination (or, in test mode, plain HTTP on 127.0.0.1); no query.
    fn endpoint(&self, url: &str) -> Option<String> {
        #[cfg(test)]
        if let Some(b) = &self.base {
            return INTERNAL.iter().find_map(|h| url.strip_prefix(&format!("https://{}", h.trim_end_matches(":443"))).map(|rest| format!("{b}{rest}")));
        }
        let (scheme, rest) = url.split_once("://")?;
        let host = rest.split('/').next()?;
        let ok = match scheme {
            "https" if !self.test_mode => internal(host),
            "http" if self.test_mode => host.strip_prefix("127.0.0.1:").is_some_and(|p| p.parse::<u16>().is_ok()),
            _ => false,
        };
        (ok && !url.contains('?') && !url.contains('#')).then(|| url.to_string())
    }
}

/// `Expiration` (RFC 3339) of a `credential_process` answer, in ms.
fn aws_expiry(b: &[u8]) -> Option<i64> {
    serde_json::from_slice::<Value>(b).ok()?["Expiration"].as_str().and_then(util::parse_rfc3339)
}

fn value(v: &[u8], prefix: &[u8]) -> Result<HeaderValue, Fail> {
    let mut b = [prefix, v].concat();
    let h = HeaderValue::from_bytes(&b);
    crate::sys::zero(&mut b);
    let mut h = h.map_err(|_| fail("key_unavailable", "the credential is not a valid header value"))?;
    h.set_sensitive(true);
    Ok(h)
}

/// The headers `r` needs (§3.4.1). `cred` is the store item `api/<provider>`: the key for the header kinds, JSON for
/// `aws_sigv4` (`aws`), `google` (`google_sa`/`google_adc`) and `azure_entra` (`azure_client`). The URL is never changed.
pub fn headers(r: &Req, cred: &Arc<Secret>, tokens: &Tokens) -> Result<Vec<(&'static str, HeaderValue)>, Fail> {
    let k = cred.bytes();
    Ok(match r.kind {
        Kind::None => vec![],
        Kind::Bearer => vec![("authorization", value(k, b"Bearer ")?)],
        Kind::XApiKey => vec![("x-api-key", value(k, b"")?)],
        Kind::ApiKey => vec![("api-key", value(k, b"")?)],
        Kind::GoogApiKey => vec![("x-goog-api-key", value(k, b"")?)],
        Kind::Google | Kind::AzureEntra => vec![("authorization", value(tokens.get(r, cred)?.bytes(), b"Bearer ")?)],
        Kind::Command if !r.command.is_some_and(|c| c.aws) => vec![("authorization", value(tokens.get(r, cred)?.bytes(), b"Bearer ")?)],
        Kind::Command => sign(r, &*tokens.get(r, cred)?, ("AccessKeyId", "SecretAccessKey", "SessionToken"))?,
        Kind::AwsSigv4 => sign(r, cred, ("access_key_id", "secret_access_key", "session_token"))?,
        Kind::OauthPkce if r.provider == oauth::PROVIDER => vec![("authorization", value(tokens.oauth.access(r.now_ms)?.bytes(), b"Bearer ")?)],
        Kind::OauthPkce => return Err(fail("login_required", format!("{}: only {} signs in with oauth_pkce", r.provider, oauth::PROVIDER))),
    })
}

/// SigV4 over the request as it will be sent (§3.4.5), with the credential's three fields named `f`.
fn sign(r: &Req, cred: &Secret, f: (&str, &str, &str)) -> Result<Vec<(&'static str, HeaderValue)>, Fail> {
    let mut v: Value = serde_json::from_slice(cred.bytes()).map_err(|_| fail("key_unavailable", format!("the AWS credential for {} is not JSON", r.provider)))?;
    let (region, service) = (r.region.unwrap_or(""), r.service.unwrap_or(""));
    let rest = r.url.split_once("://").map_or("", |x| x.1);
    let (host, pq) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (path, query) = pq.split_once('?').unwrap_or((pq, ""));
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let (id, secret, token) = (s(f.0), s(f.1), v[f.2].as_str().map(str::to_string));
    crate::keys::zero_strings(&mut v);
    let ok = !id.is_empty() && !secret.is_empty() && !region.is_empty() && !service.is_empty();
    let out = ok.then(|| sigv4::sign(r.method, host, path, query, r.body, r.content_type, region, service, &sigv4::amz_date(r.now_ms),
        &sigv4::Creds { access_key_id: &id, secret_access_key: &secret, session_token: token.as_deref() }));
    // RD-N6: the secret, the session token and the signed values are zeroed once their header values hold them
    for s in [Some(secret), token].into_iter().flatten() {
        crate::sys::zero(&mut s.into_bytes());
    }
    let out = out.ok_or_else(|| fail("key_unavailable", format!("{}: SigV4 needs an access key id, a secret, a region and a service", r.provider)))?;
    out.into_iter().map(|(n, v)| {
        let h = if n == "x-amz-security-token" || n == "authorization" { value(v.as_bytes(), b"") } else {
            HeaderValue::from_str(&v).map_err(|_| fail("auth_failed", "bad SigV4 header")) };
        crate::sys::zero(&mut v.into_bytes());
        Ok((n, h?))
    }).collect()
}

#[cfg(test)]
mod tests;
