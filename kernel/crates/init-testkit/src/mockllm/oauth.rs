//! `--oauth`: a mock OAuth 2.0 / OpenID Connect authorization server and token endpoints (PV-18), for
//! Sign in with ChatGPT (docs/providers-v2.md §3.4.4, tests OA-01…09) and the cloud token flows of §3.4.5
//! (AU-03, AU-04). docs/testing.md §3.4.7 lists the routes and controls.
//!
//! - The authorize endpoint stands in for the browser: it validates the request (RFC 6749 §4.1, RFC 7636,
//!   RFC 8252 loopback redirect) and answers `302` straight to the redirect URI, with the code, the state and
//!   the issued client id.
//! - The token endpoint exchanges a code (PKCE S256 checked) and refreshes with rotation; ID tokens are RS256
//!   JWTs signed with the published RFC 7515 A.2 key (rsa.rs), served in the JWKS.
//! - `check_bearer` lets the model routes refuse a token this mock did not issue, or one expired or revoked.
//! - `/_oauth/control` sets faults (a bad ID token, a narrower scope, a failing refresh or revocation, a later
//!   clock) and `/_oauth/state` reports counters for assertions.
//!
//! Paths and parameter names follow providers-v2 §3.4.4; the ones it marks UNVERIFIED are named below. Ids
//! are counters, the clock is the wall clock plus an offset, so tokens expire for the Root's real clock too.

use super::rsa;
use super::{Body, MockRequest, MockResponse, canon};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const AUTHORIZE_PATH: &str = "/api/accounts/authorize";
pub const TOKEN_PATH: &str = "/api/accounts/oauth/token";
/// UNVERIFIED: the revocation endpoint's path (the Root reads it from discovery).
pub const REVOKE_PATH: &str = "/api/accounts/oauth/revoke";
pub const JWKS_PATH: &str = "/.well-known/jwks.json";
/// UNVERIFIED: the name of the redirect parameter that carries the issued client id.
pub const ISSUED_CLIENT_PARAM: &str = "client_id";
/// The first-use client id of dynamic registration (§3.4.4 step 3).
pub const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
/// The accepted `ext_agent_host_id` forms (D-facts W-D-02: RFC 9278 thumbprint URN, RFC 9562 UUID URN,
/// `did:key`).
pub const HOST_ID_FORMS: [&str; 3] = [
    "urn:ietf:params:oauth:jwk-thumbprint:",
    "urn:uuid:",
    "did:key:",
];
/// The scopes §3.4.4 requests.
pub const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Google's service-account scope (§3.4.5) and Entra's.
pub const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
pub const ENTRA_SCOPE: &str = "https://ai.azure.com/.default";

/// `--oauth-issuer`, `--oauth-access-ttl`, `--oauth-refresh-ttl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthConfig {
    /// None: `http://<Host header>` of each request.
    pub issuer: Option<String>,
    pub access_ttl_s: u64,
    pub refresh_ttl_s: u64,
}

impl Default for OAuthConfig {
    fn default() -> Self {
        OAuthConfig {
            issuer: None,
            access_ttl_s: 3600,
            refresh_ttl_s: 30 * 86_400,
        }
    }
}

#[derive(Clone, Debug)]
struct Code {
    client_id: String,
    redirect_uri: String,
    challenge: String,
    nonce: String,
    scope: String,
    exp: u64,
    used: bool,
}

#[derive(Clone, Debug)]
struct Tok {
    client_id: String,
    exp: u64,
    revoked: bool,
    family: u64,
}

#[derive(Clone, Debug)]
struct Controls {
    id_token: String,
    grant_scope: Option<String>,
    refresh_fail: bool,
    revoke_status: u16,
    authorize_deny: bool,
    client_secret_ok: bool,
}

#[derive(Debug)]
struct State {
    offset: u64,
    access_ttl: u64,
    refresh_ttl: u64,
    next: u64,
    clients: Vec<(String, String, String)>,
    codes: BTreeMap<String, Code>,
    access: BTreeMap<String, Tok>,
    refresh: BTreeMap<String, Tok>,
    codes_issued: u64,
    token_requests: u64,
    refreshes: u64,
    revocations: u64,
    c: Controls,
}

/// The mock authorization server.
#[derive(Debug)]
pub struct OAuthMock {
    cfg: OAuthConfig,
    state: Mutex<State>,
}

/// Percent-decode a query or form component (`+` is a space).
fn decode(s: &str) -> String {
    super::wire::percent_decode(&s.replace('+', " "))
}

/// `application/x-www-form-urlencoded` pairs.
pub fn parse_form(s: &str) -> Vec<(String, String)> {
    s.split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// Percent-encode everything but RFC 3986 unreserved characters.
pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn get<'a>(f: &'a [(String, String)], k: &str) -> Option<&'a str> {
    f.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
}

fn resp(status: u16, v: &Value) -> MockResponse {
    let mut r = MockResponse::json(status, v);
    r.headers.push(("cache-control".into(), "no-store".into()));
    r
}

/// RFC 6749 §5.2 error.
fn oauth_error(status: u16, error: &str, desc: &str) -> MockResponse {
    resp(status, &json!({"error": error, "error_description": desc}))
}

fn bearer_error(code: &str, message: &str) -> MockResponse {
    MockResponse::json(
        401,
        &json!({"error": {"code": code, "message": message, "param": null, "type": "invalid_request_error"}}),
    )
}

/// RFC 7636 §4.1: 43–128 unreserved characters.
fn verifier_ok(v: &str) -> bool {
    (43..=128).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

/// The S256 challenge of a verifier: BASE64URL(SHA-256(ASCII(verifier))).
pub fn s256(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    rsa::b64url(&Sha256::digest(verifier.as_bytes()))
}

/// A loopback redirect URI by IP literal (RFC 8252 §7.3); `localhost` is refused (§3.4.4 step 2).
fn loopback_redirect(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("http://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    let host = host.rsplit_once(':').map_or(host, |(h, p)| {
        if p.bytes().all(|b| b.is_ascii_digit()) && !p.is_empty() {
            h
        } else {
            ""
        }
    });
    host == "127.0.0.1" || host == "[::1]"
}

fn redirect(to: &str, params: &[(&str, &str)]) -> MockResponse {
    let q: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect();
    let sep = if to.contains('?') { '&' } else { '?' };
    MockResponse {
        status: 302,
        headers: vec![("location".into(), format!("{to}{sep}{}", q.join("&")))],
        body: Body::Full(Vec::new()),
    }
}

impl OAuthMock {
    pub fn new(cfg: OAuthConfig) -> OAuthMock {
        let st = State {
            offset: 0,
            access_ttl: cfg.access_ttl_s,
            refresh_ttl: cfg.refresh_ttl_s,
            next: 0,
            clients: Vec::new(),
            codes: BTreeMap::new(),
            access: BTreeMap::new(),
            refresh: BTreeMap::new(),
            codes_issued: 0,
            token_requests: 0,
            refreshes: 0,
            revocations: 0,
            c: Controls {
                id_token: "ok".into(),
                grant_scope: None,
                refresh_fail: false,
                revoke_status: 200,
                authorize_deny: false,
                client_secret_ok: true,
            },
        };
        OAuthMock {
            cfg,
            state: Mutex::new(st),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(st: &State) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            + st.offset
    }

    fn issuer(&self, req: &MockRequest) -> String {
        match &self.cfg.issuer {
            Some(i) => i.trim_end_matches('/').to_string(),
            None => format!("http://{}", req.header("host").unwrap_or("127.0.0.1")),
        }
    }

    /// The response for an OAuth route; None for every other path.
    pub fn handle(&self, req: &MockRequest) -> Option<MockResponse> {
        let (path, query) = req.path.split_once('?').unwrap_or((req.path.as_str(), ""));
        let m = req.method.as_str();
        let body = String::from_utf8_lossy(&req.body).into_owned();
        let entra = path.ends_with("/oauth2/v2.0/token") && path.matches('/').count() == 4;
        let want = match path {
            "/.well-known/openid-configuration"
            | "/.well-known/oauth-authorization-server"
            | JWKS_PATH
            | AUTHORIZE_PATH
            | "/_oauth/state" => "GET",
            TOKEN_PATH | REVOKE_PATH | "/token" | "/_oauth/control" => "POST",
            _ if entra => "POST",
            _ => return None,
        };
        if m != want {
            return Some(MockResponse::json(
                405,
                &json!({"error": "method not allowed"}),
            ));
        }
        Some(match path {
            "/.well-known/openid-configuration" | "/.well-known/oauth-authorization-server" => {
                let iss = self.issuer(req);
                resp(
                    200,
                    &json!({
                        "authorization_endpoint": format!("{iss}{AUTHORIZE_PATH}"),
                        "code_challenge_methods_supported": ["S256"],
                        "grant_types_supported": ["authorization_code", "refresh_token"],
                        "id_token_signing_alg_values_supported": ["RS256"],
                        "issuer": iss,
                        "jwks_uri": format!("{iss}{JWKS_PATH}"),
                        "response_types_supported": ["code"],
                        "revocation_endpoint": format!("{iss}{REVOKE_PATH}"),
                        "scopes_supported": SCOPES.split(' ').collect::<Vec<_>>(),
                        "subject_types_supported": ["public"],
                        "token_endpoint": format!("{iss}{TOKEN_PATH}"),
                        "token_endpoint_auth_methods_supported": ["none"]
                    }),
                )
            }
            JWKS_PATH => resp(200, &json!({"keys": [rsa::test_jwk()]})),
            AUTHORIZE_PATH => self.authorize(&parse_form(query)),
            TOKEN_PATH => self.token(req, &parse_form(&body)),
            REVOKE_PATH => self.revoke(&parse_form(&body)),
            "/token" => self.google(&parse_form(&body)),
            "/_oauth/control" => self.control(&body),
            "/_oauth/state" => self.state_json(),
            _ => self.entra(&parse_form(&body)),
        })
    }

    fn authorize(&self, q: &[(String, String)]) -> MockResponse {
        let redirect_uri = get(q, "redirect_uri").unwrap_or("");
        if !loopback_redirect(redirect_uri) {
            return oauth_error(
                400,
                "invalid_request",
                "redirect_uri must be http://127.0.0.1:<port>/… or http://[::1]:<port>/…",
            );
        }
        let state = get(q, "state").unwrap_or("");
        let fail = |e: &str, d: &str| {
            redirect(
                redirect_uri,
                &[("error", e), ("error_description", d), ("state", state)],
            )
        };
        let mut st = self.lock();
        if get(q, "response_type") != Some("code") {
            return fail("unsupported_response_type", "response_type must be code");
        }
        let scope = get(q, "scope").unwrap_or("");
        if !scope.split(' ').any(|s| s == "openid") {
            return fail("invalid_scope", "scope must include openid");
        }
        for k in ["resource", "state", "nonce"] {
            if get(q, k).is_none_or(str::is_empty) {
                return fail("invalid_request", &format!("{k} is required"));
            }
        }
        let challenge = get(q, "code_challenge").unwrap_or("");
        if !(43..=128).contains(&challenge.len()) || rsa::b64url_decode(challenge).is_none() {
            return fail(
                "invalid_request",
                "code_challenge must be 43-128 base64url characters",
            );
        }
        if get(q, "code_challenge_method") != Some("S256") {
            return fail("invalid_request", "code_challenge_method must be S256");
        }
        if st.c.authorize_deny {
            return fail("access_denied", "the user denied the request");
        }
        let client_id = match get(q, "client_id") {
            Some(DYNAMIC_CLIENT) => {
                let (Some(hint), Some(host)) =
                    (get(q, "agent_name_hint"), get(q, "ext_agent_host_id"))
                else {
                    return fail(
                        "invalid_request",
                        "dynamic registration needs agent_name_hint and ext_agent_host_id",
                    );
                };
                if !HOST_ID_FORMS
                    .iter()
                    .any(|f| host.starts_with(f) && host.len() > f.len())
                {
                    return fail(
                        "invalid_request",
                        "ext_agent_host_id must be a jwk-thumbprint URN, a urn:uuid or a did:key",
                    );
                }
                st.next += 1;
                let id = format!("oaiapp_mock{}", st.next);
                st.clients.push((id.clone(), hint.into(), host.into()));
                id
            }
            Some(id) if st.clients.iter().any(|c| c.0 == id) => id.to_string(),
            _ => return fail("invalid_request", "unknown client_id"),
        };
        st.next += 1;
        let code = format!("mock-code-{}", st.next);
        let now = Self::now(&st);
        st.codes.insert(
            code.clone(),
            Code {
                client_id: client_id.clone(),
                redirect_uri: redirect_uri.into(),
                challenge: challenge.into(),
                nonce: get(q, "nonce").unwrap_or("").into(),
                scope: scope.into(),
                exp: now + 600,
                used: false,
            },
        );
        st.codes_issued += 1;
        redirect(
            redirect_uri,
            &[
                ("code", &code),
                ("state", state),
                (ISSUED_CLIENT_PARAM, &client_id),
                // The callback carries the granted scope too (D-facts W-D-04).
                (
                    "scope",
                    &st.c
                        .grant_scope
                        .clone()
                        .unwrap_or_else(|| scope.to_string()),
                ),
            ],
        )
    }

    /// A new token pair in `family` (a new family when None).
    fn issue(st: &mut State, client_id: &str, family: Option<u64>) -> (String, String, u64) {
        let now = Self::now(st);
        st.next += 1;
        let k = st.next;
        let family = family.unwrap_or(k);
        let (at, rt) = (format!("mock-at-{k}"), format!("mock-rt-{k}"));
        let tok = |exp| Tok {
            client_id: client_id.into(),
            exp,
            revoked: false,
            family,
        };
        st.access.insert(at.clone(), tok(now + st.access_ttl));
        st.refresh.insert(rt.clone(), tok(now + st.refresh_ttl));
        (at, rt, st.access_ttl)
    }

    fn id_token(&self, req: &MockRequest, st: &State, client_id: &str, nonce: &str) -> String {
        let now = Self::now(st);
        let mut claims = json!({"aud": client_id, "auth_time": now, "email": "owner@example.test", "exp": now + 3600,
                                "iat": now, "iss": self.issuer(req), "nonce": nonce, "sub": "mock-user-1"});
        match st.c.id_token.as_str() {
            "wrong_aud" => claims["aud"] = json!("oaiapp_someone_else"),
            "wrong_nonce" => claims["nonce"] = json!("not-the-nonce"),
            "wrong_iss" => claims["iss"] = json!("https://issuer.invalid"),
            "expired" => {
                claims["iat"] = json!(now - 7200);
                claims["exp"] = json!(now - 3600);
            }
            _ => {}
        }
        let t = rsa::jwt_rs256(
            &json!({"alg": "RS256", "kid": rsa::TEST_KID, "typ": "JWT"}),
            &claims,
        );
        if st.c.id_token == "bad_signature" {
            // Replace the signature's first characters: still well-formed, no longer valid.
            let (input, sig) = t.rsplit_once('.').unwrap_or((&t, ""));
            let flipped: String = sig
                .chars()
                .enumerate()
                .map(|(i, ch)| {
                    if i < 4 {
                        if ch == 'A' { 'B' } else { 'A' }
                    } else {
                        ch
                    }
                })
                .collect();
            return format!("{input}.{flipped}");
        }
        t
    }

    fn token(&self, req: &MockRequest, f: &[(String, String)]) -> MockResponse {
        let mut st = self.lock();
        st.token_requests += 1;
        let now = Self::now(&st);
        match get(f, "grant_type") {
            Some("authorization_code") => {
                let code = get(f, "code").unwrap_or("");
                let Some(c) = st.codes.get(code).cloned() else {
                    return oauth_error(400, "invalid_grant", "unknown authorization code");
                };
                if c.used || c.exp <= now {
                    return oauth_error(400, "invalid_grant", "authorization code used or expired");
                }
                if let Some(x) = st.codes.get_mut(code) {
                    x.used = true;
                }
                if get(f, "client_id") != Some(c.client_id.as_str()) {
                    return oauth_error(
                        400,
                        "invalid_grant",
                        "client_id differs from the authorization request",
                    );
                }
                if get(f, "redirect_uri") != Some(c.redirect_uri.as_str()) {
                    return oauth_error(
                        400,
                        "invalid_grant",
                        "redirect_uri differs from the authorization request",
                    );
                }
                if get(f, "resource").is_none_or(str::is_empty) {
                    return oauth_error(400, "invalid_request", "resource is required");
                }
                let verifier = get(f, "code_verifier").unwrap_or("");
                if !verifier_ok(verifier) || s256(verifier) != c.challenge {
                    return oauth_error(
                        400,
                        "invalid_grant",
                        "code_verifier does not match the code_challenge",
                    );
                }
                let (at, rt, ttl) = Self::issue(&mut st, &c.client_id, None);
                let id = self.id_token(req, &st, &c.client_id, &c.nonce);
                let scope = st.c.grant_scope.clone().unwrap_or(c.scope);
                resp(
                    200,
                    &json!({"access_token": at, "expires_in": ttl, "id_token": id, "refresh_token": rt,
                            "scope": scope, "token_type": "Bearer"}),
                )
            }
            Some("refresh_token") => {
                let rt = get(f, "refresh_token").unwrap_or("");
                let Some(t) = st.refresh.get(rt).cloned() else {
                    return oauth_error(400, "invalid_grant", "unknown refresh token");
                };
                // Codes from D-facts W-D-08 (their HTTP status is not documented; 400 here).
                if st.c.refresh_fail {
                    return oauth_error(400, "invalid_grant", "refresh refused (mock control)");
                }
                if t.revoked {
                    return oauth_error(
                        400,
                        "refresh_token_reused",
                        "refresh token already rotated or revoked",
                    );
                }
                if t.exp <= now {
                    return oauth_error(400, "refresh_token_expired", "refresh token expired");
                }
                if get(f, "client_id").is_some_and(|c| c != t.client_id) {
                    return oauth_error(
                        400,
                        "invalid_grant",
                        "refresh token issued to another client",
                    );
                }
                // Rotation: the old refresh token dies with this answer.
                if let Some(x) = st.refresh.get_mut(rt) {
                    x.revoked = true;
                }
                st.refreshes += 1;
                let (at, nrt, ttl) = Self::issue(&mut st, &t.client_id, Some(t.family));
                let scope = st.c.grant_scope.clone().unwrap_or_else(|| SCOPES.into());
                resp(
                    200,
                    &json!({"access_token": at, "expires_in": ttl, "refresh_token": nrt, "scope": scope,
                            "token_type": "Bearer"}),
                )
            }
            _ => oauth_error(
                400,
                "unsupported_grant_type",
                "grant_type must be authorization_code or refresh_token",
            ),
        }
    }

    /// RFC 7009: revoking a refresh token kills its whole family; unknown tokens are fine (200).
    fn revoke(&self, f: &[(String, String)]) -> MockResponse {
        let mut st = self.lock();
        if st.c.revoke_status != 200 {
            let s = st.c.revoke_status;
            return oauth_error(
                s,
                "temporarily_unavailable",
                "revocation failed (mock control)",
            );
        }
        st.revocations += 1;
        let t = get(f, "token").unwrap_or("");
        let family = st
            .refresh
            .get(t)
            .or_else(|| st.access.get(t))
            .map(|x| x.family);
        if let Some(fam) = family {
            let refresh = st.refresh.contains_key(t);
            let st = &mut *st;
            for (k, x) in st.access.iter_mut().chain(st.refresh.iter_mut()) {
                if (refresh && x.family == fam) || k == t {
                    x.revoked = true;
                }
            }
        }
        MockResponse {
            status: 200,
            headers: vec![("cache-control".into(), "no-store".into())],
            body: Body::Full(Vec::new()),
        }
    }

    fn access_only(st: &mut State, prefix: &str, client_id: &str) -> (String, u64) {
        let now = Self::now(st);
        st.next += 1;
        let t = format!("{prefix}{}", st.next);
        let fam = st.next;
        st.access.insert(
            t.clone(),
            Tok {
                client_id: client_id.into(),
                exp: now + 3599,
                revoked: false,
                family: fam,
            },
        );
        (t, 3599)
    }

    /// Google's `POST /token` (§3.4.5): the service-account JWT bearer grant (RS256 against the published
    /// test key) and the ADC refresh grant.
    fn google(&self, f: &[(String, String)]) -> MockResponse {
        let mut st = self.lock();
        st.token_requests += 1;
        let now = Self::now(&st);
        match get(f, "grant_type") {
            Some("urn:ietf:params:oauth:grant-type:jwt-bearer") => {
                let a = get(f, "assertion").unwrap_or("");
                let Some((_, c)) = rsa::jwt_verify_rs256(a, &rsa::test_n(), &rsa::test_e()) else {
                    return oauth_error(400, "invalid_grant", "Invalid JWT Signature.");
                };
                let n = |k: &str| c.get(k).and_then(Value::as_u64);
                let (Some(iat), Some(exp)) = (n("iat"), n("exp")) else {
                    return oauth_error(
                        400,
                        "invalid_grant",
                        "Invalid JWT: iat and exp are required.",
                    );
                };
                let aud_ok = c
                    .get("aud")
                    .and_then(Value::as_str)
                    .is_some_and(|x| x.ends_with("/token"));
                let iss = c.get("iss").and_then(Value::as_str).unwrap_or("");
                if !aud_ok || iss.is_empty() || c.get("scope").and_then(Value::as_str).is_none() {
                    return oauth_error(
                        400,
                        "invalid_grant",
                        "Invalid JWT: iss, scope and aud are required.",
                    );
                }
                if exp <= now || exp < iat || exp - iat > 3600 {
                    return oauth_error(
                        400,
                        "invalid_grant",
                        "Invalid JWT: Token must be a short-lived token (60 minutes) and in a reasonable timeframe.",
                    );
                }
                let (t, ttl) = Self::access_only(&mut st, "mock-gat-", iss);
                resp(
                    200,
                    &json!({"access_token": t, "expires_in": ttl, "token_type": "Bearer"}),
                )
            }
            Some("refresh_token") => {
                let ok = get(f, "refresh_token").is_some_and(|r| r.starts_with("mock-adc-"))
                    && get(f, "client_id").is_some_and(|x| !x.is_empty())
                    && get(f, "client_secret").is_some_and(|x| !x.is_empty());
                if !ok {
                    return oauth_error(400, "invalid_grant", "Bad Request");
                }
                let client = get(f, "client_id").unwrap_or("").to_string();
                let (t, ttl) = Self::access_only(&mut st, "mock-gat-", &client);
                resp(
                    200,
                    &json!({"access_token": t, "expires_in": ttl, "scope": GOOGLE_SCOPE, "token_type": "Bearer"}),
                )
            }
            _ => oauth_error(400, "unsupported_grant_type", "Invalid grant_type."),
        }
    }

    /// Azure Entra's client-credentials token endpoint (§3.4.5).
    fn entra(&self, f: &[(String, String)]) -> MockResponse {
        let mut st = self.lock();
        st.token_requests += 1;
        if get(f, "grant_type") != Some("client_credentials") {
            return oauth_error(
                400,
                "unsupported_grant_type",
                "AADSTS70003: grant_type must be client_credentials.",
            );
        }
        let id = get(f, "client_id").unwrap_or("");
        if id.is_empty()
            || get(f, "client_secret").is_none_or(str::is_empty)
            || !st.c.client_secret_ok
        {
            return oauth_error(
                401,
                "invalid_client",
                "AADSTS7000215: Invalid client secret provided.",
            );
        }
        if get(f, "scope") != Some(ENTRA_SCOPE) {
            return oauth_error(
                400,
                "invalid_scope",
                "AADSTS70011: The provided value for the input parameter 'scope' is not valid.",
            );
        }
        let id = id.to_string();
        let (t, ttl) = Self::access_only(&mut st, "mock-eat-", &id);
        resp(
            200,
            &json!({"access_token": t, "expires_in": ttl, "ext_expires_in": ttl, "token_type": "Bearer"}),
        )
    }

    fn control(&self, body: &str) -> MockResponse {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(body) else {
            return MockResponse::json(
                400,
                &json!({"error": "control body must be a JSON object"}),
            );
        };
        let mut st = self.lock();
        for (k, v) in &o {
            let ok = match (k.as_str(), v) {
                ("id_token", Value::String(s))
                    if [
                        "ok",
                        "bad_signature",
                        "wrong_aud",
                        "wrong_nonce",
                        "wrong_iss",
                        "expired",
                    ]
                    .contains(&s.as_str()) =>
                {
                    st.c.id_token = s.clone();
                    true
                }
                ("grant_scope", Value::String(s)) => {
                    st.c.grant_scope = Some(s.clone());
                    true
                }
                ("grant_scope", Value::Null) => {
                    st.c.grant_scope = None;
                    true
                }
                ("refresh", Value::String(s)) if s == "ok" || s == "invalid_grant" => {
                    st.c.refresh_fail = s == "invalid_grant";
                    true
                }
                ("revoke_status", v) if v.as_u64().is_some_and(|s| (100..600).contains(&s)) => {
                    st.c.revoke_status = v.as_u64().unwrap_or(200) as u16;
                    true
                }
                ("authorize", Value::String(s)) if s == "ok" || s == "access_denied" => {
                    st.c.authorize_deny = s == "access_denied";
                    true
                }
                ("client_secret_ok", Value::Bool(b)) => {
                    st.c.client_secret_ok = *b;
                    true
                }
                ("advance_s", v) if v.as_u64().is_some() => {
                    st.offset += v.as_u64().unwrap_or(0);
                    true
                }
                ("access_ttl_s", v) if v.as_u64().is_some() => {
                    st.access_ttl = v.as_u64().unwrap_or(3600);
                    true
                }
                ("refresh_ttl_s", v) if v.as_u64().is_some() => {
                    st.refresh_ttl = v.as_u64().unwrap_or(0);
                    true
                }
                _ => false,
            };
            if !ok {
                return MockResponse::json(
                    400,
                    &json!({"error": format!("bad control {k}: {}", canon::to_string(v))}),
                );
            }
        }
        let c = &st.c;
        MockResponse::json(
            200,
            &json!({"access_ttl_s": st.access_ttl, "authorize": if c.authorize_deny { "access_denied" } else { "ok" },
                    "client_secret_ok": c.client_secret_ok, "grant_scope": c.grant_scope, "id_token": c.id_token,
                    "offset_s": st.offset, "refresh": if c.refresh_fail { "invalid_grant" } else { "ok" },
                    "refresh_ttl_s": st.refresh_ttl, "revoke_status": c.revoke_status}),
        )
    }

    fn state_json(&self) -> MockResponse {
        let st = self.lock();
        let now = Self::now(&st);
        let live = st
            .access
            .values()
            .filter(|t| !t.revoked && t.exp > now)
            .count();
        let clients: Vec<Value> = st
            .clients
            .iter()
            .map(|(id, hint, host)| json!({"agent_name_hint": hint, "client_id": id, "ext_agent_host_id": host}))
            .collect();
        MockResponse::json(
            200,
            &json!({"clients": clients, "codes_issued": st.codes_issued, "live_access_tokens": live, "now_s": now,
                    "refreshes": st.refreshes, "revocations": st.revocations, "token_requests": st.token_requests}),
        )
    }

    /// A model request's `authorization` header: Ok for a live access token of this mock, or (unless
    /// `require`) for no header or a token this mock did not mint (prefix other than `mock-`); else the 401.
    /// Codes are synthetic (the plan route's real ones are UNVERIFIED).
    pub fn check_bearer(
        &self,
        authorization: Option<&str>,
        require: bool,
    ) -> Result<(), MockResponse> {
        let tok = authorization.and_then(|h| {
            h.strip_prefix("Bearer ")
                .or_else(|| h.strip_prefix("bearer "))
        });
        let Some(t) = tok.filter(|t| t.starts_with("mock-")) else {
            return if require {
                Err(bearer_error(
                    "invalid_token",
                    "a mock-issued access token is required",
                ))
            } else {
                Ok(())
            };
        };
        let st = self.lock();
        let now = Self::now(&st);
        match st.access.get(t) {
            None => Err(bearer_error("invalid_token", "unknown access token")),
            Some(x) if x.revoked => Err(bearer_error("token_revoked", "access token revoked")),
            Some(x) if x.exp <= now => Err(bearer_error("token_expired", "access token expired")),
            Some(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const REDIRECT: &str = "http://127.0.0.1:1455/auth/callback";

    fn mock() -> OAuthMock {
        OAuthMock::new(OAuthConfig {
            issuer: Some("http://127.0.0.1:9".into()),
            ..OAuthConfig::default()
        })
    }

    fn authorize_url(client: &str, challenge: &str, extra: &str) -> String {
        format!(
            "{AUTHORIZE_PATH}?response_type=code&client_id={client}&agent_name_hint=INIT%20Agent&ext_agent_host_id=urn%3Auuid%3A4f6e2b1c-9a3d-4e7f-8b2a-1c5d6e7f8a9b\
             &redirect_uri={}&scope={}&resource={}&state=st4te&nonce=n0nce&code_challenge={challenge}\
             &code_challenge_method=S256{extra}",
            encode(REDIRECT),
            encode(SCOPES),
            encode("https://api.openai.com/v1")
        )
    }

    fn location(r: &MockResponse) -> Vec<(String, String)> {
        assert_eq!(r.status, 302, "{}", r.text());
        let l = r.header("location").unwrap();
        assert!(l.starts_with(REDIRECT), "{l}");
        parse_form(l.split_once('?').unwrap().1)
    }

    fn post(m: &OAuthMock, path: &str, form: &[(&str, &str)]) -> MockResponse {
        let body: Vec<String> = form
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect();
        m.handle(&MockRequest::post(path, &[], body.join("&")))
            .unwrap()
    }

    /// Sign in; (client id, token response).
    fn login(m: &OAuthMock) -> (String, Value) {
        let r = m
            .handle(&MockRequest::get(&authorize_url(
                DYNAMIC_CLIENT,
                &s256(VERIFIER),
                "",
            )))
            .unwrap();
        let q = location(&r);
        let code = get(&q, "code").unwrap().to_string();
        assert_eq!(get(&q, "state"), Some("st4te"));
        let client = get(&q, ISSUED_CLIENT_PARAM).unwrap().to_string();
        let t = post(
            m,
            TOKEN_PATH,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", VERIFIER),
                ("redirect_uri", REDIRECT),
                ("client_id", &client),
                ("resource", "https://api.openai.com/v1"),
            ],
        );
        assert_eq!(t.status, 200, "{}", t.text());
        let t = t.json_body().unwrap();
        assert_eq!(
            get(&q, "scope"),
            t["scope"].as_str(),
            "the callback carries the granted scope"
        );
        (client, t)
    }

    #[test]
    fn oa01_rfc7636_appendix_b() {
        assert_eq!(
            s256(VERIFIER),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn oa02_full_login_and_id_token() {
        let m = mock();
        let (client, t) = login(&m);
        assert!(client.starts_with("oaiapp_mock"));
        assert_eq!(t["scope"], SCOPES);
        assert_eq!(t["token_type"], "Bearer");
        let jwks = m
            .handle(&MockRequest::get(JWKS_PATH))
            .unwrap()
            .json_body()
            .unwrap();
        let key = &jwks["keys"][0];
        let n = rsa::b64url_decode(key["n"].as_str().unwrap()).unwrap();
        let e = rsa::b64url_decode(key["e"].as_str().unwrap()).unwrap();
        let (h, c) = rsa::jwt_verify_rs256(t["id_token"].as_str().unwrap(), &n, &e).unwrap();
        assert_eq!(h["kid"], key["kid"]);
        assert_eq!(
            (c["iss"].as_str(), c["aud"].as_str(), c["nonce"].as_str()),
            (
                Some("http://127.0.0.1:9"),
                Some(client.as_str()),
                Some("n0nce")
            )
        );
        let disc = m
            .handle(&MockRequest::get("/.well-known/openid-configuration"))
            .unwrap()
            .json_body()
            .unwrap();
        assert_eq!(
            disc["token_endpoint"],
            format!("http://127.0.0.1:9{TOKEN_PATH}")
        );
        let st = m
            .handle(&MockRequest::get("/_oauth/state"))
            .unwrap()
            .json_body()
            .unwrap();
        assert_eq!(st["clients"][0]["agent_name_hint"], "INIT Agent");
        assert_eq!(st["live_access_tokens"], 1);
        // The issued client id is reused without dynamic registration.
        let r = m
            .handle(&MockRequest::get(&authorize_url(
                &client,
                &s256(VERIFIER),
                "",
            )))
            .unwrap();
        assert_eq!(
            get(&location(&r), ISSUED_CLIENT_PARAM),
            Some(client.as_str())
        );
        let at = format!("Bearer {}", t["access_token"].as_str().unwrap());
        assert!(m.check_bearer(Some(&at), true).is_ok());
    }

    #[test]
    fn authorize_and_exchange_refusals() {
        let m = mock();
        // A host id in plain hex is not one of the accepted forms (D-facts W-D-02).
        let hex = authorize_url(DYNAMIC_CLIENT, &s256(VERIFIER), "")
            .replace("urn%3Auuid%3A4f6e2b1c-9a3d-4e7f-8b2a-1c5d6e7f8a9b", "00ff");
        let r = m.handle(&MockRequest::get(&hex)).unwrap();
        assert_eq!(get(&location(&r), "error"), Some("invalid_request"));
        // A localhost redirect is answered here, never redirected to.
        let bad = authorize_url(DYNAMIC_CLIENT, &s256(VERIFIER), "")
            .replace(&encode(REDIRECT), &encode("http://localhost:1455/cb"));
        assert_eq!(m.handle(&MockRequest::get(&bad)).unwrap().status, 400);
        let plain =
            authorize_url(DYNAMIC_CLIENT, VERIFIER, "").replace("method=S256", "method=plain");
        assert_eq!(
            get(
                &location(&m.handle(&MockRequest::get(&plain)).unwrap()),
                "error"
            ),
            Some("invalid_request")
        );
        let r = m
            .handle(&MockRequest::get(&authorize_url(
                "oaiapp_nobody",
                &s256(VERIFIER),
                "",
            )))
            .unwrap();
        assert_eq!(get(&location(&r), "error"), Some("invalid_request"));
        // Wrong verifier, then the code is spent anyway; a reused code is refused.
        let q = location(
            &m.handle(&MockRequest::get(&authorize_url(
                DYNAMIC_CLIENT,
                &s256(VERIFIER),
                "",
            )))
            .unwrap(),
        );
        let (code, client) = (
            get(&q, "code").unwrap().to_string(),
            get(&q, "client_id").unwrap().to_string(),
        );
        let exchange = |verifier: &str, redirect: &str| {
            post(
                &m,
                TOKEN_PATH,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("code_verifier", verifier),
                    ("redirect_uri", redirect),
                    ("client_id", &client),
                    ("resource", "r"),
                ],
            )
        };
        let wrong = exchange(&"x".repeat(43), REDIRECT);
        assert_eq!(
            (wrong.status, wrong.json_body().unwrap()["error"].as_str()),
            (400, Some("invalid_grant"))
        );
        assert_eq!(exchange(VERIFIER, REDIRECT).status, 400, "single use");
        let q = location(
            &m.handle(&MockRequest::get(&authorize_url(
                &client,
                &s256(VERIFIER),
                "",
            )))
            .unwrap(),
        );
        let code2 = get(&q, "code").unwrap().to_string();
        let r = post(
            &m,
            TOKEN_PATH,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code2),
                ("code_verifier", VERIFIER),
                ("redirect_uri", "http://127.0.0.1:1456/auth/callback"),
                ("client_id", &client),
                ("resource", "r"),
            ],
        );
        assert_eq!(r.status, 400, "redirect_uri must match");
        m.handle(&MockRequest::post(
            "/_oauth/control",
            &[],
            r#"{"authorize":"access_denied"}"#,
        ))
        .unwrap();
        let r = m
            .handle(&MockRequest::get(&authorize_url(
                &client,
                &s256(VERIFIER),
                "",
            )))
            .unwrap();
        assert_eq!(get(&location(&r), "error"), Some("access_denied"));
    }

    #[test]
    fn oa05_refresh_rotates() {
        let m = mock();
        let (client, t) = login(&m);
        let rt = t["refresh_token"].as_str().unwrap().to_string();
        let r = post(
            &m,
            TOKEN_PATH,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &rt),
                ("client_id", &client),
            ],
        );
        assert_eq!(r.status, 200, "{}", r.text());
        let new = r.json_body().unwrap();
        assert_ne!(new["refresh_token"], t["refresh_token"]);
        let again = post(
            &m,
            TOKEN_PATH,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &rt),
                ("client_id", &client),
            ],
        );
        assert_eq!(
            again.json_body().unwrap()["error"],
            "refresh_token_reused",
            "the rotated token is dead"
        );
        let st = m
            .handle(&MockRequest::get("/_oauth/state"))
            .unwrap()
            .json_body()
            .unwrap();
        assert_eq!(st["refreshes"], 1);
        m.handle(&MockRequest::post(
            "/_oauth/control",
            &[],
            r#"{"refresh":"invalid_grant"}"#,
        ))
        .unwrap();
        let nrt = new["refresh_token"].as_str().unwrap();
        let r = post(
            &m,
            TOKEN_PATH,
            &[("grant_type", "refresh_token"), ("refresh_token", nrt)],
        );
        assert_eq!(r.status, 400);
    }

    #[test]
    fn oa07_revoke_and_bearer_checks() {
        let m = mock();
        let (_, t) = login(&m);
        let at = format!("Bearer {}", t["access_token"].as_str().unwrap());
        assert!(m.check_bearer(None, false).is_ok());
        assert!(m.check_bearer(Some("Bearer test-key"), false).is_ok());
        assert_eq!(m.check_bearer(None, true).unwrap_err().status, 401);
        assert_eq!(
            m.check_bearer(Some("Bearer mock-at-999"), false)
                .unwrap_err()
                .status,
            401
        );
        m.handle(&MockRequest::post(
            "/_oauth/control",
            &[],
            r#"{"revoke_status":503}"#,
        ))
        .unwrap();
        assert_eq!(
            post(
                &m,
                REVOKE_PATH,
                &[("token", t["refresh_token"].as_str().unwrap())]
            )
            .status,
            503
        );
        assert!(
            m.check_bearer(Some(&at), true).is_ok(),
            "a failed revocation revokes nothing"
        );
        m.handle(&MockRequest::post(
            "/_oauth/control",
            &[],
            r#"{"revoke_status":200}"#,
        ))
        .unwrap();
        assert_eq!(
            post(
                &m,
                REVOKE_PATH,
                &[("token", t["refresh_token"].as_str().unwrap())]
            )
            .status,
            200
        );
        let e = m.check_bearer(Some(&at), true).unwrap_err();
        assert_eq!(e.json_body().unwrap()["error"]["code"], "token_revoked");
        assert_eq!(
            post(&m, REVOKE_PATH, &[("token", "nothing")]).status,
            200,
            "RFC 7009 §2.2"
        );
        // Expiry by the clock offset.
        let (_, t2) = login(&m);
        let at2 = format!("Bearer {}", t2["access_token"].as_str().unwrap());
        m.handle(&MockRequest::post(
            "/_oauth/control",
            &[],
            r#"{"advance_s":3601}"#,
        ))
        .unwrap();
        assert_eq!(
            m.check_bearer(Some(&at2), true)
                .unwrap_err()
                .json_body()
                .unwrap()["error"]["code"],
            "token_expired"
        );
    }

    #[test]
    fn oa04_id_token_faults_and_scope() {
        for (fault, check) in [
            ("bad_signature", 0),
            ("wrong_aud", 1),
            ("wrong_nonce", 2),
            ("wrong_iss", 3),
            ("expired", 4),
        ] {
            let m = mock();
            let body = format!(r#"{{"id_token":"{fault}","grant_scope":"openid offline_access"}}"#);
            assert_eq!(
                m.handle(&MockRequest::post("/_oauth/control", &[], body))
                    .unwrap()
                    .status,
                200
            );
            let (client, t) = login(&m);
            assert_eq!(t["scope"], "openid offline_access");
            let v = rsa::jwt_verify_rs256(
                t["id_token"].as_str().unwrap(),
                &rsa::test_n(),
                &rsa::test_e(),
            );
            if check == 0 {
                assert!(v.is_none(), "bad signature fails verification");
                continue;
            }
            // Every other fault verifies but fails exactly the claim check it names.
            let c = v.unwrap().1;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let checks = [
                c["aud"] == client.as_str(),
                c["nonce"] == "n0nce",
                c["iss"] == "http://127.0.0.1:9",
                c["exp"].as_u64().unwrap() > now,
            ];
            for (i, ok) in checks.iter().enumerate() {
                assert_eq!(*ok, i + 1 != check, "{fault}: claim check {i}");
            }
        }
        let m = mock();
        assert_eq!(
            m.handle(&MockRequest::post(
                "/_oauth/control",
                &[],
                r#"{"id_token":"maybe"}"#
            ))
            .unwrap()
            .status,
            400
        );
    }

    #[test]
    fn google_and_entra() {
        let m = mock();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = json!({"aud": "http://127.0.0.1:9/token", "exp": now + 3600, "iat": now, "iss": "sa@p.iam.gserviceaccount.com",
                            "scope": GOOGLE_SCOPE});
        let jwt = rsa::jwt_rs256(&json!({"alg": "RS256", "typ": "JWT"}), &claims);
        let g = |a: &str| {
            post(
                &m,
                "/token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", a),
                ],
            )
        };
        let ok = g(&jwt);
        assert_eq!(ok.status, 200, "{}", ok.text());
        let tok = ok.json_body().unwrap()["access_token"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(m.check_bearer(Some(&format!("Bearer {tok}")), true).is_ok());
        let mut forged = jwt.clone();
        forged.truncate(jwt.len() - 4);
        forged.push_str("AAAA");
        assert_eq!(
            g(&forged).json_body().unwrap()["error_description"],
            "Invalid JWT Signature."
        );
        let adc = post(
            &m,
            "/token",
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", "mock-adc-1"),
                ("client_id", "c"),
                ("client_secret", "s"),
            ],
        );
        assert_eq!(adc.status, 200);
        let path = "/tenant-1/oauth2/v2.0/token";
        let e = |scope: &str| {
            post(
                &m,
                path,
                &[
                    ("grant_type", "client_credentials"),
                    ("client_id", "c"),
                    ("client_secret", "s"),
                    ("scope", scope),
                ],
            )
        };
        assert_eq!(e(ENTRA_SCOPE).json_body().unwrap()["ext_expires_in"], 3599);
        assert_eq!(
            e("https://other/.default").json_body().unwrap()["error"],
            "invalid_scope"
        );
        m.handle(&MockRequest::post(
            "/_oauth/control",
            &[],
            r#"{"client_secret_ok":false}"#,
        ))
        .unwrap();
        assert_eq!(e(ENTRA_SCOPE).status, 401);
        assert!(
            m.handle(&MockRequest::post("/v1/responses", &[], "{}"))
                .is_none()
        );
        assert_eq!(
            m.handle(&MockRequest::post(JWKS_PATH, &[], ""))
                .unwrap()
                .status,
            405
        );
    }
}
