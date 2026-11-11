//! The fallback model table (body/provider.md §3.3; providers-v2 §3.3.1) with each model's
//! `CacheProfile` (values: §3.2). The boot check uses it when the Root publishes no catalog view
//! (`provider::catalog`): unit tests, `init-mockllm` homes, a Root before v0.6. Anything else exits 78
//! (boot.md §3.4). Grown model-specific behavior goes in `src/profiles/<family>.rs`, not here.

use std::collections::BTreeSet;
use std::sync::Mutex;

use super::dialect::{self, Dialect};
use crate::context::model::{Breakpoints, CacheProfile, NotePlacement, Target};
use crate::model::{Api, EditRule, Effort, EffortMap, ModelInfo, Replay};

const fn deepseek_cache(provider: &'static str, window: u32, max_tokens: u32) -> CacheProfile {
    CacheProfile {
        provider,
        model_window: window,
        max_output: max_tokens,
        strip_thinking_before_epoch: false, // DeepSeek returns 400 without reasoning_content in tool mode
        note_placement: NotePlacement::UserMessage,
        breakpoints: Breakpoints::None, // automatic disk cache
        replay_raw_arguments: true,
        min_cacheable_tokens: 0,
    }
}

const fn anthropic_cache(window: u32, max_tokens: u32) -> CacheProfile {
    CacheProfile {
        provider: "anthropic",
        model_window: window,
        max_output: max_tokens,
        strip_thinking_before_epoch: true,
        note_placement: NotePlacement::MidSystemMessage,
        breakpoints: Breakpoints::Anthropic { max: 4 },
        replay_raw_arguments: false,
        min_cacheable_tokens: 512,
    }
}

const fn openai_cache(window: u32, max_tokens: u32) -> CacheProfile {
    CacheProfile {
        provider: "openai",
        model_window: window,
        max_output: max_tokens,
        strip_thinking_before_epoch: true, // conservative; UNVERIFIED (provider.md §3.2)
        note_placement: NotePlacement::DeveloperMessage,
        breakpoints: Breakpoints::OpenAiExplicit { max: 4 },
        replay_raw_arguments: true,
        min_cacheable_tokens: 1_024,
    }
}

/// DeepSeek's `reasoning_effort` takes low, high and max (provider.md §3.8.1).
const DEEPSEEK_EFFORT: EffortMap =
    EffortMap([Some("low"), Some("high"), Some("high"), Some("high"), Some("max")]);

const fn deepseek(id: &'static str, images: bool) -> ModelInfo {
    ModelInfo {
        provider: "deepseek",
        api: Api::ChatCompletions,
        dialect: Dialect::Chat(&dialect::DEEPSEEK),
        id,
        route: "/deepseek/chat/completions",
        context_window: 1_000_000,
        max_output: 393_216,
        default_max_tokens: 65_536,
        default_effort: Effort::High,
        effort: DEEPSEEK_EFFORT,
        reasoning_context: None,
        images,
        replay: Replay::MandatoryWithTools,
        edit_rule: EditRule::Free,
        cache: deepseek_cache("deepseek", 1_000_000, 65_536),
        extra: "",
    }
}

const fn anthropic(id: &'static str) -> ModelInfo {
    ModelInfo {
        provider: "anthropic",
        api: Api::Messages,
        dialect: Dialect::Messages(&dialect::ANTHROPIC),
        id,
        route: "/anthropic/v1/messages",
        context_window: 1_000_000,
        max_output: 128_000,
        default_max_tokens: 64_000,
        default_effort: Effort::High,
        effort: EffortMap::SAME,
        reasoning_context: None,
        images: true,
        replay: Replay::Mandatory,
        edit_rule: EditRule::ClosedRound,
        cache: anthropic_cache(1_000_000, 64_000),
        extra: "",
    }
}

const fn openai(id: &'static str, reasoning_context: Option<&'static str>) -> ModelInfo {
    ModelInfo {
        provider: "openai",
        api: Api::Responses,
        dialect: Dialect::Responses(&dialect::OPENAI),
        id,
        route: "/openai/v1/responses",
        context_window: 922_000, // the documented maximum input (total window 1,050,000)
        max_output: 128_000,
        default_max_tokens: 64_000,
        default_effort: Effort::Medium,
        effort: EffortMap::SAME,
        reasoning_context,
        images: true,
        replay: Replay::Recommended,
        edit_rule: EditRule::ClosedRound,
        cache: openai_cache(922_000, 64_000),
        extra: "",
    }
}

/// provider.md §3.3 seed model table.
pub static SEED_MODELS: [ModelInfo; 7] = [
    deepseek("deepseek-flash", true),
    deepseek("deepseek-v4-pro", false),
    anthropic("claude-opus-5-5"),
    anthropic("claude-sonnet-5-5"),
    openai("gpt-6-astra", None),
    // W-A-18: GPT-6.1 Sol supports `all_turns` (OpenAI's reasoning guide); Astra is not addressed.
    openai("gpt-6.1-sol", Some("all_turns")),
    // DeepSeek wire format; the proxy routes `mock` only in test mode (kernel/proxy.md §4.1).
    // It is never in the Root's catalog view: the boot check always takes this row for it.
    ModelInfo {
        provider: "mock",
        api: Api::ChatCompletions,
        dialect: Dialect::Chat(&dialect::DEEPSEEK),
        id: "mock-frontier-1",
        route: "/mock/chat/completions",
        context_window: 131_072,
        max_output: 32_768,
        default_max_tokens: 8_192,
        default_effort: Effort::High,
        effort: DEEPSEEK_EFFORT,
        reasoning_context: None,
        images: false,
        replay: Replay::MandatoryWithTools,
        edit_rule: EditRule::Free,
        cache: deepseek_cache("mock", 131_072, 8_192),
        extra: "",
    },
];

/// The table row for `(provider, model id)` from boot.json, or None (boot exits 78).
pub fn lookup(provider: &str, id: &str) -> Option<&'static ModelInfo> {
    let found = SELECTED_INFO.get().filter(|m| m.provider == provider && m.id == id)
        .or_else(|| SEED_MODELS.iter().find(|m| m.provider == provider && m.id == id));
    #[cfg(test)]
    let found = found.or_else(|| test_models::find(provider, id));
    found
}

/// Tests only: view-built models that `lookup` finds too, where production selects one model per
/// process (`select`). Each registered model is leaked once, like the process's own.
#[cfg(test)]
pub mod test_models {
    use super::ModelInfo;
    use std::sync::Mutex;

    static MODELS: Mutex<Vec<&'static ModelInfo>> = Mutex::new(Vec::new());

    pub fn register(info: ModelInfo) -> &'static ModelInfo {
        let mut g = MODELS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = g.iter().find(|m| m.provider == info.provider && m.id == info.id) {
            assert_eq!(**m, info, "one test model per (provider, id)");
            return m;
        }
        let m: &'static ModelInfo = Box::leak(Box::new(info));
        g.push(m);
        m
    }

    pub fn find(provider: &str, id: &str) -> Option<&'static ModelInfo> {
        let g = MODELS.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().find(|m| m.provider == provider && m.id == id).copied()
    }
}

/// A `&'static str` for a string read at boot (the catalog view): each distinct string is allocated
/// once and kept for the process, so this is bounded by the size of the view a body reads.
pub fn intern(s: &str) -> &'static str {
    static SEEN: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(x) = seen.get(s) {
        return x;
    }
    let x: &'static str = Box::leak(s.to_owned().into_boxed_str());
    seen.insert(x);
    x
}

/// Makes `info` (built from the catalog view) this process's model. Selecting the same model again is
/// a no-op; another one is an error (changing model needs a body restart).
pub fn select(info: ModelInfo) -> Result<&'static ModelInfo, String> {
    let chosen = SELECTED_INFO.get_or_init(|| info.clone());
    if *chosen != info {
        return Err("a different model is already selected in this process".into());
    }
    Ok(chosen)
}

/// log-context's `Target` for a model; `effort: None` means `default_effort`.
pub fn target(info: &ModelInfo, effort: Option<Effort>) -> Target {
    Target {
        provider: info.provider.to_string(),
        api: info.api,
        dialect: info.dialect,
        edit_rule: info.edit_rule,
        model: info.id.to_string(),
        effort: info.effort.wire(effort.unwrap_or(info.default_effort)).map(str::to_string),
        context_window: info.context_window,
        max_tokens: info.default_max_tokens,
        images: info.images,
        profile: info.cache.clone(),
        replay: info.replay,
        extra: info.extra.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_rows_and_lookup() {
        assert_eq!(SEED_MODELS.len(), 7);
        let f = lookup("deepseek", "deepseek-flash").unwrap();
        assert_eq!(
            (f.context_window, f.max_output, f.default_max_tokens),
            (1_000_000, 393_216, 65_536)
        );
        assert!(f.images);
        assert!(!lookup("deepseek", "deepseek-v4-pro").unwrap().images);
        assert_eq!(
            lookup("openai", "gpt-6-astra").unwrap().default_effort,
            Effort::Medium
        );
        assert_eq!(
            lookup("anthropic", "claude-opus-5-5")
                .unwrap()
                .cache
                .min_cacheable_tokens,
            512
        );
        assert!(lookup("deepseek", "deepseek-chat").is_none());
        assert!(lookup("mock", "deepseek-flash").is_none());
        for m in &SEED_MODELS {
            assert_eq!(m.cache.max_output, m.default_max_tokens, "{}", m.id);
            assert_eq!(m.cache.model_window as u64, m.context_window, "{}", m.id);
            assert!(m.default_max_tokens <= m.max_output);
            // The invariants a view-built row has by construction (`catalog::View::model_info`).
            assert_eq!(m.dialect.api(), m.api, "{}", m.id);
            assert_eq!(m.cache.strip_thinking_before_epoch, m.edit_rule == EditRule::ClosedRound, "{}", m.id);
            assert_eq!(m.cache.note_placement, m.dialect.note_placement(), "{}", m.id);
            assert_eq!(m.cache.replay_raw_arguments, m.dialect.raw_arguments(), "{}", m.id);
            assert_eq!(m.route, format!("/{}/{}", m.provider, match m.api {
                Api::ChatCompletions => "chat/completions",
                Api::Messages => "v1/messages",
                Api::Responses => "v1/responses",
                Api::GeminiGenerate => unreachable!("no Gemini row in the fallback table"),
            }));
        }
    }

    /// The table agrees with WP12's hand-written targets.
    #[test]
    fn targets_match_context() {
        assert_eq!(
            target(lookup("deepseek", "deepseek-flash").unwrap(), None),
            Target::deepseek_flash()
        );
        assert_eq!(
            target(lookup("mock", "mock-frontier-1").unwrap(), None),
            Target::mock()
        );
        let t = target(
            lookup("deepseek", "deepseek-flash").unwrap(),
            Some(Effort::Max),
        );
        assert_eq!(t.effort.as_deref(), Some("max"));
        let t = target(
            lookup("deepseek", "deepseek-flash").unwrap(),
            Some(Effort::Medium),
        );
        assert_eq!(t.effort.as_deref(), Some("high"));
        let t = target(
            lookup("anthropic", "claude-opus-5-5").unwrap(),
            Some(Effort::XHigh),
        );
        assert_eq!(t.effort.as_deref(), Some("xhigh"));
    }
}

/// One explicit model selected for this process. No endpoint or auth authority lives here.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Descriptor {
    pub api: String,
    pub context_window: u32,
    pub max_output: u32,
    pub default_max_tokens: u32,
    pub request_max_tokens: u32,
    /// Request standard Chat stream usage (default true); false supports servers rejecting it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_stream_usage: Option<bool>,
    /// Opt into model-specific reasoning/cache extensions for a custom native adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_extensions: Option<bool>,
}

impl Descriptor {
    fn validate(&self, provider: &str, id: &str) -> Result<Api, String> {
        if provider.is_empty() || provider.len() > 32 || provider == "_init"
            || !provider.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !provider.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            || id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
            return Err("invalid bounded provider/model identifier".into());
        }
        let api = Api::parse(&self.api).ok_or("unknown API wire format")?;
        if api == Api::GeminiGenerate {
            return Err("Gemini models come from the Root's catalog, not from a descriptor".into());
        }
        if !(1024..=16_777_216).contains(&self.context_window)
            || self.max_output == 0 || self.max_output >= self.context_window
            || self.default_max_tokens == 0 || self.default_max_tokens > self.max_output
            || self.request_max_tokens == 0 || self.request_max_tokens > self.max_output {
            return Err("invalid model window/output/request limits".into());
        }
        if let Some(known) = SEED_MODELS.iter().find(|m| m.provider == provider && m.id == id) {
            if api != known.api {
                return Err("descriptor cannot change a known model's wire format".into());
            }
        } else if matches!(provider, "deepseek" | "mock") {
            return Err("unknown DeepSeek/mock model requires an explicit qualified reasoning profile".into());
        }
        Ok(api)
    }
}

#[derive(PartialEq, Eq)]
struct Selected {
    provider: String,
    id: String,
    descriptor: Descriptor,
}
static SELECTED: std::sync::OnceLock<Selected> = std::sync::OnceLock::new();
static SELECTED_INFO: std::sync::OnceLock<ModelInfo> = std::sync::OnceLock::new();

/// Bounded to exactly one descriptor per body process, retaining owned strings without leaking.
/// Repeated identical registration is idempotent; changing model requires restarting the body.
pub fn register(provider: &str, id: &str, descriptor: Descriptor) -> Result<&'static ModelInfo, String> {
    let api = descriptor.validate(provider, id)?;
    let candidate = Selected { provider: provider.into(), id: id.into(), descriptor: descriptor.clone() };
    let selected = SELECTED.get_or_init(|| candidate);
    // Compare the caller's complete configuration even when another boot won initialization.
    // (Boot runs once in production; this also fails closed for accidental reconfiguration.)
    if selected.provider != provider || selected.id != id || selected.descriptor != descriptor {
        return Err("a different model is already registered in this process".into());
    }
    let info = SELECTED_INFO.get_or_init(|| {
        let d = &selected.descriptor;
        let known = SEED_MODELS.iter().find(|m| m.provider == provider && m.id == id);
        // The dialect: Chat models keep their row's (an unknown one is `generic`); Messages and
        // Responses take the native or the compatible dialect from `native_extensions`, whose
        // default is native for a known model and compatible otherwise.
        let native = d.native_extensions.unwrap_or(known.is_some());
        let dialect = match (api, known) {
            (Api::ChatCompletions, Some(k)) => k.dialect,
            (Api::ChatCompletions, None) => Dialect::Chat(&dialect::GENERIC),
            (Api::Messages, _) if native => Dialect::Messages(&dialect::ANTHROPIC),
            (Api::Messages, _) => Dialect::Messages(&dialect::ANTHROPIC_COMPAT),
            (Api::Responses, _) if native => Dialect::Responses(&dialect::OPENAI),
            (Api::Responses, _) => Dialect::Responses(&dialect::RESPONSES_COMPAT),
            (Api::GeminiGenerate, _) => Dialect::Gemini(&dialect::AI_STUDIO), // refused by `validate`
        };
        let mut info = known.cloned().unwrap_or_else(|| ModelInfo {
            provider: &selected.provider,
            api,
            dialect,
            id: &selected.id,
            route: intern(&format!("/{provider}/{}", match api {
                Api::ChatCompletions => "chat/completions",
                Api::Messages => "v1/messages",
                Api::Responses => "v1/responses",
                Api::GeminiGenerate => "v1beta/models/{id}:streamGenerateContent?alt=sse",
            })),
            context_window: u64::from(d.context_window),
            max_output: d.max_output,
            default_max_tokens: d.default_max_tokens,
            default_effort: Effort::Medium,
            effort: EffortMap::SAME,
            reasoning_context: None,
            images: false,
            replay: match api {
                Api::ChatCompletions => Replay::None, // `generic` sends no reasoning back
                Api::Messages | Api::GeminiGenerate => Replay::Mandatory,
                Api::Responses => Replay::Recommended,
            },
            edit_rule: match api {
                Api::ChatCompletions => EditRule::Free,
                Api::Messages | Api::Responses | Api::GeminiGenerate => EditRule::ClosedRound,
            },
            cache: CacheProfile {
                provider: &selected.provider,
                model_window: d.context_window,
                max_output: d.default_max_tokens,
                // Also for Chat, where nothing is replayed: it only trims the estimate.
                strip_thinking_before_epoch: true,
                note_placement: NotePlacement::UserMessage,
                breakpoints: Breakpoints::None,
                replay_raw_arguments: true,
                min_cacheable_tokens: 0,
            },
            extra: "",
        });
        info.dialect = dialect;
        info.context_window = u64::from(d.context_window);
        info.max_output = d.max_output;
        info.default_max_tokens = d.default_max_tokens.min(d.request_max_tokens);
        info.cache.model_window = d.context_window;
        info.cache.max_output = info.default_max_tokens;
        info
    });
    if info.provider != provider || info.id != id {
        return Err("a different model is already selected in this process".into());
    }
    Ok(info)
}

/// Optional request features are metadata, never route or credential authority.
pub fn chat_stream_usage(provider: &str, id: &str) -> bool {
    SELECTED.get().filter(|s| s.provider == provider && s.id == id)
        .and_then(|s| s.descriptor.chat_stream_usage).unwrap_or(true)
}

/// Explicit owner request policy is separate from the model's advertised output maximum.
pub fn request_tokens(provider: &str, id: &str, requested: u32) -> u32 {
    let cap = SELECTED.get().filter(|s| s.provider == provider && s.id == id)
        .map(|s| s.descriptor.request_max_tokens);
    let maximum = lookup(provider, id).map(|m| m.max_output);
    capped(requested.min(cap.unwrap_or(u32::MAX)).min(maximum.unwrap_or(u32::MAX)), TEST_MAX_TOKENS.get().copied())
}

/// `INIT_TEST_MAX_TOKENS` (boot.md §4.1, providers-v2 PV-19): a cap on every request's output-token
/// field. Set once at boot from `Vars::test_max_tokens`, which is None outside test mode, so a
/// normal body never sets it and `request_tokens` is unchanged.
static TEST_MAX_TOKENS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

pub fn set_test_max_tokens(n: u32) {
    let _ = TEST_MAX_TOKENS.set(n);
}

fn capped(tokens: u32, test_cap: Option<u32>) -> u32 {
    tokens.min(test_cap.unwrap_or(u32::MAX))
}

#[cfg(test)]
mod descriptor_tests {
    use super::*;
    fn descriptor() -> Descriptor {
        Descriptor { api: "chat_completions".into(), context_window: 131072,
            max_output: 32768, default_max_tokens: 8192, request_max_tokens: 4096, chat_stream_usage: None, native_extensions: None }
    }
    #[test]
    fn bounded_descriptor_validation_is_conservative() {
        let d = descriptor();
        assert_eq!(d.validate("local", "org/custom-model").unwrap(), Api::ChatCompletions);
        for provider in ["", "../escape", "https://host", "local/name"] {
            assert!(d.validate(provider, "m").is_err());
        }
        assert!(d.validate("local", &"m".repeat(257)).is_err());
        assert!(d.validate("local", "bad\nmodel").is_err());
        let mut bad = d.clone(); bad.request_max_tokens = 0;
        assert!(bad.validate("local", "m").is_err());
        bad = d.clone(); bad.max_output = bad.context_window;
        assert!(bad.validate("local", "m").is_err());
        bad = d.clone(); bad.api = "responses".into();
        assert_eq!(bad.validate("local", "m").unwrap(), Api::Responses);
        bad.api = "messages".into();
        assert_eq!(bad.validate("custom", "m").unwrap(), Api::Messages);
        assert!(bad.validate("deepseek", "deepseek-flash").is_err());
        assert!(serde_json::from_value::<Descriptor>(serde_json::json!({
            "api":"chat_completions", "context_window":131072, "max_output":8192,
            "default_max_tokens":4096, "request_max_tokens":4096, "images":true
        })).is_err());
    }
    /// PV-19 `INIT_TEST_MAX_TOKENS`: the cap lowers a request's output field and never raises it;
    /// without it (every normal body) the value is untouched. The process-wide cap is never set by
    /// a unit test, so `request_tokens` here runs as in a normal body.
    #[test]
    fn test_max_tokens_caps_only_when_set() {
        assert_eq!(capped(65_536, None), 65_536);
        assert_eq!(capped(65_536, Some(64)), 64);
        assert_eq!(capped(32, Some(64)), 32, "a cap above the request changes nothing");
        assert_eq!(capped(4096, Some(2048)), 2048);
        assert!(TEST_MAX_TOKENS.get().is_none());
        assert_eq!(request_tokens("deepseek", "deepseek-flash", 65_536), 65_536);
    }

    #[test]
    fn descriptor_registration_and_request_cap() {
        // A unique custom id avoids mutating static model behavior in other parallel tests.
        let mut d = descriptor();
        d.chat_stream_usage = Some(false);
        d.native_extensions = Some(true);
        let info = register("descriptor-test", "custom-test-model", d.clone()).unwrap();
        assert_eq!(info.max_output, 32768);
        assert_eq!(info.default_max_tokens, 4096);
        assert!(!info.images);
        assert!(!chat_stream_usage(info.provider, info.id));
        assert_eq!(info.dialect, Dialect::Chat(&dialect::GENERIC), "a Chat descriptor never gets DeepSeek's dialect");
        assert_eq!(info.route, "/descriptor-test/chat/completions");
        assert!(std::ptr::eq(info, register("descriptor-test", "custom-test-model", d).unwrap()));
        assert_eq!(request_tokens(info.provider, info.id, 16000), 4096);
        assert_eq!(request_tokens(info.provider, info.id, 2048), 2048);
        assert_eq!(lookup(info.provider, info.id).unwrap().api, Api::ChatCompletions);
        let adapter = crate::provider::for_model(info);
        for requested in [8192, 16000, 32768] {
            let request = adapter.build(&crate::provider::Prompt {
                head: crate::provider::PromptHead { core: "core", self_: "self" },
                tools: &[], messages: &[], b3: None, max_tokens: requested,
                effort: Effort::Medium, session: "descriptor-test",
            }).unwrap();
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["max_tokens"], 4096);
            assert!(body.get("stream_options").is_none());
            assert!(body.get("thinking").is_none());
            assert!(body.get("reasoning_effort").is_none());
        }

        let mut changed = descriptor(); changed.request_max_tokens = 2048;
        assert!(register(info.provider, info.id, changed).is_err());
        assert!(register("other", "m", descriptor()).is_err());
    }
}
