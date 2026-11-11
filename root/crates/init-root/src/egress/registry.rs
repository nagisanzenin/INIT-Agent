//! Providers v2 PV-05 (docs/providers-v2.md §3.5.1–§3.5.2, §3.5.4, §3.5.6; docs/root/egress.md §3.5): the provider
//! registry, catalog ∩ charter. A schema-1 provider keeps the routes it had (`v1_routes`, the F2 table frozen at
//! v0.5.6). A `[providers.<id>]` entry takes the active signed catalog's entry with its params expanded, or the
//! charter's own entry for `kind = "custom"` (here) and `kind = "local"` (local.rs). Every route is one explicit
//! (method, path template, fixed query) row; anything else is refused before a key is attached. Nothing here reads
//! a path the zone can write.

use super::classes::{Auth, Class, Model, Provider};
use super::tap::Family;
use crate::catalog::{Catalog, DENY, price::Rate};
use crate::charter::{Charter, Finding, err};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use toml::Value as T;

/// One forwarded route: billed ones are inspected, gated, reserved and settled with `family`'s usage parser (None:
/// this build has no parser, so the route is refused `class.unpriced`); free ones cost $0 and are never inspected.
#[derive(Clone, Debug, PartialEq)]
pub struct Rt {
    pub method: String,
    /// Zone-facing template: literal segments, `{model}`, `{model}:<action>` (§3.5.2).
    pub path: String,
    pub query: Option<String>,
    pub billed: bool,
    pub api: Option<String>,
    pub family: Family,
    pub dialect: Option<String>,
    /// The header this route's key goes in when it is not the provider's (DeepSeek's Anthropic surface: `x-api-key`).
    pub auth: Option<Auth>,
}

/// What a registry provider adds to `Provider`: its kind, auth kind, models and gateway settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Reg {
    pub kind: String,
    /// The charter's or the catalog's first auth kind; the egress injects `bearer`, `x-api-key` and `none` (PV-07 adds
    /// the rest; until then a provider with another kind is disabled).
    pub auth: String,
    pub dialect: Option<String>,
    pub models: BTreeMap<String, Gate>,
    /// A gateway may let the upstream collect data only when the charter says `data_collection = "allow"`.
    pub data_collection: bool,
    /// LOCAL: the server kind (§3.5.5).
    pub server: Option<String>,
    /// The endpoint factors the charter's params select (`regional_endpoint`, …), for the meter (PV-04).
    pub geo: Vec<String>,
}

/// One model of a registry provider.
#[derive(Clone, Debug, PartialEq)]
pub struct Gate {
    /// `min_level` and the meter's prices: the owner's, or until PV-04 the catalog row's dearest (`ceiling`).
    pub md: Model,
    /// The catalog row that prices it and gives its capabilities (`<provider>/<id>`).
    pub row: Option<String>,
    /// The charter prices it (an override or a custom provider's price): its row's promotion end does not apply.
    pub owner: bool,
    /// Why it cannot be admitted now (disabled, unverified, no price): `class.unpriced` with this reason.
    pub off: Option<String>,
    /// A gateway row's upstream list (`provider.only`) and the most it may cost per MTok (`max_price`), in µUSD.
    pub only: Vec<String>,
    pub cap: (u64, u64),
    /// The row's apis (§3.2.2): which of the provider's billed routes may carry the model; empty: any.
    pub apis: Vec<String>,
}

/// Schema 1: the providers with an official host the Root knows (kernel/proxy.md §3.5 presets).
pub const V1_PRESETS: [(&str, &str, Auth); 3] = [("deepseek", "api.deepseek.com:443", Auth::Bearer),
    ("anthropic", "api.anthropic.com:443", Auth::XApiKey), ("openai", "api.openai.com:443", Auth::Bearer)];
/// Schema 1's F2 table as v0.5.6 shipped it: (provider, method, path, billed); `""` serves a provider without a preset.
const V1_ROUTES: [(&str, &str, &str, bool); 19] = [("deepseek", "POST", "chat/completions", true), ("deepseek", "POST", "beta/chat/completions", true), ("deepseek", "POST", "responses", true),
    ("deepseek", "POST", "anthropic/v1/messages", true), ("deepseek", "GET", "models", false), ("deepseek", "GET", "user/balance", false),
    ("anthropic", "POST", "v1/messages", true), ("anthropic", "POST", "v1/messages/count_tokens", false), ("anthropic", "GET", "v1/models", false),
    ("openai", "POST", "v1/responses", true), ("openai", "POST", "v1/chat/completions", true), ("openai", "GET", "v1/models", false),
    ("", "POST", "chat/completions", true), ("", "POST", "v1/chat/completions", true), ("", "POST", "responses", true), ("", "POST", "v1/responses", true),
    ("", "POST", "v1/messages", true), ("", "GET", "models", false), ("", "GET", "v1/models", false)];
const KEYS: [&str; 17] = ["enabled", "models", "params", "auth", "price", "requests_per_day", "bytes_per_day", "rate_per_min", "data_collection",
    "kind", "server", "endpoint", "api", "dialect", "base_url", "geo", "command"];
pub const APIS: [&str; 6] = ["chat_completions", "responses", "messages", "gemini_generate", "gemini_interactions", "converse"];
const PARAMS: [&str; 5] = ["region", "resource", "project", "location", "workspace"];

fn rt(method: &str, path: &str, billed: bool, family: Family) -> Rt {
    Rt { method: method.into(), path: path.into(), query: None, billed, api: None, family: if billed { family } else { Family::None }, dialect: None, auth: None }
}

/// A schema-1 provider's routes: its preset's rows (or the generic ones), or with a charter `api` that api's endpoint
/// at its path and under `v1/`. A path under `anthropic/` takes `x-api-key`, as before.
pub fn v1_routes(pid: &str, api: Option<Family>) -> Vec<Rt> {
    let ep = match api {
        Some(Family::Chat) => Some("chat/completions"),
        Some(Family::Responses) => Some("responses"),
        Some(Family::Messages) => Some("messages"),
        _ => None,
    };
    let rows = match (api, ep) {
        (Some(f), Some(e)) => vec![rt("POST", e, true, f), rt("POST", &format!("v1/{e}"), true, f)],
        _ => {
            let p = if V1_PRESETS.iter().any(|x| x.0 == pid) { pid } else { "" };
            V1_ROUTES.iter().filter(|r| r.0 == p).map(|r| rt(r.1, r.2, r.3, Family::of(r.2))).collect()
        }
    };
    rows.into_iter().map(|r| Rt { auth: r.path.starts_with("anthropic/").then_some(Auth::XApiKey), ..r }).collect()
}

/// `api`'s wire family, when this Root build can meter it (§3.5.7; PV-04 adds Gemini, Interactions, Converse).
pub fn family(api: &str) -> Family {
    match api { "chat_completions" => Family::Chat, "responses" => Family::Responses, "messages" => Family::Messages,
        "gemini_generate" => Family::Gemini, _ => Family::None }
}

/// The api's standard route set (§3.5.2), under a custom or local provider's base path.
pub fn api_routes(api: &str, dialect: Option<&str>) -> Vec<Rt> {
    let b = |m: &str, p: &str, q: Option<&str>| Rt { query: q.map(String::from), api: Some(api.into()), dialect: dialect.map(String::from), ..rt(m, p, true, family(api)) };
    let f = |m: &str, p: &str| rt(m, p, false, Family::None);
    match api {
        "chat_completions" => vec![b("POST", "chat/completions", None), f("GET", "models")],
        "responses" => vec![b("POST", "responses", None), f("GET", "models")],
        "messages" => vec![b("POST", "messages", None), f("POST", "messages/count_tokens"), f("GET", "models")],
        "gemini_generate" => vec![b("POST", "models/{model}:streamGenerateContent", Some("alt=sse")), b("POST", "models/{model}:generateContent", None),
            f("POST", "models/{model}:countTokens"), f("GET", "models")],
        "gemini_interactions" => vec![b("POST", "interactions", None)],
        "converse" => vec![b("POST", "model/{model}/converse-stream", None), b("POST", "model/{model}/converse", None)],
        _ => Vec::new(),
    }
}

/// A `{model}` segment: `[A-Za-z0-9._@-]`, with `%3A` (any case) decoded to `:` and no other escape.
fn model_seg(s: &str) -> Option<String> {
    let (b, mut out, mut i) = (s.as_bytes(), String::new(), 0);
    while i < b.len() {
        match b[i] {
            b'%' if b.get(i + 1) == Some(&b'3') && matches!(b.get(i + 2), Some(b'A' | b'a')) => (out.push(':'), i += 3),
            c if c.is_ascii_alphanumeric() || b"._@-".contains(&c) => (out.push(c as char), i += 1),
            _ => return None,
        };
    }
    (!out.is_empty() && out != "." && out != "..").then_some(out)
}

/// `path` against a template; Some(the model a `{model}` segment names, if any).
fn fit(tpl: &str, path: &str) -> Option<Option<String>> {
    let (t, p): (Vec<&str>, Vec<&str>) = (tpl.split('/').collect(), path.split('/').collect());
    if t.len() != p.len() {
        return None;
    }
    let mut model = None;
    for (t, p) in t.iter().zip(&p) {
        match t.strip_prefix("{model}") {
            None if t == p => {}
            None => return None,
            Some(act) => model = Some(model_seg(p.strip_suffix(act)?)?),
        }
    }
    Some(model)
}

/// Why no route took a request: no route has the path, another method has it, or its query is not the fixed one.
#[derive(Debug, PartialEq)]
pub enum Miss { Path, Method, Query }

/// The route `method rest` takes and the model its path names. A registry provider (`strict`) forwards a query only
/// where the route fixes exactly that query, or on GET and HEAD; a schema-1 provider forwards any query, as before.
pub fn find<'a>(routes: &'a [Rt], method: &str, rest: &str, query: &str, strict: bool) -> Result<(&'a Rt, Option<String>), Miss> {
    let mut miss = Miss::Path;
    for r in routes {
        let Some(model) = fit(&r.path, rest) else { continue };
        let q = !strict || r.query.as_ref().map_or(query.is_empty() || matches!(method, "GET" | "HEAD"), |q| q == query);
        match (r.method == method, q) {
            (true, true) => return Ok((r, model)),
            (true, false) => miss = Miss::Query,
            (false, _) if miss == Miss::Path => miss = Miss::Method,
            _ => {}
        }
    }
    Err(miss)
}

/// §3.4.7 (CAT-12): the reason a destination and zone-facing path are on the catalog's ToS denylist. PV-20 note 2: the
/// host is compared without its port, a trailing dot or case, and the path without case, so no spelling of a denied
/// route passes.
pub fn denied(dest: &str, full: &str) -> Option<&'static str> {
    let full = full.to_ascii_lowercase();
    DENY.iter().find(|(h, pre, _)| *h == deny_host(dest) && full.starts_with(pre)).map(|x| x.2)
}

pub(super) fn deny_host(dest: &str) -> String {
    dest.rsplit_once(':').map_or(dest, |x| x.0).trim_end_matches('.').to_ascii_lowercase()
}

/// §3.4.7's other row (PV-20 note 2): the Anthropic API with a bearer credential. The API takes its keys in
/// `x-api-key`; a bearer there is a Claude subscription's OAuth token, which other apps may not use.
pub fn denied_auth(dest: &str, auth: Auth) -> Option<&'static str> {
    (deny_host(dest) == "api.anthropic.com" && matches!(auth, Auth::Bearer | Auth::OauthPkce)).then_some("a bearer (OAuth) credential on the Anthropic API (PROHIBITED)")
}

/// `^[a-z0-9][a-z0-9-]{0,62}$` (§3.5.1): no param carries a dot, a slash, a colon or a brace into a host or a path.
pub fn param_ok(v: &str) -> bool {
    (1..=63).contains(&v.len()) && !v.starts_with('-') && v.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// Until PV-04 settles through `price::cost`, a catalog-priced model meters at its row's dearest price in each class
/// (every era, window and tier) times its dearest multiplier, its account fee and the selected endpoint factors: an
/// upper bound on every bill the row can produce. `cap` is the same without the factors (a gateway's `max_price`).
fn ceiling(r: &Rate, geo: &[String], min_level: u8) -> (Model, (u64, u64)) {
    let mut p = [0u64; 7];
    for b in r.eras.iter().flat_map(|e| e.windows.values().chain(e.tiers.iter().flat_map(|t| t.windows.values()))) {
        p.iter_mut().zip([b.input, b.cached, b.w5, b.w30, b.w60, b.w720, b.output]).for_each(|(x, y)| *x = (*x).max(y));
    }
    let mult = r.mult.values().flatten().copied().max().unwrap_or(0).max(1_000_000);
    let f = [mult, r.fee_ppm].into_iter().chain(geo.iter().filter_map(|g| r.geo.get(g).copied()))
        .fold(1_000_000u128, |f, x| (f * u128::from(x)).div_ceil(1_000_000));
    let s = |x: u64| (u128::from(x) * f).div_ceil(1_000_000).min(u128::from(u64::MAX)) as u64;
    (Model { min_level, input: s(p[0]), cache_read: s(p[1]), cache_write: s(p[2].max(p[3])), cache_write_1h: s(p[4].max(p[5])), output: s(p[6]),
        reserve_out: 65_536 }, (p[0], p[6]))
}

/// An owner price block (`[providers.<id>.price."<m>"]`, a custom model's `price`): decimal USD per 1M tokens with the
/// catalog's keys; an absent cache read bills at input, absent writes at twice input (as schema 1, egress.md §3.4).
fn owner(t: &T, path: &str, min_level: u8, e: &mut Vec<Finding>) -> Option<Model> {
    let m = |k: &str| t.get(k).map(|v| v.as_str().and_then(crate::charter::musd));
    let w = |k: &str| t.get("cache_write").and_then(|c| c.get(k)).map(|v| v.as_str().and_then(crate::charter::musd));
    let keys_ok = t.as_table().is_some_and(|x| x.keys().all(|k| ["input", "cached_input", "output", "cache_write"].contains(&k.as_str())))
        && t.get("cache_write").is_none_or(|c| c.as_table().is_some_and(|c| c.keys().all(|k| ["5m", "30m", "1h"].contains(&k.as_str()))));
    let (Some(Some(input)), Some(Some(output))) = (m("input"), m("output")) else {
        e.push(err(path, "C20", "a price needs input and output as decimal USD per 1M tokens (\"1.25\")"));
        return None;
    };
    let vals = [m("cached_input"), w("5m"), w("30m"), w("1h")];
    if !keys_ok || vals.iter().any(|v| matches!(v, Some(None))) {
        e.push(err(path, "C20", "price keys are input, cached_input, output and cache_write.{5m,30m,1h}, each decimal USD per 1M tokens"));
        return None;
    }
    let [c, w5, w30, w1] = vals.map(Option::flatten);
    let w = w5.or(w30).unwrap_or(input.saturating_mul(2));
    Some(Model { min_level, input, cache_read: c.unwrap_or(input), cache_write: w, cache_write_1h: w1.unwrap_or(w.max(input.saturating_mul(2))), output, reserve_out: 65_536 })
}

/// A charter model entry: `<id> = <min_level>` or `{min_level, catalog?, price?, context?, max_out?}`; the id in the
/// catalog's grammar (CAT-14).
pub fn model_entry(id: &str, v: &T, path: &str, extra: &[&str], e: &mut Vec<Finding>) -> Option<(u8, Option<String>, Option<T>)> {
    let lvl = |x: Option<&T>| x.and_then(T::as_integer).filter(|n| (0..=4).contains(n)).map(|n| n as u8);
    let id_ok = (1..=128).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:@/+-".contains(&c));
    match v {
        _ if !id_ok => None,
        T::Integer(_) => lvl(Some(v)).map(|l| (l, None, None)),
        T::Table(t) if t.keys().all(|k| ["min_level", "catalog", "price"].contains(&k.as_str()) || extra.contains(&k.as_str())) => {
            let cat = t.get("catalog").map(|c| c.as_str().map(String::from));
            match (lvl(t.get("min_level")), cat) {
                (Some(l), Some(Some(c))) => Some((l, Some(c), t.get("price").cloned())),
                (Some(l), None) => Some((l, None, t.get("price").cloned())),
                _ => None,
            }
        }
        _ => None,
    }
    .or_else(|| {
        e.push(err(path, "C20", format!("a model id matches ^[A-Za-z0-9._:@/+-]{{1,128}}$ and its entry is a level 0–4 or {{min_level, catalog, price{}}}",
            extra.iter().map(|x| format!(", {x}")).collect::<String>())));
        None
    })
}

/// The classes in force: the charter's `[actions]` classes, with the registry's `[providers.<id>]` entries joining
/// `providers` (its level, volume and rate). The findings are C20's against `cat`.
pub fn classes(ch: &Charter, cat: &Catalog) -> (BTreeMap<String, Class>, Vec<Finding>) {
    let mut cs = super::classes::compile(&ch.actions);
    let taken: Vec<String> = cs.values().filter(|c| c.model).flat_map(|c| c.providers.keys().cloned()).collect();
    let (reg, found) = compile(&ch.providers, cat, &ch.catalog.accept_unverified, ch.root.test_mode, &taken);
    if let Some(c) = cs.get_mut("providers") {
        c.providers.extend(reg);
    }
    (cs, found)
}

/// C20 for `charter check`: the registry's findings, and in schema 2 at least one model admitted at L0.
pub fn check(ch: &Charter, cat: &Catalog) -> Vec<Finding> {
    let (cs, mut found) = classes(ch, cat);
    let l0 = cs.get("providers").into_iter().flat_map(|c| c.providers.values()).filter_map(|p| p.reg.as_ref())
        .any(|r| r.models.values().any(|g| g.off.is_none() && g.md.min_level == 0));
    if ch.schema_version == 2 && !l0 {
        found.push(err("providers", "C20", "schema 2 needs at least one [providers.<id>] model with min_level = 0 that can be admitted"));
    }
    found
}

/// The gate `model` is admitted under: its own; on a gateway, an id with a routing suffix (`:nitro`, `:online`) whose
/// base is listed has no row (the suffix changes the tier or adds web search), so `class.unpriced`; else `class.model`.
pub fn gate<'a>(r: &'a Reg, model: &str) -> Result<&'a Gate, (&'static str, String)> {
    r.models.get(model).ok_or_else(|| match model.rsplit_once(':') {
        Some((base, sfx)) if r.kind == "gateway" && r.models.contains_key(base) =>
            ("class.unpriced", format!("model {model:?}: the routing suffix :{sfx} has no catalog row (it changes the tier or adds tools)")),
        _ => ("class.model", format!("model {model:?} is not listed for this provider")),
    })
}

/// C20: the charter's `[providers.<id>]` entries against the active catalog. `taken`: the ids a schema-1 class
/// already serves. A provider with a structural error is left out; a model that cannot be admitted (a disabled,
/// unverified or unpriced row) stays in with its reason, so a catalog update that removes a row refuses that model
/// `class.unpriced` instead of failing the whole charter.
pub fn compile(src: &toml::Table, cat: &Catalog, accept: &[String], test: bool, taken: &[String]) -> (BTreeMap<String, Provider>, Vec<Finding>) {
    let (mut out, mut e) = (BTreeMap::new(), Vec::new());
    for (id, v) in src {
        let k = |f: &str| if f.is_empty() { format!("providers.{id}") } else { format!("providers.{id}.{f}") };
        let Some(t) = v.as_table() else {
            e.push(err(&k(""), "C20", "must be a table"));
            continue;
        };
        e.extend(t.keys().filter(|f| !KEYS.contains(&f.as_str())).map(|f| err(&k(f), "C20", "unknown key")));
        if !crate::providers::provider_id_ok(id) || taken.contains(id) {
            e.push(err(&k(""), "C20", "a provider id matches ^[a-z][a-z0-9_-]{0,31}$ and is not also a provider of an [actions] class"));
            continue;
        }
        match t.get("enabled") {
            Some(T::Boolean(false)) => continue,
            Some(T::Boolean(true)) | None => {}
            Some(_) => e.push(err(&k("enabled"), "C20", "must be a boolean")),
        }
        // provider-level limits (§4.2) are not enforced by this Root release: refused, never silently ignored
        // (PV-08: the ChatGPT plan's `requests_per_day` is its own daily request cap, `auth::Params`, not a provider limit)
        for f in ["requests_per_day", "bytes_per_day", "rate_per_min"].into_iter().filter(|f| t.contains_key(*f) && !(*f == "requests_per_day" && id == crate::auth::oauth::PROVIDER)) {
            e.push(err(&k(f), "C20", "provider-level limits are not enforced in this release; set them on [actions.providers]"));
        }
        let p = match t.get("kind").map(T::as_str) {
            None => from_catalog(id, t, cat, accept, &k, &mut e),
            Some(Some("custom")) => custom(t, cat, &k, &mut e),
            Some(Some("local")) => super::local::entry(t, test, &k, &mut e),
            Some(_) => {
                e.push(err(&k("kind"), "C20", "is \"custom\" or \"local\"; a catalog provider takes its kind from the catalog"));
                None
            }
        };
        if let Some(p) = p {
            if !p.reg.as_ref().is_some_and(|r| r.models.values().any(|g| g.off.is_none())) {
                e.push(err(&k("models"), "C20", "lists no model that can be admitted"));
            }
            out.insert(id.clone(), p);
        }
    }
    (out, e)
}

/// The models table of a registry provider: each gate priced by the owner, or by its catalog row (`<pid>/<row>`).
fn gates(pid: &str, t: &toml::Table, cat: &Catalog, accept: &[String], geo: &[String], k: &dyn Fn(&str) -> String, e: &mut Vec<Finding>)
    -> BTreeMap<String, Gate> {
    let prices = t.get("price").and_then(T::as_table);
    if t.get("price").is_some_and(|p| !p.is_table()) {
        e.push(err(&k("price"), "C20", "must be a table of \"<model>\" = {price}"));
    }
    let models = t.get("models").and_then(T::as_table);
    for m in prices.into_iter().flat_map(|p| p.keys()).filter(|m| !models.is_some_and(|ms| ms.contains_key(*m))) {
        e.push(err(&k(&format!("price.{m}")), "C20", "prices a model the provider does not list"));
    }
    let mut out = BTreeMap::new();
    for (m, v) in models.into_iter().flatten() {
        let mk = k(&format!("models.{m}"));
        let Some((lvl, row, price)) = model_entry(m, v, &mk, &[], e) else { continue };
        let key = format!("{pid}/{}", row.as_deref().unwrap_or(m));
        let r = cat.models.get(&key);
        let price = price.or_else(|| prices.and_then(|p| p.get(m)).cloned());
        let own = price.as_ref().and_then(|p| owner(p, &format!("{mk}.price"), lvl, e));
        // an owner price enables a row the catalog has not verified, or does not have (the charter's own number)
        let off = match (r, &own) {
            (_, Some(_)) => None,
            (None, None) => Some(format!("{key} is not in the active catalog, and the charter does not price it")),
            (Some(r), None) if r.disabled.is_some() => Some(format!("{key} is disabled in the catalog: {}", r.disabled.as_deref().unwrap_or(""))),
            (Some(r), None) if !Catalog::enabled(r, accept) => Some(format!("{key} is unverified (list it in catalog.accept_unverified to enable it)")),
            (Some(r), None) if r.rate.is_none() => Some(format!("{key} has no price")),
            _ => None,
        };
        if let Some(why) = &off {
            e.push(err(&mk, "C20", format!("cannot be admitted: {why}")));
        }
        let (md, cap) = match (&own, r.and_then(|r| r.rate.as_ref())) {
            (Some(o), _) => (o.clone(), (o.input, o.output)),
            (None, Some(rate)) => ceiling(rate, geo, lvl),
            (None, None) => (Model { min_level: lvl, input: 0, cache_read: 0, cache_write: 0, cache_write_1h: 0, output: 0, reserve_out: 65_536 }, (0, 0)),
        };
        let only = r.and_then(|r| r.caps["gateway"]["only"].as_array()).into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
        let apis = r.map(|r| r.apis.clone()).unwrap_or_default();
        out.insert(m.clone(), Gate { md, row: r.map(|_| key), owner: own.is_some(), off, only, cap, apis });
    }
    out
}

/// A catalog provider: the catalog's host, base path, auth kinds and routes, with the charter's params expanded.
fn from_catalog(id: &str, t: &toml::Table, cat: &Catalog, accept: &[String], k: &dyn Fn(&str) -> String, e: &mut Vec<Finding>) -> Option<Provider> {
    let Some(cp) = cat.providers.get(id).filter(|p| p.kind != "local-template") else {
        e.push(err(&k(""), "C20", format!("is not a provider of the active catalog {} (your own endpoint takes kind = \"custom\" or \"local\")", cat.version)));
        return None;
    };
    let n = e.len();
    for f in ["base_url", "api", "dialect", "endpoint", "server"].into_iter().filter(|f| t.contains_key(*f)) {
        e.push(err(&k(f), "C20", "is not a key of a catalog provider (the catalog gives it; your own endpoint takes kind = \"custom\" or \"local\")"));
    }
    let given: BTreeMap<String, String> = match t.get("params") {
        None => BTreeMap::new(),
        Some(T::Table(p)) => p.iter().map(|(a, b)| (a.clone(), b.as_str().unwrap_or("").to_string())).collect(),
        Some(_) => BTreeMap::from([(String::new(), String::new())]),
    };
    for (a, b) in &given {
        if !cp.params.contains(a) || !PARAMS.contains(&a.as_str()) || !param_ok(b) {
            e.push(err(&k(&format!("params.{a}")), "C20", format!("{id} takes the params [{}], each matching ^[a-z0-9][a-z0-9-]{{0,62}}$", cp.params.join(", "))));
        }
    }
    for a in cp.params.iter().filter(|a| !given.contains_key(*a)) {
        e.push(err(&k("params"), "C20", format!("{id} needs param {a:?}")));
    }
    let host = cp.host_by_param.iter().find_map(|(a, by)| given.get(a).and_then(|v| by.get(v))).or(cp.host.as_ref());
    let expand = |s: &str| given.iter().fold(s.to_string(), |s, (a, v)| s.replace(&format!("{{{a}}}"), v));
    let dest = host.map(|h| expand(h)).unwrap_or_default();
    let base = expand(&cp.base_path);
    let auth = match t.get("auth") {
        None => cp.auth.first().cloned().unwrap_or_else(|| "none".into()),
        Some(a) => a.as_str().filter(|a| cp.auth.iter().any(|x| x == a)).map(String::from).unwrap_or_else(|| {
            e.push(err(&k("auth"), "C20", format!("{id} takes auth {}", cp.auth.join(" or "))));
            String::new()
        }),
    };
    let dc = match t.get("data_collection").map(T::as_str) {
        None | Some(Some("deny")) => false,
        Some(Some("allow")) if cp.kind == "gateway" => true,
        _ => {
            e.push(err(&k("data_collection"), "C20", "\"deny\" or \"allow\", on a gateway only"));
            false
        }
    };
    let mut geo: Vec<String> = t.get("geo").and_then(T::as_array).into_iter().flatten().filter_map(|g| g.as_str().map(String::from)).collect();
    if given.get("location").is_some_and(|l| l != "global") || given.contains_key("region") {
        geo.push("regional_endpoint".into());
    }
    if t.get("geo").is_some_and(|g| g.as_array().is_none_or(|a| a.iter().any(|x| !x.as_str().is_some_and(|x| ["us_data_zone", "data_residency"].contains(&x))))) {
        e.push(err(&k("geo"), "C20", "a list of the endpoint factors that apply: \"us_data_zone\", \"data_residency\""));
    }
    let dialect = cp.view["dialect"].as_str().map(String::from);
    let routes: Vec<Rt> = cp.routes.iter().map(|r| Rt { method: r.method.clone(), path: r.path.clone(), query: r.query.clone(), billed: r.billed,
        api: r.api.clone(), family: if r.billed { r.api.as_deref().map_or(Family::None, family) } else { Family::None },
        dialect: r.dialect.clone().or_else(|| dialect.clone()), auth: (id == "deepseek" && r.path.starts_with("anthropic/")).then_some(Auth::XApiKey) }).collect();
    for r in &routes {
        if let Some(why) = denied(&dest, &format!("{base}{}{}", if base.is_empty() { "" } else { "/" }, r.path)) {
            e.push(err(&k(""), "C20", format!("charter.route_denied: {} {} matches the ToS denylist: {why}", r.method, r.path)));
        }
    }
    if crate::auth::internal(&dest) { // AU-08: the Root's own auth endpoints
        e.push(err(&k(""), "C20", format!("{dest} is a Root-internal auth endpoint, never a model destination")));
    }
    if dest.contains('{') || e.len() > n {
        return None;
    }
    // PV-07: the auth kind and its parameters (SigV4's region from the charter's params and, PV-15a, its service from
    // the catalog; `command`; the plan's requests_per_day), checked as `auth::Params` checks a schema-1 provider table
    let kind = Auth::parse(&auth);
    if let Some(why) = kind.and_then(|a| denied_auth(&dest, a)) {
        e.push(err(&k("auth"), "C20", format!("charter.route_denied: {why}")));
    }
    let mut pt = toml::Table::new();
    if let Some(r) = given.get("region") {
        pt.insert("region".into(), T::String(r.clone()));
    }
    if let Some(s) = &cp.sigv4_service {
        pt.insert("service".into(), T::String(s.clone()));
    }
    for f in ["command", "requests_per_day"] {
        if let Some(v) = t.get(f) {
            pt.insert(f.into(), v.clone());
        }
    }
    let params = crate::auth::Params::parse(&pt, kind).unwrap_or_else(|why| {
        e.push(err(&k("auth"), "C20", why));
        Default::default()
    });
    if e.len() > n {
        return None;
    }
    let models = gates(id, t, cat, accept, &geo, k, e);
    Some(Provider { host: dest, base_path: if base.is_empty() { base } else { format!("/{base}") }, auth: kind.unwrap_or(Auth::Bearer),
        api: None, local: false, no_auth: false, routes, params,
        reg: Some(Box::new(Reg { kind: cp.kind.clone(), auth, dialect, models, data_collection: dc, server: None, geo })) })
}

/// §3.5.6: an owner endpoint over https with the api's standard routes; every model priced by the charter (or by a
/// catalog row through `price.from`).
fn custom(t: &toml::Table, cat: &Catalog, k: &dyn Fn(&str) -> String, e: &mut Vec<Finding>) -> Option<Provider> {
    let s = |f: &str| t.get(f).and_then(T::as_str);
    let n = e.len();
    let url = s("base_url").unwrap_or("");
    let (dest, base) = match crate::providers::parse_url(url, false) {
        Ok(x) => x,
        Err(why) => {
            e.push(err(&k("base_url"), "C20", format!("charter.custom_endpoint: https://<DNS name>[:port][/path] only (no IP literal, no plain http; a server on \
                this computer is kind = \"local\"): {why}")));
            (String::new(), String::new())
        }
    };
    if crate::auth::internal(&dest) { // AU-08: the Root's own auth endpoints
        e.push(err(&k("base_url"), "C20", format!("charter.custom_endpoint: {dest} is a Root-internal auth endpoint, never a model destination")));
    }
    let api = s("api").filter(|a| APIS.contains(a)).unwrap_or_else(|| {
        e.push(err(&k("api"), "C20", format!("one of {}", APIS.join(", "))));
        ""
    });
    let dialect = s("dialect").or((api == "chat_completions").then_some("generic"));
    if dialect.is_some_and(|d| !(1..=32).contains(&d.len()) || !d.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')) {
        e.push(err(&k("dialect"), "C20", "a dialect id is [a-z0-9-]{1,32}"));
    }
    let auth = s("auth").unwrap_or("bearer");
    if !["bearer", "x-api-key", "api-key", "goog-api-key"].contains(&auth) || t.get("auth").is_some_and(|a| !a.is_str()) {
        e.push(err(&k("auth"), "C20", "bearer, x-api-key, api-key or goog-api-key"));
    }
    for f in ["server", "endpoint", "params", "data_collection", "geo", "command"].into_iter().filter(|f| t.contains_key(*f)) {
        e.push(err(&k(f), "C20", "is not a key of a custom provider"));
    }
    if let Some(why) = Auth::parse(auth).and_then(|a| denied_auth(&dest, a)) {
        e.push(err(&k("auth"), "C20", format!("charter.route_denied: {why}")));
    }
    let routes = api_routes(api, dialect);
    for r in &routes {
        if let Some(why) = denied(&dest, format!("{}/{}", base.trim_start_matches('/'), r.path).trim_start_matches('/')) {
            e.push(err(&k("base_url"), "C20", format!("charter.route_denied: {} {} matches the ToS denylist: {why}", r.method, r.path)));
        }
    }
    if e.len() > n {
        return None;
    }
    let mut models = BTreeMap::new();
    for (m, v) in t.get("models").and_then(T::as_table).into_iter().flatten() {
        let mk = k(&format!("models.{m}"));
        let Some((lvl, _, price)) = model_entry(m, v, &mk, &["context", "max_out"], e) else { continue };
        let from = price.as_ref().and_then(|p| p.get("from")).map(|f| f.as_str().and_then(|f| cat.models.get(f)).and_then(|r| r.rate.as_ref()));
        let md = match (from, &price) {
            (Some(Some(rate)), Some(p)) if p.as_table().is_some_and(|p| p.len() == 1) => Some(ceiling(rate, &[], lvl).0),
            (Some(_), _) => {
                e.push(err(&format!("{mk}.price.from"), "C20", "names a priced catalog row (\"<provider>/<model>\"), with no other price key"));
                None
            }
            (None, Some(p)) => owner(p, &format!("{mk}.price"), lvl, e),
            (None, None) => {
                e.push(err(&mk, "C20", "a custom provider prices every model (price = {input, output, …} or {from = \"<provider>/<model>\"})"));
                None
            }
        };
        if let Some(md) = md {
            let cap = (md.input, md.output);
            models.insert(m.clone(), Gate { md, row: None, owner: true, off: None, only: Vec::new(), cap, apis: Vec::new() });
        }
    }
    Some(Provider { host: dest, base_path: base, auth: Auth::parse(auth).unwrap_or(Auth::Bearer), api: None, local: false, no_auth: false, routes,
        params: Default::default(), reg: Some(Box::new(Reg { kind: "custom".into(), auth: auth.into(), dialect: dialect.map(String::from), models, data_collection: false, server: None, geo: Vec::new() })) })
}

/// docs/root/catalog.md §5 for the charter's own providers (`custom`, `local`), in lane CAT's shapes with `"source":
/// "charter"`: their zone-facing routes and models, so the kernel routes them and the body has a `ModelInfo`. No
/// host, endpoint, base path, key or param; a custom model's owner price as CAT publishes owner prices.
pub fn view_rows(cs: &BTreeMap<String, Class>, ch: &Charter) -> (Vec<Value>, Vec<Value>) {
    let (mut ps, mut ms) = (Vec::new(), Vec::new());
    let regs = cs.get("providers").into_iter().flat_map(|c| c.providers.iter()).filter_map(|(id, p)| p.reg.as_ref().map(|r| (id, p, r)));
    for (id, p, r) in regs.filter(|x| matches!(x.2.kind.as_str(), "custom" | "local")) {
        let local = r.kind == "local";
        let routes: Vec<Value> = p.routes.iter().map(|x| json!({"api": x.api, "balance": false, "dialect": x.dialect, "meter": if x.billed { "billed" } else { "free" },
            "method": x.method, "path": x.path, "query": x.query})).collect();
        ps.push(json!({"default_model": r.models.keys().next(), "dialect": r.dialect, "display": id, "id": id, "key_hint": null, "kind": r.kind,
            "routes": routes, "source": "charter"}));
        let entry = |m: &str, k: &str| ch.providers.get(id).and_then(|t| t.get("models")).and_then(|x| x.get(m)).and_then(|x| x.get(k)).and_then(T::as_integer);
        let apis: Vec<&str> = p.routes.iter().filter(|x| x.billed).filter_map(|x| x.api.as_deref()).collect();
        for (m, g) in &r.models {
            let (ctx, out) = (entry(m, "context"), entry(m, "max_out").unwrap_or(16_384));
            let price = if local { Value::Null } else { crate::catalog::price_view(&crate::catalog::owner_rate(None, super::money::owner_block(&g.md)), "owner") };
            ms.push(json!({"apis": apis, "billing": if local { "local" } else { "tokens" }, "caching": if local { "local_prefix" } else { "none" },
                "confidence": "owner", "context": ctx.unwrap_or(128_000), "ctx_known": ctx.is_some(), "default_effort": null, "default_max_tokens": out,
                "dialect": null, "display": null, "edit_rule": "free", "effort": {}, "enabled": true, "forced_tool_choice": false, "gateway": null,
                "images": false, "key": format!("{id}/{m}"), "max_out": out, "min_cache_tokens": 0, "model": m, "parallel_tools": false, "price": price,
                "provider": id, "reasoning": "optional", "replay": "none", "served_as": null, "shadow_price": null, "source": "charter", "status": "current",
                "tier": if local { "local" } else { "strong" }, "tools": true, "verified_date": "", "why_not": null, "wire_verified": "docs"}));
        }
    }
    (ps, ms)
}
