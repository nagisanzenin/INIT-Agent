//! PV-08 (providers v2 §3.4.4; the approved design is build/status/lanes-060/AUTH.md §5): Sign in with ChatGPT,
//! written from OpenAI's developer docs only (lane D, D-facts.md §1: the DevKit's licence is noncommercial, so nothing
//! is ported from it). The Root signs in with OAuth 2.0 + PKCE (RFC 7636) through dynamic registration, on a loopback
//! redirect it listens on itself (RFC 8252), checks the ID token's RS256 signature against the issuer's JWKS and its
//! `iss`, `aud`, `exp` and `nonce`, keeps none of its claims and drops it. The rotating refresh token lives in the
//! credential store; a refresh is single-flight and the new pair is stored before it is used. Logout revokes.
//! The plan policy admits a plan request only for the live lane during a Root-recorded owner turn, unless the owner
//! typed consent to background use, and never past `requests_per_day`.
//!
//! No token, code, verifier or ID token reaches the zone, a log, a record, a URL query the Root logs, argv or the
//! environment: they live in [`Secret`]s, the store item and the form bodies sent to the issuer.

use super::{Fail, fail};
use crate::keys::{ItemId, Secret, Store};
use crate::link::{Root, lock};
use crate::util::{self, icj, now_ms, rfc3339, write_atomic};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

/// The one plan provider (§3.4.7): plan traffic never mixes with API-key traffic.
pub const PROVIDER: &str = "openai-chatgpt";
/// OpenAI's discovery document (D-facts W-D-01), compiled in: the Root fetches no discovery at run time.
const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "/api/accounts/authorize";
const TOKEN: &str = "/api/accounts/oauth/token";
const REVOKE: &str = "/api/accounts/oauth/revoke";
const JWKS: &str = "/.well-known/jwks.json";
pub const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Plan use is enabled only when the granted scope holds this (W-D-04).
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const RESOURCE: &str = "https://api.openai.com/v1";
/// The first-use client id of dynamic registration; afterwards only the `oaiapp_…` id issued to INIT (D-verdicts).
const DYNAMIC: &str = "dynamic_agent_client";
pub const CALLBACK: &str = "/auth/callback";
const PORT: u16 = 1455;
pub const LOGIN_S: u64 = 300;
/// Charter `requests_per_day` default (§3.4.4 plan mode).
pub const REQUESTS_PER_DAY: u64 = 1500;
/// A refresh runs when the access token has under 300 s left; a second refresher waits at most 30 s.
const MARGIN_MS: i64 = 300_000;
const WAIT: Duration = Duration::from_secs(30);
/// Token-endpoint errors that end the session (W-D-08): the tokens are deleted and the owner signs in again.
const TERMINAL: [&str; 6] = ["invalid_grant", "invalid_refresh_token", "token_expired", "refresh_token_expired", "refresh_token_invalidated",
    "refresh_token_reused"];
/// The `x-egress-scope` labels a plan request may carry with background consent; without it, `live` only.
const SCOPES_BG: [&str; 3] = ["live", "member", "gate"];

pub type No = (&'static str, String);

fn no(code: &'static str, m: impl Into<String>) -> No {
    (code, m.into())
}

fn b64(b: &[u8]) -> String {
    B64.encode(b)
}

/// RFC 7636 §4.2: `BASE64URL(SHA256(ASCII(verifier)))`.
pub fn challenge(verifier: &str) -> String {
    b64(&Sha256::digest(verifier.as_bytes()))
}

/// `ext_agent_host_id` (W-D-02): `urn:uuid:` and a UUIDv4 from 16 random bytes (RFC 9562 §5.4: version 4, variant
/// 10), not derived from the machine, the user or an email.
pub fn host_id(mut r: [u8; 16]) -> String {
    r[6] = (r[6] & 0x0f) | 0x40;
    r[8] = (r[8] & 0x3f) | 0x80;
    let h = util::hex(&r);
    format!("urn:uuid:{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// application/x-www-form-urlencoded and query encoding: unreserved bytes kept, everything else `%XX`.
fn enc(s: &[u8], out: &mut Vec<u8>) {
    for &c in s {
        if c.is_ascii_alphanumeric() || b"-._~".contains(&c) { out.push(c) } else { out.extend(format!("%{c:02X}").bytes()) }
    }
}

/// A form body (a [`Secret`]: it carries codes, verifiers and tokens).
fn form(pairs: &[(&str, &[u8])]) -> Secret {
    let mut out = Vec::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(b'&');
        }
        enc(k.as_bytes(), &mut out);
        out.push(b'=');
        enc(v, &mut out);
    }
    Secret::new(out)
}

fn unpct(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => {
                out.push(u8::from_str_radix(std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?, 16).ok()?);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// The query of a pasted redirect URL (or of the callback's request target), as pairs; None when malformed.
fn query(url: &str) -> Option<Vec<(String, String)>> {
    let q = url.split_once('?').map_or("", |x| x.1).split('#').next().unwrap_or("");
    q.split('&').filter(|kv| !kv.is_empty()).map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        Some((unpct(k)?, unpct(v)?))
    }).collect()
}

fn param<'a>(q: &'a [(String, String)], k: &str) -> Option<&'a str> {
    q.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
}

fn has_scope(scope: &str) -> bool {
    scope.split(' ').any(|s| s == PLAN_SCOPE)
}

/// Equal without an early exit (the state and the nonce).
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// The authorize URL (§3.4.4 step 3, W-D-03): `agent_name_hint` on the first registration only.
fn authorize_url(issuer: &str, client: Option<&str>, host: &str, redirect: &str, state: &str, nonce: &str, verifier: &str) -> String {
    let mut q: Vec<(&str, String)> = vec![("response_type", "code".into()), ("client_id", client.unwrap_or(DYNAMIC).into())];
    if client.is_none() {
        q.push(("agent_name_hint", "INIT Agent".into()));
    }
    q.extend([("ext_agent_host_id", host.into()), ("redirect_uri", redirect.into()), ("scope", SCOPES.into()), ("resource", RESOURCE.into()),
        ("state", state.into()), ("nonce", nonce.into()), ("code_challenge", challenge(verifier)), ("code_challenge_method", "S256".into())]);
    let mut out = Vec::new();
    for (i, (k, v)) in q.iter().enumerate() {
        out.push(if i == 0 { b'?' } else { b'&' });
        enc(k.as_bytes(), &mut out);
        out.push(b'=');
        enc(v.as_bytes(), &mut out);
    }
    format!("{issuer}{AUTHORIZE}{}", String::from_utf8_lossy(&out))
}

/// §3.4.4 step 6: the ID token's RS256 signature against `jwks` (by `kid`, else its one RSA key), then `iss`,
/// `aud` (a string or a list), `exp` and `nonce`. Nothing of it is returned: the claims (the owner's email among
/// them) are dropped here.
pub fn verify_id_token(tok: &[u8], jwks: &Value, iss: &str, aud: &str, nonce: &str, now_s: i64) -> Result<(), String> {
    let t = std::str::from_utf8(tok).map_err(|_| "the ID token is not text")?;
    let mut parts = t.split('.');
    let (Some(h), Some(c), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Err("the ID token is not a JWS".into()) };
    let json = |p: &str| B64.decode(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let (Some(head), Some(mut claims), Some(sig)) = (json(h), json(c), B64.decode(s).ok()) else { return Err("the ID token does not decode".into()) };
    if head["alg"] != "RS256" {
        return Err("the ID token is not RS256".into());
    }
    let keys: Vec<&Value> = jwks["keys"].as_array().into_iter().flatten().filter(|k| k["kty"] == "RSA" && k["use"].as_str().is_none_or(|u| u == "sig")).collect();
    let key = match head["kid"].as_str() {
        Some(kid) => keys.iter().find(|k| k["kid"] == kid).copied(),
        None if keys.len() == 1 => Some(keys[0]),
        None => None,
    }.ok_or("no JWKS key matches the ID token")?;
    let comp = |f: &str| key[f].as_str().and_then(|x| B64.decode(x).ok()).ok_or("a JWKS key without n or e");
    let pk = ring::signature::RsaPublicKeyComponents { n: comp("n")?, e: comp("e")? };
    pk.verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, format!("{h}.{c}").as_bytes(), &sig).map_err(|_| "the ID token's signature does not verify")?;
    let aud_ok = claims["aud"] == aud || claims["aud"].as_array().is_some_and(|a| a.iter().any(|x| x == aud));
    let r = if claims["iss"] != iss {
        Err("the ID token's issuer is not the issuer")
    } else if !aud_ok {
        Err("the ID token is for another client")
    } else if !claims["exp"].as_i64().is_some_and(|e| e > now_s) {
        Err("the ID token has expired")
    } else if !claims["nonce"].as_str().is_some_and(|n| same(n.as_bytes(), nonce.as_bytes())) {
        Err("the ID token's nonce is not this sign-in's")
    } else {
        Ok(())
    };
    crate::keys::zero_strings(&mut claims);
    r.map_err(Into::into)
}

/// The kept record `keys/oauth/<provider>.app.json` (0600; not a secret, kept after logout, W-D-05): the issued
/// client id, the host id, and the owner's background consent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct App {
    pub client_id: Option<String>,
    pub host_id: String,
    pub background: bool,
}

/// A session: the store item `oauth/<provider>` (`{v:1, access, access_exp, refresh, refresh_exp, earliest_refresh,
/// scope}`, times in ms).
struct Sess {
    access: Arc<Secret>,
    access_exp: i64,
    refresh: Secret,
    refresh_exp: i64,
    earliest: i64,
    scope: String,
}

impl Sess {
    fn encode(&self) -> Secret {
        let mut v = json!({"access": String::from_utf8_lossy(self.access.bytes()), "access_exp": self.access_exp, "earliest_refresh": self.earliest,
            "refresh": String::from_utf8_lossy(self.refresh.bytes()), "refresh_exp": self.refresh_exp, "scope": self.scope, "v": 1});
        let s = Secret::new(icj(&v).unwrap_or_default().into_bytes());
        crate::keys::zero_strings(&mut v);
        s
    }
    fn decode(b: &[u8]) -> Option<Sess> {
        let mut v: Value = serde_json::from_slice(b).ok()?;
        let s = (|| Some(Sess { access: Arc::new(Secret::new(v["access"].as_str()?.as_bytes().to_vec())), access_exp: v["access_exp"].as_i64()?,
            refresh: Secret::new(v["refresh"].as_str()?.as_bytes().to_vec()), refresh_exp: v["refresh_exp"].as_i64()?,
            earliest: v["earliest_refresh"].as_i64().unwrap_or(0), scope: v["scope"].as_str()?.into() }))();
        crate::keys::zero_strings(&mut v);
        s
    }
}

/// The stored form a token item must have (keys::check, kind `oauth_pkce`).
pub fn item_ok(b: &[u8]) -> bool {
    b.len() <= 16_384 && Sess::decode(b).is_some_and(|s| !s.access.bytes().is_empty() && !s.refresh.bytes().is_empty())
}

/// A token answer (W-D-05): access, refresh (rotating), ID token, lifetime, granted scope, `earliest_refresh_at`.
struct Answer {
    access: Secret,
    refresh: Option<Secret>,
    id_token: Option<Secret>,
    expires_in: i64,
    scope: Option<String>,
    earliest: Option<i64>,
}

fn answer(body: &[u8]) -> Option<Answer> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let take = |v: &mut Value, k: &str| match v.get_mut(k).map(Value::take) {
        Some(Value::String(s)) if !s.is_empty() => Some(Secret::new(s.into_bytes())),
        _ => None,
    };
    let a = take(&mut v, "access_token").map(|access| Answer { access, refresh: take(&mut v, "refresh_token"), id_token: take(&mut v, "id_token"),
        expires_in: v["expires_in"].as_i64().filter(|s| *s > 0).unwrap_or(3600), scope: v["scope"].as_str().map(Into::into),
        // seconds since the epoch (the page does not say; a value above 1e11 is taken as ms)
        earliest: v["earliest_refresh_at"].as_i64().map(|t| if t > 100_000_000_000 { t } else { t * 1000 }) });
    crate::keys::zero_strings(&mut v);
    a
}

/// The OAuth error code of a token-endpoint answer (`{"error": "…"}`), letters and `_` only.
fn oauth_error(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let e = v["error"].as_str().or(v["error"]["code"].as_str()).unwrap_or("");
    e.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect()
}

/// A sign-in under way: its state, nonce and verifier, the redirect it registered, and when it lapses.
struct Pending {
    state: String,
    nonce: String,
    verifier: Secret,
    redirect: String,
    until: Instant,
    seq: u64,
}

/// The plan counters (§3.4.4 plan mode) per owner day and over the last 7 days, kept in
/// `state/plan-<provider>.json` so a restart does not reset the day's cap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counters {
    /// (owner day start ms, requests, tokens), newest last, at most 7.
    pub days: Vec<(i64, u64, u64)>,
}

impl Counters {
    fn today(&mut self, day: i64) -> &mut (i64, u64, u64) {
        if self.days.last().is_none_or(|d| d.0 != day) {
            self.days.push((day, 0, 0));
        }
        let n = self.days.len();
        if n > 7 {
            self.days.drain(..n - 7);
        }
        self.days.last_mut().expect("pushed")
    }
    #[cfg(test)]
    pub fn json(&self, day: i64) -> Value {
        let week = self.days.iter().filter(|d| d.0 > day - 7 * 86_400_000);
        let (wr, wt) = week.fold((0, 0), |a, d| (a.0 + d.1, a.1 + d.2));
        let t = self.days.last().filter(|d| d.0 == day).copied().unwrap_or((day, 0, 0));
        json!({"requests_today": t.1, "requests_7d": wr, "tokens_today": t.2, "tokens_7d": wt})
    }
}

/// What a plan request is (the plan policy's inputs).
pub struct Ask<'a> {
    /// `x-egress-scope` as the kernel set it: `live`, `member` or `gate`.
    pub scope: Option<&'a str>,
    /// The Root's sentinel has an owner turn open (only an owner line the Root relayed opens one).
    pub owner_turn: bool,
    pub day: i64,
    pub cap: u64,
}

/// The Sign in with ChatGPT state of one Root.
pub struct Oauth {
    rh: PathBuf,
    test_mode: bool,
    issuer: String,
    agent: ureq::Agent,
    root: OnceLock<Weak<Root>>,
    pending: Mutex<Option<Pending>>,
    seq: Mutex<u64>,
    /// None: not loaded yet; Some(None): signed out.
    sess: Mutex<Option<Option<Sess>>>,
    /// Set while one refresh runs (single-flight); waiters sleep on `done`.
    refreshing: Mutex<bool>,
    done: Condvar,
    /// The upstream said the account is not eligible (403): plan requests stop until the next sign-in.
    blocked: Mutex<Option<String>>,
    counters: Mutex<Option<Counters>>,
    /// Tests only: a callback window shorter than 300 s.
    pub window: Duration,
}

impl Oauth {
    /// `INIT_TEST_OAUTH_ISSUER` (test-fixtures builds, test mode, `http://127.0.0.1:<port>` only) stands in for the
    /// issuer; a test-mode Root without it refuses to sign in at all, so a test never contacts OpenAI.
    pub fn new(rh: &Path, test_mode: bool) -> Oauth {
        #[cfg(feature = "test-fixtures")]
        let issuer = std::env::var("INIT_TEST_OAUTH_ISSUER").ok().filter(|i| test_mode && loopback_http(i)).unwrap_or_else(|| ISSUER.into());
        #[cfg(not(feature = "test-fixtures"))]
        let issuer = ISSUER.to_string();
        Oauth::with_issuer(rh, test_mode, &issuer)
    }

    pub fn with_issuer(rh: &Path, test_mode: bool, issuer: &str) -> Oauth {
        let agent = ureq::Agent::config_builder().proxy(None).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false)
            .user_agent(format!("init-root/{}", crate::install::VERSION)).timeout_global(Some(Duration::from_secs(20))).build().into();
        Oauth { rh: rh.into(), test_mode, issuer: issuer.trim_end_matches('/').into(), agent, root: OnceLock::new(), pending: Mutex::new(None),
            seq: Mutex::new(0), sess: Mutex::new(None), refreshing: Mutex::new(false), done: Condvar::new(), blocked: Mutex::new(None),
            counters: Mutex::new(None), window: Duration::from_secs(LOGIN_S) }
    }

    /// The daemon binds its Root, for records, alerts, notices and the charter's `keys.store`.
    pub fn bind(&self, root: &Arc<Root>) {
        let _ = self.root.set(Arc::downgrade(root));
    }

    fn root(&self) -> Option<Arc<Root>> {
        self.root.get().and_then(Weak::upgrade)
    }

    /// The issuer may be used: a Root-internal destination in production, loopback in test mode (never OpenAI).
    fn issuer_ok(&self) -> Result<(), No> {
        let ok = if self.test_mode { loopback_http(&self.issuer) } else { self.issuer == ISSUER && super::internal("auth.openai.com") };
        if ok { Ok(()) } else { Err(no("login.unsupported", "this test-mode Root has no stand-in issuer, so it signs in nowhere")) }
    }

    fn store(&self) -> Store {
        let pref = self.root().and_then(|r| lock(&r.st).charter.as_ref().map(|l| l.ch.keys.store.clone())).unwrap_or_else(|| "file".into());
        Store::open(&self.rh, &pref, self.test_mode)
    }

    fn dir(&self) -> io::Result<PathBuf> {
        let d = self.rh.join("keys/oauth");
        if !d.exists() {
            std::fs::DirBuilder::new().mode(0o700).create(&d)?;
        }
        let m = std::fs::symlink_metadata(&d)?;
        if !m.is_dir() || m.uid() != crate::sys::euid() || m.mode() & 0o077 != 0 {
            return Err(util::bad("ROOT_HOME/keys/oauth must be a 0700 directory owned by you"));
        }
        Ok(d)
    }

    fn app_path(&self) -> PathBuf {
        self.rh.join(format!("keys/oauth/{PROVIDER}.app.json"))
    }

    pub fn app(&self) -> App {
        let v: Value = std::fs::read(self.app_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        App { client_id: v["client_id"].as_str().filter(|c| c.starts_with("oaiapp_")).map(Into::into), host_id: v["host_id"].as_str().unwrap_or("").into(),
            background: v["background"] == true }
    }

    fn save_app(&self, a: &App) -> io::Result<()> {
        self.dir()?;
        let v = json!({"background": a.background, "client_id": a.client_id, "host_id": a.host_id, "v": 1});
        write_atomic(&self.app_path(), icj(&v)?.as_bytes(), 0o600)
    }

    /// The kept record, with a host id made and saved before the first sign-in.
    fn app_or_new(&self) -> io::Result<App> {
        let mut a = self.app();
        if !a.host_id.starts_with("urn:uuid:") {
            a.host_id = host_id(util::random::<16>()?);
            self.save_app(&a)?;
        }
        Ok(a)
    }

    fn item() -> ItemId {
        ItemId { kind: "oauth", provider: PROVIDER.into() }
    }

    /// The backend that holds the token item; None when there is none.
    fn held_in(&self) -> Option<String> {
        self.store().list().ok()?.into_iter().find(|(i, _)| *i == Self::item()).map(|x| x.1.backend)
    }

    /// The session, loaded from the store at first use.
    fn with_sess<T>(&self, f: impl FnOnce(&mut Option<Sess>) -> T) -> T {
        let mut g = lock(&self.sess);
        if g.is_none() {
            *g = Some(self.store().load(&Self::item()).ok().and_then(|(s, _)| Sess::decode(s.bytes())));
        }
        f(g.as_mut().expect("loaded"))
    }

    /// Forget the in-memory session (keys.reload: the store is read again at next use).
    pub fn reload(&self) {
        *lock(&self.sess) = None;
    }

    #[cfg(test)]
    pub fn signed_in(&self) -> bool {
        self.with_sess(|s| s.is_some())
    }

    /// The line guard: does `text` hold a token of this session?
    pub fn holds(&self, text: &[u8]) -> bool {
        lock(&self.sess).as_ref().and_then(Option::as_ref)
            .is_some_and(|s| crate::keys::guard::holds(text, s.access.bytes()) || crate::keys::guard::holds(text, s.refresh.bytes()))
    }

    fn record(&self, action: &str, backend: &str) {
        if let Some(r) = self.root() {
            r.append("credential", json!({"action": action, "backend": backend, "kind": "oauth_pkce", "provider": PROVIDER}));
        }
    }

    fn alert(&self, code: &str, msg: &str) {
        match self.root() {
            Some(r) => r.alert_from("egress", code, msg),
            None => util::log(&self.rh, "warn", &format!("{code}: {msg}")),
        }
    }

    fn reload_egress(&self) {
        if let Some(e) = self.root().and_then(|r| r.egress.get().cloned()) {
            e.reload_keys();
        }
    }

    fn post(&self, path: &str, f: &Secret) -> (u16, Vec<u8>) {
        let url = format!("{}{path}", self.issuer);
        let req = ureq::http::Request::builder().method("POST").uri(url.as_str()).header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json").body(f.bytes().to_vec());
        let res = req.map_err(|e| e.to_string()).and_then(|r| self.agent.run(r).map_err(|e| e.to_string()));
        let status = res.as_ref().map_or(0, |r| r.status().as_u16());
        let _ = util::append_line(&self.rh.join("egress/auth.jsonl"), &json!({"at": rfc3339(now_ms()), "endpoint": path, "provider": PROVIDER, "status": status, "v": 1}));
        let mut body = Vec::new();
        if let Ok(r) = res {
            let _ = r.into_body().into_reader().take(65_536).read_to_end(&mut body);
        }
        (status, body)
    }

    fn jwks(&self) -> Result<Value, String> {
        let r = self.agent.get(format!("{}{JWKS}", self.issuer)).call().map_err(|e| format!("the JWKS request failed ({e})"))?;
        let status = r.status().as_u16();
        let _ = util::append_line(&self.rh.join("egress/auth.jsonl"), &json!({"at": rfc3339(now_ms()), "endpoint": JWKS, "provider": PROVIDER, "status": status, "v": 1}));
        let mut b = Vec::new();
        r.into_body().into_reader().take(262_144).read_to_end(&mut b).map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("the JWKS answered HTTP {status}"));
        }
        serde_json::from_slice(&b).map_err(|_| "the JWKS is not JSON".into())
    }

    // ---------------------------------------------------------------------------------------------- sign-in

    /// §3.4.4 steps 1–3: the host id, the loopback listener (started before any browser opens; `manual`: none), the
    /// state, nonce and verifier, and the authorize URL. One sign-in at a time.
    pub fn start(&self, port: Option<u16>, manual: bool) -> Result<(String, Option<(TcpListener, u64)>), No> {
        self.issuer_ok()?;
        let mut p = lock(&self.pending);
        if p.as_ref().is_some_and(|x| x.until > Instant::now()) {
            return Err(no("login.busy", "a sign-in is under way; finish it in the browser, or wait 5 minutes"));
        }
        let app = self.app_or_new().map_err(|e| no("keys.store", e.to_string()))?;
        let listener = if manual {
            None
        } else {
            let l = match TcpListener::bind(("127.0.0.1", port.unwrap_or(PORT))) {
                Ok(l) => l,
                // the default port is taken: any free loopback port is allowed (W-D-04); a chosen one is not replaced
                Err(_) if port.is_none() => TcpListener::bind(("127.0.0.1", 0)).map_err(|e| no("login.port", e.to_string()))?,
                Err(e) => return Err(no("login.port", format!("127.0.0.1:{}: {e}", port.unwrap_or(PORT)))),
            };
            Some(l)
        };
        let port = listener.as_ref().and_then(|l| l.local_addr().ok()).map_or(port.unwrap_or(PORT), |a| a.port());
        let r = |n| util::random::<32>().map(|b| b64(&b[..n])).map_err(|e| no("root.internal", e.to_string()));
        let (state, nonce, verifier) = (r(16)?, r(16)?, r(32)?);
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK}");
        let url = authorize_url(&self.issuer, app.client_id.as_deref(), &app.host_id, &redirect, &state, &nonce, &verifier);
        let seq = {
            let mut s = lock(&self.seq);
            *s += 1;
            *s
        };
        *p = Some(Pending { state, nonce, verifier: Secret::new(verifier.into_bytes()), redirect, until: Instant::now() + self.window, seq });
        Ok((url, listener.map(|l| (l, seq))))
    }

    /// Step 4: exactly one `GET /auth/callback` with this sign-in's `state` within the window, answered with a fixed
    /// page; the listener closes with it. Other paths get 404, and a callback with another state 400 (PV-20 S3: with
    /// full access the zone can reach this port too); neither counts. The result is [`Oauth::complete`]'s on the
    /// callback's query.
    pub fn serve(&self, l: TcpListener, seq: u64) -> Result<bool, No> {
        /// REV-D-ROOT RD-N3, REV-E-ROOT RE-N4: the connections whose request line has not come yet, read without blocking,
        /// each for at most 5 s (never past the window), at most `OPEN` at once (more wait in the backlog). So neither a
        /// client that trickles bytes with no newline nor a queue of them delays the browser's callback, which is read as soon
        /// as it is sent; a line its deadline cut is dropped, not parsed.
        const OPEN: usize = 16;
        let until = Instant::now() + self.window;
        let _ = l.set_nonblocking(true);
        let mut open: Vec<(std::net::TcpStream, Vec<u8>, Instant)> = Vec::new();
        loop {
            if lock(&self.pending).as_ref().is_none_or(|p| p.seq != seq) {
                return Err(no("login.superseded", "the sign-in was completed or replaced another way; the listener is closed"));
            }
            if Instant::now() >= until {
                self.cancel(seq);
                return Err(no("login.timeout", format!("no sign-in arrived within {} s; the listener is closed", self.window.as_secs())));
            }
            // REV-F-ROOT RF-N2: at most the free places per pass (the rest wait in the backlog), so no connection is dropped
            // unread and every pass reaches the reads and the window check
            while open.len() < OPEN {
                let Ok((c, _)) = l.accept() else { break };
                if c.set_nonblocking(true).is_ok() {
                    open.push((c, Vec::new(), until.min(Instant::now() + Duration::from_secs(5))));
                }
            }
            let mut got = None;
            let mut i = 0;
            while i < open.len() && got.is_none() {
                let (c, b, end) = &mut open[i];
                let mut chunk = [0u8; 1024];
                // RF-N2: what has come so far, up to 8 KiB (as the old reader took), not only the line: a request's headers left
                // unread would turn the close after the page into a reset
                let whole = loop {
                    match c.read(&mut chunk) {
                        Ok(n) if n > 0 => b.extend_from_slice(&chunk[..n]),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break b.contains(&b'\n'),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        _ => break true, // closed (what it sent is the line) or failed
                    }
                    if b.len() >= 8192 {
                        break true;
                    }
                };
                if whole {
                    got = Some(open.remove(i));
                } else if Instant::now() >= *end {
                    open.remove(i);
                } else {
                    i += 1;
                }
            }
            let Some((mut c, b, _)) = got else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let _ = c.set_nonblocking(false);
            let _ = c.set_write_timeout(Some(Duration::from_secs(2)));
            let line = String::from_utf8_lossy(b.split(|&x| x == b'\n').next().unwrap_or_default());
            let target = line.strip_prefix("GET ").and_then(|r| r.split(' ').next()).unwrap_or("");
            if target.split('?').next() != Some(CALLBACK) {
                let _ = c.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                continue;
            }
            if !self.state_ok(target) {
                let _ = c.write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                continue;
            }
            drop(l); // one callback: a second one finds no listener
            let r = self.complete(target);
            let page: &[u8] = if r.is_ok() { b"Signed in. You can close this tab." } else { b"The sign-in did not complete. You can close this tab; INIT says why." };
            let _ = write!(c, "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", page.len());
            let _ = c.write_all(page);
            return r;
        }
    }

    /// PV-20 S3: whether `url`'s `state` is the pending sign-in's (compared in constant time); it takes nothing.
    fn state_ok(&self, url: &str) -> bool {
        let p = lock(&self.pending);
        p.as_ref().is_some_and(|p| query(url).is_some_and(|q| param(&q, "state").is_some_and(|s| same(s.as_bytes(), p.state.as_bytes()))))
    }

    fn cancel(&self, seq: u64) {
        let mut p = lock(&self.pending);
        if p.as_ref().is_some_and(|x| x.seq == seq) {
            *p = None;
        }
    }

    /// Steps 4–7 on the callback's (or the pasted redirect URL's) query: the state, the issued client id, the
    /// granted scope, the code exchange, the ID token check, then the store. Returns the background consent.
    pub fn complete(&self, url: &str) -> Result<bool, No> {
        // PV-20 S3: a redirect with another state changes nothing; the sign-in stays pending for the right one
        if lock(&self.pending).is_some() && !self.state_ok(url) {
            return Err(no("login.state", "the redirect's state is not this sign-in's: nothing was exchanged"));
        }
        let p = lock(&self.pending).take().filter(|p| p.until > Instant::now()).ok_or(no("login.state", "no sign-in is under way (or it lapsed): start it again"))?;
        let q = query(url).ok_or(no("login.state", "the redirect URL does not parse"))?;
        if !param(&q, "state").is_some_and(|s| same(s.as_bytes(), p.state.as_bytes())) {
            return Err(no("login.state", "the redirect's state is not this sign-in's: nothing was exchanged"));
        }
        if let Some(e) = param(&q, "error") {
            let e: String = e.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect();
            return Err(no("login.denied", format!("the sign-in was not granted ({e})")));
        }
        let mut app = self.app_or_new().map_err(|e| no("keys.store", e.to_string()))?;
        let client = match (app.client_id.clone(), param(&q, "client_id")) {
            (Some(kept), Some(c)) if c != kept => return Err(no("login.client", "the redirect names another client id than INIT's: nothing was exchanged")),
            (Some(kept), _) => kept,
            (None, Some(c)) if c.starts_with("oaiapp_") && c.len() <= 128 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') => c.to_string(),
            (None, _) => return Err(no("login.client", "the redirect carries no issued client id (oaiapp_…)")),
        };
        if param(&q, "scope").is_some_and(|s| !has_scope(s)) {
            return Err(no("login.scope", "plan use was not granted (chatgpt.tokens.use.direct); nothing was kept"));
        }
        let code = param(&q, "code").filter(|c| !c.is_empty()).ok_or(no("login.state", "the redirect carries no code"))?;
        let f = form(&[("grant_type", b"authorization_code"), ("code", code.as_bytes()), ("code_verifier", p.verifier.bytes()),
            ("redirect_uri", p.redirect.as_bytes()), ("client_id", client.as_bytes()), ("resource", RESOURCE.as_bytes())]);
        let (status, mut body) = self.post(TOKEN, &f);
        drop(f);
        let a = if status == 200 { answer(&body) } else { None };
        let err = oauth_error(&body);
        crate::sys::zero(&mut body);
        let a = a.ok_or_else(|| no("login.exchange", format!("the token endpoint refused the code (HTTP {status}{})", if err.is_empty() { String::new() } else { format!(", {err}") })))?;
        crate::lineage::env_fault("root.oauth.after_exchange").map_err(|e| no("root.internal", e.to_string()))?;
        if !a.scope.as_deref().is_some_and(has_scope) {
            return Err(no("login.scope", "the granted scope lacks chatgpt.tokens.use.direct; nothing was kept"));
        }
        let refresh = a.refresh.ok_or(no("login.exchange", "the token answer has no refresh token"))?;
        let id = a.id_token.ok_or(no("login.id_token", "the token answer has no ID token"))?;
        let now = now_ms();
        self.jwks().and_then(|j| verify_id_token(id.bytes(), &j, &self.issuer, &client, &p.nonce, now / 1000)).map_err(|m| no("login.id_token", m))?;
        drop(id); // zeroed: no claim is kept
        let s = Sess { access: Arc::new(a.access), access_exp: now + a.expires_in * 1000, refresh, refresh_exp: now + 30 * 86_400_000,
            earliest: a.earliest.unwrap_or(0), scope: a.scope.unwrap_or_default() };
        let backend = self.store().put(&Self::item(), "oauth_pkce", &s.encode()).map_err(|e| no("keys.store", e.to_string()))?;
        app.client_id = Some(client);
        self.save_app(&app).map_err(|e| no("keys.store", e.to_string()))?;
        *lock(&self.sess) = Some(Some(s));
        *lock(&self.blocked) = None;
        self.record("login", backend);
        self.reload_egress();
        Ok(app.background)
    }

    // ---------------------------------------------------------------------------------------------- tokens

    /// The access token for a plan request: the current one, or (only when it has expired) a refresh now.
    pub fn access(&self, now: i64) -> Result<Arc<Secret>, Fail> {
        if let Some(why) = lock(&self.blocked).clone() {
            return Err(fail("plan_not_eligible", format!("{PROVIDER}: {why}")));
        }
        if let Some(a) = self.with_sess(|s| s.as_ref().filter(|s| s.access_exp > now).map(|s| s.access.clone())) {
            return Ok(a);
        }
        self.refresh(now, true, false)
    }

    /// The egress's minute thread: a refresh when under 300 s are left (and not before `earliest_refresh_at`).
    pub fn refresh_due(&self, now: i64) {
        if self.with_sess(|s| s.as_ref().is_some_and(|s| s.access_exp - now < MARGIN_MS && now >= s.earliest)) {
            let _ = self.refresh(now, false, false);
        }
    }

    /// Single-flight (§3.4.4): one refresh at a time; another caller waits up to 30 s for it and takes its result.
    /// `force` (the upstream refused the access token) refreshes even when the token has not expired, unless another
    /// refresh finished while this caller waited.
    fn refresh(&self, now: i64, needed: bool, force: bool) -> Result<Arc<Secret>, Fail> {
        let usable = |s: &Option<Sess>| s.as_ref().filter(|s| s.access_exp > now && (needed || s.access_exp - now >= MARGIN_MS)).map(|s| s.access.clone());
        let mut busy = lock(&self.refreshing);
        let waited = *busy;
        if waited {
            busy = self.done.wait_timeout_while(busy, WAIT, |b| *b).map_or_else(|e| e.into_inner().0, |r| r.0);
            if *busy {
                return Err(fail("auth_failed", format!("{PROVIDER}: a token refresh did not finish within 30 s")));
            }
        }
        if (!force || waited) && let Some(a) = self.with_sess(|s| usable(s)) {
            return Ok(a); // another caller refreshed while this one waited
        }
        *busy = true;
        drop(busy);
        let r = self.refresh_now();
        *lock(&self.refreshing) = false;
        self.done.notify_all();
        r
    }

    /// One refresh: the new pair goes to the store before memory, so no two holders ever keep different "current"
    /// refresh tokens. A terminal answer deletes the tokens (`login_required`); anything else keeps them.
    fn refresh_now(&self) -> Result<Arc<Secret>, Fail> {
        let Some((f, scope)) = self.with_sess(|s| s.as_ref().map(|s| (s.refresh.bytes().to_vec(), s.scope.clone()))) else {
            return Err(fail("login_required", format!("{PROVIDER}: not signed in: run {}", self.login_cmd())));
        };
        let mut rt = f;
        let client = self.app().client_id.unwrap_or_default();
        let form = form(&[("grant_type", b"refresh_token"), ("client_id", client.as_bytes()), ("refresh_token", &rt), ("resource", RESOURCE.as_bytes())]);
        crate::sys::zero(&mut rt);
        let (status, mut body) = self.post(TOKEN, &form);
        drop(form);
        let a = if status == 200 { answer(&body) } else { None };
        let err = oauth_error(&body);
        crate::sys::zero(&mut body);
        let Some(a) = a else {
            if TERMINAL.contains(&err.as_str()) {
                self.end_session("refresh_failed", &format!("the provider ended the session ({err})"));
                return Err(fail("login_required", format!("{PROVIDER}: the session ended ({err}): sign in again with {}", self.login_cmd())));
            }
            return Err(fail("auth_failed", format!("{PROVIDER}: the token refresh failed (HTTP {status}{})", if err.is_empty() { String::new() } else { format!(", {err}") })));
        };
        let now = now_ms();
        let refresh = match a.refresh {
            Some(r) => r,
            None => Secret::new(self.with_sess(|s| s.as_ref().map(|s| s.refresh.bytes().to_vec())).unwrap_or_default()),
        };
        let s = Sess { access: Arc::new(a.access), access_exp: now + a.expires_in * 1000, refresh, refresh_exp: now + 30 * 86_400_000,
            earliest: a.earliest.unwrap_or(0), scope: a.scope.unwrap_or(scope) };
        // written before it is used: a failed write keeps the old (now rotated-out) pair in memory, and the next
        // refresh then ends the session with `refresh_token_reused` rather than two "current" tokens existing
        if let Err(e) = self.store().put(&Self::item(), "oauth_pkce", &s.encode()) {
            self.alert("key_unavailable", &format!("[egress] {PROVIDER}: the refreshed tokens could not be stored ({e}); the old ones stay in use"));
            return Err(fail("key_unavailable", format!("{PROVIDER}: the refreshed tokens could not be stored ({e})")));
        }
        let access = s.access.clone();
        *lock(&self.sess) = Some(Some(s));
        Ok(access)
    }

    fn login_cmd(&self) -> String {
        util::root_cmd(&self.rh, &format!("login {PROVIDER}"))
    }

    /// The session is over (a terminal refresh error, or the upstream's 401 after a failed refresh): tokens deleted,
    /// the client and host ids kept, a record and alert `login_required`.
    fn end_session(&self, action: &str, why: &str) {
        let backend = self.held_in().unwrap_or_else(|| "file".into());
        let _ = self.store().delete(&Self::item());
        *lock(&self.sess) = Some(None);
        self.record(action, &backend);
        self.alert("login_required", &format!("[egress] {PROVIDER}: {why}; the plan is off until you sign in again: {}", self.login_cmd()));
        self.reload_egress();
    }

    /// The egress's error contract (W-D-08) for a plan response's error code; the request itself is never retried.
    pub fn upstream_error(&self, status: u16, code: &str) {
        match (status, code) {
            (403, "subscription_sharing_user_not_eligible") => {
                *lock(&self.blocked) = Some("this ChatGPT account is not eligible for plan use in other apps".into());
                self.alert("plan_not_eligible", &format!("[egress] {PROVIDER}: this ChatGPT account is not eligible for plan use in other apps; the provider is off until you sign in with another account"));
            }
            (401, _) => {
                // `invalid_user`: a refresh now; the owner signs in again only if it ends the session (W-D-08)
                let _ = self.refresh(now_ms(), true, true);
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------------------------------------- logout, consent

    /// Sign-out (§3.4.4, W-D-05): revoke the refresh token (retried twice with a backoff on a network error or a
    /// 5xx), then delete the tokens whatever the answer, keep the client and host ids. True when revoked.
    pub fn logout(&self) -> Result<bool, No> {
        let rt = self.with_sess(|s| s.as_ref().map(|s| s.refresh.bytes().to_vec()));
        let in_store = self.held_in();
        if rt.is_none() && in_store.is_none() {
            return Err(no("keys.unknown_provider", format!("{PROVIDER}: not signed in")));
        }
        let mut revoked = false;
        if let Some(mut rt) = rt.filter(|_| self.issuer_ok().is_ok()) {
            let client = self.app().client_id.unwrap_or_default();
            let f = form(&[("token", &rt), ("token_type_hint", b"refresh_token"), ("client_id", client.as_bytes())]);
            crate::sys::zero(&mut rt);
            for i in 0..3 {
                let (status, _) = self.post(REVOKE, &f);
                if status == 200 {
                    revoked = true;
                    break;
                }
                if (400..500).contains(&status) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(if cfg!(test) { 20 } else { 500 << i }));
            }
        }
        let _ = self.store().delete(&Self::item());
        *lock(&self.sess) = Some(None);
        *lock(&self.blocked) = None;
        let backend = in_store.as_deref().unwrap_or("file");
        self.record("logout", backend);
        // a logout also takes back background consent (AUTH.md §5.2); the next sign-in asks again
        let mut app = self.app();
        if app.background {
            app.background = false;
            if self.save_app(&app).is_ok() {
                self.record("consent_off", backend);
            }
        }
        if !revoked {
            self.alert("plan_revoke", &format!("[egress] {PROVIDER}: the sign-out was not confirmed by OpenAI; the local tokens are deleted. \
                To be sure, disconnect INIT Agent in ChatGPT: Settings, Connected apps"));
        }
        self.reload_egress();
        Ok(revoked)
    }

    /// Background consent (AUTH.md §5.2): on only with the typed phrase; every change is recorded.
    pub fn consent(&self, background: bool) -> Result<bool, No> {
        let mut a = self.app_or_new().map_err(|e| no("keys.store", e.to_string()))?;
        if a.background != background {
            a.background = background;
            self.save_app(&a).map_err(|e| no("keys.store", e.to_string()))?;
            let backend = self.held_in().unwrap_or_else(|| "file".into());
            self.record(if background { "consent_on" } else { "consent_off" }, &backend);
        }
        Ok(background)
    }

    // ---------------------------------------------------------------------------------------------- plan policy

    fn counters_path(&self) -> PathBuf {
        self.rh.join(format!("state/plan-{PROVIDER}.json"))
    }

    fn with_counters<T>(&self, f: impl FnOnce(&mut Counters) -> T) -> T {
        let mut g = lock(&self.counters);
        let c = g.get_or_insert_with(|| {
            let v: Value = std::fs::read(self.counters_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
            let days = v["days"].as_array().into_iter().flatten().filter_map(|d| Some((d[0].as_i64()?, d[1].as_u64()?, d[2].as_u64()?))).collect();
            Counters { days }
        });
        let r = f(c);
        let _ = write_atomic(&self.counters_path(), json!({"days": c.days.iter().map(|d| json!([d.0, d.1, d.2])).collect::<Vec<_>>(), "v": 1}).to_string().as_bytes(), 0o600);
        r
    }

    /// The plan policy (AUTH.md §5.2, §3.4.4), before any token is attached: without background consent only the
    /// live lane during an owner turn; with it, `live`, `member` and `gate`; never past `requests_per_day`.
    /// A refusal is `plan.consent` (403) or `plan.exhausted` (429); neither is a hit or retried.
    pub fn admit(&self, a: &Ask) -> Result<(), No> {
        let bg = self.app().background;
        let scope = a.scope.unwrap_or("");
        if !(if bg { SCOPES_BG.contains(&scope) } else { scope == "live" && a.owner_turn }) {
            return Err(no("plan.consent", format!("the ChatGPT plan is kept for your own turns; this background step needs a pay-per-token model \
                or your consent ({})", util::root_cmd(&self.rh, &format!("login {PROVIDER} --background on")))));
        }
        self.with_counters(|c| {
            let t = c.today(a.day);
            if t.1 >= a.cap {
                return Err(no("plan.exhausted", format!("the ChatGPT plan's limit of {} requests per day (charter requests_per_day) is reached", a.cap)));
            }
            t.1 += 1;
            Ok(())
        })
    }

    /// A plan request's tokens (its usage), for the counters.
    pub fn usage(&self, day: i64, tokens: u64) {
        self.with_counters(|c| c.today(day).2 += tokens);
    }

    #[cfg(test)]
    pub fn counters(&self, day: i64) -> Value {
        self.with_counters(|c| c.json(day))
    }
}

fn loopback_http(u: &str) -> bool {
    u.strip_prefix("http://127.0.0.1:").is_some_and(|p| p.trim_end_matches('/').parse::<u16>().is_ok())
}

// -------------------------------------------------------------------------------------------------- owner.sock

type Err3 = crate::zone::Err3;

fn e3((code, m): No) -> Err3 {
    (code, m, Value::Null)
}

fn oauth(root: &Root, a: &Value) -> Result<Arc<crate::egress::Egress>, Err3> {
    let p = a["provider"].as_str().unwrap_or("");
    if p != PROVIDER {
        return Err(("login.unsupported", format!("{p:?} has no sign-in: only {PROVIDER} signs in (the others take a key: /key)"), Value::Null));
    }
    root.egress.get().cloned().ok_or(("root.mode", "the egress is not running".into(), Value::Null))
}

/// The Root's result notice (`notice{code:"login", data:{provider, ok, background?, error?}}`; KT's TUI reads it).
fn notify(root: &Root, r: &Result<bool, No>) {
    let (level, text, data) = match r {
        Ok(bg) => ("info", format!("[root] signed in to {PROVIDER}: the ChatGPT plan is ready ({})", if *bg { "background use allowed" } else { "your own turns only" }),
            json!({"background": bg, "ok": true, "provider": PROVIDER})),
        Err((c, m)) => ("warn", format!("[root] {PROVIDER}: the sign-in did not complete: {m}"), json!({"error": c, "ok": false, "provider": PROVIDER})),
    };
    root.notice_data(level, "login", &text, data);
}

/// `login.start{provider, manual?, port?, no_browser?}` → `{url, expires_in_s}`. The daemon listens for the
/// callback itself and opens the browser with `/usr/bin/open` (never in test mode, never with `manual` or
/// `no_browser`); completion arrives as `notice{code:"login"}`.
pub fn login_start(root: &Arc<Root>, a: &Value) -> Result<Value, Err3> {
    let e = oauth(root, a)?;
    let port = match &a["port"] {
        Value::Null => None,
        v => Some(v.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p >= 1024).ok_or(("root.args", "port is 1024–65535".into(), Value::Null))?),
    };
    let manual = a["manual"] == true;
    let o = e.oauth();
    let (url, l) = o.start(port, manual).map_err(e3)?;
    if let Some((l, seq)) = l {
        let (e2, r2) = (e.clone(), root.clone());
        std::thread::spawn(move || {
            let r = e2.oauth().serve(l, seq);
            if !matches!(&r, Err(("login.superseded", _))) {
                notify(&r2, &r);
            }
        });
        let open = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "/usr/bin/xdg-open" };
        if !o.test_mode && a["no_browser"] != true && Path::new(open).exists() {
            let _ = std::process::Command::new(open).arg(&url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()).spawn().and_then(|mut c| c.wait());
        }
    }
    Ok(json!({"expires_in_s": o.window.as_secs(), "manual": manual, "url": url}))
}

/// `login.complete{provider, redirect_url}` (`--manual`, or the TUI's paste) → `{ok, background}`.
pub fn login_complete(root: &Arc<Root>, a: &Value) -> Result<Value, Err3> {
    let e = oauth(root, a)?;
    let url = a["redirect_url"].as_str().filter(|u| u.len() <= 8192).ok_or(("root.args", "redirect_url is the address the browser ended on".into(), Value::Null))?;
    let r = e.oauth().complete(url);
    notify(root, &r);
    r.map(|bg| json!({"background": bg, "ok": true, "provider": PROVIDER})).map_err(e3)
}

/// `logout{provider}` → `{revoked}`.
pub fn logout(root: &Arc<Root>, a: &Value) -> Result<Value, Err3> {
    let e = oauth(root, a)?;
    e.oauth().logout().map(|r| json!({"provider": PROVIDER, "revoked": r})).map_err(e3)
}

/// The consent sentence (AUTH.md §5.2), asked once per change to `on`.
pub const QUESTION: &str = "May INIT also use your ChatGPT plan for background work (self-changes, gates and evolution runs, anything that \
    is not answering your own message)? Type `allow background` to allow, anything else to keep the plan for your own turns only.";
/// What the owner types to allow it. Never an ordinary chat reply (`yes`, `ok`): the question can show while the agent
/// has just asked something in its answer text, and a reply meant for the agent must not count (REV-D-EDGE D7).
pub const PHRASE: &str = "allow background";

/// `login.consent{provider, background, confirm?}`: `background: true` without `confirm` asks (`root.confirm` with
/// `data.phrase` and `data.question`); only the exact phrase turns it on. `false` turns it off at once.
pub fn consent(root: &Arc<Root>, a: &Value) -> Result<Value, Err3> {
    let e = oauth(root, a)?;
    let on = a["background"].as_bool().ok_or(("root.args", "background is true or false".into(), Value::Null))?;
    if on && a["confirm"].as_str() != Some(PHRASE) {
        return Err(("root.confirm", QUESTION.into(), json!({"phrase": PHRASE, "question": QUESTION})));
    }
    e.oauth().consent(on).map(|b| json!({"background": b, "provider": PROVIDER})).map_err(e3)
}

#[cfg(test)]
#[path = "oauth_tests.rs"]
mod tests;
