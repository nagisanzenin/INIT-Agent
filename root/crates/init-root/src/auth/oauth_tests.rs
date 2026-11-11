//! OA-01…OA-07 and the plan policy, against lane DIA's mock authorization server (`init-mockllm --oauth`, PV-18) on
//! loopback. The mock's authorize endpoint stands in for the browser: it answers `302` to the redirect URI, and the
//! test follows that one redirect to the Root's own listener by hand. No real endpoint, no browser.

use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};

/// RFC 7636 Appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

/// OA-01: the RFC 7636 Appendix B verifier gives its challenge, byte for byte.
#[test]
fn oa01_pkce_rfc7636_appendix_b() {
    assert_eq!(challenge(VERIFIER), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
}

/// W-D-02: `urn:uuid:` and a version-4, variant-10 UUID from the random bytes, nothing else.
#[test]
fn host_id_is_a_uuid_v4_urn() {
    let h = host_id([0xff; 16]);
    assert_eq!(h, "urn:uuid:ffffffff-ffff-4fff-bfff-ffffffffffff");
    assert_eq!(host_id([0; 16]), "urn:uuid:00000000-0000-4000-8000-000000000000");
}

/// REV-D-EDGE D7: the background-consent phrase is never an ordinary chat reply. The Root's question can show while
/// the agent has just asked something in its answer text ("Shall I go on?"), and the owner's reply to the agent must
/// not turn background use on. The question names the phrase as it must be typed.
#[test]
fn consent_phrase_is_not_a_chat_reply() {
    for reply in ["yes", "Yes", "y", "ok", "okay", "sure", "go on", "yes please", "allow", "no"] {
        assert_ne!(PHRASE, reply);
        assert_ne!(PHRASE.to_lowercase(), reply.to_lowercase());
    }
    assert_eq!(PHRASE, "allow background");
    assert!(QUESTION.contains(&format!("Type `{PHRASE}` to allow")), "{QUESTION}");
    assert!(!QUESTION.contains("Type yes"), "{QUESTION}");
}

/// The mock: `INIT_MOCKLLM_BIN` when it takes `--oauth` (lane DIA's PV-18 build).
fn mock_bin() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("INIT_MOCKLLM_BIN")?);
    let help = Command::new(&p).arg("--help").output().ok()?;
    (String::from_utf8_lossy(&help.stdout).contains("--oauth") || String::from_utf8_lossy(&help.stderr).contains("--oauth")).then_some(p)
}

struct Mock {
    child: Child,
    base: String,
    agent: ureq::Agent,
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill(); // our own child, by its handle
        let _ = self.child.wait();
    }
}

impl Mock {
    fn control(&self, v: Value) {
        let r = self.agent.post(format!("{}/_oauth/control", self.base)).header("content-type", "application/json").send(v.to_string()).unwrap();
        assert_eq!(r.status().as_u16(), 200);
    }
    fn state(&self) -> Value {
        let mut r = self.agent.get(format!("{}/_oauth/state", self.base)).call().unwrap();
        serde_json::from_str(&r.body_mut().read_to_string().unwrap()).unwrap()
    }
    /// The browser's part: GET the authorize URL, take the mock's `302 Location` (the redirect to the Root).
    fn authorize(&self, url: &str) -> String {
        let r = self.agent.get(url).call().unwrap();
        assert_eq!(r.status().as_u16(), 302, "the mock refused the authorize request");
        r.headers().get("location").unwrap().to_str().unwrap().to_string()
    }
}

fn mock(d: &Path, extra: &[&str]) -> Option<Mock> {
    let Some(bin) = mock_bin() else {
        eprintln!("SKIP: init-mockllm with --oauth is not built (set INIT_MOCKLLM_BIN to lane DIA's PV-18 build)");
        return None;
    };
    let pf = d.join("mock.port");
    let child = Command::new(bin).args(["--mode", "upstream", "--listen", "127.0.0.1:0", "--port-file"]).arg(&pf).arg("--oauth").args(extra)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    let port = loop {
        if let Some(p) = fs::read_to_string(&pf).ok().and_then(|s| s.trim().parse::<u16>().ok()) {
            break p;
        }
        assert!(Instant::now() < until, "the mock did not start");
        std::thread::sleep(Duration::from_millis(20));
    };
    let agent = ureq::Agent::config_builder().http_status_as_error(false).max_redirects(0).build().into();
    Some(Mock { child, base: format!("http://127.0.0.1:{port}"), agent })
}

fn dir(tag: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../target/test-homes/oauth-{tag}-{}", std::process::id()));
    if d.exists() {
        fs::remove_dir_all(&d).unwrap(); // exact path, an earlier run of this test
    }
    for s in ["rh/keys", "rh/egress", "rh/state"] {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(d.join(s)).unwrap();
    }
    d
}

fn oauth(d: &Path, m: &Mock) -> Oauth {
    Oauth::with_issuer(&d.join("rh"), true, &m.base)
}

/// Every file under `d` (the mock's port file aside), as text.
fn all_text(d: &Path) -> String {
    let mut out = String::new();
    let mut stack = vec![d.to_path_buf()];
    while let Some(p) = stack.pop() {
        for e in fs::read_dir(&p).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(b) = fs::read(&path) {
                out.push_str(&format!("\n== {}\n{}", path.display(), String::from_utf8_lossy(&b)));
            }
        }
    }
    out
}

/// A full sign-in through the listener; the callback's query and the result.
fn sign_in(o: &Oauth, m: &Mock) -> Result<bool, No> {
    let (url, l) = o.start(Some(0), false).unwrap();
    let (l, seq) = l.unwrap();
    let loc = m.authorize(&url);
    let port = l.local_addr().unwrap().port();
    assert!(loc.starts_with(&format!("http://127.0.0.1:{port}/auth/callback?")), "{loc}");
    let t = std::thread::spawn(move || {
        let a: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        a.get(&loc).call().map(|mut r| r.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default()
    });
    let r = o.serve(l, seq);
    let page = t.join().unwrap();
    assert!(page.contains("You can close this tab"), "{page}");
    r
}

/// OA-02: dynamic registration (agent_name_hint, a urn:uuid host id), the issued client id saved, the plan scope
/// granted, tokens stored 0600, the ID token checked and dropped (no `eyJ` anywhere on disk), auth.jsonl without
/// tokens; a second sign-in reuses the issued id without registering again and keeps the host id.
#[test]
fn oa02_full_sign_in_against_the_mock() {
    let d = dir("oa02");
    let Some(m) = mock(&d, &[]) else { return };
    let o = oauth(&d, &m);
    assert_eq!(sign_in(&o, &m), Ok(false), "signed in, background off by default");
    let app = o.app();
    assert!(app.client_id.as_deref().is_some_and(|c| c.starts_with("oaiapp_mock")), "{app:?}");
    assert!(app.host_id.starts_with("urn:uuid:") && app.host_id.len() == 45, "{app:?}");
    let st = m.state();
    assert_eq!((st["clients"][0]["agent_name_hint"].as_str(), st["clients"][0]["ext_agent_host_id"].as_str()), (Some("INIT Agent"), Some(app.host_id.as_str())));
    let item = d.join("rh/keys/oauth/openai-chatgpt.json");
    assert_eq!(fs::metadata(&item).unwrap().permissions().mode() & 0o777, 0o600);
    let s: Value = serde_json::from_slice(&fs::read(&item).unwrap()).unwrap();
    assert!(s["access"].as_str().unwrap().starts_with("mock-at-") && s["refresh"].as_str().unwrap().starts_with("mock-rt-"));
    assert!(s["scope"].as_str().unwrap().contains("chatgpt.tokens.use.direct"));
    assert_eq!(s.as_object().unwrap().keys().cloned().collect::<Vec<_>>(), ["access", "access_exp", "earliest_refresh", "refresh", "refresh_exp", "scope", "v"]);
    let text = all_text(&d.join("rh"));
    assert!(!text.contains("eyJhbGciOiJSUzI1NiIs") && !text.contains("owner@example.test") && !text.contains("mock-code-"), "no ID token, email or code on disk");
    let log = fs::read_to_string(d.join("rh/egress/auth.jsonl")).unwrap();
    assert!(log.contains("/api/accounts/oauth/token") && log.contains("jwks") && !log.contains("mock-"), "{log}");
    assert!(o.signed_in() && o.access(now_ms()).unwrap().bytes().starts_with(b"mock-at-"));
    // a second sign-in: the issued client id, no new registration, the same host id
    assert_eq!(sign_in(&o, &m), Ok(false));
    let st = m.state();
    assert_eq!(st["clients"].as_array().unwrap().len(), 1, "no second registration");
    assert_eq!(o.app().host_id, app.host_id);
    let (url, _) = o.start(None, true).unwrap();
    assert!(!url.contains("agent_name_hint") && url.contains(&format!("client_id={}", app.client_id.unwrap())), "{url}");
    fs::remove_dir_all(&d).unwrap();
}

/// OA-03: a wrong `state` is refused and nothing is exchanged; with no callback in the window, the listener closes
/// (`login.timeout`). Also a denial and a wrong issued client id. PV-20 S3: with full access the zone can reach the
/// listener, so a wrong-state callback gets 400 and changes nothing: the browser's callback, with the right state,
/// still completes the sign-in in the window, and only then does the listener close.
#[test]
fn oa03_state_second_callback_and_timeout() {
    let d = dir("oa03");
    let Some(m) = mock(&d, &[]) else { return };
    let mut o = oauth(&d, &m);
    // a wrong state, then the right one, through the listener
    let (url, l) = o.start(Some(0), false).unwrap();
    let (l, seq) = l.unwrap();
    let good = m.authorize(&url);
    let bad = good.replace("state=", "state=x");
    let port = l.local_addr().unwrap().port();
    let t = std::thread::spawn(move || {
        let a: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let first = a.get(&bad).call().map(|r| r.status().as_u16()).ok();
        let second = a.get(&good).call().map(|r| r.status().as_u16()).ok();
        let third = a.get(&good).call().is_ok(); // the listener is closed: refused
        (first, second, third)
    });
    assert_eq!(o.serve(l, seq).map_err(|e| e.0), Ok(false), "the right state completes the sign-in");
    assert_eq!(t.join().unwrap(), (Some(400), Some(200), false), "400 for the wrong state; the right one served; then no listener");
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err(), "the listener is closed");
    assert_eq!(m.state()["token_requests"], 1, "only the right state's code was exchanged");
    assert!(d.join("rh/keys/oauth/openai-chatgpt.json").exists(), "the tokens are stored");
    // a pasted redirect (manual): another state keeps the sign-in pending, a missing sign-in is refused
    let (url, _) = o.start(None, true).unwrap();
    let loc = m.authorize(&url);
    assert_eq!(o.complete(&loc.replace("state=", "state=x")).map_err(|e| e.0), Err("login.state"));
    assert_eq!(o.complete(&loc).map_err(|e| e.0), Ok(false), "still pending for the right state");
    assert_eq!(o.complete("http://127.0.0.1:1455/auth/callback?code=x&state=y").map_err(|e| e.0), Err("login.state"));
    let (url, _) = o.start(None, true).unwrap();
    m.control(json!({"authorize": "access_denied"}));
    assert_eq!(o.complete(&m.authorize(&url)).map_err(|e| e.0), Err("login.denied"));
    m.control(json!({"authorize": "ok"}));
    // the redirect names another client id than the issued one
    let (url, _) = o.start(None, true).unwrap();
    assert_eq!(o.complete(&m.authorize(&url)).map_err(|e| e.0), Ok(false));
    let (url, _) = o.start(None, true).unwrap();
    let loc = m.authorize(&url);
    let kept = o.app().client_id.unwrap();
    assert_eq!(o.complete(&loc.replace(&kept, "oaiapp_other")).map_err(|e| e.0), Err("login.client"));
    // one sign-in at a time; then no callback within the window
    o.window = Duration::from_millis(300);
    let (_, l) = o.start(Some(0), false).unwrap();
    assert_eq!(o.start(Some(0), false).map_err(|e| e.0).err(), Some("login.busy"));
    let (l, seq) = l.unwrap();
    let port = l.local_addr().unwrap().port();
    assert_eq!(o.serve(l, seq).map_err(|e| e.0), Err("login.timeout"));
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err(), "the listener is closed after the timeout");
    fs::remove_dir_all(&d).unwrap();
}

/// REV-D-ROOT RD-N3 (OA-03): a loopback client that connects first and sends a byte every second with no newline (the
/// zone can, in full mode) held the one listener thread for as long as it kept sending (5 s per read), so the browser's
/// callback went unread. Now the request line has one 5 s deadline: the right callback, sent meanwhile, is answered 200
/// and completes the sign-in within the window, long before the stalled client gives up (20 s).
#[test]
fn oa03_a_stalled_connection_does_not_hold_the_listener() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let d = dir("oa03s");
    let Some(m) = mock(&d, &[]) else { return };
    let mut o = oauth(&d, &m);
    o.window = Duration::from_secs(60);
    let (url, l) = o.start(Some(0), false).unwrap();
    let (l, seq) = l.unwrap();
    let good = m.authorize(&url);
    let port = l.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let staller = std::thread::spawn(move || {
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _ = c.write_all(b"GET /auth/callback?");
        for _ in 0..20 {
            std::thread::sleep(Duration::from_secs(1));
            if s2.load(SeqCst) || c.write_all(b"x").is_err() {
                break;
            }
        }
    });
    std::thread::sleep(Duration::from_millis(300)); // the stalled client is first in the listener's queue
    let at = Instant::now();
    let browser = std::thread::spawn(move || {
        let a: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(12))).build().into();
        a.get(&good).call().map(|r| r.status().as_u16()).ok()
    });
    assert_eq!(o.serve(l, seq).map_err(|e| e.0), Ok(false), "the right callback completes the sign-in");
    let (status, took) = (browser.join().unwrap(), at.elapsed());
    stop.store(true, SeqCst);
    staller.join().unwrap();
    assert_eq!(status, Some(200), "the browser's callback was answered, after {took:?}");
    assert!(took < Duration::from_secs(10), "by the stalled line's deadline, not when the stalled client gave up: {took:?}");
    fs::remove_dir_all(&d).unwrap();
}

/// REV-E-ROOT RE-N4: a queue of stalled loopback clients ahead of the browser (each trickling a request line, or sending
/// nothing) does not delay its callback: the listener reads every open connection without blocking, so the right callback
/// is read and answered at once, not after 5 s per client ahead of it (here 6: 30 s, past the browser's 12 s).
#[test]
fn oa03_a_queue_of_stalled_connections_does_not_delay_the_callback() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let d = dir("oa03q");
    let Some(m) = mock(&d, &[]) else { return };
    let mut o = oauth(&d, &m);
    o.window = Duration::from_secs(60);
    let (url, l) = o.start(Some(0), false).unwrap();
    let (l, seq) = l.unwrap();
    let good = m.authorize(&url);
    let port = l.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stallers: Vec<_> = (0..6).map(|i| {
        let s2 = stop.clone();
        std::thread::spawn(move || {
            let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            if i % 2 == 0 {
                let _ = c.write_all(b"GET /auth/callback?");
            }
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(500));
                if s2.load(SeqCst) || (i % 2 == 0 && c.write_all(b"x").is_err()) {
                    break;
                }
            }
        })
    }).collect();
    std::thread::sleep(Duration::from_millis(300)); // the stalled clients are first in the listener's queue
    let at = Instant::now();
    let browser = std::thread::spawn(move || {
        let a: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(12))).build().into();
        a.get(&good).call().map(|r| r.status().as_u16()).ok()
    });
    assert_eq!(o.serve(l, seq).map_err(|e| e.0), Ok(false), "the right callback completes the sign-in");
    let (status, took) = (browser.join().unwrap(), at.elapsed());
    stop.store(true, SeqCst);
    stallers.into_iter().for_each(|t| t.join().unwrap());
    assert_eq!(status, Some(200), "the browser's callback was answered, after {took:?}");
    assert!(took < Duration::from_secs(3), "at once, not after the stalled clients' deadlines: {took:?}");
    fs::remove_dir_all(&d).unwrap();
}

/// OA-04: an ID token with a bad signature, another `aud`, another `nonce`, another issuer or past `exp`, and a
/// grant without the plan scope: each refused, nothing stored. The PKCE verifier is checked by the mock: a changed
/// verifier is refused at the exchange.
#[test]
fn oa04_id_token_checks_and_scope() {
    let d = dir("oa04");
    let Some(m) = mock(&d, &[]) else { return };
    let o = oauth(&d, &m);
    let item = d.join("rh/keys/oauth/openai-chatgpt.json");
    for (fault, code) in [("bad_signature", "login.id_token"), ("wrong_aud", "login.id_token"), ("wrong_nonce", "login.id_token"),
        ("wrong_iss", "login.id_token"), ("expired", "login.id_token")] {
        m.control(json!({"id_token": fault}));
        let (url, _) = o.start(None, true).unwrap();
        assert_eq!(o.complete(&m.authorize(&url)).map_err(|e| e.0), Err(code), "{fault}");
        assert!(!item.exists(), "{fault}: nothing stored");
    }
    m.control(json!({"id_token": "ok", "grant_scope": "openid profile email offline_access"}));
    let (url, _) = o.start(None, true).unwrap();
    assert_eq!(o.complete(&m.authorize(&url)).map_err(|e| e.0), Err("login.scope"));
    assert!(!item.exists());
    m.control(json!({"grant_scope": null}));
    // the verifier: the pending sign-in's is replaced, so the mock's S256 check fails
    let (url, _) = o.start(None, true).unwrap();
    lock(&o.pending).as_mut().unwrap().verifier = Secret::new(VERIFIER.as_bytes().to_vec());
    assert_eq!(o.complete(&m.authorize(&url)).map_err(|e| e.0), Err("login.exchange"));
    assert!(!item.exists());
    // and the good path after all of it
    let (url, _) = o.start(None, true).unwrap();
    assert_eq!(o.complete(&m.authorize(&url)), Ok(false));
    assert!(item.exists());
    fs::remove_dir_all(&d).unwrap();
}

/// The ID token check on its own: a token signed by the mock's published key verifies only with every claim right.
#[test]
fn id_token_claims_and_signature_unit() {
    let jwks = json!({"keys": [{"kty": "RSA", "kid": "k", "n": "AQAB", "e": "AQAB"}]});
    assert!(verify_id_token(b"a.b", &jwks, "i", "a", "n", 0).is_err());
    assert!(verify_id_token(b"eyJhbGciOiJIUzI1NiJ9.e30.c2ln", &jwks, "i", "a", "n", 0).unwrap_err().contains("RS256"));
}

/// OA-05: 20 threads asking for the token across the refresh boundary make exactly one refresh; the new pair is in
/// the store before it is used, and the rotated-out refresh token is dead at the mock. A failed store write keeps
/// the old pair in memory (the new one is never used unstored).
#[test]
fn oa05_single_flight_rotating_refresh() {
    let d = dir("oa05");
    let Some(m) = mock(&d, &["--oauth-access-ttl", "1"]) else { return };
    let o = Arc::new(oauth(&d, &m));
    assert_eq!(sign_in(&o, &m), Ok(false));
    let item = d.join("rh/keys/oauth/openai-chatgpt.json");
    let first: Value = serde_json::from_slice(&fs::read(&item).unwrap()).unwrap();
    std::thread::sleep(Duration::from_millis(1100)); // the access token has expired
    let now = now_ms();
    let hs: Vec<_> = (0..20).map(|_| {
        let o = o.clone();
        std::thread::spawn(move || o.access(now).map(|s| s.bytes().to_vec()))
    }).collect();
    let got: Vec<Vec<u8>> = hs.into_iter().map(|h| h.join().unwrap().unwrap()).collect();
    assert_eq!(m.state()["refreshes"], 1, "exactly one refresh");
    assert!(got.windows(2).all(|w| w[0] == w[1]), "every caller got the one new token");
    let second: Value = serde_json::from_slice(&fs::read(&item).unwrap()).unwrap();
    assert_ne!(first["refresh"], second["refresh"], "rotated");
    assert_eq!(second["access"].as_str().unwrap().as_bytes(), got[0].as_slice(), "the token in use is the stored one");
    // the old refresh token is dead: replaying it is `refresh_token_reused`
    let f = form(&[("grant_type", b"refresh_token"), ("client_id", o.app().client_id.unwrap().as_bytes()),
        ("refresh_token", first["refresh"].as_str().unwrap().as_bytes()), ("resource", RESOURCE.as_bytes())]);
    let (_, b) = o.post(TOKEN, &f);
    assert_eq!(oauth_error(&b), "refresh_token_reused");
    // a failed store write: the refresh is refused and the stored pair stays the one in memory
    std::thread::sleep(Duration::from_millis(1100));
    fs::set_permissions(d.join("rh/keys/oauth"), fs::Permissions::from_mode(0o500)).unwrap();
    let e = o.access(now_ms()).err().map(|f| f.alert);
    fs::set_permissions(d.join("rh/keys/oauth"), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(e, Some("key_unavailable"));
    let s = lock(&o.sess);
    let mem = s.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(mem.refresh.bytes(), second["refresh"].as_str().unwrap().as_bytes(), "the unstored pair is never used");
    drop(s);
    fs::remove_dir_all(&d).unwrap();
}

/// A terminal refresh answer ends the session: tokens deleted (`login_required`), the client and host ids kept.
#[test]
fn refresh_invalid_grant_ends_the_session() {
    let d = dir("rfail");
    let Some(m) = mock(&d, &["--oauth-access-ttl", "1"]) else { return };
    let o = oauth(&d, &m);
    assert_eq!(sign_in(&o, &m), Ok(false));
    let app = o.app();
    std::thread::sleep(Duration::from_millis(1100));
    m.control(json!({"refresh": "invalid_grant"}));
    assert_eq!(o.access(now_ms()).err().map(|f| f.alert), Some("login_required"));
    assert!(!d.join("rh/keys/oauth/openai-chatgpt.json").exists() && !o.signed_in());
    assert_eq!(o.app(), app, "the client id and host id are kept");
    fs::remove_dir_all(&d).unwrap();
}

/// OA-07: logout revokes and deletes; when the revocation fails (HTTP 500, retried), the tokens are deleted anyway
/// and the result says `revoked: false`. The client and host ids are kept for the next sign-in.
#[test]
fn oa07_logout_revoke_ok_and_failed() {
    let d = dir("oa07");
    let Some(m) = mock(&d, &[]) else { return };
    let o = oauth(&d, &m);
    let item = d.join("rh/keys/oauth/openai-chatgpt.json");
    assert_eq!(sign_in(&o, &m), Ok(false));
    let tok = o.access(now_ms()).unwrap().bytes().to_vec();
    assert_eq!(o.logout(), Ok(true));
    assert!(!item.exists() && !o.signed_in());
    assert_eq!(m.state()["revocations"], 1);
    assert_eq!(m.state()["live_access_tokens"], 0, "the family is revoked at the mock");
    assert!(!all_text(&d.join("rh")).contains(&*String::from_utf8_lossy(&tok)));
    assert_eq!(o.logout().map_err(|e| e.0), Err("keys.unknown_provider"), "not signed in");
    let app = o.app();
    assert!(app.client_id.is_some());
    assert_eq!(sign_in(&o, &m), Ok(false));
    assert_eq!(o.consent(true), Ok(true));
    m.control(json!({"revoke_status": 500}));
    assert_eq!(o.logout(), Ok(false));
    assert!(!item.exists() && !o.signed_in());
    assert_eq!(o.app(), app, "the ids kept, and background consent taken back by the logout");
    fs::remove_dir_all(&d).unwrap();
}

/// The plan policy (AUTH.md §5.2): without consent only `live` inside an owner turn; with it `live`, `member` and
/// `gate`; never past `requests_per_day`; consent on and off; the counters survive a new instance (a restart).
#[test]
fn plan_policy_consent_owner_turn_and_cap() {
    let d = dir("policy");
    let o = Oauth::with_issuer(&d.join("rh"), true, "http://127.0.0.1:9");
    let ask = |scope: &'static str, owner_turn: bool| Ask { scope: Some(scope), owner_turn, day: 86_400_000, cap: 4 };
    assert_eq!(o.admit(&ask("live", true)), Ok(()));
    for (scope, turn) in [("live", false), ("member", true), ("gate", true), ("gate", false), ("other", true)] {
        assert_eq!(o.admit(&ask(scope, turn)).map_err(|e| e.0), Err("plan.consent"), "{scope} {turn}");
    }
    assert_eq!(o.admit(&Ask { scope: None, ..ask("live", true) }).map_err(|e| e.0), Err("plan.consent"), "no scope label");
    assert_eq!(o.consent(true), Ok(true));
    assert!(o.app().background);
    for scope in ["member", "gate", "live"] {
        assert_eq!(o.admit(&ask(scope, false)), Ok(()), "{scope} with consent");
    }
    assert_eq!(o.admit(&ask("other", true)).map_err(|e| e.0), Err("plan.consent"), "an unknown label even with consent");
    assert_eq!(o.admit(&ask("live", true)).map_err(|e| e.0), Err("plan.exhausted"), "4 a day");
    let o2 = Oauth::with_issuer(&d.join("rh"), true, "http://127.0.0.1:9");
    assert_eq!(o2.admit(&ask("live", true)).map_err(|e| e.0), Err("plan.exhausted"), "the count survives a restart");
    assert_eq!(o2.admit(&Ask { day: 2 * 86_400_000, ..ask("live", true) }), Ok(()), "a new owner day");
    o2.usage(2 * 86_400_000, 120);
    assert_eq!(o2.counters(2 * 86_400_000), json!({"requests_today": 1, "requests_7d": 5, "tokens_today": 120, "tokens_7d": 120}));
    assert_eq!(o2.consent(false), Ok(false));
    assert_eq!(o2.admit(&Ask { day: 2 * 86_400_000, ..ask("gate", true) }).map_err(|e| e.0), Err("plan.consent"));
    fs::remove_dir_all(&d).unwrap();
}

/// A test-mode Root with no loopback stand-in signs in nowhere (it would otherwise reach auth.openai.com).
#[test]
fn test_mode_never_reaches_openai() {
    let d = dir("nowhere");
    let o = Oauth::with_issuer(&d.join("rh"), true, ISSUER);
    assert_eq!(o.start(None, true).map_err(|e| e.0).err(), Some("login.unsupported"));
    let prod = Oauth::with_issuer(&d.join("rh"), false, "https://auth.openai.com.evil.example");
    assert_eq!(prod.start(None, true).map_err(|e| e.0).err(), Some("login.unsupported"), "production: the compiled issuer only");
    assert!(super::super::internal("auth.openai.com:443"));
    fs::remove_dir_all(&d).unwrap();
}

/// The authorize URL carries every parameter of W-D-03, encoded, and `agent_name_hint` only at first registration.
#[test]
fn authorize_url_parameters() {
    let u = authorize_url("https://auth.openai.com", None, "urn:uuid:x", "http://127.0.0.1:1455/auth/callback", "st", "no", VERIFIER);
    assert!(u.starts_with("https://auth.openai.com/api/accounts/authorize?response_type=code&client_id=dynamic_agent_client&agent_name_hint=INIT%20Agent&ext_agent_host_id=urn%3Auuid%3Ax\
        &redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback&scope=openid%20profile%20email%20offline_access%20resource.invoke%20chatgpt.tokens.use.direct\
        &resource=https%3A%2F%2Fapi.openai.com%2Fv1&state=st&nonce=no&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256"), "{u}");
    let q = query(&u).unwrap();
    assert_eq!(param(&q, "scope"), Some(SCOPES));
    let u = authorize_url("https://auth.openai.com", Some("oaiapp_1"), "urn:uuid:x", "r", "st", "no", VERIFIER);
    assert!(!u.contains("agent_name_hint") && u.contains("client_id=oaiapp_1"));
}

/// No token reaches argv or the environment: the sign-in code spawns one program, the browser opener, with the
/// authorize URL alone (which holds no secret: state, nonce and the challenge are not credentials), and sets no
/// environment variable. (The paths to disk, records, alerts and the ring are checked in tests/siwc.rs.)
#[test]
fn no_token_in_argv_or_env() {
    let src = include_str!("oauth.rs");
    let code: String = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    assert_eq!(code.matches("Command::new(").count(), 1, "one spawn: the browser opener");
    assert!(code.contains("Command::new(open).arg(&url)"), "with the URL only");
    assert!(!code.contains(".env(") && !code.contains("set_var") && !code.contains(".envs("), "no environment");
    assert!(!code.contains("util::log(&self.rh, \"info\""), "no info log of the flow");
}

/// REV-F-ROOT RF-N2: connections that come after the browser's, more than the listener keeps open at once, do not push
/// the browser's out unread: they wait in the backlog, and its callback is answered at once.
#[test]
fn oa03_a_flood_after_the_callback_does_not_drop_it() {
    let d = dir("oa03f");
    let Some(m) = mock(&d, &[]) else { return };
    let mut o = oauth(&d, &m);
    o.window = Duration::from_secs(60);
    let (url, l) = o.start(Some(0), false).unwrap();
    let (l, seq) = l.unwrap();
    let good = m.authorize(&url);
    let port = l.local_addr().unwrap().port();
    let at = Instant::now();
    let browser = std::thread::spawn(move || {
        let a: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(12))).build().into();
        a.get(&good).call().map(|r| r.status().as_u16()).ok()
    });
    std::thread::sleep(Duration::from_millis(300)); // the browser's request waits in the backlog, first
    let flood: Vec<std::net::TcpStream> = (0..40).map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap()).collect();
    assert_eq!(o.serve(l, seq).map_err(|e| e.0), Ok(false), "the right callback completes the sign-in");
    let (status, took) = (browser.join().unwrap(), at.elapsed());
    drop(flood);
    assert_eq!(status, Some(200), "the browser's callback was answered, after {took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    fs::remove_dir_all(&d).unwrap();
}
