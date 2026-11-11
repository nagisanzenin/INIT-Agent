//! Dialects (providers-v2 §3.3.1): data rows that adjust one codec to one provider's quirks without
//! new code. The pair `(api, dialect)` picks the adapter (`provider::for_model`), and a `ModelInfo`
//! always carries a dialect of its own api, so no renderer has to guess from a provider's name. The
//! Root's catalog view names the dialect per provider, route or model (`provider::catalog`); a model
//! whose dialect this body does not know is refused at boot (exit 78).
//!
//! Where the next work packages plug in:
//! - Chat Completions (§3.3.6, PV-11): the rows live in `chat::dialects` (carriers, think tags,
//!   never-send lists, call-id rules, `extra` objects, overflow patterns). Both Chat renderers read only
//!   the row: `chat::build_body` (the adapter's own) and `context::render` (the running body's).
//! - Messages and Responses host dialects (PV-12, §3.3.3–3.3.4, with lane D's verified facts
//!   D-facts.md W-A-17…38 where they differ from the design) are rows below: one field per request
//!   difference, read by `anthropic::build_body` / `openai::build_body`.

use crate::context::model::{Api, NotePlacement};
use crate::model::Carrier;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Chat(&'static ChatDialect),
    Messages(&'static MessagesDialect),
    Responses(&'static ResponsesDialect),
    Gemini(&'static GeminiDialect),
}

pub use super::chat::dialects::{
    ChatDialect, DEEPSEEK, DEEPSEEK_HOST, DEEPSEEK_TOGETHER, EffortParam, GENERIC, GLM, GPT_OSS,
    JAN, KIMI, LLAMA_SERVER, LMSTUDIO, LOCALAI, MINIMAX, MISTRAL, MLX_LM, OLLAMA, OPENAI as OPENAI_CHAT,
    OPENROUTER, QWEN, ReasoningField, SGLANG, Toggle, VLLM, XAI as XAI_CHAT,
};

/// One Anthropic Messages dialect (§3.3.4).
#[derive(Debug, PartialEq, Eq)]
pub struct MessagesDialect {
    pub id: &'static str,
    /// `model` in the body; else the route names it (Vertex `…/models/{model}:streamRawPredict`).
    pub model_in_body: bool,
    /// The API version: `anthropic-version` header, or the body's `anthropic_version` (Vertex).
    pub version: Version,
    /// Adaptive thinking (`thinking: {type: "adaptive"}`) and `output_config.effort`.
    pub thinking: bool,
    /// The binding-controls beta and `thinking.block_binding` (W-A-27: only with adaptive thinking;
    /// W-A-28: Anthropic, Vertex and Foundry, not Bedrock Mantle).
    pub binding: bool,
    /// The `cache_control` markers: the automatic top-level one and B1/B2 on the head.
    pub cache_control: bool,
    /// Notes as mid-conversation `system` messages (Claude only); else user text after the results.
    pub mid_system_notes: bool,
}

/// Where a Messages request carries the API version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Header(&'static str),
    Body(&'static str),
}

/// One OpenAI Responses dialect (§3.3.3).
#[derive(Debug, PartialEq, Eq)]
pub struct ResponsesDialect {
    pub id: &'static str,
    /// `include: ["reasoning.encrypted_content"]` (W-A-19: the default with `store: false`, still
    /// needed on older models).
    pub include: bool,
    /// `reasoning.effort`.
    pub effort: bool,
    /// `prompt_cache_key` (the session id).
    pub cache_key: bool,
    /// The explicit `prompt_cache_breakpoint` on the head's `self_` part (GPT-5.6+ caching).
    pub breakpoint: bool,
    /// `max_output_tokens` (the ChatGPT plan refuses it, W-D-06).
    pub max_output_tokens: bool,
}

/// The version every Messages dialect pins (W-A-35: `2026-10-21` refuses sampling fields).
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Anthropic's own API.
pub const ANTHROPIC: MessagesDialect = MessagesDialect {
    id: "anthropic",
    model_in_body: true,
    version: Version::Header(ANTHROPIC_VERSION),
    thinking: true,
    binding: true,
    cache_control: true,
    mid_system_notes: true,
};

/// Claude on Amazon Bedrock's Messages endpoint (W-A-33): the same body, no binding beta (W-A-29).
pub const BEDROCK_MANTLE: MessagesDialect = MessagesDialect {
    id: "bedrock-mantle",
    binding: false,
    ..ANTHROPIC
};

/// Claude on Google Vertex (W-A-31): the model in the URL, the version in the body; the binding beta
/// is supported there (W-A-28).
pub const VERTEX: MessagesDialect = MessagesDialect {
    id: "vertex",
    model_in_body: false,
    version: Version::Body("vertex-2023-10-16"),
    ..ANTHROPIC
};

/// Claude on Microsoft Foundry (W-A-34): `model` is the deployment name; the binding beta is
/// supported (W-A-28).
pub const FOUNDRY: MessagesDialect = MessagesDialect {
    id: "foundry",
    ..ANTHROPIC
};

/// Another host speaking Messages (DeepSeek, MiniMax, Z.ai, Kimi, local servers): none of
/// Anthropic's extensions, and notes as user text, because a mid-conversation `system` message is
/// Claude's.
pub const ANTHROPIC_COMPAT: MessagesDialect = MessagesDialect {
    id: "anthropic-compat",
    thinking: false,
    binding: false,
    cache_control: false,
    mid_system_notes: false,
    ..ANTHROPIC
};

/// OpenAI's own API.
pub const OPENAI: ResponsesDialect = ResponsesDialect {
    id: "openai",
    include: true,
    effort: true,
    cache_key: true,
    breakpoint: true,
    max_output_tokens: true,
};

/// Azure OpenAI's v1 API: the same body, `model` the deployment name, no `api-version` query.
pub const AZURE: ResponsesDialect = ResponsesDialect {
    id: "azure",
    ..OPENAI
};

/// OpenAI models on Amazon Bedrock (W-A-37/38: it streams; explicit breakpoints on GPT-5.6+).
/// `prompt_cache_key` is not documented there, so it is not sent.
pub const BEDROCK_OPENAI: ResponsesDialect = ResponsesDialect {
    id: "bedrock-openai",
    cache_key: false,
    ..OPENAI
};

/// xAI's Responses API: encrypted reasoning is always returned (no `include`), and OpenAI's cache
/// fields are not documented there.
pub const XAI: ResponsesDialect = ResponsesDialect {
    id: "xai",
    include: false,
    cache_key: false,
    breakpoint: false,
    ..OPENAI
};

/// The ChatGPT plan (Sign in with ChatGPT, §3.4.4; W-D-06): no `max_output_tokens`; `reasoning.effort`
/// and `include` are sent, the cache fields are not documented there and are not.
pub const SIWC: ResponsesDialect = ResponsesDialect {
    id: "siwc",
    cache_key: false,
    breakpoint: false,
    max_output_tokens: false,
    ..OPENAI
};

/// Another server speaking Responses (DeepSeek, Z.ai, local servers): none of OpenAI's extensions.
pub const RESPONSES_COMPAT: ResponsesDialect = ResponsesDialect {
    id: "responses-compat",
    include: false,
    effort: false,
    cache_key: false,
    breakpoint: false,
    max_output_tokens: true,
};

/// One Gemini generateContent dialect (§3.3.5). AI Studio and Vertex send the same body: their
/// routes (the catalog's) and their auth (the Root's: an `x-goog-api-key` header, or an OAuth bearer)
/// differ.
#[derive(Debug, PartialEq, Eq)]
pub struct GeminiDialect {
    pub id: &'static str,
}

pub const AI_STUDIO: GeminiDialect = GeminiDialect { id: "ai-studio" };
pub const GEMINI_VERTEX: GeminiDialect = GeminiDialect { id: "vertex" };

/// Every dialect this body build implements (the Chat rows: `chat::dialects::ROWS`).
pub const TABLE: [Dialect; 34] = [
    Dialect::Chat(&DEEPSEEK),
    Dialect::Chat(&GENERIC),
    Dialect::Chat(&OPENAI_CHAT),
    Dialect::Chat(&DEEPSEEK_HOST),
    Dialect::Chat(&DEEPSEEK_TOGETHER),
    Dialect::Chat(&KIMI),
    Dialect::Chat(&QWEN),
    Dialect::Chat(&GLM),
    Dialect::Chat(&MINIMAX),
    Dialect::Chat(&XAI_CHAT),
    Dialect::Chat(&MISTRAL),
    Dialect::Chat(&GPT_OSS),
    Dialect::Chat(&OPENROUTER),
    Dialect::Chat(&OLLAMA),
    Dialect::Chat(&LLAMA_SERVER),
    Dialect::Chat(&VLLM),
    Dialect::Chat(&SGLANG),
    Dialect::Chat(&LMSTUDIO),
    Dialect::Chat(&JAN),
    Dialect::Chat(&LOCALAI),
    Dialect::Chat(&MLX_LM),
    Dialect::Messages(&ANTHROPIC),
    Dialect::Messages(&BEDROCK_MANTLE),
    Dialect::Messages(&VERTEX),
    Dialect::Messages(&FOUNDRY),
    Dialect::Messages(&ANTHROPIC_COMPAT),
    Dialect::Responses(&OPENAI),
    Dialect::Responses(&AZURE),
    Dialect::Responses(&BEDROCK_OPENAI),
    Dialect::Responses(&XAI),
    Dialect::Responses(&SIWC),
    Dialect::Responses(&RESPONSES_COMPAT),
    Dialect::Gemini(&AI_STUDIO),
    Dialect::Gemini(&GEMINI_VERTEX),
];

/// The dialect `id` of `api`, or None when this body does not implement it.
pub fn lookup(api: Api, id: &str) -> Option<Dialect> {
    TABLE.into_iter().find(|d| d.api() == api && d.id() == id)
}

impl Dialect {
    pub fn id(self) -> &'static str {
        match self {
            Dialect::Chat(d) => d.id,
            Dialect::Messages(d) => d.id,
            Dialect::Responses(d) => d.id,
            Dialect::Gemini(d) => d.id,
        }
    }

    pub fn api(self) -> Api {
        match self {
            Dialect::Chat(_) => Api::ChatCompletions,
            Dialect::Messages(_) => Api::Messages,
            Dialect::Responses(_) => Api::Responses,
            Dialect::Gemini(_) => Api::GeminiGenerate,
        }
    }

    pub fn chat(self) -> Option<&'static ChatDialect> {
        match self {
            Dialect::Chat(d) => Some(d),
            _ => None,
        }
    }

    /// Where this dialect's reasoning travels on the wire (§3.3.8); None when it has none.
    pub fn carrier(self) -> Option<Carrier> {
        match self {
            Dialect::Chat(d) if d.think_tags => Some(Carrier::InlineTags),
            Dialect::Chat(d) => match d.reasoning_in {
                ReasoningField::None => None,
                ReasoningField::Details => Some(Carrier::ReasoningDetails),
                ReasoningField::ThinkChunks => Some(Carrier::ThinkChunks),
                r => r.key().map(Carrier::PlainField),
            },
            Dialect::Messages(_) => Some(Carrier::SignedBlock),
            Dialect::Responses(_) => Some(Carrier::EncryptedItem),
            Dialect::Gemini(_) => Some(Carrier::ThoughtSignature),
        }
    }

    /// Where log-context puts a harness note (§3.3.11).
    pub fn note_placement(self) -> NotePlacement {
        match self {
            Dialect::Chat(_) => NotePlacement::UserMessage,
            Dialect::Messages(d) if d.mid_system_notes => NotePlacement::MidSystemMessage,
            Dialect::Messages(_) => NotePlacement::TextAfterToolResults,
            Dialect::Responses(_) => NotePlacement::DeveloperMessage,
            Dialect::Gemini(_) => NotePlacement::UserMessage,
        }
    }

    /// Tool arguments are replayed as the model's raw string (Chat, Responses), not as an object.
    pub fn raw_arguments(self) -> bool {
        !matches!(self, Dialect::Messages(_) | Dialect::Gemini(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_ids_are_unique_per_api_and_found() {
        for d in TABLE {
            assert_eq!(lookup(d.api(), d.id()), Some(d));
            let same = TABLE.iter().filter(|x| x.api() == d.api() && x.id() == d.id()).count();
            assert_eq!(same, 1, "{}", d.id());
        }
        assert_eq!(lookup(Api::Messages, "deepseek"), None, "a dialect belongs to one api");
        assert_eq!(lookup(Api::ChatCompletions, "nope"), None);
        let chat: Vec<&str> = TABLE.iter().filter_map(|d| d.chat()).map(|d| d.id).collect();
        let rows: Vec<&str> = super::super::chat::dialects::ROWS.iter().map(|d| d.id).collect();
        assert_eq!(chat, rows, "TABLE lists every Chat row, in order");
    }
}
