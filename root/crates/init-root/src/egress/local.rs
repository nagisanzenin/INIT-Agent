//! Providers v2 PV-16 (docs/providers-v2.md §3.5.5): the LOCAL class, loopback LLM servers the owner registers.
//! A `kind = "local"` entry is exactly `127.0.0.1:<port>` or `[::1]:<port>` over plain HTTP, and only the inference
//! paths of its server kind are routed, so a keyless server's management endpoints are never reachable through the
//! egress. `init-root local add` probes the server from the owner's process (never from the zone): the exposure
//! check, the fingerprint, the context (with Ollama's derived model), and a $0 tool-call conformance probe; then it
//! appends the entry to the charter and applies it. `local scan` and `local remove`; `doctor` re-runs the exposure check.

use super::classes::{Auth, Model, Provider};
use super::registry::{self, Gate, Reg, Rt};
use crate::charter::{Finding, err};
use crate::install::Paths;
use crate::util;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;
use toml::Value as T;

/// Server kinds: (id, default port, dialect, serves Responses and Messages too).
pub const KINDS: [(&str, u16, &str, bool); 9] = [("ollama", 11434, "ollama", true), ("llama-server", 8080, "llama-server", true),
    ("vllm", 8000, "vllm", true), ("sglang", 30000, "sglang", false), ("lmstudio", 1234, "lmstudio", true), ("mlx-lm", 8080, "mlx-lm", false),
    ("jan", 1337, "jan", false), ("localai", 8080, "localai", false), ("openai-compatible", 8080, "generic", false)];
/// The context floor: below it, silent truncation corrupts tool loops (§3.5.5).
pub const CONTEXT_FLOOR: u64 = 32_768;
/// The conformance probe's case (lane DIA's set, docs/testing.md §3.4.10): two calls in one answer.
const PROBE: &str = "[init:conformance parallel] In one response, call bash with command `ls` and read with path `README.md` in parallel. \
    After the results, answer `parallel done`.";

fn kind(server: &str) -> Option<&'static (&'static str, u16, &'static str, bool)> {
    KINDS.iter().find(|k| k.0 == server)
}

/// LOC-01: `127.0.0.1:<port>` or `[::1]:<port>`, literally: never a hostname, `localhost`, `0.0.0.0` or a LAN address.
pub fn endpoint_ok(s: &str) -> bool {
    s.rsplit_once(':').is_some_and(|(h, p)| matches!(h, "127.0.0.1" | "[::1]") && p.parse::<u16>().is_ok_and(|n| n > 0 && n.to_string() == p))
}

/// The server kind's (method, path) allowlist (§3.5.5): chat, plus Responses and Messages where it serves them, and the
/// model list. Model management, slots, tools, adapters and admin paths have no route, so they are `class.path`.
pub fn routes(server: &str) -> Vec<Rt> {
    let k = kind(server).copied().unwrap_or(("", 0, "generic", false));
    let mut apis = vec!["chat_completions"];
    if k.3 {
        apis.extend(["responses", "messages"]);
    }
    let mut out: Vec<Rt> = apis.iter().flat_map(|a| registry::api_routes(a, Some(k.2)).into_iter().take(1))
        .map(|r| Rt { path: format!("v1/{}", r.path), ..r }).collect();
    out.push(Rt { method: "GET".into(), path: "v1/models".into(), query: None, billed: false, api: None, family: super::tap::Family::None, dialect: None, auth: None });
    out
}

/// C20 for a `kind = "local"` entry (§3.5.5): server, endpoint, api, auth `none` or `bearer`, and each model's context
/// (at least the floor) and output limit. Local models cost no money (`billing = "local"`); their limits are the class's.
pub fn entry(t: &toml::Table, _test: bool, k: &dyn Fn(&str) -> String, e: &mut Vec<Finding>) -> Option<Provider> {
    let s = |f: &str| t.get(f).and_then(T::as_str);
    let n = e.len();
    let Some(sk) = s("server").and_then(kind) else {
        e.push(err(&k("server"), "C20", format!("one of {}", KINDS.map(|x| x.0).join(", "))));
        return None;
    };
    let endpoint = s("endpoint").filter(|x| endpoint_ok(x)).unwrap_or_else(|| {
        e.push(err(&k("endpoint"), "C20", "charter.local_endpoint: exactly 127.0.0.1:<port> or [::1]:<port> (no hostname, no localhost, no 0.0.0.0, no LAN address)"));
        ""
    });
    let api = s("api").unwrap_or("chat_completions");
    if !(api == "chat_completions" || (sk.3 && matches!(api, "responses" | "messages"))) {
        e.push(err(&k("api"), "C20", format!("{} serves chat_completions{}", sk.0, if sk.3 { ", responses and messages" } else { " only" })));
    }
    let auth = s("auth").unwrap_or("none");
    if !matches!(auth, "none" | "bearer") {
        e.push(err(&k("auth"), "C20", "\"none\" or \"bearer\" (with a key the owner sets for this provider)"));
    }
    for f in ["params", "base_url", "price", "data_collection", "geo"].into_iter().filter(|f| t.contains_key(*f)) {
        e.push(err(&k(f), "C20", "is not a key of a local provider"));
    }
    let mut models = BTreeMap::new();
    for (m, v) in t.get("models").and_then(T::as_table).into_iter().flatten() {
        let mk = k(&format!("models.{m}"));
        let Some((lvl, _, _)) = registry::model_entry(m, v, &mk, &["context", "max_out"], e) else { continue };
        let (ctx, out) = (v.get("context").and_then(T::as_integer).unwrap_or(0), v.get("max_out").and_then(T::as_integer).unwrap_or(0));
        if ctx < CONTEXT_FLOOR as i64 || out <= 0 || out >= ctx {
            e.push(err(&mk, "C20", format!("needs context ≥ {CONTEXT_FLOOR} (the server's, set explicitly) and 0 < max_out < context")));
            continue;
        }
        let md = Model { min_level: lvl, input: 0, cache_read: 0, cache_write: 0, cache_write_1h: 0, output: 0, reserve_out: out as u64 };
        models.insert(m.clone(), Gate { md, row: None, owner: true, off: None, only: Vec::new(), cap: (0, 0), apis: Vec::new() });
    }
    if e.len() > n {
        return None;
    }
    let dialect = s("dialect").unwrap_or(sk.2).to_string();
    Some(Provider { host: endpoint.into(), base_path: String::new(), auth: Auth::Bearer, api: None, local: true, no_auth: auth == "none", routes: routes(sk.0),
        params: Default::default(), reg: Some(Box::new(Reg { kind: "local".into(), auth: auth.into(), dialect: Some(dialect), models, data_collection: false, server: Some(sk.0.into()), geo: Vec::new() })) })
}

// ------------------------------------------------------------------------------------------------ probes (owner process)

fn agent(secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder().proxy(None).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false)
        .user_agent(format!("init-root/{}", crate::install::VERSION)).timeout_global(Some(Duration::from_secs(secs))).build().into()
}

/// One loopback request: (status, body as JSON or Null). Never a redirect, never another host.
fn call(endpoint: &str, method: &str, path: &str, body: Option<&Value>, secs: u64) -> Result<(u16, Value), String> {
    let url = format!("http://{endpoint}/{path}");
    let r = match body {
        Some(b) => agent(secs).post(&url).header("content-type", "application/json").send(b.to_string().as_bytes()),
        None if method == "GET" => agent(secs).get(&url).call(),
        None => return Err("a POST needs a body".into()),
    };
    let mut r = r.map_err(|e| format!("{method} {url}: {e}"))?;
    let text = r.body_mut().read_to_string().unwrap_or_default();
    Ok((r.status().as_u16(), serde_json::from_str(&text).unwrap_or(Value::String(text))))
}

/// LOC-06: what `GET v1/models` says the server is (`owned_by`); the kind is never guessed from the port.
pub fn fingerprint(v: &Value) -> Option<&'static str> {
    let data = v["data"].as_array().filter(|_| v["object"] == "list")?;
    let owner = data.iter().filter_map(|m| m["owned_by"].as_str()).next().unwrap_or("");
    Some(match owner { "library" => "ollama", "llamacpp" => "llama-server", "vllm" => "vllm", _ => "openai-compatible" })
}

/// LOC-07: the host's non-loopback addresses on which `port` accepts a connection (a server bound beyond loopback).
pub fn exposed(port: u16, addrs: &[IpAddr]) -> Vec<SocketAddr> {
    addrs.iter().map(|a| SocketAddr::new(*a, port)).filter(|a| TcpStream::connect_timeout(a, Duration::from_millis(500)).is_ok()).collect()
}

/// The context the server reports for `model` (LOC-04): Ollama's model parameters (`num_ctx`), llama-server's
/// `default_generation_settings.n_ctx`, vLLM's `max_model_len`; None when the kind reports none.
fn reported(endpoint: &str, server: &str, model: &str, models: &Value) -> Result<Option<u64>, String> {
    Ok(match server {
        "ollama" => {
            let (st, v) = call(endpoint, "POST", "api/show", Some(&json!({"model": model})), 10)?;
            let p = v["parameters"].as_str().unwrap_or("");
            let n = p.lines().find_map(|l| l.trim().strip_prefix("num_ctx").map(|x| x.trim().parse::<u64>().ok())).flatten();
            if st != 200 { return Err(format!("POST api/show answered {st}")) }
            n
        }
        "llama-server" => call(endpoint, "GET", "props", None, 10)?.1["default_generation_settings"]["n_ctx"].as_u64(),
        "vllm" => models["data"].as_array().into_iter().flatten().find(|m| m["id"] == model).and_then(|m| m["max_model_len"].as_u64()),
        _ => None,
    })
}

/// LOC-08: the $0 tool-call probe on the chat route: a native answer calls `bash` and `read` in one response.
fn conformance(endpoint: &str, model: &str, max_out: u64) -> Result<(), String> {
    let tool = |n: &str, p: &str| json!({"type": "function", "function": {"name": n, "description": format!("{n} a {p}"),
        "parameters": {"type": "object", "properties": {p: {"type": "string"}}, "required": [p]}}});
    let req = json!({"model": model, "max_tokens": max_out.min(4096), "stream": true, "stream_options": {"include_usage": true},
        "messages": [{"role": "user", "content": PROBE}], "tools": [tool("bash", "command"), tool("read", "path")]});
    let (st, v) = call(endpoint, "POST", "v1/chat/completions", Some(&req), 300)?;
    let text = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
    let names: Vec<String> = text.lines().filter_map(|l| serde_json::from_str::<Value>(l.strip_prefix("data:")?.trim()).ok())
        .flat_map(|c| c["choices"][0]["delta"]["tool_calls"].as_array().cloned().unwrap_or_default())
        .filter_map(|c| c["function"]["name"].as_str().map(String::from)).collect();
    match (st, names.iter().any(|n| n == "bash") && names.iter().any(|n| n == "read")) {
        (200, true) => Ok(()),
        (200, false) => Err(format!("the model answered without native tool calls (calls seen: {names:?})")),
        (st, _) => Err(format!("the chat route answered {st}")),
    }
}

// ------------------------------------------------------------------------------------------------ the CLI

fn opt(a: &[String], name: &str) -> Option<String> {
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1)).cloned()
}

fn ask(yes: bool, q: &str) -> Result<(), (u8, String)> {
    if yes {
        return Ok(());
    }
    if !crate::sys::isatty(0) {
        return Err((2, "not a TTY: pass --yes".into()));
    }
    eprint!("{q} [y/N] ");
    let mut s = String::new();
    let ok = std::io::stdin().read_line(&mut s).is_ok() && matches!(s.trim(), "y" | "Y" | "yes");
    if ok { Ok(()) } else { Err((1, "not changed".into())) }
}

/// Writes the new charter text after `charter check`'s rules pass, applies it, and puts the old text back on failure.
fn rewrite(p: &Paths, old: &str, new: &str) -> Result<Value, (u8, String)> {
    crate::charter::parse(new, &p.ctx()).map_err(|fs| (2, fs.iter().filter(|f| !f.warn).map(ToString::to_string).collect::<Vec<_>>().join("\n")))?;
    let path = p.r("charter.toml");
    util::write_atomic(&path, new.as_bytes(), 0o600).map_err(|e| (1, e.to_string()))?;
    crate::cli::apply_own_charter(p).inspect_err(|_| drop(util::write_atomic(&path, old.as_bytes(), 0o600)))
}

/// `init-root local add|scan|remove` (providers-v2.md §4.5).
pub fn cli(p: &Paths, a: Vec<String>) -> u8 {
    let w = |i: usize| a.get(i).map(String::as_str).filter(|x| !x.starts_with("--"));
    let r = match (w(1), w(2)) {
        (Some("add"), Some(id)) => add(p, id, &a),
        (Some("scan"), _) => Ok(scan(&KINDS.map(|k| k.1))),
        (Some("remove"), Some(id)) => remove(p, id, a.iter().any(|x| x == "--yes")),
        _ => Err((64, "usage: init-root local add <id> --server <kind> --endpoint <ip:port> --model <name> --context <n> [--max-out N] [--api A] \
            [--key] [--accept-probe-failure] [--yes] · local scan · local remove <id> [--yes]".into())),
    };
    match r {
        Ok(v) => { println!("{}", util::icj(&v).unwrap_or_default()); 0 }
        Err((c, m)) => { eprintln!("init-root: {m}"); c }
    }
}

/// What `local add` learned from the server, before anything is written.
#[derive(Debug, PartialEq)]
pub struct Probed {
    /// The model to register: the owner's, or Ollama's derived model with the context baked in.
    pub model: String,
    /// The context the server reports (None: the kind reports none, `ctx_known = false`).
    pub ctx: Option<u64>,
    /// The conformance probe: Err(reason) when the model does not call tools natively.
    pub tools: Result<(), String>,
}

/// The probes of `local add`, in the owner's process, against `endpoint` only (LOC-04…08): the exposure check over
/// `addrs`, the fingerprint, the model's presence, the context (with Ollama's derived model, after `yes`), and the
/// conformance probe.
pub fn probe(server: &str, endpoint: &str, model: &str, context: u64, max_out: u64, addrs: &[IpAddr], yes: bool) -> Result<Probed, (u8, String)> {
    let sk = kind(server).ok_or_else(|| (2, format!("--server: one of {}", KINDS.map(|x| x.0).join(", "))))?;
    if !endpoint_ok(endpoint) || model.is_empty() || context < CONTEXT_FLOOR || max_out == 0 || max_out >= context {
        return Err((2, format!("needs --endpoint 127.0.0.1:<port> or [::1]:<port>, --model, --context ≥ {CONTEXT_FLOOR} and 0 < --max-out < --context")));
    }
    let port: u16 = endpoint.rsplit_once(':').and_then(|x| x.1.parse().ok()).unwrap_or(0);
    if let Some(x) = exposed(port, addrs).first() {
        return Err((2, format!("local_exposed: {server} also answers on {x}, beyond loopback; bind it to {endpoint} only, then run this again")));
    }
    let (st, models) = call(endpoint, "GET", "v1/models", None, 10).map_err(|m| (1, m))?;
    let seen = fingerprint(&models).filter(|_| st == 200);
    if seen.is_none() || (seen != Some(sk.0) && matches!(sk.0, "ollama" | "llama-server" | "vllm")) {
        return Err((1, format!("{endpoint} answers GET v1/models as {}, not as {server}", seen.unwrap_or("no model server"))));
    }
    if !models["data"].as_array().into_iter().flatten().any(|m| m["id"] == model) {
        return Err((1, format!("{endpoint} serves no model {model:?} (GET v1/models)")));
    }
    let mut name = model.to_string();
    let mut ctx = reported(endpoint, sk.0, &name, &models).map_err(|m| (1, m))?;
    if sk.0 == "ollama" && ctx.is_none_or(|c| c < context) {
        // Ollama's OpenAI path ignores context settings: an owner-run derived model carries it (§3.5.5, lane D W-B-43/44)
        name = format!("init-{}-ctx{}k", model.replace([':', '/'], "-"), context / 1024);
        ask(yes, &format!("create the Ollama model {name} from {model} with num_ctx {context}?"))?;
        let req = json!({"model": name, "from": model, "parameters": {"num_ctx": context}, "stream": false});
        match call(endpoint, "POST", "api/create", Some(&req), 120).map_err(|m| (1, m))? {
            (200, _) => ctx = reported(endpoint, "ollama", &name, &models).map_err(|m| (1, m))?,
            (st, _) => return Err((1, format!("POST api/create answered {st}"))),
        }
    }
    if let Some(c) = ctx.filter(|c| *c < context) {
        return Err((1, format!("local_ctx_mismatch: the server runs {name} with a {c}-token context, below the declared {context}")));
    }
    Ok(Probed { tools: conformance(endpoint, &name, max_out), model: name, ctx })
}

fn add(p: &Paths, id: &str, a: &[String]) -> Result<Value, (u8, String)> {
    let (yes, accept) = (a.iter().any(|x| x == "--yes"), a.iter().any(|x| x == "--accept-probe-failure"));
    let num = |k: &str| opt(a, k).map(|c| c.parse::<u64>().map_err(|_| (2, format!("{k} takes a number"))));
    let context = num("--context").ok_or_else(|| (2, "--context <n>: the context the server runs the model with".to_string()))??;
    let max_out = num("--max-out").transpose()?.unwrap_or((context / 4).min(32_768));
    let (server, endpoint, api) = (opt(a, "--server").unwrap_or_default(), opt(a, "--endpoint").unwrap_or_default(), opt(a, "--api").unwrap_or_else(|| "chat_completions".into()));
    if !crate::providers::provider_id_ok(id) {
        return Err((2, "the id matches ^[a-z][a-z0-9_-]{0,31}$".into()));
    }
    let src = std::fs::read_to_string(p.r("charter.toml")).map_err(|e| (1, e.to_string()))?;
    if toml::from_str::<toml::Table>(&src).ok().is_some_and(|t| t.get("providers").and_then(|x| x.get(id)).is_some()) {
        return Err((2, format!("charter.toml already has [providers.{id}] (remove it first: {})", p.cmd(&format!("local remove {id}")))));
    }
    eprintln!("Turn off the server's own tools, agent mode and admin endpoints (llama-server --tools, VLLM_SERVER_DEV_MODE, Jan's MCP): \
        INIT never routes to them, but other programs on this computer could use them.");
    let pr = probe(&server, &endpoint, &opt(a, "--model").unwrap_or_default(), context, max_out, &crate::sys::interface_addrs(), yes)?;
    if let Err(why) = &pr.tools {
        eprintln!("init-root: the tool-call probe failed ({why}); {} is registered{}", pr.model, if accept { " (--accept-probe-failure)" } else { " but not selectable as the default" });
    }
    let rec = json!({"api": api, "at": util::rfc3339(util::now_ms()), "context": context, "ctx_known": pr.ctx.is_some(), "endpoint": endpoint,
        "model": pr.model, "probe": pr.tools.as_ref().err(), "server": server, "tool_calling": if pr.tools.is_ok() || accept { "ok" } else { "failed" }, "v": 1});
    let auth = if a.iter().any(|x| x == "--key") { "bearer" } else { "none" };
    let full = toml::from_str::<toml::Table>(&src).ok().and_then(|t| t.get("sandbox")?.get("allow_full")?.as_bool()).unwrap_or(true);
    if auth == "bearer" && full {
        eprintln!("init-root: with full access (sandbox.allow_full) the Root does not send a local server's key, so this provider's requests are refused \
            until you run the server without a key or set sandbox.allow_full = false (the agent could listen on the port and receive the key).");
    }
    let block = format!("\n[providers.{id}]   # added by local add\nkind = \"local\"\nserver = \"{server}\"\nendpoint = \"{endpoint}\"\napi = \"{api}\"\n\
        auth = \"{auth}\"\nmodels = {{ {} = {{ min_level = 0, context = {context}, max_out = {max_out} }} }}\n", serde_json::to_string(&pr.model).unwrap_or_default());
    eprintln!("charter.toml gets:{block}");
    ask(yes, "apply?")?;
    let applied = rewrite(p, &src, &format!("{src}{block}"))?;
    let dir = p.r("local");
    let text = format!("{}\n", util::icj(&rec).map_err(|e| (1, e.to_string()))?);
    std::fs::create_dir_all(&dir).and_then(|_| util::write_atomic(&dir.join(format!("{id}.json")), text.as_bytes(), 0o600)).map_err(|e| (1, e.to_string()))?;
    Ok(json!({"applied": applied, "local": rec}))
}

/// `local scan`: a read-only `GET v1/models` on loopback at each known default port, and what answers there.
pub fn scan(ports: &[u16]) -> Value {
    let mut ports = ports.to_vec();
    ports.sort_unstable();
    ports.dedup();
    let found: Vec<Value> = ports.iter().filter_map(|port| {
        let ep = format!("127.0.0.1:{port}");
        let (st, v) = call(&ep, "GET", "v1/models", None, 2).ok()?;
        let ids: Vec<&str> = v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str()).collect();
        Some(json!({"answers_as": fingerprint(&v).filter(|_| st == 200), "endpoint": ep, "kinds_on_this_port": KINDS.iter().filter(|k| k.1 == *port).map(|k| k.0).collect::<Vec<_>>(), "models": ids}))
    }).collect();
    json!({"found": found})
}

/// Removes the `[providers.<id>]` entry `local add` appended (its own lines only) and applies the charter.
fn remove(p: &Paths, id: &str, yes: bool) -> Result<Value, (u8, String)> {
    let src = std::fs::read_to_string(p.r("charter.toml")).map_err(|e| (1, e.to_string()))?;
    let head = format!("[providers.{id}]");
    let lines: Vec<&str> = src.split_inclusive('\n').collect();
    let at = lines.iter().position(|l| l.trim_start().starts_with(&head)).ok_or_else(|| (2, format!("charter.toml has no {head}")))?;
    let end = lines[at + 1..].iter().position(|l| l.trim_start().starts_with('[') && !l.trim_start().starts_with(&format!("[providers.{id}."))).map_or(lines.len(), |i| at + 1 + i);
    let start = if at > 0 && lines[at - 1].trim().is_empty() { at - 1 } else { at }; // the blank line `add` put before it
    let new: String = lines[..start].concat() + &lines[end..].concat();
    let (mut want, got): (toml::Table, toml::Table) = (toml::from_str(&src).map_err(|e| (2, e.to_string()))?, toml::from_str(&new).map_err(|e| (2, e.to_string()))?);
    let gone = want.get_mut("providers").and_then(|t| t.as_table_mut()).and_then(|t| t.remove(id));
    if want.get("providers").and_then(T::as_table).is_some_and(toml::Table::is_empty) {
        want.remove("providers");
    }
    if gone.as_ref().and_then(|g| g.get("kind")).and_then(T::as_str) != Some("local") || got != want {
        return Err((2, format!("{head} is not a local provider this command can remove safely; edit charter.toml by hand")));
    }
    eprintln!("charter.toml loses:\n{}", lines[at..end].concat());
    ask(yes, "apply?")?;
    let applied = rewrite(p, &src, &new)?;
    let _ = std::fs::remove_file(p.r(&format!("local/{id}.json")));
    Ok(json!({"applied": applied, "removed": id}))
}

/// `init-root doctor`: the exposure check of every registered LOCAL server (LOC-07): one that also answers beyond
/// loopback is reported `local_exposed` (anyone on the LAN can reach its unauthenticated management endpoints).
pub fn doctor(p: &Paths) -> Value {
    let ch = crate::charter::load(&p.r("state/charter.active.toml"), &p.ctx()).map(|l| l.ch);
    let addrs = crate::sys::interface_addrs();
    let checks: Vec<Value> = ch.iter().flat_map(|c| c.providers.iter()).filter(|(_, t)| t.get("kind").and_then(T::as_str) == Some("local")).map(|(id, t)| {
        let port = t.get("endpoint").and_then(T::as_str).and_then(|e| e.rsplit_once(':')).and_then(|x| x.1.parse().ok()).unwrap_or(0);
        let on: Vec<String> = exposed(port, &addrs).iter().map(ToString::to_string).collect();
        json!({"id": id, "local_exposed": !on.is_empty(), "on": on, "server": t.get("server").and_then(T::as_str)})
    }).collect();
    json!({"local": checks, "non_loopback_addresses": addrs.len()})
}
