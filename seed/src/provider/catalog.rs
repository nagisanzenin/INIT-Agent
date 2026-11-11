//! The Root's published model catalog, `INIT_HOME/root/catalog.json` (providers-v2 §3.2.7, §4.3), read
//! into a `ModelInfo`. This is the only module that knows the view's format: the Root's catalog lane
//! owns it, so a change of format touches this file alone. The view carries wire hints only (limits,
//! effort map, replay and edit rules, caching kind, dialect, route). The Root meters and routes from
//! its own catalog whatever the body reads here.
//!
//! The format is lane CAT's contract, docs/root/catalog.md §5 (v1; fixture
//! `testdata/catalog/view-v1.json`). Fields the body does not use (prices, schedules, tiers, billing,
//! status, verification) are ignored: additions keep `v: 1`, so the view may grow without a body change.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::dialect;
use super::models::intern;
use crate::context::model::{Api, Breakpoints, CacheProfile};
use crate::model::{EditRule, Effort, EffortMap, ModelInfo, Replay};

/// The view's path under `INIT_HOME`.
pub const FILE: &str = "root/catalog.json";

#[derive(Debug, Deserialize)]
pub struct View {
    v: u64,
    #[serde(default)]
    pub catalog_version: String,
    providers: Vec<ProviderRow>,
    models: Vec<ModelRow>,
}

#[derive(Debug, Deserialize)]
struct ProviderRow {
    id: String,
    #[serde(default)]
    dialect: Option<String>,
    #[serde(default)]
    routes: Vec<RouteRow>,
}

#[derive(Debug, Deserialize)]
struct RouteRow {
    method: String,
    /// What follows `/<provider id>/` on the wire; `{model}` is the model id.
    path: String,
    /// A fixed query (`alt=sse`), or null.
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    api: Option<String>,
    /// Null: the provider's.
    #[serde(default)]
    dialect: Option<String>,
    meter: String,
}

#[derive(Debug, Deserialize)]
struct ModelRow {
    provider: String,
    #[serde(rename = "model")]
    id: String,
    /// False: the catalog disables the row (or the charter does not accept an unverified one); the
    /// Root refuses its requests as unpriced.
    enabled: bool,
    #[serde(default)]
    why_not: Option<String>,
    context: u64,
    max_out: u32,
    default_max_tokens: u32,
    /// In the catalog's order of preference.
    apis: Vec<String>,
    images: bool,
    replay: String,
    edit_rule: String,
    /// level → wire value, or `false` for "not sent"; a level that is not a key is not offered.
    effort: BTreeMap<String, Value>,
    /// Null for a model without reasoning effort.
    #[serde(default)]
    default_effort: Option<String>,
    /// Responses' `reasoning.context`: "auto", "current_turn" or "all_turns"; null: not sent.
    #[serde(default)]
    reasoning_context: Option<String>,
    caching: String,
    #[serde(default)]
    min_cache_tokens: u32,
    /// The model's own dialect; null for the provider's.
    #[serde(default)]
    dialect: Option<String>,
    /// A gateway row's routing (`{"only": [<upstream>]}`), else null (providers-v2 §3.5.4).
    #[serde(default)]
    gateway: Option<Value>,
    /// The resolved prices (µUSD per MTok per window and tier); null for plan and local rows.
    #[serde(default)]
    price: Option<Value>,
}

/// The fixed routing object of a gateway row (providers-v2 §3.5.4; D-facts W-B-41): one upstream set,
/// no fallbacks, parameters required, no data collection, and a hard price cap at the row's dearest
/// window and tier, in USD per MTok. The Root checks it against its own row; "" for any other row.
fn gateway_extra(dialect: &str, gateway: Option<&Value>, price: Option<&Value>) -> String {
    let (Some(only), "openrouter") = (gateway.and_then(|g| g.get("only")), dialect) else {
        return String::new();
    };
    let mut prompt = 0u64;
    let mut completion = 0u64;
    let mut windows: Vec<&Value> = Vec::new();
    if let Some(p) = price {
        windows.extend(p.get("windows").and_then(Value::as_object).into_iter().flat_map(|w| w.values()));
        for t in p.get("tiers").and_then(Value::as_array).into_iter().flatten() {
            windows.extend(t.get("windows").and_then(Value::as_object).into_iter().flat_map(|w| w.values()));
        }
    }
    for w in windows {
        prompt = prompt.max(w.get("input").and_then(Value::as_u64).unwrap_or(0));
        completion = completion.max(w.get("output").and_then(Value::as_u64).unwrap_or(0));
    }
    let usd = |musd: u64| {
        let s = format!("{}.{:06}", musd / 1_000_000, musd % 1_000_000);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    let v = serde_json::json!({"provider": {"allow_fallbacks": false, "data_collection": "deny",
        "max_price": {"completion": usd(completion), "prompt": usd(prompt)}, "only": only, "require_parameters": true}});
    crate::log::icj::to_string(&v).unwrap_or_default()
}

/// The kernel's copy of the view in a probe root (lane KT, PV-09): `ProbeRoot::create` clones the
/// live view there, beside the probe's `boot.json`, because a probe body may read the real
/// `INIT_HOME/root` but not its own root's `root/`. The kernel never writes it in the live home.
pub const PROBE_FILE: &str = "state/kernel/catalog.json";

/// The view under `home` (the probe copy first); `Ok(None)` when there is none (unit tests, mock
/// homes, a Root before v0.6).
pub fn read(home: &Path) -> Result<Option<View>, String> {
    match read_at(&home.join(PROBE_FILE))? {
        Some(v) => Ok(Some(v)),
        None => read_at(&home.join(FILE)),
    }
}

pub fn read_at(path: &Path) -> Result<Option<View>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let view: View =
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if view.v != 1 {
        return Err(format!(
            "{}: view format v{}, this body reads v1",
            path.display(),
            view.v
        ));
    }
    Ok(Some(view))
}

fn replay(s: &str) -> Option<Replay> {
    Some(match s {
        "mandatory" => Replay::Mandatory,
        "mandatory_with_tools" => Replay::MandatoryWithTools,
        "recommended" => Replay::Recommended,
        "drop_after_final" => Replay::DropAfterFinal,
        "none" => Replay::None,
        _ => return None,
    })
}

fn edit_rule(s: &str) -> Option<EditRule> {
    Some(match s {
        "free" => EditRule::Free,
        "closed_round" => EditRule::ClosedRound,
        _ => return None,
    })
}

/// A level the map does not list is not sent, like an explicit `false`.
fn effort_map(m: &BTreeMap<String, Value>) -> Result<EffortMap, String> {
    let mut out = [None; 5];
    for (k, v) in m {
        let level = Effort::parse(k).ok_or_else(|| format!("effort level {k:?}"))?;
        out[level as usize] = match v {
            Value::String(s) => Some(intern(s)),
            Value::Bool(false) => None,
            other => return Err(format!("effort.{k} = {other}")),
        };
    }
    Ok(EffortMap(out))
}

impl View {
    /// `provider/id` as a `ModelInfo`: `Ok(None)` when the view does not list it, `Err` when it does
    /// but the model is disabled or this body cannot speak it (none of its apis is implemented here,
    /// its dialect is unknown, or a field is out of range). The api is the first of the row's `apis`
    /// this body implements; its route is the provider's first billed `POST` route for that api, and
    /// the dialect the route's, else the model's, else the provider's.
    pub fn model_info(&self, provider: &str, id: &str) -> Result<Option<ModelInfo>, String> {
        self.model_info_api(provider, id, None)
    }

    /// `model_info` on a chosen surface. `want` is test mode's `INIT_TEST_API` (boot.md §4.1,
    /// providers-v2 PV-19; `Vars::test_api` is its only source, None outside test mode): the api to
    /// speak instead of the row's first. It must be an api this body implements, one the row lists
    /// and one the provider has a billed route for; anything else is an error (the boot check's
    /// exit 78), never the row's first api instead.
    pub fn model_info_api(&self, provider: &str, id: &str, want: Option<&str>) -> Result<Option<ModelInfo>, String> {
        let Some(m) = self.models.iter().find(|m| m.provider == provider && m.id == id) else {
            return Ok(None);
        };
        if !m.enabled {
            return Err(format!(
                "{provider}/{id} is disabled in the Root's catalog ({})",
                m.why_not.as_deref().unwrap_or("no reason given")
            ));
        }
        let p = self
            .providers
            .iter()
            .find(|p| p.id == provider)
            .ok_or_else(|| format!("provider {provider:?} is not in the view"))?;
        let offered: Vec<Api> = match want {
            None => m.apis.iter().filter_map(|a| Api::parse(a)).collect(),
            Some(w) => {
                let api = Api::parse(w).ok_or_else(|| {
                    format!("INIT_TEST_API={w:?}: this body implements {:?}", Api::ALL.map(Api::as_str))
                })?;
                if !m.apis.iter().any(|a| a == w) {
                    return Err(format!("INIT_TEST_API={w:?}: {provider}/{id} offers {:?}", m.apis));
                }
                vec![api]
            }
        };
        let Some((api, route)) = offered.into_iter().find_map(|api| {
            let r = p.routes.iter().find(|r| {
                r.method == "POST" && r.meter == "billed" && r.api.as_deref() == Some(api.as_str())
            })?;
            Some((api, r))
        }) else {
            if let Some(w) = want {
                return Err(format!("INIT_TEST_API={w:?}: provider {provider:?} has no billed POST route for it"));
            }
            return Err(format!(
                "{provider}/{id} offers {:?}; this body implements {:?}",
                m.apis,
                Api::ALL.map(Api::as_str)
            ));
        };
        let dialect_id = route
            .dialect
            .as_deref()
            .or(m.dialect.as_deref())
            .or(p.dialect.as_deref())
            .unwrap_or("");
        let dialect = dialect::lookup(api, dialect_id).ok_or_else(|| {
            format!("{provider}/{id}: dialect {dialect_id:?} of {} is not built in this body", api.as_str())
        })?;
        let replay = replay(&m.replay).ok_or_else(|| format!("replay {:?}", m.replay))?;
        let edit_rule = edit_rule(&m.edit_rule).ok_or_else(|| format!("edit_rule {:?}", m.edit_rule))?;
        // A model without reasoning effort sends none at any level; `High` is only its label.
        let default_effort = match m.default_effort.as_deref() {
            None => Effort::High,
            Some(e) => Effort::parse(e).ok_or_else(|| format!("default_effort {e:?}"))?,
        };
        let window = u32::try_from(m.context).map_err(|_| format!("context {}", m.context))?;
        if let Some(c) = m.reasoning_context.as_deref()
            && !matches!(c, "auto" | "current_turn" | "all_turns")
        {
            return Err(format!("reasoning_context {c:?}"));
        }
        if m.max_out == 0 || m.default_max_tokens == 0 || m.default_max_tokens > m.max_out || m.max_out >= window {
            return Err(format!(
                "{provider}/{id}: limits context {} max_out {} default_max_tokens {}",
                m.context, m.max_out, m.default_max_tokens
            ));
        }
        let provider = intern(provider);
        Ok(Some(ModelInfo {
            provider,
            api,
            dialect,
            id: intern(id),
            route: intern(&format!(
                "/{provider}/{}{}",
                route.path.replace("{model}", id),
                route.query.as_deref().map(|q| format!("?{q}")).unwrap_or_default()
            )),
            context_window: m.context,
            max_output: m.max_out,
            default_max_tokens: m.default_max_tokens,
            default_effort,
            effort: effort_map(&m.effort)?,
            reasoning_context: m.reasoning_context.as_deref().map(intern),
            images: m.images,
            replay,
            edit_rule,
            cache: CacheProfile {
                provider,
                model_window: window,
                max_output: m.default_max_tokens,
                strip_thinking_before_epoch: edit_rule == EditRule::ClosedRound,
                note_placement: dialect.note_placement(),
                breakpoints: match m.caching.as_str() {
                    "anthropic" => Breakpoints::Anthropic { max: 4 },
                    "openai_explicit" => Breakpoints::OpenAiExplicit { max: 4 },
                    _ => Breakpoints::None,
                },
                replay_raw_arguments: dialect.raw_arguments(),
                min_cacheable_tokens: m.min_cache_tokens,
            },
            extra: intern(&gateway_extra(dialect.id(), m.gateway.as_ref(), m.price.as_ref())),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::models::SEED_MODELS;

    fn fixture() -> View {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/provider/testdata/catalog/view-v1.json");
        read_at(&p).unwrap().unwrap()
    }

    /// CDX-01: the view's rows for the seed models give exactly the fallback table's `ModelInfo`, so a
    /// body that reads the view sends the same bytes as one that does not.
    #[test]
    fn cdx_01_view_rows_equal_the_fallback_table() {
        let v = fixture();
        assert_eq!(v.catalog_version, "2026.11.03.1");
        for seed in SEED_MODELS.iter().filter(|m| m.provider != "mock") {
            let info = v.model_info(seed.provider, seed.id).unwrap().unwrap();
            assert_eq!(&info, seed, "{}/{}", seed.provider, seed.id);
        }
        assert_eq!(v.model_info("deepseek", "deepseek-chat").unwrap(), None);
        assert_eq!(v.model_info("mock", "mock-frontier-1").unwrap(), None);
    }

    /// CDX-03 (the view half): a model whose apis this body does not implement (Bedrock Converse,
    /// v1.1), or whose dialect it does not know, is an error naming why; the boot check turns it into
    /// exit 78. Gemini generateContent is built (PV-13): AI Studio and Vertex both resolve.
    #[test]
    fn cdx_03_unknown_api_or_dialect_is_refused() {
        let v = fixture();
        let e = v.model_info("bedrock", "meta.llama-5").unwrap_err();
        assert!(e.contains("converse") && e.contains("implements"), "{e}");
        let g = v.model_info("google", "gemini-4-argon").unwrap().unwrap();
        assert_eq!((g.api, g.dialect.id()), (Api::GeminiGenerate, "ai-studio"));
        assert_eq!(g.route, "/google/v1beta/models/gemini-4-argon:streamGenerateContent?alt=sse");
        let g = v.model_info("vertex", "gemini-4-argon").unwrap().unwrap();
        assert_eq!((g.api, g.dialect.id()), (Api::GeminiGenerate, "vertex"));
        assert_eq!(g.route, "/vertex/google/models/gemini-4-argon:streamGenerateContent?alt=sse");
        let e = v.model_info("acme", "acme-1").unwrap_err();
        assert!(e.contains("\"acme-chat\"") && e.contains("not built"), "{e}");
        // Kimi's dialect is built (PV-11): its row gives a Chat model of that dialect.
        let k = v.model_info("moonshot", "kimi-k3").unwrap().unwrap();
        assert_eq!(k.dialect, dialect::Dialect::Chat(&dialect::KIMI));
    }

    /// The route and dialect rules: the route's dialect wins over the provider's, `{model}` expands,
    /// an absent level and `false` are both "not sent", and a bad field is refused.
    #[test]
    fn route_dialect_effort_and_bad_rows() {
        let mut v = fixture();
        let flash = v.models.iter_mut().find(|m| m.id == "deepseek-flash").unwrap();
        flash.apis = vec!["gemini_generate".into(), "messages".into()];
        flash.effort.insert("max".into(), Value::Bool(false));
        flash.effort.remove("xhigh");
        let info = v.model_info("deepseek", "deepseek-flash").unwrap().unwrap();
        assert_eq!(info.api, Api::Messages);
        assert_eq!(info.dialect, dialect::Dialect::Messages(&dialect::ANTHROPIC_COMPAT));
        assert_eq!(info.route, "/deepseek/anthropic/v1/messages");
        assert_eq!(info.effort.wire(Effort::Low), Some("low"));
        assert_eq!((info.effort.wire(Effort::XHigh), info.effort.wire(Effort::Max)), (None, None));
        assert_eq!(info.cache.note_placement, crate::context::model::NotePlacement::TextAfterToolResults);
        assert!(!info.cache.replay_raw_arguments);

        let p = v.providers.iter_mut().find(|p| p.id == "deepseek").unwrap();
        p.routes[2].path = "models/{model}/messages".into();
        assert_eq!(v.model_info("deepseek", "deepseek-flash").unwrap().unwrap().route, "/deepseek/models/deepseek-flash/messages");

        for (field, bad) in [("replay", "always"), ("edit_rule", "sometimes"), ("default_effort", "huge")] {
            let mut v = fixture();
            let m = v.models.iter_mut().find(|m| m.id == "deepseek-flash").unwrap();
            match field {
                "replay" => m.replay = bad.into(),
                "edit_rule" => m.edit_rule = bad.into(),
                _ => m.default_effort = Some(bad.into()),
            }
            let e = v.model_info("deepseek", "deepseek-flash").unwrap_err();
            assert!(e.contains(bad), "{field}: {e}");
        }
        let mut v = fixture();
        v.models.iter_mut().find(|m| m.id == "deepseek-flash").unwrap().default_max_tokens = 400_000;
        assert!(v.model_info("deepseek", "deepseek-flash").unwrap_err().contains("limits"));
    }

    /// PV-19 (`INIT_TEST_API`): the chosen surface replaces the row's first api, with that surface's
    /// route and dialect; DeepSeek's three surfaces all resolve. With no choice the row's order rules.
    #[test]
    fn init_test_api_picks_the_surface() {
        let v = fixture();
        let pick = |w| v.model_info_api("deepseek", "deepseek-flash", w).unwrap().unwrap();
        let first = pick(None);
        assert_eq!((first.api, first.route), (Api::ChatCompletions, "/deepseek/chat/completions"));
        assert_eq!(first, v.model_info("deepseek", "deepseek-flash").unwrap().unwrap());
        assert_eq!(pick(Some("chat_completions")), first);
        let m = pick(Some("messages"));
        assert_eq!((m.api, m.route), (Api::Messages, "/deepseek/anthropic/v1/messages"));
        assert_eq!(m.dialect, dialect::Dialect::Messages(&dialect::ANTHROPIC_COMPAT));
        let r = pick(Some("responses"));
        assert_eq!((r.api, r.route, r.dialect.id()), (Api::Responses, "/deepseek/responses", "responses-compat"));
        // the model is the same row on every surface
        assert_eq!((m.id, m.context_window, m.replay, m.edit_rule), (first.id, first.context_window, first.replay, first.edit_rule));
    }

    /// PV-19: a chosen api the row does not list, one this body does not implement, or one the
    /// provider has no billed route for is an error naming the variable, never the row's first api.
    #[test]
    fn init_test_api_refuses_what_the_row_lacks() {
        let mut v = fixture();
        // the row lacks it, although the provider has the route and the body implements it
        v.models.iter_mut().find(|m| m.id == "deepseek-flash").unwrap().apis = vec!["chat_completions".into()];
        let e = v.model_info_api("deepseek", "deepseek-flash", Some("messages")).unwrap_err();
        assert!(e.contains("INIT_TEST_API=\"messages\"") && e.contains("offers [\"chat_completions\"]"), "{e}");
        assert_eq!(v.model_info_api("deepseek", "deepseek-flash", Some("chat_completions")).unwrap().unwrap().api, Api::ChatCompletions);
        // not an api of this body (a typo, or Converse)
        let v = fixture();
        for bad in ["converse", "Messages", ""] {
            let e = v.model_info_api("deepseek", "deepseek-flash", Some(bad)).unwrap_err();
            assert!(e.contains("INIT_TEST_API") && e.contains("implements"), "{bad}: {e}");
        }
        // the row lists it and the body implements it, but the provider has no billed route for it
        let mut v = fixture();
        v.models.iter_mut().find(|m| m.id == "deepseek-flash").unwrap().apis.push("gemini_generate".into());
        let e = v.model_info_api("deepseek", "deepseek-flash", Some("gemini_generate")).unwrap_err();
        assert!(e.contains("INIT_TEST_API") && e.contains("no billed POST route"), "{e}");
        // a model the view does not list stays "not listed"
        assert_eq!(fixture().model_info_api("deepseek", "deepseek-chat", Some("messages")).unwrap(), None);
    }

    /// PV-19: outside test mode the variable is dead. The boot path's only source of the choice is
    /// `Vars::test_api`, which is None without `INIT_TEST=1`, so the row's first api is spoken.
    #[test]
    fn init_test_api_is_ignored_outside_test_mode() {
        use crate::boot::env::Vars;
        let v = fixture();
        let vars = |pairs: &[(&str, &str)]| Vars(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
        let outside = vars(&[("INIT_TEST_API", "messages")]);
        assert_eq!(outside.test_api(), None);
        let info = v.model_info_api("deepseek", "deepseek-flash", outside.test_api()).unwrap().unwrap();
        assert_eq!((info.api, info.route), (Api::ChatCompletions, "/deepseek/chat/completions"));
        // not even a value that would be refused in test mode has an effect
        let outside = vars(&[("INIT_TEST", "0"), ("INIT_TEST_API", "converse")]);
        assert_eq!(v.model_info_api("deepseek", "deepseek-flash", outside.test_api()).unwrap().unwrap().api, Api::ChatCompletions);
        let inside = vars(&[("INIT_TEST", "1"), ("INIT_TEST_API", "messages")]);
        assert_eq!(v.model_info_api("deepseek", "deepseek-flash", inside.test_api()).unwrap().unwrap().api, Api::Messages);
    }

    /// `reasoning_context` (D-facts W-A-18; lane CAT's key): the view's value, absent or null as
    /// None, and anything but the three documented values refused.
    #[test]
    fn reasoning_context_from_the_view() {
        let v = fixture();
        assert_eq!(v.model_info("openai", "gpt-6.1-sol").unwrap().unwrap().reasoning_context, Some("all_turns"));
        assert_eq!(v.model_info("openai", "gpt-6-astra").unwrap().unwrap().reasoning_context, None);
        assert_eq!(v.model_info("openai-chatgpt", "gpt-6.1-sol").unwrap().unwrap().reasoning_context, None, "the plan: not documented");
        let mut v = fixture();
        v.models.iter_mut().find(|m| m.provider == "openai" && m.id == "gpt-6.1-sol").unwrap().reasoning_context = Some("always".into());
        assert!(v.model_info("openai", "gpt-6.1-sol").unwrap_err().contains("reasoning_context"));
    }

    /// The contract's other cases (docs/root/catalog.md §5): a disabled row is refused with its
    /// reason, a route's fixed query is part of the path, and a model without reasoning effort sends
    /// none.
    #[test]
    fn disabled_rows_queries_and_no_effort() {
        let v = fixture();
        let e = v.model_info("openai", "gpt-6-astra-pro").unwrap_err();
        assert!(e.contains("disabled") && e.contains("trusted access only"), "{e}");
        let mut v = fixture();
        let p = v.providers.iter_mut().find(|p| p.id == "deepseek").unwrap();
        p.routes[0].query = Some("alt=sse".into());
        let flash = v.models.iter_mut().find(|m| m.id == "deepseek-flash").unwrap();
        (flash.effort, flash.default_effort) = (BTreeMap::new(), None);
        let info = v.model_info("deepseek", "deepseek-flash").unwrap().unwrap();
        assert_eq!(info.route, "/deepseek/chat/completions?alt=sse");
        assert_eq!(info.effort, EffortMap([None; 5]));
        assert_eq!(info.default_effort, Effort::High);
    }

    /// CDX-02 (the reader half): no file is "no view"; a newer format or garbage is an error, which
    /// the boot check reports as a warning and answers with the fallback table.
    /// A gateway row (OpenRouter, providers-v2 §3.5.4) gets its fixed routing object: the row's upstream
    /// set and a price cap at its dearest window and tier, in USD per MTok; any other row gets none.
    #[test]
    fn gateway_rows_get_their_routing_object() {
        let mut v: Value = serde_json::from_slice(&std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/provider/testdata/catalog/view-v1.json"),
        ).unwrap()).unwrap();
        let mut row = v["models"].as_array().unwrap().iter().find(|m| m["key"] == "anthropic/claude-opus-5-5").unwrap().clone();
        row["key"] = "openrouter/anthropic/claude-opus-5.5".into();
        row["provider"] = "openrouter".into();
        row["model"] = "anthropic/claude-opus-5.5".into();
        row["apis"] = serde_json::json!(["chat_completions"]);
        row["gateway"] = serde_json::json!({"only": ["anthropic"]});
        row["price"]["tiers"] = serde_json::json!([{"above_prompt_tokens": 200000, "measure": "total_prompt",
            "windows": {"standard": {"input": 6000000, "output": 22500000}}}]);
        v["models"].as_array_mut().unwrap().push(row);
        v["providers"].as_array_mut().unwrap().push(serde_json::json!({"default_model": "anthropic/claude-opus-5.5",
            "dialect": "openrouter", "display": "OpenRouter", "id": "openrouter", "key_hint": "sk-or-", "kind": "gateway",
            "routes": [{"api": "chat_completions", "balance": false, "dialect": null, "meter": "billed", "method": "POST",
                        "path": "api/v1/chat/completions", "query": null}]}));
        let view: View = serde_json::from_value(v).unwrap();
        let info = view.model_info("openrouter", "anthropic/claude-opus-5.5").unwrap().unwrap();
        assert_eq!(info.dialect, dialect::Dialect::Chat(&dialect::OPENROUTER));
        let x: Value = serde_json::from_str(info.extra).unwrap();
        assert_eq!(x, serde_json::json!({"provider": {"allow_fallbacks": false, "data_collection": "deny",
            "max_price": {"completion": "22.5", "prompt": "6"}, "only": ["anthropic"], "require_parameters": true}}));
        assert_eq!(view.model_info("deepseek", "deepseek-flash").unwrap().unwrap().extra, "");
    }

    #[test]
    fn cdx_02_absent_newer_or_bad_views() {
        let dir = crate::log::testutil::TempHome::new("pv10-view");
        assert!(read(&dir.path).unwrap().is_none());
        std::fs::create_dir_all(dir.path.join("root")).unwrap();
        std::fs::write(dir.path.join(FILE), br#"{"v":2,"providers":[],"models":[]}"#).unwrap();
        assert!(read(&dir.path).unwrap_err().contains("v2"));
        std::fs::write(dir.path.join(FILE), b"{not json").unwrap();
        assert!(read(&dir.path).is_err());
        // A probe root: the kernel's copy beside boot.json wins.
        std::fs::create_dir_all(dir.path.join("state/kernel")).unwrap();
        std::fs::write(dir.path.join(PROBE_FILE), br#"{"catalog_version":"probe","v":1,"providers":[],"models":[]}"#).unwrap();
        assert_eq!(read(&dir.path).unwrap().unwrap().catalog_version, "probe");
    }
}
