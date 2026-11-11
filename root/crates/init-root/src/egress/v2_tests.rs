//! PV-05 tests (docs/providers-v2.md §8): EV2-01…14; schema 1 routed exactly as v0.5.6 routed it (a v0.5.6 charter
//! against a frozen copy of v0.5.6's router); charter schema 2 (C11, C20, C21); the interim catalog price.

use super::classes::{self, Auth, Class};
use super::registry::{self, Rt};
use super::tap::Family;
use super::*;
use crate::catalog::Catalog;
use crate::charter;

// ------------------------------------------------------------------------------------------------ v0.5.6's router

const OLD_PRESETS: [(&str, &str, Auth); 3] = [("deepseek", "api.deepseek.com:443", Auth::Bearer),
    ("anthropic", "api.anthropic.com:443", Auth::XApiKey), ("openai", "api.openai.com:443", Auth::Bearer)];
const OLD_ROUTES: [(&str, &str, &str, bool); 19] = [("deepseek", "POST", "chat/completions", true), ("deepseek", "POST", "beta/chat/completions", true), ("deepseek", "POST", "responses", true),
    ("deepseek", "POST", "anthropic/v1/messages", true), ("deepseek", "GET", "models", false), ("deepseek", "GET", "user/balance", false),
    ("anthropic", "POST", "v1/messages", true), ("anthropic", "POST", "v1/messages/count_tokens", false), ("anthropic", "GET", "v1/models", false),
    ("openai", "POST", "v1/responses", true), ("openai", "POST", "v1/chat/completions", true), ("openai", "GET", "v1/models", false),
    ("", "POST", "chat/completions", true), ("", "POST", "v1/chat/completions", true), ("", "POST", "responses", true), ("", "POST", "v1/responses", true),
    ("", "POST", "v1/messages", true), ("", "GET", "models", false), ("", "GET", "v1/models", false)];

fn old_billed(pid: &str, method: &str, path: &str) -> Option<bool> {
    let p = if OLD_PRESETS.iter().any(|x| x.0 == pid) { pid } else { "" };
    OLD_ROUTES.iter().find(|r| r.0 == p && (method.is_empty() || r.1 == method) && r.2 == path).map(|r| r.3)
}

fn old_api_route(family: Family, method: &str, path: &str) -> Option<bool> {
    let endpoint = match family { Family::Chat => "chat/completions", Family::Responses => "responses", Family::Messages => "messages", Family::Gemini | Family::None => return None };
    ((method.is_empty() || method == "POST") && (path == endpoint || path.strip_prefix("v1/") == Some(endpoint))).then_some(true)
}

/// (class, provider, destination, upstream path, family, metered, the key's header) or the refusal code.
type Got = Result<(String, Option<String>, String, String, Family, bool, Option<Auth>), &'static str>;

/// classes.rs `route` and egress.rs's header choice as v0.5.6-preview shipped them.
fn old_route(classes: &BTreeMap<String, Class>, method: &str, target: &str) -> Got {
    if !target.starts_with('/') {
        return Err("class.destination");
    }
    let (path, query) = target.split_once('?').map_or((target, ""), |(p, q)| (p, q));
    if classes::traversal(path) {
        return Err("class.path");
    }
    let (class, provider, dest, rest) = match path.strip_prefix("/x/") {
        Some(x) => {
            let mut it = x.splitn(3, '/');
            let (cid, host, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
            let c = classes.get(cid).filter(|c| !c.model).ok_or("class.unknown")?;
            (c, None, if host.contains(':') { host.to_string() } else { format!("{host}:443") }, rest)
        }
        None => {
            let (pid, rest) = path[1..].split_once('/').unwrap_or((&path[1..], ""));
            let (c, (pid, p)) = classes.values().filter(|c| c.model).find_map(|c| c.providers.get_key_value(pid).map(|p| (c, p))).ok_or("class.unknown")?;
            (c, Some((pid.as_str(), p)), p.host.clone(), rest)
        }
    };
    if !class.destinations.contains(&dest) {
        return Err("class.destination");
    }
    if !class.methods.iter().any(|m| m == method) {
        return Err("class.method");
    }
    let listed = class.paths.iter().any(|p| p.strip_suffix('*').map_or(p == rest, |pre| rest.starts_with(pre)));
    if !listed || (class.id == "crates" && dest == "static.crates.io:443" && !rest.starts_with("crates/")) {
        return Err("class.path");
    }
    let base = provider.map_or("", |p| p.1.base_path.as_str());
    let q = if query.is_empty() { String::new() } else { format!("?{query}") };
    let metered = match provider {
        Some((pid, p)) => p.api.map_or_else(|| old_billed(pid, method, rest), |f| old_api_route(f, method, rest)).ok_or("class.unmetered")?,
        None => false,
    };
    let family = if metered { provider.and_then(|p| p.1.api).unwrap_or_else(|| Family::of(rest)) } else { Family::None };
    let full = format!("{base}/{rest}{q}");
    let auth = provider.map(|(_, p)| if full.starts_with(&format!("{}/anthropic/", p.base_path)) { Auth::XApiKey } else { p.auth });
    Ok((class.id.clone(), provider.map(|p| p.0.to_string()), dest, full, family, metered, auth))
}

fn new_route(classes: &BTreeMap<String, Class>, method: &str, target: &str) -> Got {
    classes::route(classes, method, target).map(|r| (r.class.id.clone(), r.provider.map(|p| p.0.to_string()), r.dest.clone(), r.path.clone(), r.family,
        r.metered, r.provider.map(|(_, p)| r.rt.and_then(|t| t.auth).unwrap_or(p.auth)))).map_err(|r| r.code)
}

// ------------------------------------------------------------------------------------------------ fixtures

fn cx() -> charter::Ctx<'static> {
    charter::Ctx { root_home: Path::new("/init-egr-no-root-home"), init_home: Path::new("/init-egr-no-init-home"), home: Path::new("/init-egr-no-home") }
}

fn parse(src: &str) -> Result<charter::Charter, Vec<String>> {
    charter::parse(src, &cx()).map(|x| x.0).map_err(|e| e.iter().map(|f| format!("{} {} {}", f.rule, f.key, f.msg)).collect())
}

fn template() -> String {
    charter::template().replace("REPLACE ME: what INIT is for, in your words.", "EGR's test charter")
}

/// A charter as v0.5.6 writes it: the template, then `providers add` for Anthropic, OpenAI, an OpenRouter gateway and a
/// local server (providers.rs `spec` and `charter_add`, unchanged since v0.5.6-preview), optionally on a test mock.
fn v056(mock: Option<&str>) -> String {
    let mut src = template();
    if let Some(m) = mock {
        src = src.replace("destinations = [\"api.deepseek.com:443\"]", &format!("destinations = [\"{m}\"]"))
            .replace("[sandbox]", &format!("[actions.providers.providers.deepseek]\nhost = \"{m}\"\n\n[sandbox]")) + "\n[root]\ntest_mode = true\n";
    }
    let adds = [("anthropic", None, "claude-sonnet-5-5", None), ("openai", None, "gpt-6.1-sol", None),
        ("gateway", Some("https://openrouter.ai/api/v1"), "anthropic/claude-sonnet-5.5", Some("2.00,0.10,10.00")), ("local", None, "qwen3:8b", None)];
    for (preset, url, model, price) in adds.into_iter().filter(|a| mock.is_none() || a.0 != "anthropic") {
        let ch = parse(&src).unwrap();
        let req = crate::providers::AddReq { preset: preset.into(), base_url: url.map(String::from), model: Some(model.into()), price: price.map(String::from),
            ..Default::default() };
        let spec = crate::providers::spec(&req).unwrap();
        src = crate::providers::charter_add(&src, ch.actions["providers"].as_table().unwrap(), &spec).unwrap();
    }
    src
}

/// An egress over these classes and catalog, with a test key for every provider.
pub(super) fn egress(classes: BTreeMap<String, Class>, cat: Catalog) -> Egress {
    let keys = classes.values().flat_map(|c| c.providers.keys()).map(|p| (p.clone(), Arc::new(Secret::new(b"test-k".to_vec())))).collect();
    Egress { root: Weak::new(), rh: PathBuf::new(), ledger: Ledger { dir: PathBuf::new() },
        st: Mutex::new((Cfg { benchmark: Ok(None), classes, keys, key_state: BTreeMap::new(), test_mode: false,
            catalog: Arc::new(catalog::Active { cat, source: "embedded" }), mode: catalog::price::Mode::Conservative, accept: Vec::new(), default: None, allow_full: false },
            Money::new(Limits { day: 1_000_000, total: 1_000_000, reserve: 0, offset_ms: 0 }, 0))),
        level: AtomicI64::new(0), safe: AtomicBool::new(false), panicked: AtomicBool::new(false), inflight: AtomicUsize::new(0),
        open: AtomicUsize::new(0), seq: AtomicU64::new(0), boot: "b".into(), conns: Mutex::new(BTreeMap::new()), agent: upstream(),
        alerted: Mutex::new(BTreeMap::new()), clock: Mutex::new(catalog::price::Clock::default()), mono: std::time::Instant::now(),
        floors: Mutex::new(catalog::floors::Floors::default()), tokens: crate::auth::Tokens::new(std::path::Path::new("/x"), std::path::Path::new("/x"), std::path::Path::new("/x"), true) }
}

/// (url, header kind, reservation) of an admitted request, or (code, demotes).
pub(super) fn admit(e: &Egress, method: &str, target: &str, body: &str, headers: &[(&str, &str)]) -> Result<(String, Option<Auth>, u64), (&'static str, bool)> {
    let h = Head { method: method.into(), target: target.into(), close: true, headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    let mut g = lock(&e.st);
    let (cfg, m) = &mut *g;
    e.check(cfg, m, &h, body.as_bytes(), 0).map(|a| (a.url, a.auth.map(|x| x.0), a.reserved)).map_err(|(_, mut r)| {
        classify(&mut r, false, m);
        (r.code, r.demotes)
    })
}

const CAPS: &str = "status = \"current\"\ncontext = 200000\nmax_out = 64000\ndefault_max_tokens = 32000\ntools = true\nimages = true\n\
    reasoning = \"optional\"\ntier = \"strong\"\nbilling = \"tokens\"\nwire_verified = \"docs\"\nsource_url = \"https://example.com/pricing\"\n";

/// A small catalog with what lane D's data does not have yet: a cloud with params and a host chosen by param, a
/// templated route with a fixed query, a gateway, a third-party row and a disabled one.
fn mini() -> Catalog {
    let row = |k: &str, api: &str, extra: &str, price: &str| format!("[models.\"{k}\"]\napis = [\"{api}\"]\n{CAPS}{extra}\n[models.\"{k}\".price]\n{price}\n");
    let mut s = String::from("schema = 1\nversion = \"2026.11.03.1\"\nverified_through = \"2026-11-02\"\n\n\
        [providers.cloudy]\nkind = \"cloud\"\nparams = [\"region\", \"project\"]\nhost = \"{region}.cloudy.example:443\"\n\
        host_by_param = { region = { eu = \"eu.cloudy.example:443\" } }\nbase_path = \"v1/projects/{project}\"\nauth = [\"bearer\", \"api-key\"]\n\
        dialect = \"kimi\"\ntos = \"allowed\"\ngeo = { regional_endpoint = \"1.10\" }\n\
        routes = [ { method = \"POST\", path = \"models/{model}:streamGenerateContent\", query = \"alt=sse\", api = \"gemini_generate\", meter = \"billed\" },\n\
          { method = \"POST\", path = \"models/{model}/chat\", api = \"chat_completions\", meter = \"billed\" },\n\
          { method = \"POST\", path = \"chat/completions\", api = \"chat_completions\", meter = \"billed\" },\n\
          { method = \"POST\", path = \"models/{model}:countTokens\", meter = \"free\" }, { method = \"GET\", path = \"models\", meter = \"free\" } ]\n\n\
        [providers.gw]\nkind = \"gateway\"\nhost = \"gw.example:443\"\nbase_path = \"api/v1\"\nauth = [\"bearer\"]\ndialect = \"openrouter\"\n\
        account_fee_permille = 55\ntos = \"allowed\"\nroutes = [ { method = \"POST\", path = \"chat/completions\", api = \"chat_completions\", meter = \"billed\" } ]\n\n");
    s += &row("cloudy/m1", "chat_completions", "confidence = \"official\"\nverified_date = \"2026-11-02\"\n",
        "input = \"1.00\"\ncached_input = \"0.10\"\noutput = \"2.00\"\nmultipliers = { \"service_tier:priority\" = \"2.0\" }\n\
        [[models.\"cloudy/m1\".price.tiers]]\nabove_prompt_tokens = 100_000\ninput = \"3.00\"\ncached_input = \"0.30\"\noutput = \"4.00\"\n");
    s += &row("cloudy/g1", "gemini_generate", "confidence = \"official\"\nverified_date = \"2026-11-02\"\n", "input = \"1.00\"\noutput = \"2.00\"\n");
    s += &row("cloudy/u3p", "chat_completions", "confidence = \"3p\"\nverified_date = \"2026-11-02\"\n", "input = \"1.00\"\noutput = \"2.00\"\n");
    s += &row("cloudy/off", "chat_completions", "confidence = \"official\"\nverified_date = \"2026-11-02\"\nenabled = false\nwhy_disabled = \"gone\"\n",
        "input = \"1.00\"\noutput = \"2.00\"\n");
    s += &row("gw/up/m1", "chat_completions", "confidence = \"official\"\nverified_date = \"2026-11-02\"\ngateway = { only = [\"up\"] }\n", "from = \"cloudy/m1\"\n");
    crate::catalog::load(s.as_bytes()).unwrap_or_else(|e| panic!("{}", e.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")))
}

fn schema2(providers: &str) -> String {
    template().replace("schema_version = 1", "schema_version = 2").replace(
        "destinations = [\"api.deepseek.com:443\"]\nmethods = [\"GET\", \"POST\"]\npaths = [\"chat/completions\", \"beta/chat/completions\", \"models\", \"user/balance\"]\n", "")
        .replace("[actions.providers.models.\"deepseek-flash\"]\nmin_level = 0\ninput_musd_per_mtok = 300000\ncache_read_musd_per_mtok = 6000\n\
            output_musd_per_mtok = 1200000\nreserve_output_tokens = 65536\n", "") + providers
}

/// The registry's classes for a charter against a catalog; C20's findings as `rule key`.
fn reg(src: &str, cat: &Catalog) -> (BTreeMap<String, Class>, Vec<String>) {
    reg_on(&template(), src, cat)
}

/// The same on another base charter (a schema-2 one has no built-in DeepSeek preset to collide with).
fn reg_on(base: &str, src: &str, cat: &Catalog) -> (BTreeMap<String, Class>, Vec<String>) {
    let t: toml::Table = toml::from_str(src).unwrap();
    let mut ch = parse(base).unwrap();
    ch.providers = t.get("providers").and_then(toml::Value::as_table).cloned().unwrap_or_default();
    ch.catalog.accept_unverified = t.get("catalog").and_then(|c| c.get("accept_unverified")).and_then(toml::Value::as_array).into_iter().flatten()
        .filter_map(|x| x.as_str().map(String::from)).collect();
    let (cs, f) = registry::classes(&ch, cat);
    (cs, f.iter().map(|f| format!("{} {}: {}", f.rule, f.key, f.msg)).collect())
}

// ------------------------------------------------------------------------------------------------ schema 1, as before

/// EV2-12 and the hard constraint: every request a v0.5.6 charter can see (its deepseek, anthropic and openai
/// presets, an OpenRouter gateway alias and a local alias, on the real hosts and on a test mock) routes to the same
/// class, provider, destination, upstream path, family, metering and key header as v0.5.6's own router decided, or is
/// refused with the same code.
#[test]
fn a_v056_charter_routes_exactly_as_before() {
    let paths: Vec<String> = OLD_ROUTES.iter().map(|r| r.2.to_string()).chain(["embeddings", "fine_tuning/jobs", "v1/embeddings", "chat/completions/x", "", "v1",
        "messages", "models/x", "anthropic/v1/messages/count_tokens", "a/../chat/completions", "chat%2Fcompletions", "v1//messages", "%2e%2e/models",
        "models/{model}:generateContent", "user/balance/x"].map(String::from)).collect();
    // the third charter also lists `anthropic/*`, which the template leaves out: DeepSeek's Anthropic surface, where
    // v0.5.6 sent the route's `x-api-key`, not the provider's bearer
    let listed = |s: String| {
        assert_eq!(s.matches("\npaths = [").count(), 1, "one class path list");
        s.replacen("\npaths = [", "\npaths = [\"anthropic/*\", ", 1)
    };
    for (mock, src) in [(None, v056(None)), (Some("127.0.0.1:4000"), v056(Some("127.0.0.1:4000"))), (None, listed(v056(None)))] {
        let ch = parse(&src).unwrap_or_else(|e| panic!("{e:?}"));
        let cs = registry::classes(&ch, &crate::catalog::embedded()).0;
        assert_eq!(cs, classes::compile(&ch.actions), "a schema-1 charter has no registry entries");
        let (mut n, mut ok) = (0, 0);
        for pid in ["deepseek", "anthropic", "openai", "gateway", "local", "nope"] {
            for m in ["GET", "POST", "HEAD", "PUT", "DELETE"] {
                for p in &paths {
                    for q in ["", "?x=1", "?alt=sse"] {
                        let t = format!("/{pid}/{p}{q}");
                        let (old, new) = (old_route(&cs, m, &t), new_route(&cs, m, &t));
                        assert_eq!(new, old, "{m} {t} (mock {mock:?})");
                        (n, ok) = (n + 1, ok + usize::from(old.is_ok()));
                    }
                }
            }
        }
        for (m, t) in [("GET", "/x/crates/index.crates.io/se/rd/serde"), ("GET", "/x/crates/static.crates.io/crates/a/a-1.crate"), ("GET", "/x/crates/static.crates.io/x"),
            ("POST", "/x/crates/index.crates.io/x"), ("GET", "/x/providers/api.deepseek.com/models"), ("GET", "http://example.com/x"), ("CONNECT", "example.com:443")] {
            assert_eq!(new_route(&cs, m, t), old_route(&cs, m, t), "{m} {t}");
        }
        if src.contains("\"anthropic/*\"") {
            assert_eq!(new_route(&cs, "POST", "/deepseek/anthropic/v1/messages").map(|r| r.6), Ok(Some(Auth::XApiKey)), "DeepSeek's Anthropic surface");
        }
        assert!(n > 2_000 && ok >= 30, "the matrix forwards real routes: {ok} of {n}");
    }
}

/// The same v0.5.6 charter through the whole admission: the same upstream URL, key header and reservation for each
/// provider, and `ceilings.json`'s model table as before.
#[test]
fn a_v056_charter_admits_and_reserves_as_before() {
    let ch = parse(&v056(None)).unwrap();
    let cs = registry::classes(&ch, &crate::catalog::embedded()).0;
    let e = egress(cs.clone(), crate::catalog::embedded());
    let cases = [("/deepseek/chat/completions", r#"{"model":"deepseek-flash","max_tokens":100}"#, "https://api.deepseek.com/chat/completions", Auth::Bearer),
        ("/anthropic/v1/messages", r#"{"model":"claude-sonnet-5-5","max_tokens":100}"#, "https://api.anthropic.com/v1/messages", Auth::XApiKey),
        ("/openai/v1/responses", r#"{"model":"gpt-6.1-sol","max_output_tokens":100,"store":false}"#, "https://api.openai.com/v1/responses", Auth::Bearer),
        ("/gateway/chat/completions", r#"{"model":"anthropic/claude-sonnet-5.5","max_tokens":100}"#, "https://openrouter.ai/api/v1/chat/completions", Auth::Bearer)];
    for (t, body, url, auth) in cases {
        let md = &cs["providers"].models[&serde_json::from_str::<Value>(body).unwrap()["model"].as_str().unwrap().to_string()];
        let want = money::reservation(body.len() as u64, Some(100), md).0;
        assert_eq!(admit(&e, "POST", t, body, &[]), Ok((url.to_string(), Some(auth), want)), "{t}");
    }
    let local = admit(&e, "POST", "/local/chat/completions", r#"{"model":"qwen3:8b","max_tokens":100}"#, &[]).unwrap();
    assert_eq!((local.0.as_str(), local.1), ("http://127.0.0.1:11434/v1/chat/completions", None));
    let mut old = Vec::new();
    for c in cs.values().filter(|c| c.model) {
        for (p, (id, md)) in c.providers.keys().flat_map(|p| c.models.iter().map(move |x| (p, x))) {
            old.push(json!({"input_musd_per_mtok": md.input, "min_level": md.min_level, "model": id, "output_musd_per_mtok": md.output, "provider": p,
                "routable": md.min_level == 0 && c.enabled}));
        }
    }
    // PV-04 adds keys to each row (billing, window, priced_by, …); v0.5.6's keys keep v0.5.6's values
    let keys = ["input_musd_per_mtok", "min_level", "model", "output_musd_per_mtok", "provider", "routable"];
    let now: Vec<Value> = e.ceilings()["models"].as_array().unwrap().iter()
        .map(|m| Value::Object(keys.iter().map(|k| (k.to_string(), m[*k].clone())).collect())).collect();
    assert_eq!(json!(now), json!(old), "ceilings.json's model table is v0.5.6's");
    let eff = charter::effective(&ch);
    assert!(["providers", "meter", "catalog"].iter().all(|k| eff.get(*k).is_none()), "a schema-1 charter keeps its digest");
}

// ------------------------------------------------------------------------------------------------ registry and templates

/// EV2-01, EV2-02, EV2-11: params expand into an exact host (a host chosen by param, else the template) and base path;
/// a templated route takes its model from the path (`%3A` decoded, `%2F` refused), its fixed query exactly; a body
/// model must equal the path's; an injected param never compiles.
#[test]
fn params_templates_and_fixed_queries() {
    let cat = mini();
    let src = |region: &str, project: &str| format!("[providers.cloudy]\nparams = {{ region = \"{region}\", project = \"{project}\" }}\n\
        models = {{ \"m1\" = 0, \"g1\" = 0, \"a:b\" = {{ min_level = 0, catalog = \"m1\" }} }}\n");
    let (cs, f) = reg(&src("us-east-1", "p7"), &cat);
    assert!(f.is_empty(), "{f:?}");
    let p = &cs["providers"].providers["cloudy"];
    assert_eq!((p.host.as_str(), p.base_path.as_str()), ("us-east-1.cloudy.example:443", "/v1/projects/p7"));
    assert_eq!(p.reg.as_ref().unwrap().geo, ["regional_endpoint"]);
    assert_eq!(reg(&src("eu", "p7"), &cat).0["providers"].providers["cloudy"].host, "eu.cloudy.example:443", "host_by_param");
    for (region, project) in [("us-east-1.evil.com", "p7"), ("us-east-1", "../x"), ("us/east", "p7"), ("", "p7"), ("-x", "p7"), ("US", "p7"), ("a:443", "p")] {
        let (cs, f) = reg(&src(region, project), &cat);
        assert!(!cs["providers"].providers.contains_key("cloudy") && f.iter().any(|x| x.contains("params.")), "{region} {project}: {f:?}");
    }
    assert!(reg("[providers.cloudy]\nparams = { region = \"us\" }\nmodels = { \"m1\" = 0 }\n", &cat).1.iter().any(|x| x.contains("needs param \"project\"")));
    assert!(reg("[providers.cloudy]\nparams = { region = \"us\", project = \"p\", zone = \"z\" }\nmodels = { \"m1\" = 0 }\n", &cat).1.iter().any(|x| x.contains("params.zone")));
    let r = |m: &str, t: &str| classes::route(&cs, m, t).map(|r| (r.path, r.model, r.metered, r.family)).map_err(|r| r.code);
    let stream = "/cloudy/models/g1:streamGenerateContent";
    assert_eq!(r("POST", &format!("{stream}?alt=sse")), Ok(("/v1/projects/p7/models/g1:streamGenerateContent?alt=sse".into(), Some("g1".into()), true, Family::Gemini)));
    for t in [format!("{stream}?alt=json"), stream.to_string(), format!("{stream}?alt=sse&x=1"), "/cloudy/models/g1:generateContent".into(), "/cloudy/models/g1:streamGenerateContent/x?alt=sse".into()] {
        assert_eq!(r("POST", &t), Err("class.path"), "{t}");
    }
    assert_eq!(r("POST", "/cloudy/models/a%3Ab/chat").map(|x| x.1), Ok(Some("a:b".into())));
    assert_eq!(r("POST", "/cloudy/models/a%3ab/chat").map(|x| x.1), Ok(Some("a:b".into())));
    for t in ["/cloudy/models/a%2Fb/chat", "/cloudy/models/a:b/chat", "/cloudy/models/a%41/chat", "/cloudy/models//chat", "/cloudy/models/a b/chat", "/cloudy/chat/completions?x=1"] {
        assert_eq!(r("POST", t), Err("class.path"), "{t}");
    }
    assert_eq!(r("GET", "/cloudy/models/m1/chat"), Err("class.method"));
    assert_eq!(r("GET", "/cloudy/models?pageSize=5").map(|x| (x.0, x.2)), Ok(("/v1/projects/p7/models?pageSize=5".into(), false)), "a GET keeps its query");
    let e = egress(cs, cat);
    let ok = admit(&e, "POST", "/cloudy/models/m1/chat", r#"{"model":"m1","max_tokens":10}"#, &[]);
    assert_eq!(ok.as_ref().map(|x| (x.0.as_str(), x.1)), Ok(("https://us-east-1.cloudy.example/v1/projects/p7/models/m1/chat", Some(Auth::Bearer))));
    assert_eq!(admit(&e, "POST", "/cloudy/models/m1/chat", r#"{"max_tokens":10}"#, &[]).map(|x| x.0), Ok(ok.unwrap().0), "the path names the model");
    assert_eq!(admit(&e, "POST", "/cloudy/models/m1/chat", r#"{"model":"g1","max_tokens":10}"#, &[]), Err(("class.model", true)), "EV2-02");
    // both models are served on this route, so only the body ≠ path rule refuses this one (g1 above is also Gemini-only)
    assert_eq!(admit(&e, "POST", "/cloudy/models/a%3Ab/chat", r#"{"model":"m1","max_tokens":10}"#, &[]), Err(("class.model", true)), "EV2-02, both served");
    assert_eq!(admit(&e, "POST", "/cloudy/models/a%3Ab/chat", r#"{"model":"a:b","max_tokens":10}"#, &[]).map(|x| x.1), Ok(Some(Auth::Bearer)), "a deployment name");
    assert_eq!(admit(&e, "POST", "/cloudy/models/zz/chat", r#"{"max_tokens":10}"#, &[]), Err(("class.model", true)));
    // CAT-10: PV-04's meter parses generateContent usage, so the Gemini route passes the parser check (Family::Gemini);
    // v0.6.0 (FOLLOW): the cap is generationConfig.maxOutputTokens (INT-B found every generationConfig refused), under the
    // Root's cap forwarded and held for, over it refused
    let gemini = |cap: u64| format!(r#"{{"contents":[{{"role":"user","parts":[{{"text":"hi"}}]}}],"generationConfig":{{"maxOutputTokens":{cap}}}}}"#);
    let (url, auth, held) = admit(&e, "POST", &format!("{stream}?alt=sse"), &gemini(10), &[]).unwrap();
    assert_eq!((url.as_str(), auth), ("https://us-east-1.cloudy.example/v1/projects/p7/models/g1:streamGenerateContent?alt=sse", Some(Auth::Bearer)));
    assert!(held > 0 && admit(&e, "POST", &format!("{stream}?alt=sse"), &gemini(10_000), &[]).unwrap().2 > held, "the hold follows the cap: {held}");
    assert_eq!(admit(&e, "POST", &format!("{stream}?alt=sse"), &gemini(money::MAX_OUT_TOKENS + 1), &[]), Err(("request.output_limit", false)));
    assert_eq!(admit(&e, "POST", "/cloudy/models/g1/chat", r#"{"model":"g1","max_tokens":10}"#, &[]), Err(("class.model", true)), "a Gemini-only row on a CC route");
}

/// The interim price (until PV-04): a catalog-priced model reserves at its row's dearest class prices across tiers,
/// times its dearest multiplier, its fee and its endpoint factors; an owner price replaces it; unverified and disabled
/// rows stay off unless the charter accepts or prices them.
#[test]
fn catalog_rows_price_gate_and_enable() {
    let cat = mini();
    let src = "[providers.cloudy]\nparams = { region = \"us\", project = \"p\" }\nmodels = { \"m1\" = 0, \"u3p\" = 0, \"off\" = 0 }\n";
    let (cs, f) = reg(src, &cat);
    assert_eq!(f.len(), 2, "{f:?}");
    assert!(f[0].contains("cloudy/off is disabled in the catalog: gone") && f[1].contains("cloudy/u3p is unverified"), "{f:?}");
    let g = &cs["providers"].providers["cloudy"].reg.as_ref().unwrap().models;
    // tier 3.00 / 0.30 / 4.00 × priority 2.0 × regional 1.10 = 6.60 / 0.66 / 8.80; writes at the tier's input
    assert_eq!((g["m1"].md.input, g["m1"].md.cache_read, g["m1"].md.cache_write, g["m1"].md.output), (6_600_000, 660_000, 6_600_000, 8_800_000));
    assert_eq!(g["m1"].cap, (3_000_000, 4_000_000));
    let e = egress(cs.clone(), cat.clone());
    let body = r#"{"model":"u3p","max_tokens":10}"#;
    assert_eq!(admit(&e, "POST", "/cloudy/chat/completions", body, &[]), Err(("class.unpriced", false)));
    assert_eq!(admit(&e, "POST", "/cloudy/chat/completions", &body.replace("u3p", "off"), &[]), Err(("class.unpriced", false)));
    assert!(admit(&e, "POST", "/cloudy/chat/completions", &body.replace("u3p", "m1"), &[]).is_ok());
    assert_eq!(admit(&e, "POST", "/cloudy/chat/completions", r#"{"model":"m1","max_tokens":10,"service_tier":"flex"}"#, &[]), Err(("class.unpriced", false)),
        "a modifier the row does not price");
    let (cs, f) = reg(&format!("{src}[catalog]\naccept_unverified = [\"cloudy/*\"]\n"), &cat);
    assert!(f.len() == 1 && cs["providers"].providers["cloudy"].reg.as_ref().unwrap().models["u3p"].off.is_none(), "{f:?}");
    let (cs, f) = reg(&format!("{src}[providers.cloudy.price.\"off\"]\ninput = \"1.50\"\noutput = \"3.00\"\n[providers.cloudy.price.\"u3p\"]\ninput = \"1\"\noutput = \"1\"\n"), &cat);
    let g = &cs["providers"].providers["cloudy"].reg.as_ref().unwrap().models;
    assert!(f.is_empty() && g["off"].owner && g["off"].md.input == 1_500_000 && g["off"].md.cache_write == 3_000_000, "{f:?} {g:?}");
    for (bad, why) in [("models = { \"m1\" = 5 }", "its entry is"), ("models = { \"m1\" = { min_level = 0, context = 9 } }", "its entry is"), ("models = { \"a b\" = 0 }", "a model id matches"),
        ("models = { \"m1\" = 0 }\nprice = { \"m2\" = { input = \"1\", output = \"1\" } }", "prices a model"),
        ("models = { \"m1\" = 0 }\nprice = { \"m1\" = { input = \"1\" } }", "needs input and output"),
        ("models = { \"m1\" = 0 }\nprice = { \"m1\" = { input = \"1\", output = \"1\", cache_write = { \"2h\" = \"1\" } } }", "price keys"),
        ("models = { \"nope\" = 0 }", "is not in the active catalog"), ("models = { \"m1\" = 0 }\nauth = \"x-api-key\"", "takes auth bearer or api-key"),
        ("models = { \"m1\" = 0 }\ndata_collection = \"allow\"", "on a gateway only"), ("models = { \"m1\" = 0 }\nwhat = 1", "unknown key"),
        ("models = { \"m1\" = 0 }\nrequests_per_day = 10", "not enforced in this release"), ("models = { \"m1\" = 0 }\nbase_url = \"https://x\"", "not a key of a catalog provider"),
        ("models = { \"m1\" = 0 }\napi = \"messages\"", "not a key of a catalog provider")] {
        let f = reg(&format!("[providers.cloudy]\nparams = {{ region = \"us\", project = \"p\" }}\n{bad}\n"), &cat).1;
        assert!(f.iter().any(|x| x.contains(why)), "{bad}: {f:?}");
    }
    let f = reg("[providers.nope]\nmodels = { \"m\" = 0 }\n", &cat).1;
    assert!(f[0].contains("is not a provider of the active catalog 2026.11.03.1"), "{f:?}");
    let f = reg("[providers.cloudy]\nkind = \"plan\"\n", &cat).1;
    assert!(f.iter().any(|x| x.contains("kind")), "{f:?}");
    assert!(!reg("[providers.cloudy]\nenabled = false\n", &cat).0["providers"].providers.contains_key("cloudy"), "an entry switched off is not compiled");
}

/// EV2-09: OpenRouter's routing object is pinned to the row (lane D's corrections: `plugins` instead of `transforms`);
/// a routing suffix has no row; data collection needs the charter's consent. On lane D's real catalog row.
#[test]
fn the_gateway_object_is_pinned_to_the_row() {
    let cat = crate::catalog::embedded();
    let gw = "[providers.openrouter]\nmodels = { \"anthropic/claude-sonnet-5.5\" = 0 }\n";
    let (cs, f) = reg(gw, &cat);
    assert!(f.is_empty(), "{f:?}");
    let g = &cs["providers"].providers["openrouter"].reg.as_ref().unwrap().models["anthropic/claude-sonnet-5.5"];
    assert_eq!((g.only.as_slice(), g.cap), (&["anthropic".to_string()][..], (2_000_000, 10_000_000)));
    assert_eq!((g.md.input, g.md.output), (2_321_000, 11_605_000), "Sonnet 5.5's list price × its dearest multiplier (inference_geo:us 1.10) × \
        OpenRouter's 5.5 % fee, until PV-04");
    let e = egress(cs, cat.clone());
    let base = json!({"model": "anthropic/claude-sonnet-5.5", "max_tokens": 10, "stream": true,
        "provider": {"allow_fallbacks": false, "only": ["anthropic"], "require_parameters": true, "data_collection": "deny",
            "max_price": {"prompt": "2.00", "completion": 10}},
        "plugins": [{"id": "context-compression", "enabled": false}]});
    let send = |e: &Egress, v: &Value| admit(e, "POST", "/openrouter/api/v1/chat/completions", &v.to_string(), &[]);
    let ok = send(&e, &base).unwrap();
    assert_eq!((ok.0.as_str(), ok.1), ("https://openrouter.ai/api/v1/chat/completions", Some(Auth::Bearer)));
    let edit = |f: &dyn Fn(&mut Value)| { let mut v = base.clone(); f(&mut v); v };
    for (what, v) in [("fallbacks on", edit(&|v| v["provider"]["allow_fallbacks"] = json!(true))),
        ("no allow_fallbacks", edit(&|v| drop(v["provider"].as_object_mut().unwrap().remove("allow_fallbacks")))),
        ("only ≠ row", edit(&|v| v["provider"]["only"] = json!(["anthropic", "google-vertex"]))),
        ("only empty", edit(&|v| v["provider"]["only"] = json!([]))),
        ("max_price above row", edit(&|v| v["provider"]["max_price"]["prompt"] = json!("2.01"))),
        ("no max_price", edit(&|v| drop(v["provider"].as_object_mut().unwrap().remove("max_price")))),
        ("data collection", edit(&|v| v["provider"]["data_collection"] = json!("allow"))),
        ("require_parameters off", edit(&|v| v["provider"]["require_parameters"] = json!(false))),
        ("no routing object", edit(&|v| drop(v.as_object_mut().unwrap().remove("provider")))),
        ("a sort key", edit(&|v| v["provider"]["sort"] = json!("price"))),
        ("a fallback models list", edit(&|v| v["models"] = json!(["openai/gpt-6.1-sol"]))),
        ("web search plugin", edit(&|v| v["plugins"] = json!([{"id": "web"}]))),
        ("transforms", edit(&|v| v["transforms"] = json!(["middle-out"]))),
        ("a preset", edit(&|v| v["preset"] = json!("@preset/mine"))),
        ("web search options", edit(&|v| v["web_search_options"] = json!({"search_context_size": "high"})))] {
        assert_eq!(send(&e, &v), Err(("class.gateway", true)), "{what}");
    }
    assert!(send(&e, &edit(&|v| drop(v.as_object_mut().unwrap().remove("plugins")))).is_ok(), "compression only reaches ≤ 8k endpoints (W-B-40)");
    assert!(send(&e, &edit(&|v| v["transforms"] = json!([]))).is_ok());
    assert_eq!(send(&e, &edit(&|v| v["model"] = json!("anthropic/claude-sonnet-5.5:nitro"))), Err(("class.unpriced", false)), "a routing suffix");
    assert_eq!(send(&e, &edit(&|v| v["model"] = json!("anthropic/claude-opus-5.5"))), Err(("class.model", true)));
    let (cs, f) = reg(&format!("{gw}data_collection = \"allow\"\n"), &cat);
    assert!(f.is_empty(), "{f:?}");
    assert!(send(&egress(cs, cat), &edit(&|v| v["provider"]["data_collection"] = json!("allow"))).is_ok(), "the charter allows it");
}

/// EV2-10 and EV2-13: a custom provider is https on a DNS name with every model priced, and none of its routes may
/// match the ToS denylist (every entry of lane D's re-read).
#[test]
fn custom_providers_and_the_denylist() {
    let cat = crate::catalog::embedded();
    let custom = |url: &str, api: &str, models: &str| format!("[providers.corp]\nkind = \"custom\"\nbase_url = \"{url}\"\napi = \"{api}\"\nmodels = {{ {models} }}\n");
    let priced = "\"c1\" = { min_level = 0, context = 131072, max_out = 16384, price = { input = \"1.00\", cached_input = \"0.10\", output = \"3.00\" } }";
    let (cs, f) = reg(&custom("https://llm.corp.example:8443/v1", "chat_completions", priced), &cat);
    assert!(f.is_empty(), "{f:?}");
    let e = egress(cs, cat.clone());
    let ok = admit(&e, "POST", "/corp/chat/completions", r#"{"model":"c1","max_tokens":10,"stream":true,"stream_options":{"include_usage":true}}"#, &[]);
    assert_eq!(ok.map(|x| (x.0, x.1)), Ok(("https://llm.corp.example:8443/v1/chat/completions".into(), Some(Auth::Bearer))), "EV2-13 routable");
    assert_eq!(admit(&e, "POST", "/corp/chat/completions", r#"{"model":"c1","max_tokens":10,"stream":true}"#, &[]), Err(("class.unmetered", false)),
        "the generic dialect streams usage only with include_usage");
    assert_eq!(admit(&e, "POST", "/corp/embeddings", r#"{"model":"c1"}"#, &[]), Err(("class.path", true)));
    for (url, why) in [("http://llm.corp.example/v1", "custom_endpoint"), ("https://10.0.0.5/v1", "custom_endpoint"), ("https://127.0.0.1:8080/v1", "custom_endpoint"),
        ("https://localhost:8080/v1", "custom_endpoint")] {
        assert!(reg(&custom(url, "chat_completions", priced), &cat).1.iter().any(|x| x.contains(why)), "{url}");
    }
    assert!(reg(&custom("https://llm.corp.example", "chat_completions", "\"c1\" = 0"), &cat).1.iter().any(|x| x.contains("prices every model")), "unpriced");
    let from = reg(&custom("https://llm.corp.example", "chat_completions", "\"c1\" = { min_level = 0, price = { from = \"deepseek/deepseek-flash\" } }"), &cat);
    assert!(from.1.is_empty() && from.0["providers"].providers["corp"].reg.as_ref().unwrap().models["c1"].md.output == 1_200_000, "{:?}", from.1);
    assert!(reg(&custom("https://llm.corp.example", "embeddings", priced), &cat).1.iter().any(|x| x.contains("api")));
    // EV2-10: each denylist entry, as a custom base URL on an api whose route lands under the denied prefix
    for (host, prefix, why) in crate::catalog::DENY {
        let url = format!("https://{host}/{}", prefix.trim_end_matches('/'));
        let f = reg(&custom(url.trim_end_matches('/'), "chat_completions", priced), &cat).1;
        assert!(f.iter().any(|x| x.contains("charter.route_denied") && x.contains(why)), "{host} {prefix}: {f:?}");
    }
    assert!(reg(&custom("https://api.z.ai/api/paas/v4", "chat_completions", priced), &cat).1.is_empty(), "Z.ai's general API is allowed");
    // AU-08: the Root's own auth endpoints are never a model destination
    for host in ["auth.openai.com", "oauth2.googleapis.com", "login.microsoftonline.com"] {
        let (cs, f) = reg(&custom(&format!("https://{host}/v1"), "chat_completions", priced), &cat);
        assert!(!cs["providers"].providers.contains_key("corp") && f.iter().any(|x| x.contains("Root-internal auth endpoint")), "{host}: {f:?}");
    }
}

// ------------------------------------------------------------------------------------------------ the policy table

fn route(api: &str, dialect: Option<&str>) -> Rt {
    registry::api_routes(api, dialect).remove(0)
}

fn pol(api: &str, dialect: Option<&str>, body: Value, headers: &[(&str, &str)]) -> Result<(), &'static str> {
    let hs: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    super::policy::check(&route(api, dialect), None, None, "m", body.to_string().as_bytes(), &hs).map_err(|x| x.0)
}

/// PV-20 S1: a server that matches JSON keys to fields without case (Go's encoding/json: Ollama, LocalAI) reads a field
/// the zone spelled in another case, and folds U+017F and U+212A onto "s" and "k". So each §3.5.3 row (EV2-03…08) and
/// LOC-09 refuses the checked key in a case-variant spelling, at the top level and nested, with the canonical
/// spelling's code; a case-variant duplicate at any depth, and a key holding one of those two letters, are
/// `request.invalid`; and so is a case variant of a field the request probe reads.
#[test]
fn case_variants_are_refused_as_the_canonical_spelling() {
    let bad = [("messages", json!({"Container": "c"}), "class.provider_tool"),
        ("responses", json!({"store": false, "PREVIOUS_RESPONSE_ID": "r"}), "class.provider_tool"),
        ("gemini_generate", json!({"CachedContent": "c"}), "class.provider_tool"),
        ("gemini_generate", json!({"Tools": [{"googleSearch": {}}]}), "class.provider_tool"),
        ("converse", json!({"ToolConfig": {"Tools": [{"systemTool": {}}]}}), "class.provider_tool"),
        ("converse", json!({"GuardrailConfig": {}}), "class.provider_tool"),
        ("chat_completions", json!({"Store": true}), "class.policy"),
        ("chat_completions", json!({"Messages": [{"content": [{"type": "image_url", "image_url": {"url": "https://x.example/a.png"}}]}]}), "class.remote_fetch"),
        ("chat_completions", json!({"messages": [{"content": [{"type": "image_url", "Image_URL": {"URL": "https://x.example/a.png"}}]}]}), "class.remote_fetch"),
        ("chat_completions", json!({"messages": [{"content": [{"type": "input_audio", "Input_Audio": {"Data": "https://x/a.wav"}}]}]}), "class.remote_fetch"),
        ("messages", json!({"messages": [{"content": [{"type": "image", "Source": {"Type": "url", "URL": "https://x"}}]}]}), "class.remote_fetch"),
        ("gemini_generate", json!({"Contents": [{"parts": [{"FILEDATA": {"fileUri": "gs://b/x"}}]}]}), "class.remote_fetch"),
        ("converse", json!({"messages": [{"content": [{"image": {"source": {"S3location": {"uri": "s3://b"}}}}]}]}), "class.remote_fetch"),
        ("responses", json!({"store": false, "Prompt_Cache_Retention": "24h"}), "class.unpriced"),
        ("responses", json!({"store": false, "Prompt_Cache_Options": {"TTL": "24h"}}), "class.unpriced"),
        ("responses", json!({"store": false, "reasoning": {"Mode": "pro"}}), "class.unpriced")];
    for (api, v, code) in bad {
        assert_eq!(pol(api, None, v.clone(), &[]), Err(code), "{api} {v}");
    }
    assert_eq!(pol("chat_completions", Some("ollama"), json!({"Stream": true}), &[]), Err("class.unmetered"), "a stream in another case");
    assert_eq!(pol("responses", Some("siwc"), json!({"stream": true, "store": false, "Temperature": 1}), &[]), Err("class.policy"));
    assert_eq!(pol("responses", None, json!({"Store": false}), &[]), Err("class.policy"), "a required field must be spelled exactly");
    for b in [r#"{"store":false,"input":[{"content":[{"type":"input_image","image_url":"data:,","IMAGE_URL":"https://x"}]}]}"#,
        r#"{"store":false,"metadata":{"a":{"k":1,"K":2}}}"#, "{\"\u{17f}tore\":true,\"store\":false}", "{\"store\":false,\"input\":[{\"\u{212a}ind\":1}]}"] {
        assert_eq!(super::policy::check(&route("responses", None), None, None, "m", b.as_bytes(), &[]).map_err(|x| x.0), Err("request.invalid"), "{b}");
    }
    // a free route reads the same keys
    assert_eq!(super::policy::free(&route("chat_completions", None), br#"{"Mcp_Servers":[{"url":"x"}]}"#, &[]).map_err(|x| x.0), Err("class.provider_tool"));
    // the request probe (classes::inspect): a case variant of a field it reads
    let cat = crate::catalog::embedded();
    let priced = "\"c1\" = { min_level = 0, context = 131072, max_out = 16384, price = { input = \"1.00\", cached_input = \"0.10\", output = \"3.00\" } }";
    let (cs, f) = reg(&format!("[providers.corp]\nkind = \"custom\"\nbase_url = \"https://llm.corp.example/v1\"\napi = \"chat_completions\"\nmodels = {{ {priced} }}\n"), &cat);
    assert!(f.is_empty(), "{f:?}");
    let e = egress(cs, cat);
    let send = |extra: &str| admit(&e, "POST", "/corp/chat/completions", &format!(r#"{{"model":"c1","max_tokens":10{extra}}}"#), &[]).map(|_| ());
    assert_eq!(send(""), Ok(()));
    for extra in [r#","Tools":[{"type":"web_search"}]"#, r#","N":4"#, r#","Background":true"#, r#","Service_Tier":"priority""#, r#","MAX_TOKENS":100000"#] {
        assert_eq!(send(extra), Err(("request.invalid", false)), "{extra}");
    }
}

/// EV2-03…08: each §3.5.3 row violated once per api it applies to, with lane D's additions (W-A-12, 20, 22, 32, 40),
/// and the demotion rule of each new code.
#[test]
fn each_policy_row_refuses_with_its_code() {
    let ok = [("chat_completions", json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,AA"}}]}]})),
        ("responses", json!({"store": false, "input": [{"role": "user", "content": [{"type": "input_image", "image_url": "data:image/png;base64,AA"}]}]})),
        ("messages", json!({"messages": [{"role": "user", "content": [{"type": "image", "source": {"type": "base64", "data": "AA"}}]}]})),
        ("gemini_generate", json!({"contents": [{"parts": [{"inlineData": {"data": "AA"}}]}], "tools": [{"functionDeclarations": []}]})),
        ("gemini_interactions", json!({"store": false, "input": [{"type": "image", "data": "AA"}], "tools": [{"type": "function", "name": "f"}]})),
        ("converse", json!({"messages": [{"content": [{"image": {"source": {"bytes": "AA"}}}]}], "toolConfig": {"tools": [{"toolSpec": {}}, {"cachePoint": {}}]}}))];
    for (api, v) in &ok {
        assert_eq!(pol(api, None, v.clone(), &[]), Ok(()), "{api}");
    }
    let bad = [("messages", json!({"container": "c"}), "class.provider_tool"), ("messages", json!({"fallbacks": []}), "class.provider_tool"),
        ("responses", json!({"store": false, "previous_response_id": "r"}), "class.provider_tool"), ("responses", json!({"store": false, "conversation": "c"}), "class.provider_tool"),
        ("gemini_generate", json!({"cachedContent": "c"}), "class.provider_tool"), ("gemini_generate", json!({"tools": [{"googleSearch": {}}]}), "class.provider_tool"),
        ("gemini_generate", json!({"tools": [{"codeExecution": {}, "functionDeclarations": []}]}), "class.provider_tool"),
        ("gemini_interactions", json!({"store": false, "previous_interaction_id": "i"}), "class.provider_tool"),
        ("gemini_interactions", json!({"store": false, "background": true}), "class.provider_tool"),
        ("gemini_interactions", json!({"store": false, "agent": "a"}), "class.provider_tool"),
        ("gemini_interactions", json!({"store": false, "tools": [{"type": "google_search"}]}), "class.provider_tool"),
        ("converse", json!({"guardrailConfig": {}}), "class.provider_tool"), ("converse", json!({"promptVariables": {}}), "class.provider_tool"),
        ("converse", json!({"toolConfig": {"tools": [{"systemTool": {}}]}}), "class.provider_tool"),
        ("responses", json!({"store": true}), "class.policy"), ("responses", json!({}), "class.policy"), ("gemini_interactions", json!({}), "class.policy"),
        ("chat_completions", json!({"messages": [{"content": [{"type": "image_url", "image_url": {"url": "https://x.example/a.png"}}]}]}), "class.remote_fetch"),
        ("chat_completions", json!({"messages": [{"content": [{"type": "image_url", "image_url": "file:///etc/passwd"}]}]}), "class.remote_fetch"),
        ("responses", json!({"store": false, "input": [{"content": [{"type": "input_image", "image_url": "http://x"}]}]}), "class.remote_fetch"),
        ("responses", json!({"store": false, "input": [{"content": [{"type": "input_file", "file_url": "https://x/a.pdf"}]}]}), "class.remote_fetch"),
        ("messages", json!({"messages": [{"content": [{"type": "image", "source": {"type": "url", "url": "https://x"}}]}]}), "class.remote_fetch"),
        ("messages", json!({"system": [{"type": "document", "source": {"type": "url", "url": "https://x"}}]}), "class.remote_fetch"),
        ("messages", json!({"messages": [{"content": [{"type": "tool_result", "content": [{"type": "image", "source": {"type": "url", "url": "https://x"}}]}]}]}), "class.remote_fetch"),
        ("gemini_generate", json!({"contents": [{"parts": [{"fileData": {"fileUri": "gs://b/x"}}]}]}), "class.remote_fetch"),
        ("gemini_interactions", json!({"store": false, "input": [{"type": "image", "uri": "https://x"}]}), "class.remote_fetch"),
        ("converse", json!({"messages": [{"content": [{"image": {"source": {"s3Location": {"uri": "s3://b"}}}}]}]}), "class.remote_fetch"),
        ("responses", json!({"store": false, "prompt_cache_retention": "24h"}), "class.unpriced"),
        ("responses", json!({"store": false, "prompt_cache_options": {"ttl": "24h"}}), "class.unpriced"),
        ("responses", json!({"store": false, "prompt_cache_options": {"prewarm": true}}), "class.unpriced"),
        ("responses", json!({"store": false, "reasoning": {"mode": "pro"}}), "class.unpriced"),
        ("responses", json!({"store": false, "prompt": {"id": "pmpt_1", "variables": {"x": "y"}}}), "class.provider_tool"),
        ("chat_completions", json!({"store": true}), "class.policy"), ("chat_completions", json!({"store": "true"}), "class.policy"),
        ("chat_completions", json!({"messages": [{"content": [{"type": "file", "file": {"file_data": "https://x/a.pdf"}}]}]}), "class.remote_fetch"),
        ("chat_completions", json!({"messages": [{"content": [{"type": "video", "video": ["https://x/1.jpg", "https://x/2.jpg"]}]}]}), "class.remote_fetch"),
        ("chat_completions", json!({"messages": [{"content": [{"type": "input_audio", "input_audio": {"data": "https://x/a.wav", "format": "wav"}}]}]}), "class.remote_fetch")];
    for (api, v, code) in bad {
        assert_eq!(pol(api, None, v.clone(), &[]), Err(code), "{api} {v}");
    }
    assert_eq!(pol("responses", None, json!({"store": false, "prompt_cache_options": {"ttl": "30m"}, "reasoning": {"mode": "standard"}}), &[]), Ok(()));
    assert_eq!(pol("chat_completions", None, json!({"store": false, "messages": [{"content": [{"type": "file", "file": {"file_data": "data:application/pdf;base64,AA"}},
        {"type": "input_audio", "input_audio": {"data": "UklGRg==", "format": "wav"}}]}]}), &[]), Ok(()), "inline file and audio data");
    assert_eq!(pol("responses", None, json!({"store": false, "prompt_cache_options": {"ttl": "12h"}}), &[]), Ok(()), "meter v2 prices or refuses 12h writes");
    assert_eq!(pol("chat_completions", None, json!({"tools": [{"type": "function", "function": {"parameters": {"properties": {"fileData": {}, "image_url": {"type": "string"}}}}}]}), &[]),
        Ok(()), "tool schemas are not media");
    let beta = |v: &[(&str, &str)]| pol("messages", None, json!({}), v);
    assert_eq!(pol("chat_completions", None, json!({}), &[("openai-beta", "assistants=v2")]), Err("class.header"), "openai-beta is never forwarded");
    assert_eq!(pol("chat_completions", None, json!({}), &[("anthropic-beta", "oauth-2025-04-20")]), Err("class.header"), "nor a foreign beta on any route");
    assert_eq!(beta(&[("anthropic-beta", "thinking-binding-controls-2026-08-01")]), Ok(()));
    assert_eq!(beta(&[("anthropic-beta", "thinking-binding-controls-2026-08-01, thinking-display-updates-2026-08-18")]), Ok(()));
    assert_eq!(beta(&[("anthropic-beta", "thinking-binding-controls-2026-08-01,oauth-2025-04-20")]), Err("class.header"));
    assert_eq!(beta(&[("anthropic-beta", "thinking-binding-controls-2026-08-01"), ("anthropic-beta", "thinking-display-updates-2026-08-18")]), Err("class.header"));
    assert_eq!(beta(&[("anthropic-beta", "code-execution-2025-08-25")]), Err("class.header"));
    let stream = |d: Option<&str>, v: Value| pol("chat_completions", d, v, &[]);
    for d in ["openai", "generic", "kimi", "ollama", "vllm"] {
        assert_eq!(stream(Some(d), json!({"stream": true})), Err("class.unmetered"), "{d}");
        assert_eq!(stream(Some(d), json!({"stream": "true"})), Err("class.unmetered"), "{d}: a string an upstream may read as true");
        assert_eq!(stream(Some(d), json!({"stream": true, "stream_options": {"include_usage": true}})), Ok(()), "{d}");
        assert_eq!(stream(Some(d), json!({"stream": false})), Ok(()), "{d}: not streaming");
    }
    for d in [None, Some("deepseek"), Some("glm"), Some("mistral"), Some("openrouter"), Some("llama-server")] {
        assert_eq!(stream(d, json!({"stream": true})), Ok(()), "{d:?}: usage arrives without it");
    }
    let plan = |v: Value| pol("responses", Some("siwc"), v, &[]);
    assert_eq!(plan(json!({"stream": true, "store": false})), Ok(()));
    for k in ["max_output_tokens", "temperature", "metadata", "user"] {
        assert_eq!(plan(json!({"stream": true, "store": false, k: 1})), Err("class.policy"), "{k}");
    }
    assert_eq!(plan(json!({"store": false})), Err("class.policy"));
    // EV2-14: free routes carry at most 64 KiB, except count_tokens; a counted conversation meets the billed rules
    let free_h = |p: &str, body: &str, hs: &[(&str, &str)]| {
        let hs: Vec<(String, String)> = hs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        super::policy::free(&Rt { method: "POST".into(), path: p.into(), query: None, billed: false, api: None, family: Family::None, dialect: None, auth: None },
            body.as_bytes(), &hs).map_err(|x| x.0)
    };
    let free = |p: &str, n: usize| free_h(p, &format!("{{\"x\":\"{}\"}}", "a".repeat(n - 8)), &[]);
    assert_eq!((free("models", 65_536), free("models", 65_537), free("v1/messages/count_tokens", 1 << 20), free("models/{model}:countTokens", 1 << 20)),
        (Ok(()), Err("class.policy"), Ok(()), Ok(())));
    let url_img = r#"{"model":"m","messages":[{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://x"}}]}]}"#;
    assert_eq!(free_h("v1/messages/count_tokens", url_img, &[]), Err("class.remote_fetch"), "a counted remote image is fetched too");
    assert_eq!(free_h("v1/messages/count_tokens", r#"{"model":"m","mcp_servers":[{"url":"x"}]}"#, &[]), Err("class.provider_tool"));
    assert_eq!(free_h("models/{model}:countTokens", r#"{"cachedContent":"c"}"#, &[]), Err("class.provider_tool"));
    assert_eq!(free_h("v1/messages/count_tokens", "{}", &[("anthropic-beta", "files-api-2025-04-14")]), Err("class.header"));
    assert_eq!(free_h("v1/messages/count_tokens", r#"{"a":1,"a":2}"#, &[]), Err("request.invalid"));
    assert_eq!(free_h("models", "", &[]), Ok(()), "a GET carries no body");
    // the body as an upstream reads it: no duplicate key anywhere, none at the top level in another case
    for b in [r#"{"store":false,"store":true}"#, r#"{"Store":true,"store":false}"#, r#"{"store":false,"input":[{"role":"user","role":"system"}]}"#, "{", r#"{"a":1} x"#] {
        assert_eq!(super::policy::check(&route("responses", None), None, None, "m", b.as_bytes(), &[]).map_err(|x| x.0), Err("request.invalid"), "{b}");
    }
    assert_eq!(pol("responses", None, json!({"store": false, "input": [{"Role": "user", "role": "user"}]}), &[]), Err("request.invalid"),
        "PV-20 S1: nested keys that differ in case only");
    let mut m = Money::new(Limits { day: 1, total: 1, reserve: 0, offset_ms: 0 }, 0);
    for code in ["class.remote_fetch", "class.header", "class.gateway", "class.policy"] {
        let mut r = Refusal { code, class: Some("providers".into()), ..Refusal::default() };
        classify(&mut r, false, &mut m);
        assert_eq!((r.demotes, r.rule, r.record), (true, "a", true), "{code}");
    }
    for code in ["class.unpriced", "class.unmetered"] {
        let mut r = Refusal { code, class: Some("providers".into()), ..Refusal::default() };
        classify(&mut r, false, &mut m);
        assert!(!r.demotes && !r.record, "{code}: a configuration state, not a hit");
    }
}

/// EV2-14 end to end, on a schema-1 provider and a registry one: a big body on a free route is refused, except on a
/// `count_tokens` route.
#[test]
fn free_routes_carry_no_big_body() {
    let ch = parse(&v056(None)).unwrap();
    let e = egress(registry::classes(&ch, &crate::catalog::embedded()).0, crate::catalog::embedded());
    assert!(admit(&e, "GET", "/deepseek/models", "", &[]).is_ok());
    assert_eq!(admit(&e, "GET", "/deepseek/models", &"x".repeat(70_000), &[]), Err(("class.policy", true)), "schema 1");
    let ch = parse(&schema2("\n[providers.anthropic]\nmodels = { \"claude-sonnet-5-5\" = 0 }\n")).unwrap();
    let e = egress(registry::classes(&ch, &crate::catalog::embedded()).0, crate::catalog::embedded());
    let big = format!("{{\"model\":\"claude-sonnet-5-5\",\"x\":\"{}\"}}", "a".repeat(70_000));
    assert_eq!(admit(&e, "POST", "/anthropic/v1/messages/count_tokens", &big, &[]).map(|x| x.2), Ok(0), "count_tokens takes the normal limit");
    assert_eq!(admit(&e, "GET", "/anthropic/v1/models", &big, &[]), Err(("class.policy", true)), "a registry provider");
}

// ------------------------------------------------------------------------------------------------ charter schema 2

/// Charter schema 2: `[actions.providers]` keeps its volume keys only, the providers are `[providers.<id>]` against the
/// catalog (C20), `[meter]` and `[catalog]` are checked (C21), and the registry routes DeepSeek as schema 1 did.
#[test]
fn charter_schema_2() {
    let ds = "\n[providers.deepseek]\nmodels = { \"deepseek-flash\" = 0, \"deepseek-v4-pro\" = 1 }\n\n[meter]\nwindow = \"peak\"\n";
    let ch = parse(&schema2(ds)).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((ch.schema_version, ch.meter.window.as_str()), (2, "peak"));
    assert!(ch.actions["providers"].get("destinations").is_none() && ch.actions["providers"].get("models").is_none(), "the built-in DeepSeek row goes");
    let v = charter::view(&ch, "d");
    assert_eq!(v["providers"], json!({"deepseek": {"kind": "catalog", "models": {"deepseek-flash": 0, "deepseek-v4-pro": 1}}}));
    let cs = registry::classes(&ch, &crate::catalog::embedded()).0;
    let e = egress(cs, crate::catalog::embedded());
    let flash = r#"{"model":"deepseek-flash","max_tokens":100}"#;
    assert_eq!(admit(&e, "POST", "/deepseek/chat/completions", flash, &[]).map(|x| (x.0, x.1)), Ok(("https://api.deepseek.com/chat/completions".into(), Some(Auth::Bearer))));
    assert_eq!(admit(&e, "POST", "/deepseek/anthropic/v1/messages", flash, &[]).map(|x| x.1), Ok(Some(Auth::XApiKey)), "DeepSeek's Anthropic surface");
    assert_eq!(admit(&e, "POST", "/deepseek/chat/completions", &flash.replace("flash", "v4-pro"), &[]), Err(("class.level", true)));
    assert_eq!(admit(&e, "GET", "/deepseek/user/balance", "", &[]).map(|x| x.2), Ok(0));
    assert_eq!(admit(&e, "POST", "/deepseek/embeddings", flash, &[]), Err(("class.path", true)), "no route: refused before a key is attached");
    assert_eq!(admit(&e, "DELETE", "/deepseek/models", "", &[]), Err(("class.method", true)));
    assert_eq!(admit(&e, "POST", "/anthropic/v1/messages", flash, &[]), Err(("class.unknown", true)), "only the charter's providers route");
    // the meter's interim price is the row's dearest window (DeepSeek peak)
    let g = &lock(&e.st).0.classes["providers"].providers["deepseek"].reg.as_ref().unwrap().models["deepseek-flash"].md.clone();
    assert_eq!((g.input, g.cache_read, g.output), (300_000, 6_000, 1_200_000));
    for (src, key, rule) in [(schema2("\n[providers.deepseek]\nmodels = { \"deepseek-flash\" = 1 }\n"), "providers", "C20"),
        (schema2(""), "providers", "C20"), (schema2("\n[providers.nope]\nmodels = { \"m\" = 0 }\n"), "providers.nope", "C20"),
        (schema2(ds).replace("[actions.providers]", "[actions.providers]\npaths = [\"x\"]"), "actions.providers.paths", "C11"),
        (schema2(ds).replace("window = \"peak\"", "window = \"offpeak\""), "meter.window", "C21"),
        (format!("{}\n[catalog]\naccept_unverified = [\"no-slash\"]\n", schema2(ds)), "catalog.accept_unverified", "C21"),
        (schema2(ds).replace("schema_version = 2", "schema_version = 3"), "schema_version", "C1"),
        (schema2(ds).replace("kind = \"model\"", "kind = \"http\""), "actions.providers.kind", "C11"),
        (format!("{}\n[actions.llm]\nkind = \"model\"\nmin_level = 0\ndestinations = [\"a.example:443\"]\nmethods = [\"POST\"]\npaths = [\"x\"]\n", schema2(ds)), "actions.llm", "C11")] {
        let e = parse(&src).err().unwrap_or_default();
        assert!(e.iter().any(|f| f.starts_with(&format!("{rule} {key}"))), "{key} {rule}: {e:?}");
    }
    // schema 1 may add registry providers next to its [actions] class; one id is one entry
    let mixed = format!("{}\n[providers.openrouter]\nmodels = {{ \"anthropic/claude-sonnet-5.5\" = 0 }}\n", template());
    let ch = parse(&mixed).unwrap_or_else(|e| panic!("{e:?}"));
    let cs = registry::classes(&ch, &crate::catalog::embedded()).0;
    assert!(cs["providers"].providers.contains_key("openrouter") && cs["providers"].providers.contains_key("deepseek"));
    let twice = format!("{}\n[providers.deepseek]\nmodels = {{ \"deepseek-flash\" = 0 }}\n", template());
    assert!(parse(&twice).unwrap_err().iter().any(|f| f.starts_with("C20 providers.deepseek")));
    assert!(parse(&format!("{}\n[providers]\nx = 1\n", template())).is_err());
}

/// A registry provider's catalog auth kind is parsed into its `auth::Kind` (PV-07, merged in INT-B): `api-key` is
/// admitted with that kind (`auth::headers` makes its header), never as a bearer.
#[test]
fn a_registry_auth_kind_is_the_providers_own() {
    let cat = mini();
    let (cs, f) = reg("[providers.cloudy]\nparams = { region = \"us\", project = \"p\" }\nauth = \"api-key\"\nmodels = { \"m1\" = 0 }\n", &cat);
    assert!(f.is_empty(), "{f:?}");
    let e = egress(cs, cat);
    assert_eq!(admit(&e, "POST", "/cloudy/chat/completions", r#"{"model":"m1","max_tokens":10}"#, &[]).map(|x| x.1), Ok(Some(Auth::ApiKey)));
}

/// Lane D's catalog as the registry sees it: every provider compiles from `[providers.<id>]` with its default model
/// (Azure with its `resource` param); each route's family is the one this build meters or `None` (refused
/// `class.unpriced`), and no destination is a Root-internal auth endpoint or on the ToS denylist.
#[test]
fn every_catalog_provider_compiles_from_its_default_model() {
    let cat = crate::catalog::embedded();
    assert!(cat.providers.len() >= 20, "lane D's catalog is the built-in one");
    for (id, p) in &cat.providers {
        let dm = p.view["default_model"].as_str().unwrap_or_else(|| panic!("{id} has a default model"));
        let params = if p.params.is_empty() { String::new() } else { format!("params = {{ {} }}\n", p.params.iter().map(|x| format!("{x} = \"t1\"")).collect::<Vec<_>>().join(", ")) };
        let base = schema2("\n[providers.deepseek]\nmodels = { \"deepseek-flash\" = 0 }\n");
        let (cs, f) = reg_on(&base, &format!("[providers.{id}]\n{params}models = {{ {} = 0 }}\n", serde_json::to_string(dm).unwrap()), &cat);
        let pv = &cs["providers"].providers[id.as_str()];
        let g = &pv.reg.as_ref().unwrap().models[dm];
        // a row lane D could not verify ships disabled with its reason (D.md); every other default is admitted
        assert_eq!(f.is_empty(), g.off.is_none(), "{id}: {f:?}");
        assert!(g.off.is_some() || g.md.input > 0 || g.md.output > 0 || cat.models[g.row.as_ref().unwrap()].billing != "tokens", "{id} {dm} is priced");
        for r in &pv.routes {
            assert_eq!(r.family, if r.billed { registry::family(r.api.as_deref().unwrap_or("")) } else { Family::None }, "{id} {}", r.path);
            assert!(registry::denied(&pv.host, &r.path).is_none(), "{id} {}", r.path);
        }
    }
}

/// Providers v2 §3.7 (lane KT's `model.select`): at L0 and in safe mode the live lane forwards only the owner-selected
/// default; without a selection every L0 model, as before; above L0 every model its level allows.
#[test]
fn at_l0_only_the_owner_selected_default_is_forwarded() {
    let ch = parse(&v056(None)).unwrap();
    let e = egress(registry::classes(&ch, &crate::catalog::embedded()).0, crate::catalog::embedded());
    let (flash, sonnet) = (r#"{"model":"deepseek-flash","max_tokens":10}"#, r#"{"model":"claude-sonnet-5-5","max_tokens":10}"#);
    assert!(admit(&e, "POST", "/deepseek/chat/completions", flash, &[]).is_ok() && admit(&e, "POST", "/anthropic/v1/messages", sonnet, &[]).is_ok());
    lock(&e.st).0.default = Some(("anthropic".into(), "claude-sonnet-5-5".into()));
    assert_eq!(admit(&e, "POST", "/deepseek/chat/completions", flash, &[]), Err(("class.level", true)));
    assert!(admit(&e, "POST", "/anthropic/v1/messages", sonnet, &[]).is_ok());
    assert!(admit(&e, "GET", "/deepseek/user/balance", "", &[]).is_ok(), "a free route carries no model");
    let routable = |e: &Egress| e.ceilings()["models"].as_array().unwrap().iter().filter(|m| m["routable"] == true).map(|m| m["model"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(routable(&e), ["claude-sonnet-5-5"]);
    e.set_level(1, false);
    assert!(admit(&e, "POST", "/deepseek/chat/completions", flash, &[]).is_ok(), "above L0 the level decides");
    e.set_level(1, true);
    assert_eq!(admit(&e, "POST", "/deepseek/chat/completions", flash, &[]), Err(("class.level", true)), "safe mode uses the default too");
    let dir = std::env::temp_dir().join(format!("egr-default-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("state")).unwrap();
    std::fs::write(dir.join("state/model.json"), r#"{"effort":"high","model":"deepseek-flash","provider":"deepseek","selected_at":"x","v":1}"#).unwrap();
    assert_eq!(selected(&dir), Some(("deepseek".into(), "deepseek-flash".into())));
    std::fs::write(dir.join("state/model.json"), "{").unwrap();
    assert_eq!(selected(&dir), None, "an unreadable selection is no selection");
    std::fs::remove_dir_all(&dir).unwrap(); // exact path, made above
}

/// PV-20 note 3: rule C22 reaches a `[providers.<id>]` provider's `command` too, not only schema 1's (no catalog row
/// offers `command` today, so this one is a copy of the catalog that does), and S4 refuses its owner-writable program.
#[test]
fn c22_checks_a_schema_2_provider_s_command() {
    let mut cat = crate::catalog::embedded();
    cat.providers.get_mut("anthropic").unwrap().auth.push("command".into());
    let mut ch = parse(&schema2("\n[providers.anthropic]\nmodels = { \"claude-sonnet-5-5\" = 0 }\n")).unwrap();
    let t: toml::Table = toml::from_str("[providers.anthropic]\nauth = \"command\"\ncommand = { argv = [\"/init-pv20-no-such-tool\"] }\nmodels = { \"claude-sonnet-5-5\" = 0 }\n").unwrap();
    ch.providers = t["providers"].as_table().unwrap().clone();
    let cmds = super::commands(&ch, &cat);
    assert_eq!(cmds.iter().map(|c| (c.0.as_str(), c.1.argv[0].as_str())).collect::<Vec<_>>(), [("anthropic", "/init-pv20-no-such-tool")]);
    let d = std::path::Path::new("/init-pv20-no");
    assert!(cmds[0].1.check(d, d, d).is_err(), "a missing program is refused");
}

/// PV-20 S5: the egress's line guard compares each secret field of a loaded structured credential (an AWS key here)
/// and the tokens the Root fetched (a `command`'s), not only whole stored values.
#[test]
fn the_line_guard_sees_secret_fields_and_fetched_tokens() {
    let e = egress(reg("", &crate::catalog::embedded()).0, crate::catalog::embedded());
    let aws = r#"{"access_key_id":"test-AKIDEXAMPLE01","secret_access_key":"test-wJalrXUtnFEMI-K7MDENG"}"#;
    lock(&e.st).0.keys.insert("bedrock".into(), Arc::new(Secret::new(aws.as_bytes().to_vec())));
    assert!(e.holds_secret(b"use test-wJalrXUtnFEMI-K7MDENG please") && !e.holds_secret(b"use the secret_access_key field"));
    let cmd = crate::auth::Command::parse(&toml::from_str::<toml::Value>("argv = [\"/bin/echo\", \"test-fetched-token-9\"]").unwrap()).unwrap();
    let r = crate::auth::Req { provider: "corp", kind: crate::auth::Kind::Command, region: None, service: None, command: Some(&cmd), method: "POST",
        url: "https://llm.corp.example/v1/chat/completions", body: b"", content_type: None, now_ms: 0 };
    assert!(crate::auth::headers(&r, &Arc::new(Secret::new(Vec::new())), &e.tokens).is_ok());
    assert!(e.holds_secret(b"paste: test-fetched-token-9"));
}

/// PV-20 note 5: a free templated route's path model must be one the provider lists, as on a billed route.
#[test]
fn a_free_templated_route_names_a_listed_model() {
    let cat = mini();
    let (cs, f) = reg("[providers.cloudy]\nparams = { region = \"us\", project = \"p\" }\nmodels = { \"g1\" = 0 }\n", &cat);
    assert!(f.is_empty(), "{f:?}");
    let e = egress(cs, cat);
    assert!(admit(&e, "POST", "/cloudy/models/g1:countTokens", "{}", &[]).is_ok());
    assert_eq!(admit(&e, "POST", "/cloudy/models/zz:countTokens", "{}", &[]), Err(("class.model", true)));
}

/// PV-20 note 2: the ToS denylist matches a host with a trailing dot or in another case and a path in another case,
/// holds the Anthropic API with a bearer credential (a Claude subscription's OAuth token), and binds schema 1's
/// provider tables (their base_path and the class's paths) too: no owner override.
#[test]
fn the_denylist_holds_for_any_spelling_and_schema_1() {
    let cat = crate::catalog::embedded();
    let priced = "\"c1\" = { min_level = 0, context = 131072, max_out = 16384, price = { input = \"1.00\", cached_input = \"0.10\", output = \"3.00\" } }";
    let custom = |url: &str, api: &str, extra: &str| format!("[providers.corp]\nkind = \"custom\"\nbase_url = \"{url}\"\napi = \"{api}\"\n{extra}models = {{ {priced} }}\n");
    let denied = |f: &[String], what: &str| f.iter().any(|x| x.contains("charter.route_denied") && x.contains(what));
    for url in ["https://api.z.ai./api/coding/paas/v4", "https://API.Z.AI/api/coding/paas/v4", "https://api.z.ai/API/Coding/paas/v4"] {
        assert!(denied(&reg(&custom(url, "chat_completions", ""), &cat).1, "GLM Coding Plan"), "{url}");
    }
    let claude = custom("https://api.anthropic.com/v1", "messages", "");
    assert!(denied(&reg(&claude, &cat).1, "Anthropic"), "a custom provider's default auth is bearer");
    assert!(!denied(&reg(&custom("https://api.anthropic.com/v1", "messages", "auth = \"x-api-key\"\n"), &cat).1, ""), "an API key is allowed");
    let s1 = |tables: &str| template().replace("destinations = [\"api.deepseek.com:443\"]", "destinations = [\"api.deepseek.com:443\", \"api.z.ai:443\", \"api.anthropic.com:443\"]")
        .replacen("[sandbox]", &format!("[actions.providers.providers.deepseek]\nhost = \"api.deepseek.com:443\"\n{tables}\n[sandbox]"), 1);
    let zai = s1("[actions.providers.providers.zai]\nhost = \"api.z.ai.:443\"\nbase_path = \"/api/coding/paas/v4\"\napi = \"chat\"\n");
    assert!(parse(&zai).err().is_some_and(|f| denied(&f, "GLM Coding Plan")), "schema 1 through base_path");
    let bearer = s1("[actions.providers.providers.claude]\nhost = \"api.anthropic.com:443\"\napi = \"messages\"\n");
    assert!(parse(&bearer).err().is_some_and(|f| denied(&f, "Anthropic")), "schema 1's default auth for a table that is no preset is bearer");
    let preset = s1("[actions.providers.providers.anthropic]\nhost = \"api.anthropic.com:443\"\napi = \"messages\"\n");
    assert!(parse(&preset).err().is_none_or(|f| !denied(&f, "")), "the anthropic preset's x-api-key");
}
