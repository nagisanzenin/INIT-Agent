//! Providers v2 PV-05 (docs/providers-v2.md §3.5.3–§3.5.4; docs/root/egress.md §3.5): the request policy per api,
//! after the model and level gates and before a key is attached. The Root reads the JSON it already buffers and never
//! rewrites it: a request that asks the provider to run a tool, keep state, fetch a remote URL, use an unlisted beta,
//! stream without usage, or route through a gateway other than the pinned way is refused. Each code's demotion rule
//! is egress.rs `classify`; `class.unpriced` and `class.unmetered` are configuration states, not hits.

use super::registry::{Gate, Reg, Rt};
use super::tap::Family;
use serde::de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::collections::BTreeSet;

/// A free route carries at most this much body; a `count_tokens` route takes the normal limit (§3.5.2).
const FREE_BODY: usize = 64 << 10;
/// The `anthropic-beta` values a Messages request may carry: the thinking-binding pair (§3.3.4).
const BETAS: [&str; 2] = ["thinking-binding-controls-2026-08-01", "thinking-display-updates-2026-08-18"];
/// Chat Completions dialects whose streams report usage only with `stream_options.include_usage` (§3.3.6), each of
/// which the body's dialect row sends it for (lane DIA's PV-11); DeepSeek, GLM, Mistral and OpenRouter never send it.
const INCLUDE_USAGE: [&str; 9] = ["openai", "generic", "deepseek-host", "kimi", "qwen", "minimax", "ollama", "vllm", "sglang"];
/// The conversation's keys: the remote-media walk stays out of tool schemas.
const TURNS: [&str; 7] = ["messages", "input", "contents", "system", "systemInstruction", "system_instruction", "instructions"];
/// Keys that name a media source; any value but an inline `data:` URL makes the provider (or a local server) fetch it.
const MEDIA: [&str; 8] = ["image_url", "file_url", "video_url", "audio_url", "document_url", "uri", "fileUri", "file_uri"];
/// OpenRouter's routing object, pinned (§3.5.4, lane D W-B-40/41): these keys only.
const OR_KEYS: [&str; 5] = ["allow_fallbacks", "only", "require_parameters", "data_collection", "max_price"];

type No = (&'static str, String);

fn no(code: &'static str, m: impl Into<String>) -> Result<(), No> {
    Err((code, m.into()))
}

/// JSON as an upstream reads it, or `request.invalid`: no key twice in an object, at any depth and in any ASCII case,
/// and no key holding U+017F or U+212A, which Go's encoding/json folds onto `s` and `k` (PV-20 S1). So a parser that
/// keeps the first of two keys, or matches keys to fields without case (Go's: Ollama, LocalAI), sees what was checked;
/// the rows that refuse a field look it up in any case (`get`).
struct Strict;

impl<'de> DeserializeSeed<'de> for Strict {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Strict {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_bool<E>(self, b: bool) -> Result<Value, E> { Ok(Value::Bool(b)) }
    fn visit_i64<E>(self, n: i64) -> Result<Value, E> { Ok(n.into()) }
    fn visit_u64<E>(self, n: u64) -> Result<Value, E> { Ok(n.into()) }
    fn visit_f64<E>(self, n: f64) -> Result<Value, E> { Ok(serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)) }
    fn visit_str<E>(self, s: &str) -> Result<Value, E> { Ok(Value::String(s.into())) }
    fn visit_unit<E>(self) -> Result<Value, E> { Ok(Value::Null) }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut v = Vec::new();
        while let Some(x) = a.next_element_seed(Strict)? {
            v.push(x);
        }
        Ok(Value::Array(v))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let (mut m, mut seen) = (serde_json::Map::new(), BTreeSet::new());
        while let Some(k) = a.next_key::<String>()? {
            if k.contains(['\u{17f}', '\u{212a}']) {
                return Err(A::Error::custom(format!("the key {k:?} holds a letter a server may read as an ASCII one")));
            }
            if !seen.insert(k.to_ascii_lowercase()) {
                return Err(A::Error::custom(format!("the key {k:?} appears twice (in some case)")));
            }
            m.insert(k, a.next_value_seed(Strict)?);
        }
        Ok(Value::Object(m))
    }
}

fn strict(body: &[u8]) -> Result<Value, No> {
    let mut d = serde_json::Deserializer::from_slice(body);
    Strict.deserialize(&mut d).and_then(|v| d.end().map(|_| v)).map_err(|e| ("request.invalid", format!("the request body: {e}")))
}

/// PV-20 S1: member `k` of `v` in any ASCII case (`Strict` leaves at most one), for the rows that refuse a field.
pub(super) fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object()?.iter().find_map(|(x, y)| x.eq_ignore_ascii_case(k).then_some(y))
}

/// The headers every route checks: one `anthropic-beta` of the pair the body uses, and no `openai-beta` (§3.5.3).
fn headers(hs: &[(String, String)]) -> Result<(), No> {
    let betas: Vec<&str> = hs.iter().filter(|(k, _)| k == "anthropic-beta").map(|(_, v)| v.as_str()).collect();
    if betas.len() > 1 || betas.iter().flat_map(|b| b.split(',')).any(|b| !BETAS.contains(&b.trim())) || hs.iter().any(|(k, _)| k == "openai-beta") {
        return no("class.header", format!("anthropic-beta takes one header of {}; openai-beta is not forwarded", BETAS.join(", ")));
    }
    Ok(())
}

/// §3.5.2 and §3.5.3 on a free route: no big body (a `count_tokens` route takes the normal limit), and a counted
/// conversation is held to the same media, state and header rules as a billed one, since the provider reads it.
pub fn free(rt: &Rt, body: &[u8], hs: &[(String, String)]) -> Result<(), No> {
    let count = rt.path.contains("count_tokens") || rt.path.contains("countTokens");
    if body.len() > FREE_BODY && !count {
        return no("class.policy", format!("{} {} is a free route: its body may be at most {FREE_BODY} bytes", rt.method, rt.path));
    }
    headers(hs)?;
    if body.is_empty() {
        return Ok(());
    }
    let v = strict(body)?;
    let api = if rt.path.contains("countTokens") { "gemini_generate" } else { "messages" };
    if let Some(f) = ["mcp_servers"].iter().chain(stateful(api)).find(|f| get(&v, f).is_some_and(|x| !x.is_null() && *x != false)) {
        return no("class.provider_tool", format!("{f} makes the provider act or keep state outside every class"));
    }
    match TURNS.iter().find_map(|k| get(&v, k).and_then(remote)) {
        Some(k) => no("class.remote_fetch", format!("{k}: media must be inline (a data: URL or base64); a remote URL makes the upstream fetch it")),
        None => Ok(()),
    }
}

/// Fields that make the provider run tools, keep state or fall back on its side, per api (§3.5.3 row 2, lane D
/// W-A-12, W-A-40). `background: true` and `mcp_servers` are refused for every api by `classes::inspect`.
fn stateful(api: &str) -> &'static [&'static str] {
    match api {
        "messages" => &["container", "fallbacks"],
        "responses" => &["conversation", "previous_response_id", "prompt"],
        "gemini_generate" => &["cachedContent", "cached_content"],
        "gemini_interactions" => &["previous_interaction_id", "agent", "webhook_config", "continuation_token", "background"],
        "converse" => &["guardrailConfig", "promptVariables"],
        _ => &[],
    }
}

/// A remote media reference in the conversation: a media key whose value (or its `url`) is not a `data:` URL,
/// Anthropic's `source.type = "url"`, Gemini's `fileData`, Converse's `s3Location`; and a URL where inline data is
/// expected (a chat `file.file_data`, a `video` list, `input_audio.data`: OpenRouter and Model Studio fetch those).
fn remote(v: &Value) -> Option<String> {
    let inline = |x: &Value| x.as_str().or_else(|| get(x, "url").and_then(Value::as_str)).is_none_or(|u| u.trim_start().starts_with("data:"));
    let urlish = |x: &Value| x.as_str().is_some_and(|u| u.trim_start().starts_with("//") || u.get(..16).unwrap_or(u).contains("://"));
    match v {
        Value::Array(a) => a.iter().find_map(remote),
        // PV-20 S1: keys in any ASCII case, as a server that matches them without case reads them
        Value::Object(o) => o.iter().find_map(|(k, x)| match k.to_ascii_lowercase().as_str() {
            l if MEDIA.iter().any(|m| m.eq_ignore_ascii_case(l)) && !inline(x) => Some(k.to_string()),
            "file_data" if urlish(x) => Some(k.to_string()),
            "video" if urlish(x) || x.as_array().is_some_and(|a| a.iter().any(urlish)) => Some(k.to_string()),
            "input_audio" if get(x, "data").is_some_and(urlish) => Some(k.to_string()),
            "filedata" | "file_data_uri" | "s3location" | "s3_location" => Some(k.to_string()),
            "type" if x == "url" && get(v, "url").is_some() => Some("source.type = \"url\"".into()),
            _ => None,
        }).or_else(|| o.values().find_map(remote)),
        _ => None,
    }
}

/// USD per 1M tokens (a string or a number) in µUSD.
fn usd(v: &Value) -> Option<u64> {
    v.as_str().map(String::from).or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| format!("{f}"))).and_then(|s| crate::charter::musd(&s))
}

/// §3.5.4: OpenRouter's routing object pinned to the row (no fallbacks, its `only` list, `require_parameters`, data
/// collection denied unless the charter allows it, `max_price` at most the row's price); no fallback `models`, no
/// `route`, no transform, no plugin but compression off. Vercel: no `providerOptions` (order, BYOK fallbacks, caching)
/// and no fallback `models`.
fn gateway(v: &Value, reg: &Reg, gate: &Gate) -> Result<(), No> {
    let bad = |m: &str| no("class.gateway", format!("the gateway request {m} (providers v2 §3.5.4)"));
    if ["models", "route", "preset", "web_search_options"].iter().any(|k| get(v, k).is_some()) {
        return bad("carries a fallback models list, a route, a preset or web search options");
    }
    if reg.dialect.as_deref() != Some("openrouter") {
        return if get(v, "providerOptions").is_some() { bad("sets providerOptions (routing, fallbacks or caching)") } else { Ok(()) };
    }
    let p = &v["provider"];
    let mut only: Vec<&str> = p["only"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let mut want: Vec<&str> = gate.only.iter().map(String::as_str).collect();
    only.sort();
    want.sort();
    let dc = p["data_collection"].as_str();
    let max = |k: &str, cap: u64| usd(&p["max_price"][k]).is_some_and(|m| m <= cap);
    if !p.as_object().is_some_and(|o| o.keys().all(|k| OR_KEYS.contains(&k.as_str()))) || p["allow_fallbacks"] != false || p["require_parameters"] != true {
        return bad("needs provider = {allow_fallbacks: false, only, require_parameters: true, data_collection, max_price} and nothing else");
    }
    if only.is_empty() || only != want {
        return bad(&format!("must pin provider.only to the catalog row's {want:?}"));
    }
    if !(dc == Some("deny") || (dc == Some("allow") && reg.data_collection)) {
        return bad("must set provider.data_collection = \"deny\" (\"allow\" needs data_collection = \"allow\" in the charter)");
    }
    if !max("prompt", gate.cap.0) || !max("completion", gate.cap.1) {
        return bad("must cap provider.max_price.prompt and .completion at the row's price (USD per 1M tokens)");
    }
    let off = |x: &Value| x.as_object().is_some_and(|o| o.len() == 2 && o.get("id").and_then(Value::as_str) == Some("context-compression") && o.get("enabled") == Some(&Value::Bool(false)));
    if get(v, "transforms").is_some_and(|t| t.as_array().is_none_or(|a| !a.is_empty())) || get(v, "plugins").is_some_and(|ps| ps.as_array().is_none_or(|a| !a.iter().all(off))) {
        return bad("sets transforms or plugins other than context-compression off");
    }
    Ok(())
}

/// The §3.5.3 rows for one billed request; `model` is what the gates admitted.
pub fn check(rt: &Rt, reg: Option<&Reg>, gate: Option<&Gate>, model: &str, body: &[u8], headers_in: &[(String, String)]) -> Result<(), No> {
    let api = rt.api.as_deref().unwrap_or(match rt.family { Family::Chat => "chat_completions", Family::Messages => "messages", Family::Responses => "responses", Family::Gemini => "gemini_generate", Family::None => "" });
    if let Some(g) = gate.filter(|g| !g.apis.is_empty() && !g.apis.iter().any(|a| a == api)) {
        return no("class.model", format!("model {model} is not served on {api} routes (the catalog lists {})", g.apis.join(", ")));
    }
    headers(headers_in)?;
    let v = strict(body)?;
    let set = |k: &str| get(&v, k).is_some_and(|x| !x.is_null() && *x != false);
    if let Some(f) = stateful(api).iter().find(|f| set(f)) {
        return no("class.provider_tool", format!("{f} makes the provider act or keep state outside every class"));
    }
    if api == "chat_completions" && set("store") {
        return no("class.policy", "a stored chat completion stays on the provider: \"store\" must be absent or false");
    }
    let tools = get(&v, if api == "converse" { "toolConfig" } else { "tools" });
    let tools = if api == "converse" { tools.and_then(|t| get(t, "tools")) } else { tools };
    let tools_ok = match api {
        "gemini_generate" => tools.and_then(Value::as_array).is_none_or(|ts| ts.iter().all(|t| t.as_object().is_some_and(|o| o.keys().all(|k| k == "functionDeclarations")))),
        "gemini_interactions" => tools.and_then(Value::as_array).is_none_or(|ts| ts.iter().all(|t| t["type"] == "function")),
        "converse" => tools.and_then(Value::as_array).is_none_or(|ts| ts.iter().all(|t| t.as_object().is_some_and(|o| o.keys().all(|k| k == "toolSpec" || k == "cachePoint")))),
        _ => true, // Chat, Responses and Messages tools: `classes::inspect`
    };
    if !tools_ok {
        return no("class.provider_tool", "provider-executed tools are refused: only function declarations");
    }
    if matches!(api, "responses" | "gemini_interactions") && v.get("store") != Some(&Value::Bool(false)) {
        return no("class.policy", "this api keeps the conversation on the provider unless the request sets \"store\": false");
    }
    if let Some(k) = TURNS.iter().find_map(|k| get(&v, k).and_then(remote)) {
        return no("class.remote_fetch", format!("{k}: media must be inline (a data: URL or base64); a remote URL makes the upstream fetch it"));
    }
    if api == "responses" {
        // a 12-hour write is meter v2's to price or refuse (lane CAT, `Inspected.ttl12`); any other TTL has no class
        let ttl_ok = |x: Option<&Value>| x.is_none_or(|x| x.is_null() || *x == "30m" || *x == "12h");
        let pco = get(&v, "prompt_cache_options");
        if get(&v, "prompt_cache_retention").is_some() || pco.and_then(|o| get(o, "prewarm")).is_some() || !ttl_ok(pco.and_then(|o| get(o, "ttl")))
            || get(&v, "reasoning").and_then(|r| get(r, "mode")).and_then(Value::as_str).is_some_and(|m| m != "standard") {
            return no("class.unpriced", "prompt_cache_retention, prewarm, a cache TTL other than 30m or 12h and reasoning.mode other than standard are not priced");
        }
    }
    let dialect = rt.dialect.as_deref().or(reg.and_then(|r| r.dialect.as_deref()));
    let stream = get(&v, "stream").is_some_and(|x| !x.is_null() && *x != false); // an upstream may read "true" as true
    if api == "chat_completions" && stream && dialect.is_some_and(|d| INCLUDE_USAGE.contains(&d)) && v["stream_options"]["include_usage"] != true {
        return no("class.unmetered", format!("the {} dialect streams usage only with stream_options.include_usage = true", dialect.unwrap_or("")));
    }
    if dialect == Some("siwc") && (!stream || ["max_output_tokens", "temperature", "metadata", "user"].iter().any(|k| get(&v, k).is_some())) {
        return no("class.policy", "a plan request streams, and sets no max_output_tokens, temperature, metadata or user");
    }
    match (reg.filter(|r| r.kind == "gateway"), gate) {
        (Some(r), Some(g)) => gateway(&v, r, g),
        _ => Ok(()),
    }
}
