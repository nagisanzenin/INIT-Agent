//! `init-mockllm`: the deterministic $0 model server (testing.md §3.4; script format: body/provider.md §3.12).
//!
//! ```text
//! init-mockllm --mode upstream --listen 127.0.0.1:0 --port-file $RUN/mock.port \
//!              --script scripts/a3.mock.jsonl [--tasks-dir scripts/a3/tasks/] --record-dir $RUN/mock
//!              [--record-bodies all|none] [--strict deepseek] [--simulate-cache [--cache-unit-tokens 64]]
//!              [--no-probe-responder] [--no-g3-responder]
//! init-mockllm --mode socket --socket $RUN/proxy.sock --script … --record-dir …
//! ```
//!
//! PV-18 (docs/testing.md §3.4.7–3.4.10), each off unless given: `--strict thinking-binding|dialect|siwc`
//! (repeatable, beside `deepseek`), `--dialect ID`, `--omit-call-ids`, `--conformance-responder`,
//! `--conformance-fail`,
//! `--socket-provider ID`, `--oauth [--oauth-issuer URL] [--oauth-access-ttl S] [--oauth-refresh-ttl S]
//! [--oauth-require-bearer]`, `--server ollama|llama-server|vllm [--server-model ID]… [--server-context N]`.
//!
//! `init-mockllm conformance --url http://HOST:PORT --api API --model M [--base PATH] [--header K:V]…
//! [--record FILE] [--overflow]` runs the conformance request set against a server (a mock, or the owner's
//! own local server at $0) and prints one line per case; exit 0 when every case passes, 1 otherwise.
//!
//! `--socket` also works in upstream mode (a `unix:` upstream). The server runs until it is killed.
//! Exit codes: 64 usage, 66 script unreadable or invalid, 74 bind/IO failure.

use init_testkit::mockllm::http::{Listen, MockServer};
use init_testkit::mockllm::local::{LocalConfig, ServerKind};
use init_testkit::mockllm::oauth::OAuthConfig;
use init_testkit::mockllm::{Mock, MockConfig, Mode, Script, client, conformance, dialect};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: init-mockllm [--mode upstream|socket] [--listen HOST:PORT] [--port-file PATH] \
[--socket PATH] [--script PATH] [--tasks-dir DIR] [--record-dir DIR] [--record-bodies all|none] \
[--strict deepseek|thinking-binding|dialect|siwc]... [--simulate-cache] [--cache-unit-tokens N] \
[--no-probe-responder] [--no-g3-responder] [--dialect ID] [--omit-call-ids] [--conformance-responder] \
[--conformance-fail] [--socket-provider ID]... [--oauth [--oauth-issuer URL] [--oauth-access-ttl S] [--oauth-refresh-ttl S] \
[--oauth-require-bearer]] [--server ollama|llama-server|vllm [--server-model ID]... [--server-context N]]
       init-mockllm conformance --url http://HOST:PORT --api API --model M [--base PATH] [--header K:V]... \
[--record FILE] [--overflow]";

#[derive(Debug, Default)]
struct Args {
    mode: Option<Mode>,
    listen: Option<String>,
    port_file: Option<PathBuf>,
    socket: Option<PathBuf>,
    script: Option<PathBuf>,
    tasks_dir: Option<PathBuf>,
    record_dir: Option<PathBuf>,
    record_bodies: bool,
    strict: bool,
    simulate_cache: bool,
    cache_unit: Option<u64>,
    no_probe: bool,
    no_g3: bool,
    strict_binding: bool,
    strict_dialect: bool,
    strict_siwc: bool,
    dialect: Option<String>,
    omit_call_ids: bool,
    conformance_responder: bool,
    conformance_fail: bool,
    socket_providers: Vec<String>,
    oauth: Option<OAuthConfig>,
    oauth_require_bearer: bool,
    server: Option<LocalConfig>,
}

fn num(flag: &str, v: String) -> Result<u64, String> {
    v.parse()
        .map_err(|_| format!("{flag} needs a non-negative integer"))
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut a = Args {
        record_bodies: true,
        ..Args::default()
    };
    let mut it = argv.iter();
    while let Some(flag) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--mode" => {
                a.mode = Some(match val()?.as_str() {
                    "upstream" => Mode::Upstream,
                    "socket" => Mode::Socket,
                    m => return Err(format!("unknown mode {m:?}")),
                })
            }
            "--listen" => a.listen = Some(val()?),
            "--port-file" => a.port_file = Some(val()?.into()),
            "--socket" => a.socket = Some(val()?.into()),
            "--script" => a.script = Some(val()?.into()),
            "--tasks-dir" => a.tasks_dir = Some(val()?.into()),
            "--record-dir" => a.record_dir = Some(val()?.into()),
            "--record-bodies" => {
                a.record_bodies = match val()?.as_str() {
                    "all" => true,
                    "none" => false,
                    v => return Err(format!("--record-bodies takes all or none, not {v:?}")),
                }
            }
            "--strict" => match val()?.as_str() {
                "deepseek" => a.strict = true,
                "thinking-binding" => a.strict_binding = true,
                "dialect" => a.strict_dialect = true,
                "siwc" => a.strict_siwc = true,
                v => {
                    return Err(format!(
                        "--strict takes deepseek, thinking-binding, dialect or siwc, not {v:?}"
                    ));
                }
            },
            "--dialect" => {
                let d = val()?;
                if !dialect::known(&d) {
                    return Err(format!("unknown dialect {d:?}"));
                }
                a.dialect = Some(d);
            }
            "--omit-call-ids" => a.omit_call_ids = true,
            "--conformance-responder" => a.conformance_responder = true,
            "--conformance-fail" => a.conformance_fail = true,
            "--socket-provider" => a.socket_providers.push(val()?),
            "--oauth" => {
                a.oauth.get_or_insert_with(OAuthConfig::default);
            }
            "--oauth-issuer" => {
                a.oauth.get_or_insert_with(OAuthConfig::default).issuer = Some(val()?)
            }
            "--oauth-access-ttl" => {
                let n = num(flag, val()?)?;
                a.oauth
                    .get_or_insert_with(OAuthConfig::default)
                    .access_ttl_s = n;
            }
            "--oauth-refresh-ttl" => {
                let n = num(flag, val()?)?;
                a.oauth
                    .get_or_insert_with(OAuthConfig::default)
                    .refresh_ttl_s = n;
            }
            "--oauth-require-bearer" => a.oauth_require_bearer = true,
            "--server" => {
                let k = val()?;
                let kind = ServerKind::parse(&k).ok_or_else(|| {
                    format!("--server takes ollama, llama-server or vllm, not {k:?}")
                })?;
                let (models, context) = a
                    .server
                    .take()
                    .map_or((vec![], None), |l| (l.models, l.context));
                a.server = Some(LocalConfig {
                    kind,
                    models,
                    context,
                });
            }
            "--server-model" => {
                let m = val()?;
                a.server
                    .get_or_insert_with(|| LocalConfig::new(ServerKind::Ollama))
                    .models
                    .push(m);
            }
            "--server-context" => {
                let n = num(flag, val()?)?;
                a.server
                    .get_or_insert_with(|| LocalConfig::new(ServerKind::Ollama))
                    .context = Some(n);
            }
            "--simulate-cache" => a.simulate_cache = true,
            "--cache-unit-tokens" => {
                let n: u64 = val()?
                    .parse()
                    .map_err(|_| "--cache-unit-tokens needs a positive integer")?;
                if n == 0 {
                    return Err("--cache-unit-tokens needs a positive integer".into());
                }
                a.cache_unit = Some(n);
            }
            "--no-probe-responder" => a.no_probe = true,
            "--no-g3-responder" => a.no_g3 = true,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    if a.oauth_require_bearer && a.oauth.is_none() {
        return Err("--oauth-require-bearer needs --oauth".into());
    }
    let server_flag = argv.iter().any(|f| f == "--server");
    if a.server.is_some() && !server_flag {
        return Err("--server-model and --server-context need --server".into());
    }
    Ok(a)
}

/// `init-mockllm conformance …`: run the request set against `--url` and print the verdicts.
fn conformance_main(argv: &[String]) -> ExitCode {
    let mut url = None;
    let mut api = None;
    let mut model = None;
    let mut base = None;
    let mut headers = Vec::new();
    let mut record = None;
    let mut overflow = false;
    let mut it = argv.iter();
    let usage = |e: &str| {
        eprintln!("init-mockllm: {e}\n{USAGE}");
        ExitCode::from(64)
    };
    while let Some(f) = it.next() {
        let mut val = || it.next().cloned();
        match f.as_str() {
            "--url" => url = val(),
            "--api" => api = val().and_then(|a| conformance::Api::parse(&a)),
            "--model" => model = val(),
            "--base" => base = val(),
            "--header" => match val().as_deref().and_then(|h| h.split_once(':')) {
                Some((k, v)) => headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string())),
                None => return usage("--header takes K:V"),
            },
            "--record" => record = val().map(PathBuf::from),
            "--overflow" => overflow = true,
            other => return usage(&format!("unknown conformance argument {other:?}")),
        }
    }
    let (Some(url), Some(api), Some(model)) = (url, api, model) else {
        return usage("conformance needs --url, --api (e.g. chat_completions:ollama) and --model");
    };
    let Some(addr) = url
        .strip_prefix("http://")
        .map(|r| r.trim_end_matches('/').to_string())
    else {
        return usage("--url must be http://HOST:PORT (loopback servers only)");
    };
    let base = base.unwrap_or_else(|| {
        match api {
            conformance::Api::Gemini | conformance::Api::Interactions => "/v1beta",
            _ => "/v1",
        }
        .to_string()
    });
    let run = conformance::Run {
        api,
        model,
        base,
        headers,
        overflow,
    };
    let reports = conformance::run(&run, &mut |req| client::request_tcp(&addr, req));
    let mut lines = Vec::new();
    let mut ok = true;
    for r in &reports {
        ok &= r.pass;
        println!(
            "{} {}: {}",
            if r.pass { "PASS" } else { "FAIL" },
            r.case.name(),
            r.detail
        );
        lines.extend(r.exchanges.iter().map(|e| e.to_line()));
    }
    if let Some(p) = record {
        let mut text = lines.join("\n");
        text.push('\n');
        if let Err(e) = std::fs::write(&p, text) {
            eprintln!("init-mockllm: record {}: {e}", p.display());
            return ExitCode::from(74);
        }
    }
    ExitCode::from(u8::from(!ok))
}

/// The default tasks dir for `scripts/<name>.mock.jsonl` is `scripts/<name>/tasks/` (testing.md §3.3).
fn default_tasks_dir(script: &Path) -> Option<PathBuf> {
    let name = script.file_name()?.to_str()?.strip_suffix(".mock.jsonl")?;
    let d = script.parent()?.join(name).join("tasks");
    d.is_dir().then_some(d)
}

fn write_port_file(path: &Path, port: u16) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, format!("{port}\n"))?;
    std::fs::rename(&tmp, path)
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("conformance") {
        return conformance_main(&argv[1..]);
    }
    let args = match parse_args(&argv) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("init-mockllm: {e}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(if e.is_empty() { 0 } else { 64 });
        }
    };
    let mode = args.mode.unwrap_or(Mode::Upstream);
    let script = match &args.script {
        Some(p) => match Script::load(p) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("init-mockllm: script: {e}");
                return ExitCode::from(66);
            }
        },
        None => Script::empty(),
    };
    let mut cfg = MockConfig::new(mode, script);
    cfg.tasks_dir = args
        .tasks_dir
        .clone()
        .or_else(|| args.script.as_deref().and_then(default_tasks_dir));
    cfg.record_dir = args.record_dir.clone();
    cfg.record_bodies = args.record_bodies;
    cfg.strict_deepseek = args.strict;
    cfg.simulate_cache = args.simulate_cache;
    if let Some(u) = args.cache_unit {
        cfg.cache_unit_tokens = u;
    }
    cfg.probe_responder = !args.no_probe;
    cfg.g3_responder = !args.no_g3;
    cfg.strict_binding = args.strict_binding;
    cfg.strict_dialect = args.strict_dialect;
    cfg.strict_siwc = args.strict_siwc;
    cfg.dialect = args.dialect.clone();
    cfg.omit_call_ids = args.omit_call_ids;
    cfg.conformance_responder = args.conformance_responder;
    cfg.conformance_fail = args.conformance_fail;
    cfg.socket_providers = args.socket_providers.clone();
    cfg.oauth = args.oauth.clone();
    cfg.oauth_require_bearer = args.oauth_require_bearer;
    cfg.server = args.server.clone();

    let listen = match (&args.socket, &args.listen, mode) {
        (Some(_), Some(_), _) => {
            eprintln!("init-mockllm: give --socket or --listen, not both\n{USAGE}");
            return ExitCode::from(64);
        }
        (Some(p), None, _) => {
            if p.as_os_str().len() > 103 {
                eprintln!(
                    "init-mockllm: socket path longer than 103 bytes: {}",
                    p.display()
                );
                return ExitCode::from(64);
            }
            Listen::Unix(p.clone())
        }
        (None, Some(l), _) => Listen::Tcp(l.clone()),
        (None, None, Mode::Upstream) => Listen::Tcp("127.0.0.1:0".into()),
        (None, None, Mode::Socket) => {
            eprintln!("init-mockllm: socket mode needs --socket\n{USAGE}");
            return ExitCode::from(64);
        }
    };
    let mock = match Mock::new(cfg) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("init-mockllm: record dir: {e}");
            return ExitCode::from(74);
        }
    };
    let server = match MockServer::start(mock, listen) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("init-mockllm: bind: {e}");
            return ExitCode::from(74);
        }
    };
    if let (Some(pf), Some(port)) = (&args.port_file, server.port())
        && let Err(e) = write_port_file(pf, port)
    {
        eprintln!("init-mockllm: port file {}: {e}", pf.display());
        return ExitCode::from(74);
    }
    match (server.port(), server.socket_path()) {
        (Some(p), _) => eprintln!("init-mockllm: listening on 127.0.0.1:{p}"),
        (_, Some(s)) => eprintln!("init-mockllm: listening on {}", s.display()),
        _ => {}
    }
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Args, String> {
        parse_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn parses_the_documented_flags() {
        let a = args("--mode socket --socket /tmp/x.sock --script s.mock.jsonl --record-dir r --record-bodies none \
                      --strict deepseek --simulate-cache --cache-unit-tokens 32 --no-probe-responder --no-g3-responder")
        .unwrap();
        assert_eq!(a.mode, Some(Mode::Socket));
        assert!(a.strict && a.simulate_cache && a.no_probe && a.no_g3 && !a.record_bodies);
        assert_eq!(a.cache_unit, Some(32));
    }

    #[test]
    fn parses_the_pv18_flags() {
        let a = args("--strict deepseek --strict thinking-binding --strict dialect --strict siwc --dialect kimi \
                      --omit-call-ids --conformance-responder --socket-provider acme --socket-provider zed --oauth \
                      --oauth-issuer http://127.0.0.1:9 --oauth-access-ttl 301 --oauth-require-bearer \
                      --server vllm --server-model m1 --server-model m2 --server-context 65536")
        .unwrap();
        assert!(a.strict && a.strict_binding && a.strict_dialect && a.strict_siwc);
        assert!(a.omit_call_ids && a.conformance_responder && a.oauth_require_bearer);
        assert_eq!(a.dialect.as_deref(), Some("kimi"));
        assert_eq!(a.socket_providers, vec!["acme", "zed"]);
        let o = a.oauth.unwrap();
        assert_eq!(
            (o.issuer.as_deref(), o.access_ttl_s),
            (Some("http://127.0.0.1:9"), 301)
        );
        let s = a.server.unwrap();
        assert_eq!(
            (s.kind, s.models.len(), s.context),
            (ServerKind::Vllm, 2, Some(65536))
        );
        // Flag order does not matter for the server's model list.
        let b = args("--server-model m1 --server ollama").unwrap();
        assert_eq!(b.server.unwrap().models, vec!["m1"]);
    }

    #[test]
    fn rejects_bad_pv18_flags() {
        assert!(args("--dialect nope").is_err());
        assert!(args("--server lmstudio").is_err());
        assert!(args("--server-context 5").is_err(), "needs --server");
        assert!(args("--oauth-require-bearer").is_err(), "needs --oauth");
        assert!(args("--oauth-access-ttl soon").is_err());
    }

    #[test]
    fn rejects_bad_flags() {
        assert!(args("--strict anthropic").is_err());
        assert!(args("--mode both").is_err());
        assert!(args("--cache-unit-tokens 0").is_err());
        assert!(args("--listen").is_err());
        assert!(args("--frobnicate").is_err());
    }
}
