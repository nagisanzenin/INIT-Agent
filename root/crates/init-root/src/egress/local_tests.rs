//! PV-16 tests (docs/providers-v2.md §8): LOC-01…10. The server fakes are lane DIA's `init-mockllm --server <kind>`
//! (INIT_MOCKLLM_BIN, else the newest kernel/target build), on 127.0.0.1 ports they pick; nothing here connects to a
//! port the test did not open (`local scan` is driven at the mock's port only).

use super::classes::{self, Class};
use super::local::{self, CONTEXT_FLOOR};
use super::v2_tests::{admit, egress};
use super::*;
use std::io::{BufRead, BufReader};
use std::net::{IpAddr, TcpListener};
use std::process::{Child, Command, Stdio};

fn mock_bin() -> Option<PathBuf> {
    let p = match std::env::var_os("INIT_MOCKLLM_BIN") {
        Some(p) => Some(PathBuf::from(p)),
        None => {
            let k = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../kernel/target");
            let mut c = vec![k.join("debug/init-mockllm")];
            c.extend(std::fs::read_dir(&k).into_iter().flatten().flatten().map(|e| e.path().join("debug/init-mockllm")));
            c.into_iter().filter(|p| p.is_file()).max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        }
    }?;
    // lane DIA's local-server fakes (PV-18); an older mock has no --server
    let help = Command::new(&p).arg("--help").output().ok()?;
    String::from_utf8_lossy(&help.stderr).contains("--server").then_some(p)
}

/// The fake, its endpoint, and its stderr kept open (a closed pipe would fail the mock's next log line).
struct Mock(Child, String, #[allow(dead_code)] BufReader<std::process::ChildStderr>);
impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.0.kill(); // our own child, by its handle
        let _ = self.0.wait();
    }
}

/// A fake `server` on 127.0.0.1, its endpoint read from the line it prints.
fn mock(bin: &Path, server: &str, extra: &[&str]) -> Mock {
    let mut c = Command::new(bin).args(["--mode", "upstream", "--listen", "127.0.0.1:0", "--server", server]).args(extra)
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let (mut line, mut err) = (String::new(), BufReader::new(c.stderr.take().unwrap()));
    err.read_line(&mut line).unwrap();
    let ep = line.trim().rsplit(' ').next().unwrap().to_string();
    assert!(ep.starts_with("127.0.0.1:"), "{line}");
    Mock(c, ep, err)
}

macro_rules! need_mock {
    () => {
        match mock_bin() {
            Some(b) => b,
            None => {
                eprintln!("SKIP: no init-mockllm with --server (set INIT_MOCKLLM_BIN to lane DIA's build)");
                return;
            }
        }
    };
}

fn local_charter(entry: &str) -> (BTreeMap<String, Class>, Vec<String>) {
    let src = format!("[providers.lo]\nkind = \"local\"\n{entry}\n");
    let t: toml::Table = toml::from_str(&src).unwrap();
    let mut ch = crate::charter::parse(&crate::charter::template().replace("REPLACE ME: what INIT is for, in your words.", "LOC"),
        &crate::charter::Ctx { root_home: Path::new("/init-egr-no-root-home"), init_home: Path::new("/init-egr-no"), home: Path::new("/init-egr-no") }).unwrap().0;
    ch.providers = t["providers"].as_table().unwrap().clone();
    let (cs, f) = registry::classes(&ch, &crate::catalog::embedded());
    (cs, f.iter().map(|f| format!("{} {}", f.key, f.msg)).collect())
}

const M: &str = "models = { \"q\" = { min_level = 0, context = 65536, max_out = 16384 } }";

/// LOC-01: the endpoint is a loopback literal and a port, nothing else; the context has its floor.
#[test]
fn local_endpoints_are_loopback_literals() {
    for (ep, ok) in [("localhost:11434", false), ("0.0.0.0:11434", false), ("192.168.1.5:11434", false), ("127.0.0.1:11434", true), ("[::1]:8080", true),
        ("127.0.0.1:0", false), ("127.0.0.1:011434", false), ("127.0.0.2:11434", false), ("[::]:8080", false), ("ollama.local:11434", false), ("127.0.0.1", false)] {
        let (cs, f) = local_charter(&format!("server = \"ollama\"\nendpoint = \"{ep}\"\n{M}"));
        assert_eq!(cs["providers"].providers.contains_key("lo"), ok, "{ep}: {f:?}");
        assert_eq!(f.iter().any(|x| x.contains("charter.local_endpoint")), !ok, "{ep}: {f:?}");
    }
    let (_, f) = local_charter(&format!("server = \"ollama\"\nendpoint = \"127.0.0.1:11434\"\nmodels = {{ \"q\" = {{ min_level = 0, context = {}, max_out = 1024 }} }}", CONTEXT_FLOOR - 1));
    assert!(f.iter().any(|x| x.contains("context ≥ 32768")), "{f:?}");
    for bad in ["server = \"tgi\"", "server = \"sglang\"\napi = \"messages\"", "server = \"ollama\"\nauth = \"x-api-key\"", "server = \"ollama\"\nbase_url = \"x\""] {
        assert!(!local_charter(&format!("{bad}\nendpoint = \"127.0.0.1:1\"\n{M}")).1.is_empty(), "{bad}");
    }
}

/// LOC-02, LOC-05, LOC-09: each server kind's inference paths are forwarded (plain HTTP, no key, $0), and every
/// management, slot, tool, adapter and admin path of §3.5.5's table is `class.path`, Ollama's `api/create` included;
/// a remote image URL in a local request is `class.remote_fetch`.
#[test]
fn each_server_kind_routes_its_inference_paths_only() {
    let denied: [(&str, &[&str]); 6] = [("ollama", &["api/pull", "api/create", "api/push", "api/delete", "api/copy", "api/blobs/sha256:00", "api/generate", "api/chat", "api/show", "api/ps"]),
        ("llama-server", &["slots", "slots/0", "props", "completion", "infill", "lora-adapters", "tools", "apply-template"]),
        ("vllm", &["collective_rpc", "pause", "sleep", "wake_up", "reset_prefix_cache", "v1/load_lora_adapter", "start_profile"]),
        ("sglang", &["update_weights_from_disk", "flush_cache", "server_info", "get_server_info", "start_profile", "v1/responses", "v1/messages"]),
        ("lmstudio", &["api/v0/models", "api/v0/chat/completions"]), ("mlx-lm", &["v1/completions", "v1/responses", "health"])];
    for (server, deny) in denied {
        let (cs, f) = local_charter(&format!("server = \"{server}\"\nendpoint = \"127.0.0.1:4100\"\n{M}"));
        assert!(f.is_empty(), "{server}: {f:?}");
        let e = egress(cs.clone(), crate::catalog::embedded());
        let both = matches!(server, "ollama" | "llama-server" | "vllm" | "lmstudio");
        let mut allowed = vec![("POST", "v1/chat/completions", r#"{"model":"q","max_tokens":5}"#), ("GET", "v1/models", "")];
        if both {
            allowed.extend([("POST", "v1/responses", r#"{"model":"q","max_output_tokens":5,"store":false}"#), ("POST", "v1/messages", r#"{"model":"q","max_tokens":5}"#)]);
        }
        for (m, p, body) in allowed {
            let got = admit(&e, m, &format!("/lo/{p}"), body, &[]);
            assert_eq!(got, Ok((format!("http://127.0.0.1:4100/{p}"), None, 0)), "{server} {m} {p}");
        }
        for p in deny {
            for m in ["GET", "POST", "DELETE"] {
                let code = classes::route(&cs, m, &format!("/lo/{p}")).err().map(|r| r.code);
                assert!(matches!(code, Some("class.path") | Some("class.method")), "{server} {m} {p}: {code:?}");
                assert_eq!(admit(&e, m, &format!("/lo/{p}"), r#"{"model":"q"}"#, &[]).map_err(|x| x.1), Err(true), "{server} {m} {p} demotes");
            }
        }
    }
    let (cs, _) = local_charter(&format!("server = \"sglang\"\nendpoint = \"[::1]:30000\"\n{M}"));
    let e = egress(cs, crate::catalog::embedded());
    let img = r#"{"model":"q","max_tokens":5,"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"http://169.254.169.254/latest"}}]}]}"#;
    assert_eq!(admit(&e, "POST", "/lo/v1/chat/completions", img, &[]), Err(("class.remote_fetch", true)), "LOC-09");
    // PV-20 S1: the same image in another case, as a server matching keys without case reads it
    assert_eq!(admit(&e, "POST", "/lo/v1/chat/completions", &img.replace("\"image_url\":{\"url\"", "\"Image_Url\":{\"URL\""), &[]), Err(("class.remote_fetch", true)), "LOC-09 case");
    let ok = admit(&e, "POST", "/lo/v1/chat/completions", r#"{"model":"q","max_tokens":5}"#, &[]);
    assert_eq!(ok.map(|x| x.0), Ok("http://[::1]:30000/v1/chat/completions".into()));
    assert_eq!(admit(&e, "POST", "/lo/v1/chat/completions", r#"{"model":"q","max_tokens":5,"stream":true}"#, &[]), Err(("class.unmetered", false)),
        "SGLang streams usage only with include_usage");
}

/// LOC-07: a server that also accepts on a non-loopback address is exposed. The test stands a listener on 127.0.0.1
/// in for "the LAN address" (binding a real interface would expose a port on the owner's network).
/// PV-20 S2: with full access (`sandbox.allow_full`, the default) the agent may listen on loopback TCP. A stand-in for
/// it holds the keyed server's port while the server is down; the Root refuses the request (`class.disabled`, the
/// reason named) before it connects, so the key never reaches the listener. Without full access, or for a keyless
/// server, the request is forwarded as before.
#[test]
fn a_local_server_s_key_is_not_sent_while_full_access_is_allowed() {
    let zone = TcpListener::bind("127.0.0.1:0").unwrap();
    zone.set_nonblocking(true).unwrap();
    let port = zone.local_addr().unwrap().port();
    let (cs, f) = local_charter(&format!("server = \"vllm\"\nendpoint = \"127.0.0.1:{port}\"\nauth = \"bearer\"\n{M}"));
    assert!(f.is_empty(), "{f:?}");
    let e = egress(cs, crate::catalog::embedded());
    let body = r#"{"model":"q","max_tokens":5}"#;
    assert_eq!(admit(&e, "POST", "/lo/v1/chat/completions", body, &[]).map(|x| x.1), Ok(Some(Auth::Bearer)), "no full access: the key goes");
    lock(&e.st).0.allow_full = true;
    assert_eq!(admit(&e, "POST", "/lo/v1/chat/completions", body, &[]), Err(("class.disabled", false)));
    let why = {
        let mut g = lock(&e.st);
        let (cfg, m) = &mut *g;
        let h = Head { method: "POST".into(), target: "/lo/v1/chat/completions".into(), close: true, headers: Vec::new() };
        e.check(cfg, m, &h, body.as_bytes(), 0).err().map(|x| x.1.msg).unwrap_or_default()
    };
    assert!(why.contains("sandbox.allow_full") && why.contains("without a key"), "{why}");
    assert!(zone.accept().is_err_and(|x| x.kind() == std::io::ErrorKind::WouldBlock), "nothing connected to the stand-in");
    let (cs, _) = local_charter(&format!("server = \"vllm\"\nendpoint = \"127.0.0.1:{port}\"\n{M}"));
    let e = egress(cs, crate::catalog::embedded());
    lock(&e.st).0.allow_full = true;
    assert_eq!(admit(&e, "POST", "/lo/v1/chat/completions", body, &[]).map(|x| x.1), Ok(None), "a keyless server is unchanged");
}

#[test]
fn the_exposure_check_finds_a_server_beyond_loopback() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let lan: IpAddr = "127.0.0.1".parse().unwrap();
    assert_eq!(local::exposed(port, &[lan]), vec![std::net::SocketAddr::new(lan, port)]);
    drop(l);
    assert!(local::exposed(port, &[lan]).is_empty());
    assert!(crate::sys::interface_addrs().iter().all(|a| !a.is_loopback() && !a.is_unspecified()), "only non-loopback addresses");
}

/// LOC-04, LOC-05, LOC-06, LOC-08 against lane DIA's fakes: the declared context against the server's, Ollama's
/// derived model (an owner-run `api/create`), the fingerprint, the tool-call probe, and `local scan`.
#[test]
fn local_add_probes_the_fakes() {
    let bin = need_mock!();
    let none: [IpAddr; 0] = [];
    // LOC-04: llama-server reports n_ctx 4096 by default; a declared 65,536 is refused, a matching one passes
    let ls = mock(&bin, "llama-server", &[]);
    let m = "qwen3.6-35b-a3b-q4_k_m.gguf";
    let r = local::probe("llama-server", &ls.1, m, 65_536, 8_192, &none, true);
    assert!(matches!(&r, Err((1, s)) if s.contains("local_ctx_mismatch") && s.contains("4096")), "{r:?}");
    let ls2 = mock(&bin, "llama-server", &["--server-context", "65536"]);
    assert_eq!(local::probe("llama-server", &ls2.1, m, 65_536, 8_192, &none, true).map(|p| (p.ctx, p.tools)), Ok((Some(65_536), Ok(()))));
    // LOC-06: a declared vllm that answers as Ollama is refused; vLLM's max_model_len is its context
    let ol = mock(&bin, "ollama", &[]);
    let r = local::probe("vllm", &ol.1, "qwen3.6:35b-a3b", 32_768, 8_192, &none, true);
    assert!(matches!(&r, Err((1, s)) if s.contains("as ollama, not as vllm")), "{r:?}");
    let vl = mock(&bin, "vllm", &[]);
    assert_eq!(local::probe("vllm", &vl.1, "Qwen/Qwen3.6-35B-A3B", 32_768, 8_192, &none, true).map(|p| p.ctx), Ok(Some(32_768)));
    assert!(matches!(local::probe("vllm", &vl.1, "Qwen/Qwen3.6-35B-A3B", 65_536, 8_192, &none, true), Err((1, s)) if s.contains("local_ctx_mismatch")));
    assert!(matches!(local::probe("vllm", &vl.1, "other", 32_768, 8_192, &none, true), Err((1, s)) if s.contains("serves no model")));
    // an unverifiable kind registers with ctx_known = false
    assert_eq!(local::probe("openai-compatible", &vl.1, "Qwen/Qwen3.6-35B-A3B", 65_536, 8_192, &none, true).map(|p| p.ctx), Ok(None));
    // LOC-05: Ollama reports no num_ctx: the Root creates init-<model>-ctx64k with it (an owner command), then reads it back
    let p = local::probe("ollama", &ol.1, "qwen3.6:35b-a3b", 65_536, 8_192, &none, true).unwrap();
    assert_eq!((p.model.as_str(), p.ctx, p.tools.is_ok()), ("init-qwen3.6-35b-a3b-ctx64k", Some(65_536), true));
    assert!(matches!(local::probe("ollama", &ol.1, "qwen3.6:35b-a3b", 65_536, 8_192, &none, false), Err((2, _))), "no TTY, no --yes: nothing created");
    // LOC-08: a model without native tool calls fails the probe with its reason
    let bad = mock(&bin, "vllm", &["--conformance-fail"]);
    let p = local::probe("vllm", &bad.1, "Qwen/Qwen3.6-35B-A3B", 32_768, 8_192, &none, true).unwrap();
    assert!(p.tools.as_ref().is_err_and(|w| w.contains("without native tool calls")), "{:?}", p.tools);
    // LOC-07 inside the probe: a port that also answers beyond loopback is refused before any request
    let lan: IpAddr = "127.0.0.1".parse().unwrap();
    assert!(matches!(local::probe("vllm", &vl.1, "Qwen/Qwen3.6-35B-A3B", 32_768, 8_192, &[lan], true), Err((2, s)) if s.contains("local_exposed")));
    // `local scan`, at the fakes' own ports only
    let port = |m: &Mock| m.1.rsplit_once(':').unwrap().1.parse::<u16>().unwrap();
    let s = local::scan(&[port(&ol), port(&vl), port(&ls)]);
    let seen: Vec<&str> = s["found"].as_array().unwrap().iter().filter_map(|f| f["answers_as"].as_str()).collect();
    assert_eq!(seen.len(), 3, "{s}");
    assert!(seen.contains(&"ollama") && seen.contains(&"vllm") && seen.contains(&"llama-server"), "{s}");
}

/// LOC-10: the Root sends `Host: <ip>:<port>` (the literal) and never follows a redirect.
#[test]
fn a_local_request_sends_the_literal_host_and_follows_no_redirect() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let ep = l.local_addr().unwrap().to_string();
    let to = format!("HTTP/1.1 302 Found\r\nlocation: http://{ep}/v1/models\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let t = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut head = String::new();
        let mut r = BufReader::new(s.try_clone().unwrap());
        while r.read_line(&mut head).is_ok_and(|n| n > 2) {}
        s.write_all(to.as_bytes()).unwrap();
        l.set_nonblocking(true).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        (head, l.accept().is_ok())
    });
    let (cs, f) = local_charter(&format!("server = \"llama-server\"\nendpoint = \"{ep}\"\n{M}"));
    assert!(f.is_empty(), "{f:?}");
    let e = egress(cs, crate::catalog::embedded());
    let body = br#"{"model":"q","max_tokens":5}"#;
    let h = Head { method: "POST".into(), target: "/lo/v1/chat/completions".into(), headers: vec![], close: true };
    let a = {
        let mut g = lock(&e.st);
        let (cfg, m) = &mut *g;
        e.check(cfg, m, &h, body, 0).unwrap_or_else(|(_, r)| panic!("{}", r.msg))
    };
    assert!(a.auth.is_none(), "a keyless local server: no credential becomes headers");
    let resp = e.send(&a, &h, body, &[]).unwrap();
    assert_eq!(resp.status().as_u16(), 302, "returned as is: `forward` answers it upstream.redirect");
    let (head, second) = t.join().unwrap();
    assert!(head.to_ascii_lowercase().contains(&format!("\r\nhost: {ep}\r\n")), "{head}");
    assert!(!head.to_ascii_lowercase().contains("authorization"), "a keyless local server gets no key: {head}");
    assert!(!second, "no second connection: the redirect was not followed");
}

/// The published view (docs/root/catalog.md §5.1) carries a LOCAL provider and its models in the catalog's shapes,
/// with `"source": "charter"`, its zone-facing routes, and no endpoint; a custom provider's model carries its owner
/// price. The body's reader takes every model row (seed/src/provider/catalog.rs `ModelRow`).
#[test]
fn the_view_carries_the_charter_s_own_providers() {
    let src = format!("[providers.lo]\nkind = \"local\"\nserver = \"vllm\"\nendpoint = \"127.0.0.1:8000\"\n{M}\n\
        [providers.corp]\nkind = \"custom\"\nbase_url = \"https://llm.corp.example/v1\"\napi = \"messages\"\n\
        models = {{ \"c1\" = {{ min_level = 0, context = 200000, max_out = 32000, price = {{ input = \"1.00\", output = \"3.00\" }} }} }}\n");
    let t: toml::Table = toml::from_str(&src).unwrap();
    let mut ch = crate::charter::parse(&crate::charter::template().replace("REPLACE ME: what INIT is for, in your words.", "LOC"),
        &crate::charter::Ctx { root_home: Path::new("/init-egr-no-root-home"), init_home: Path::new("/init-egr-no"), home: Path::new("/init-egr-no") }).unwrap().0;
    ch.providers = t["providers"].as_table().unwrap().clone();
    let (ps, ms) = super::view_rows(&ch, &crate::catalog::embedded());
    assert_eq!(ps.iter().map(|p| (p["id"].as_str().unwrap(), p["kind"].as_str().unwrap(), p["source"].as_str().unwrap())).collect::<Vec<_>>(),
        [("corp", "custom", "charter"), ("lo", "local", "charter")]);
    let text = serde_json::to_string(&(&ps, &ms)).unwrap();
    assert!(!text.contains("127.0.0.1") && !text.contains("llm.corp.example") && !text.contains("endpoint"), "no endpoint or base URL: {text}");
    let lo = ms.iter().find(|m| m["key"] == "lo/q").unwrap();
    assert_eq!((lo["context"].as_u64(), lo["max_out"].as_u64(), lo["billing"].as_str(), lo["price"].is_null(), lo["apis"].as_array().map(Vec::len)),
        (Some(65_536), Some(16_384), Some("local"), true, Some(3)));
    let paths: Vec<&str> = ps[1]["routes"].as_array().unwrap().iter().map(|r| r["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["v1/chat/completions", "v1/responses", "v1/messages", "v1/models"]);
    let c1 = ms.iter().find(|m| m["key"] == "corp/c1").unwrap();
    assert_eq!((c1["billing"].as_str(), c1["price"]["priced_by"].as_str(), c1["price"]["windows"]["standard"]["input"].as_u64()), (Some("tokens"), Some("owner"), Some(1_000_000)));
    for m in &ms {
        for k in ["provider", "model", "enabled", "context", "max_out", "default_max_tokens", "apis", "images", "replay", "edit_rule", "effort", "caching"] {
            assert!(!m[k].is_null(), "{k} is required by the body's reader: {m}");
        }
    }
}
