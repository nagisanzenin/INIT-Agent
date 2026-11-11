//! AU-03 (the service-account flow), AU-04, AU-05, AU-06, AU-07 against in-test loopback token endpoints and scratch
//! programs. No real endpoint, no real credential: every value is a `test-` one.

use super::*;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;

/// A token endpoint on loopback: every POST answers `{"access_token":"test-tok-<n>","expires_in":<life>}`; the
/// request lines and bodies are kept.
/// Each request a stand-in endpoint saw: `(request line, body)`.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

fn endpoint(life: i64) -> (String, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut r = BufReader::new(c.try_clone().unwrap());
            let (mut first, mut len) = (String::new(), 0usize);
            let _ = r.read_line(&mut first);
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; len];
            let _ = r.read_exact(&mut body);
            let n = {
                let mut g = s.lock().unwrap();
                g.push((first.trim().to_string(), String::from_utf8_lossy(&body).into_owned()));
                g.len()
            };
            let b = format!("{{\"access_token\":\"test-tok-{n}\",\"expires_in\":{life},\"token_type\":\"Bearer\"}}");
            let _ = (&c).write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}", b.len()).as_bytes());
        }
    });
    (base, seen)
}

fn dir(tag: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../target/test-homes/auth-{tag}-{}", std::process::id()));
    if d.exists() {
        fs::remove_dir_all(&d).unwrap(); // exact path, an earlier run of this test
    }
    for s in ["rh/egress", "ih", "home", "bin"] {
        fs::create_dir_all(d.join(s)).unwrap();
    }
    d
}

fn tokens(d: &Path, test_mode: bool) -> Tokens {
    Tokens::new(&d.join("rh"), &d.join("ih"), &d.join("home"), test_mode)
}

fn req<'a>(provider: &'a str, kind: Kind, command: Option<&'a Command>, now_ms: i64) -> Req<'a> {
    Req { provider, kind, region: Some("us-east-1"), service: Some("bedrock"), command, method: "POST",
        url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/m%3A0/invoke", body: b"{}", content_type: None, now_ms }
}

fn cred(s: &str) -> Arc<Secret> {
    Arc::new(Secret::new(s.as_bytes().to_vec()))
}

fn h(v: &[(&'static str, HeaderValue)], name: &str) -> String {
    v.iter().find(|x| x.0 == name).map(|x| x.1.to_str().unwrap().to_string()).unwrap_or_default()
}

/// AU-06 and AU-07: each header kind puts the key in its own header and nowhere else; the URL is never an input the
/// headers change, and no kind adds a query. SigV4 signs with the credential's JSON fields.
#[test]
fn au06_au07_header_kinds() {
    let d = dir("kinds");
    let t = tokens(&d, true);
    let k = cred("test-key-0123456789");
    for (kind, name, want) in [(Kind::Bearer, "authorization", "Bearer test-key-0123456789"), (Kind::XApiKey, "x-api-key", "test-key-0123456789"),
        (Kind::ApiKey, "api-key", "test-key-0123456789"), (Kind::GoogApiKey, "x-goog-api-key", "test-key-0123456789")] {
        let v = headers(&req("p", kind, None, 0), &k, &t).unwrap();
        assert_eq!((v.len(), h(&v, name)), (1, want.to_string()), "{kind:?}");
        assert!(v[0].1.is_sensitive());
    }
    assert!(headers(&req("p", Kind::None, None, 0), &k, &t).unwrap().is_empty());
    let aws = cred(r#"{"access_key_id":"AKIDEXAMPLE","secret_access_key":"test-wJalr","session_token":"test-sess"}"#);
    let v = headers(&req("b", Kind::AwsSigv4, None, 1_440_938_160_000), &aws, &t).unwrap();
    let names: Vec<&str> = v.iter().map(|x| x.0).collect();
    assert_eq!(names, ["x-amz-date", "x-amz-content-sha256", "x-amz-security-token", "authorization"]);
    assert_eq!(h(&v, "x-amz-date"), "20150830T123600Z");
    assert!(h(&v, "authorization").starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/bedrock/aws4_request, \
        SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token, Signature="));
    assert!(v.iter().all(|x| !x.1.to_str().unwrap().contains("test-wJalr")), "the secret is never a header");
    let no_region = Req { region: None, ..req("b", Kind::AwsSigv4, None, 0) };
    assert_eq!(headers(&no_region, &aws, &t).unwrap_err().alert, "key_unavailable");
    assert_eq!(headers(&req("o", Kind::OauthPkce, None, 0), &k, &t).unwrap_err().alert, "login_required");
    assert!(headers(&req("p", Kind::Bearer, None, 0), &cred("test-\nbad"), &t).is_err(), "no header injection");
    for n in NAMES {
        assert_eq!(Kind::parse(n.0), Some(n.1));
        assert_eq!(n.1.as_str(), n.0);
    }
    assert!(internal("oauth2.googleapis.com:443") && internal("login.microsoftonline.com") && !internal("api.openai.com:443"));
    fs::remove_dir_all(&d).unwrap();
}

/// AU-03 and AU-04: the service-account, ADC and Entra flows against loopback token endpoints. The token is cached
/// (one POST for many requests), renewed by `refresh_due` 300 s before it expires and never in the request path, and
/// a re-set credential fetches anew. Every call is in `egress/auth.jsonl`, without a token or a query.
#[test]
fn au03_au04_token_flows_cache_and_refresh() {
    let d = dir("tok");
    let (base, seen) = endpoint(3600);
    let mut t = tokens(&d, true);
    let pem = format!("{}\n{}\n{}\n", jwt::PEM_BEGIN, include_str!("testdata/rs256-test-key.p8.b64").trim(), jwt::PEM_END);
    let sa = cred(&json!({"client_email": "sa@t.invalid", "private_key": pem, "token_uri": format!("{base}/token")}).to_string());
    let t0 = 1_900_000_000_000;
    for i in 0..5 {
        let v = headers(&req("vertex", Kind::Google, None, t0 + i * 60_000), &sa, &t).unwrap();
        assert_eq!(h(&v, "authorization"), "Bearer test-tok-1");
    }
    assert_eq!(seen.lock().unwrap().len(), 1, "cached");
    let (line, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(line, "POST /token HTTP/1.1");
    assert!(body.starts_with("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9."));
    t.refresh_due(t0 + 3_000_000); // 600 s before expiry: nothing due
    assert_eq!(seen.lock().unwrap().len(), 1);
    t.refresh_due(t0 + 3_400_000); // 200 s before expiry: renewed off the request path
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(h(&headers(&req("vertex", Kind::Google, None, t0 + 3_500_000), &sa, &t).unwrap(), "authorization"), "Bearer test-tok-2");
    // ADC user credentials and Entra, through the fixed endpoints (the test base stands in for https://<internal host>)
    t.base = Some(base.clone());
    let adc = cred(r#"{"client_id":"c","client_secret":"test-s","refresh_token":"test-r"}"#);
    assert_eq!(h(&headers(&req("vertex2", Kind::Google, None, t0), &adc, &t).unwrap(), "authorization"), "Bearer test-tok-3");
    let az = cred(r#"{"tenant":"t1","client_id":"c","client_secret":"test-s"}"#);
    assert_eq!(h(&headers(&req("azure", Kind::AzureEntra, None, t0), &az, &t).unwrap(), "authorization"), "Bearer test-tok-4");
    let g = seen.lock().unwrap().clone();
    assert_eq!((g[2].0.as_str(), g[3].0.as_str()), ("POST /token HTTP/1.1", "POST /t1/oauth2/v2.0/token HTTP/1.1"));
    assert_eq!(g[2].1, "grant_type=refresh_token&client_id=c&client_secret=test-s&refresh_token=test-r");
    let az2 = cred(r#"{"tenant":"t1","client_id":"c","client_secret":"test-s2"}"#);
    assert_eq!(h(&headers(&req("azure", Kind::AzureEntra, None, t0), &az2, &t).unwrap(), "authorization"), "Bearer test-tok-5", "re-set");
    let log = fs::read_to_string(d.join("rh/egress/auth.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 5);
    assert!(log.contains("\"endpoint\":\"127.0.0.1:") && log.contains("\"status\":200") && !log.contains("test-tok") && !log.contains("test-s"), "{log}");
    // only Root-internal destinations: a service account whose token_uri is elsewhere is refused before any request
    t.base = None;
    let elsewhere = cred(&json!({"client_email": "sa@t.invalid", "private_key": pem, "token_uri": "https://evil.example/token"}).to_string());
    let e = headers(&req("v3", Kind::Google, None, t0), &elsewhere, &t).unwrap_err();
    assert!(e.alert == "auth_failed" && e.msg.contains("not a Root-internal auth destination"), "refused before any request: {e:?}");
    let prod = tokens(&d, false);
    assert!(prod.endpoint("https://oauth2.googleapis.com/token").is_some() && prod.endpoint(&format!("{base}/token")).is_none());
    assert!(prod.endpoint("https://evil.example/token").is_none() && prod.endpoint("https://oauth2.googleapis.com.evil.example/token").is_none());
    assert!(prod.endpoint("https://oauth2.googleapis.com/token?x=1").is_none() && prod.endpoint("http://oauth2.googleapis.com/token").is_none());
    assert_eq!(seen.lock().unwrap().len(), 5);
    fs::remove_dir_all(&d).unwrap();
}

/// AU-05: `command`'s charter rule (relative, under the home, group-writable, and since PV-20 S4 any program the owner
/// can replace: refused; the runs use root's programs, /bin/echo and /bin/sh), a hang (killed at the timeout,
/// the provider unusable), stderr holding a key (withheld), a token on stdout (used and cached), and the AWS
/// `credential_process` form (SigV4 with its fields).
#[test]
fn au05_command_rule_timeout_stderr_and_formats() {
    let d = dir("cmd");
    let t = tokens(&d, true);
    let (home, ih, rh) = (d.join("home"), d.join("ih"), d.join("rh"));
    let script = |name: &str, body: &str, mode: u32| {
        let p = d.join("bin").join(name);
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        p.display().to_string()
    };
    let cmd = |argv: &[&str], extra: &str| {
        let mut t: toml::Table = toml::from_str(extra).unwrap();
        t.insert("argv".into(), toml::Value::Array(argv.iter().map(|a| toml::Value::String(a.to_string())).collect()));
        Command::parse(&toml::Value::Table(t))
    };
    // the rule
    assert!(cmd(&["bin/tool"], "").is_err(), "relative");
    let in_home = home.join("tool");
    fs::write(&in_home, "#!/bin/sh\necho x\n").unwrap();
    fs::set_permissions(&in_home, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(cmd(&[&in_home.display().to_string()], "").unwrap().check(&home, &ih, &rh).unwrap_err().contains("inside the home"));
    let in_home_cmd = cmd(&[&in_home.display().to_string()], "").unwrap();
    let e = headers(&req("ih", Kind::Command, Some(&in_home_cmd), 0), &cred(""), &t).unwrap_err();
    assert!(e.alert == "auth_command" && e.msg.contains("inside the home"), "checked again before every run: {e:?}");
    // PV-20 S4: with full access the agent runs as the owner, so a program the owner can replace (its own file, or one
    // in a folder the owner can write, also through a link there) is refused, outside the home too, at check and run
    let own = script("own", "echo test-cmd-token-0", 0o755);
    let link = d.join("bin/echo-link");
    std::os::unix::fs::symlink("/bin/echo", &link).unwrap();
    for (what, p) in [("an owner-owned program outside the home", own.clone()), ("group-writable", script("gw", "echo x", 0o775)),
        ("root's program through a link in the owner's folder", link.display().to_string())] {
        let m = cmd(&[&p], "").unwrap().check(&home, &ih, &rh).unwrap_err();
        assert!(m.contains("owned by root and not group- or world-writable"), "{what}: {m}");
    }
    let e = headers(&req("own", Kind::Command, Some(&cmd(&[&own], "").unwrap()), 0), &cred(""), &t).unwrap_err();
    assert!(e.alert == "auth_command" && e.msg.contains("owned by root"), "and before every run: {e:?}");
    assert_eq!(cmd(&["/bin/echo"], "").unwrap().check(&home, &ih, &rh), Ok(()), "root's program in root's folders");
    let me = crate::sys::euid();
    assert!(super::root_only(0, 0o100_755) && super::root_only(0, 0o40_755), "root's, not group- or world-writable");
    for (uid, mode) in [(me, 0o100_755), (me, 0o100_555), (0, 0o100_775), (0, 0o100_757), (0, 0o41_777)] {
        assert!(me == 0 || !super::root_only(uid, mode), "uid {uid} mode {mode:o}");
    }
    assert!(cmd(&["/usr/bin/true"], "format = \"jwt\"").is_err() && cmd(&["/usr/bin/true"], "refresh_s = 5").is_err() && cmd(&["/usr/bin/true"], "shell = true").is_err());
    // a token on stdout: used, cached for refresh_s
    let ok = cmd(&["/bin/echo", "test-cmd-token-1"], "refresh_s = 120").unwrap();
    let k = cred("");
    let v = headers(&req("c", Kind::Command, Some(&ok), 0), &k, &t).unwrap();
    assert_eq!(h(&v, "authorization"), "Bearer test-cmd-token-1");
    assert!(t.cache.lock().unwrap()["c"].exp_ms == 120_000);
    // PV-20 S5: the line guard sees a token the Root fetched
    assert!(t.holds(b"the agent said test-cmd-token-1 works") && !t.holds(b"the agent said hello"));
    // a hang is killed at the timeout
    let hang = cmd(&["/bin/sleep", "15"], "timeout_ms = 1000").unwrap();
    let at = Instant::now();
    let e = headers(&req("h", Kind::Command, Some(&hang), 0), &k, &t).unwrap_err();
    assert!(at.elapsed() < Duration::from_secs(5) && e.alert == "auth_command" && e.msg.contains("timed out"), "{e:?}");
    // stderr with a credential in it is withheld
    let leak = cmd(&["/bin/sh", "-c", "echo 'token sk-A1b2C3d4E5f6G7h8I9j0K1L2 expired' >&2; exit 3"], "").unwrap();
    let e = headers(&req("l", Kind::Command, Some(&leak), 0), &k, &t).unwrap_err();
    assert!(e.msg.contains("[stderr withheld") && !e.msg.contains("sk-A1b2"), "{e:?}");
    let plain = cmd(&["/bin/sh", "-c", "echo 'not signed in' >&2; exit 1"], "").unwrap();
    assert!(headers(&req("n", Kind::Command, Some(&plain), 0), &k, &t).unwrap_err().msg.contains("not signed in"));
    // the AWS credential_process form signs the request
    let cp = r#"{"Version":1,"AccessKeyId":"AKIDEXAMPLE","SecretAccessKey":"test-sec","SessionToken":"test-st","Expiration":"2030-01-01T00:00:00Z"}"#;
    let aws = cmd(&["/bin/echo", cp], "format = \"aws-credential-process\"").unwrap();
    let v = headers(&req("a", Kind::Command, Some(&aws), 0), &k, &t).unwrap();
    assert!(h(&v, "authorization").starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/") && h(&v, "x-amz-security-token") == "test-st");
    assert!(t.holds(b"the secret is test-sec ok"), "a credential_process answer's secret field, alone");
    assert_eq!(t.cache.lock().unwrap()["a"].exp_ms, 3_000_000, "refresh_s bounds a later Expiration");
    fs::remove_dir_all(&d).unwrap();
}

/// REV-D-ROOT RD-N4 (AU-05, C22): a link chain is checked hop by hop. `/A/link/prog` with `/A/link → /X/link2 → /B/C`:
/// `/A`, `/B`, `/B/C` and the program are root's, `/X` is the owner's, so the agent (full access, as the owner) could
/// re-point `link2` between the check and the run. Refused; the same chain through a root folder passes. The rule runs
/// over a stand-in for `lstat` (a test cannot make root's folders); `check` runs it over the real one (AU-05 above).
#[test]
fn au05_c22_every_hop_of_a_link_chain() {
    use super::{Node, fixed};
    let owner = crate::sys::euid().max(1); // never root's uid
    let tree = |x_uid: u32, loop_: bool| move |p: &Path| -> Option<Node> {
        Some(match p.to_str()? {
            "/" | "/A" | "/B" | "/B/C" => Node::Other(0, 0o40_755),
            "/X" => Node::Other(x_uid, 0o40_755),
            "/A/link" => Node::Link(PathBuf::from("/X/link2")),
            "/X/link2" if loop_ => Node::Link(PathBuf::from("/A/link")),
            "/X/link2" => Node::Link(PathBuf::from("/B/C")),
            "/A/link/prog" | "/B/C/prog" => Node::Other(0, 0o100_755),
            "/B/rel" => Node::Link(PathBuf::from("C/prog")),
            _ => return None,
        })
    };
    let prog = Path::new("/A/link/prog");
    assert!(!fixed(prog, 0, &tree(owner, false)), "/X, the owner's, on the second hop");
    assert!(fixed(prog, 0, &tree(0, false)), "every hop root's");
    assert!(fixed(Path::new("/B/C/prog"), 0, &tree(owner, false)), "no link on the way");
    assert!(fixed(Path::new("/B/rel"), 0, &tree(owner, false)), "a relative link, followed from its own folder");
    assert!(!fixed(Path::new("/A/link"), 0, &tree(owner, false)), "a link at the path itself is followed too");
    assert!(!fixed(prog, 0, &tree(0, true)), "a link loop fails");
    assert!(!fixed(Path::new("/A/missing"), 0, &tree(0, false)), "unreadable: refused");
}

/// REV-D-ROOT RD-N6: signing a request with an AWS credential frees no memory that still holds the secret key (also as the
/// first key of the chain, "AWS4" + secret) or the session token: the credential's fields, the first key, the canonical
/// request and the signed values are zeroed before they go. (The chain's keys and the HMAC blocks live on the stack and
/// are zeroed too; an allocator cannot see them.) The returned header values hold the token, as the request must.
#[test]
fn sigv4_frees_no_copy_of_the_secret_or_the_session_token() {
    let d = dir("rdn6");
    let t = tokens(&d, true);
    let (secret, token) = ("test-secret-RDN6-wJalrXUtnFEMI-K7MDENG-bPxRfiCY", "test-session-token-RDN6-AQoDYXdzEPT");
    let k = cred(&json!({"access_key_id": "AKIDEXAMPLE", "secret_access_key": secret, "session_token": token}).to_string());
    let r = Req { content_type: Some("application/json"), ..req("b6", Kind::AwsSigv4, None, 0) };
    let mut out = None;
    let hits = crate::sys::scan::freed_with([secret.as_bytes(), token.as_bytes()], || out = Some(headers(&r, &k, &t)));
    let out = out.unwrap().unwrap();
    assert!(h(&out, "authorization").starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/") && h(&out, "x-amz-security-token") == token);
    assert_eq!(hits, 0, "a freed block held the secret or the session token");
    drop(out);
    fs::remove_dir_all(&d).unwrap();
}
