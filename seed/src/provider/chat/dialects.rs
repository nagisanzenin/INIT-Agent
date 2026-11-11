//! The Chat Completions dialect profiles (providers-v2 §3.3.6): one static row per provider family,
//! read by both Chat renderers (`chat::build_body`, the adapter's, and `context::render`, the running
//! body's) and by the decoder. A dialect may only remove fields or add constant ones relative to
//! `openai`; anything else would be a new codec. Rows follow §3.3.6 as corrected by lane D's verified
//! facts (build/status/lanes-060/D-facts.md, W-B-01…49); a fact no official page confirmed is noted on
//! its row. The catalog names the dialect per provider, route or model (`provider::catalog`).

/// Where a Chat Completions stream carries reasoning, and where replay puts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningField {
    None,
    /// `reasoning_content` (DeepSeek, Kimi, Qwen, GLM, MiniMax with `reasoning_split`).
    ReasoningContent,
    /// `reasoning` (gpt-oss hosts, Ollama, vLLM, LM Studio, DeepSeek on Together).
    Reasoning,
    /// Either field, whichever arrives (a server of unknown family; read only, never replayed).
    AnyPlain,
    /// OpenRouter: `reasoning` (text, shown) and `reasoning_details[]`, replayed whole and in order.
    Details,
    /// Mistral: with reasoning on, `content` is a list of chunks whose `thinking` chunks hold the
    /// reasoning; replay sends the chunk list back ("Do not strip ThinkChunk", D-facts W-B-36).
    ThinkChunks,
}

impl ReasoningField {
    /// The message field of a plain-text carrier.
    pub fn key(self) -> Option<&'static str> {
        match self {
            ReasoningField::ReasoningContent | ReasoningField::AnyPlain => Some("reasoning_content"),
            ReasoningField::Reasoning => Some("reasoning"),
            ReasoningField::None | ReasoningField::Details | ReasoningField::ThinkChunks => None,
        }
    }

    /// The delta fields the decoder reads as reasoning text, in order of preference.
    pub fn stream_keys(self) -> &'static [&'static str] {
        match self {
            ReasoningField::ReasoningContent => &["reasoning_content"],
            ReasoningField::Reasoning | ReasoningField::Details => &["reasoning"],
            ReasoningField::AnyPlain => &["reasoning_content", "reasoning"],
            ReasoningField::None | ReasoningField::ThinkChunks => &[],
        }
    }
}

/// How a Chat request turns thinking on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    None,
    /// `"thinking": {"type": "enabled"}` (DeepSeek).
    DeepSeekObject,
}

/// Where a Chat request carries the effort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortParam {
    None,
    /// `"reasoning_effort": <the model's wire value>`.
    ReasoningEffort,
    /// OpenRouter: `"reasoning": {"effort": <value>}`.
    OpenRouterReasoning,
}

/// The tool-call id rule of a server (§3.3.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdRule {
    /// Ids are sent as they were received.
    Verbatim,
    /// Mistral: exactly nine ASCII alphanumerics. An id that is not one (a foreign turn's) becomes the
    /// first nine base62 digits of its SHA-256, the same in a call and in its result.
    Alnum9,
}

/// What a vendor's own `finish_reason` value means, beyond OpenAI's enum (`stop`, `length`, `tool_calls`,
/// `content_filter`, the deprecated `function_call`), which every row shares. A value neither OpenAI nor the row
/// documents is read as `stop` with a `Warning` (`ChatDecoder`): a complete reply is never thrown away over a
/// value this body does not know (REV-D P-1; the kernel's tap reads such a value as `Finish::Other` and goes on).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishMeaning {
    /// A natural end, as OpenAI's `stop`: `ToolUse` when calls were assembled, else `EndTurn`.
    Stop,
    /// The output limit: `MaxTokens`.
    Length,
    /// The context window filled: `ContextWindow` (a length stop).
    ContextWindow,
    /// A safety stop: `Refusal` with this category.
    Refusal(&'static str),
    /// The server failed mid-reply: a retryable `Stream{Server}` error; the attempt's output is void.
    ServerError,
}

/// How a finish reason that no list documents is read (REV-F F-S1): conservatively, by its name. A name that says the
/// generation failed is not a normal end, nor is one that says it was filtered; only a name that says neither ends the
/// reply as a natural stop (with a `Warning`). Shared by the Chat and Gemini decoders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Undocumented {
    /// The name contains one of [`FAILURE_WORDS`]: a retryable `Stream{Server}` error; the attempt's output is void.
    Failure,
    /// The name contains one of [`FILTER_WORDS`] (and none of the failure words): `Refusal` with the value as category.
    Filtered,
    /// Neither: `stop` semantics, said in a `Warning`.
    Stop,
}

/// Words that mark a failed, aborted, cut or cancelled generation (matched case-insensitively, anywhere in the name).
pub const FAILURE_WORDS: [&str; 7] = ["error", "abort", "fail", "cancel", "timeout", "network", "overload"];
/// Words that mark a filtered or refused generation.
pub const FILTER_WORDS: [&str; 4] = ["filter", "sensitive", "safety", "block"];

/// The conservative reading of an undocumented finish reason `f`.
pub fn undocumented(f: &str) -> Undocumented {
    let l = f.to_ascii_lowercase();
    if FAILURE_WORDS.iter().any(|w| l.contains(w)) {
        Undocumented::Failure
    } else if FILTER_WORDS.iter().any(|w| l.contains(w)) {
        Undocumented::Filtered
    } else {
        Undocumented::Stop
    }
}

/// The local servers' and the generic row's failure values, written on the rows (REV-F F-S1): vLLM-style engines end
/// an aborted or failed generation with `abort` / `error`. Not taken from a vendor page here; the conservative rule
/// would read them the same way, the row makes it explicit and silent.
const LOCAL_FINISH: &[(&str, FinishMeaning)] = &[("abort", FinishMeaning::ServerError), ("error", FinishMeaning::ServerError)];

/// One Chat Completions dialect.
#[derive(Debug, PartialEq, Eq)]
pub struct ChatDialect {
    pub id: &'static str,
    /// Where the stream carries reasoning (the decoder reads it, displays it and logs it).
    pub reasoning_in: ReasoningField,
    /// Where replay puts this model's reasoning; `None`: it is never sent back.
    pub reasoning_out: ReasoningField,
    /// A plain-field replay sends `""` on an assistant message without this model's reasoning:
    /// DeepSeek refuses a tool-mode request with an assistant message that lacks the field (live
    /// V-DS-3), and the families with the same mandatory rule get the same safety. Otherwise the field
    /// is left out.
    pub empty_reasoning: bool,
    /// Split an inline `<think>…</think>` at the start of `content` into reasoning (shown, never
    /// replayed).
    pub think_tags: bool,
    pub thinking_toggle: Toggle,
    pub effort_param: EffortParam,
    /// `max_tokens`, or `max_completion_tokens` where the server takes only that.
    pub max_tokens_field: &'static str,
    /// Send `stream_options.include_usage = true` (a model descriptor may turn it off,
    /// `models::chat_stream_usage`). Never sent where usage always arrives (DeepSeek, OpenRouter, GLM).
    pub include_usage: bool,
    /// `parallel_tool_calls` sent explicitly (servers whose default is off).
    pub parallel_tool_calls: Option<bool>,
    pub call_ids: IdRule,
    /// The server may stream a call without an id: the decoder gives it a deterministic one.
    pub synth_call_ids: bool,
    /// A constant JSON object merged into every request (never a time, an id or a random value).
    pub extra: &'static str,
    /// Request fields the server refuses or ignores: no renderer may send them (checked by a test).
    pub never_send: &'static [&'static str],
    /// Context-overflow wording beyond the shared patterns (`provider::mentions_overflow`).
    pub overflow: &'static [&'static str],
    /// The vendor's documented `finish_reason` values beyond OpenAI's, each verified in the vendor's own API
    /// reference (build/status/lanes-060/SEEDFIX.md, P-1).
    pub finish_reasons: &'static [(&'static str, FinishMeaning)],
}

impl ChatDialect {
    /// What this row's vendor documents `finish_reason` = `f` to mean; `None` outside the row's list.
    pub fn finish_meaning(&self, f: &str) -> Option<FinishMeaning> {
        self.finish_reasons.iter().find(|(v, _)| *v == f).map(|(_, m)| *m)
    }
}

/// The OpenAI shape every other row adjusts.
const fn openai_like(id: &'static str) -> ChatDialect {
    ChatDialect {
        id,
        reasoning_in: ReasoningField::None,
        reasoning_out: ReasoningField::None,
        empty_reasoning: false,
        think_tags: false,
        thinking_toggle: Toggle::None,
        effort_param: EffortParam::ReasoningEffort,
        max_tokens_field: "max_tokens",
        include_usage: true,
        parallel_tool_calls: None,
        call_ids: IdRule::Verbatim,
        synth_call_ids: false,
        extra: "",
        never_send: &[],
        overflow: &[],
        finish_reasons: &[],
    }
}

/// A local server: reasoning shown, never sent back; calls may come without ids.
const fn local(id: &'static str, reasoning_in: ReasoningField) -> ChatDialect {
    ChatDialect {
        reasoning_in,
        effort_param: EffortParam::None,
        synth_call_ids: true,
        finish_reasons: LOCAL_FINISH,
        ..openai_like(id)
    }
}

pub const DEEPSEEK: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ReasoningContent,
    reasoning_out: ReasoningField::ReasoningContent,
    empty_reasoning: true,
    thinking_toggle: Toggle::DeepSeekObject,
    include_usage: false,
    never_send: &["temperature", "top_p", "presence_penalty", "frequency_penalty", "tool_choice", "stream_options"],
    ..openai_like("deepseek")
};

/// Any other OpenAI-compatible server (gateways, custom endpoints): reasoning shown, never sent back,
/// and nothing the server might refuse.
pub const GENERIC: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::AnyPlain,
    effort_param: EffortParam::None,
    synth_call_ids: true,
    never_send: &["tool_choice", "parallel_tool_calls"],
    finish_reasons: LOCAL_FINISH,
    ..openai_like("generic")
};

/// OpenAI's own Chat Completions (also Azure's and Bedrock's OpenAI routes): no reasoning returned.
pub const OPENAI: ChatDialect = ChatDialect {
    max_tokens_field: "max_completion_tokens",
    ..openai_like("openai")
};

/// DeepSeek models on Fireworks and DeepInfra: `reasoning_content` both ways (Fireworks: D-facts
/// W-B-32; DeepInfra not checked). Fireworks refuses `thinking` together with `reasoning_effort`, so only
/// the effort is sent.
pub const DEEPSEEK_HOST: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ReasoningContent,
    reasoning_out: ReasoningField::ReasoningContent,
    empty_reasoning: true,
    never_send: &["temperature", "top_p", "presence_penalty", "frequency_penalty", "tool_choice"],
    ..openai_like("deepseek-host")
};

/// DeepSeek models on Together: `reasoning` both ways ("use the same field for input and output") and
/// the `reasoning: {enabled}` toggle (D-facts W-B-34).
pub const DEEPSEEK_TOGETHER: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::Reasoning,
    reasoning_out: ReasoningField::Reasoning,
    empty_reasoning: true,
    extra: r#"{"reasoning":{"enabled":true}}"#,
    never_send: &["temperature", "top_p", "presence_penalty", "frequency_penalty", "tool_choice"],
    // docs.together.ai/reference/chat-completions-1: `stop`, `eos`, `length`, `tool_calls`, `function_call`.
    finish_reasons: &[("eos", FinishMeaning::Stop)],
    ..openai_like("deepseek-together")
};

/// Moonshot Kimi: `reasoning_content` replayed on every turn (K3 preserved thinking, W-B-08); a
/// constant cache TTL so the Root knows the write class (W-B-10/11).
pub const KIMI: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ReasoningContent,
    reasoning_out: ReasoningField::ReasoningContent,
    empty_reasoning: true,
    extra: r#"{"prompt_cache_options":{"ttl":"5m"}}"#,
    never_send: &["temperature", "top_p", "n", "presence_penalty", "frequency_penalty", "thinking"],
    ..openai_like("kimi")
};

/// Alibaba Qwen: `reasoning_content`, mandatory replay on 3.8 (`preserve_thinking`, W-B-15); usage only
/// with `include_usage` (W-B-16).
pub const QWEN: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ReasoningContent,
    reasoning_out: ReasoningField::ReasoningContent,
    empty_reasoning: true,
    never_send: &["thinking_budget", "tool_choice"],
    ..openai_like("qwen")
};

/// Z.ai GLM: thinking cannot be off, and replay works only with `clear_thinking: false` (W-B-18/20);
/// usage arrives on the last chunk without asking (W-B-21).
pub const GLM: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ReasoningContent,
    reasoning_out: ReasoningField::ReasoningContent,
    empty_reasoning: true,
    include_usage: false,
    extra: r#"{"thinking":{"clear_thinking":false,"type":"enabled"}}"#,
    never_send: &["stream_options", "tool_choice"],
    // docs.z.ai/api-reference/llm/chat-completion: `stop`, `tool_calls`, `length`, `sensitive`,
    // `model_context_window_exceeded`, `network_error` (the page gives no meanings; these follow the names).
    finish_reasons: &[
        ("sensitive", FinishMeaning::Refusal("sensitive")),
        ("model_context_window_exceeded", FinishMeaning::ContextWindow),
        ("network_error", FinishMeaning::ServerError),
    ],
    ..openai_like("glm")
};

/// MiniMax: `reasoning_split: true` puts the reasoning in `reasoning_content` (without it, inline
/// `<think>` that would have to be replayed in the content); thinking always `adaptive` (W-B-23/26).
pub const MINIMAX: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ReasoningContent,
    reasoning_out: ReasoningField::ReasoningContent,
    empty_reasoning: true,
    extra: r#"{"reasoning_split":true,"thinking":{"type":"adaptive"}}"#,
    never_send: &["temperature", "top_p", "presence_penalty", "frequency_penalty", "logit_bias", "n"],
    ..openai_like("minimax")
};

/// xAI's Chat Completions (a fallback; the catalog prefers Responses): `reasoning_content` is shown,
/// never replayed ("no field for the ciphertext", W-B-28).
pub const XAI: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ReasoningContent,
    max_tokens_field: "max_completion_tokens",
    never_send: &["stop", "presence_penalty", "frequency_penalty"],
    ..openai_like("xai")
};

/// Mistral: nine-character alphanumeric call ids (W-B-35), thinking chunks when reasoning is on
/// (W-B-36). Usage arrives on the last chunk; `stream_options` is not in its API (UNVERIFIED), so it is
/// not sent.
pub const MISTRAL: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::ThinkChunks,
    reasoning_out: ReasoningField::ThinkChunks,
    include_usage: false,
    call_ids: IdRule::Alnum9,
    never_send: &["stream_options", "tool_choice"],
    // docs.mistral.ai/openapi.yaml: `stop`, `length`, `model_length`, `error`, `tool_calls` (`model_length` only in
    // the non-streaming enum; no meanings given, these follow the names).
    finish_reasons: &[("model_length", FinishMeaning::ContextWindow), ("error", FinishMeaning::ServerError)],
    ..openai_like("mistral")
};

/// gpt-oss (Groq, Cerebras, SambaNova, local): `reasoning` kept until the final answer and dropped after
/// it (the model's `drop_after_final` replay); parallel calls asked for explicitly.
pub const GPT_OSS: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::Reasoning,
    reasoning_out: ReasoningField::Reasoning,
    parallel_tool_calls: Some(true),
    ..openai_like("gpt-oss")
};

/// OpenRouter: `reasoning_details[]` replayed whole and in order, effort as `reasoning.effort`, usage
/// always included (the old flags are deprecated, W-B-39), context compression off (W-B-40). The
/// per-model routing object comes from the catalog row (`ModelInfo::extra`).
pub const OPENROUTER: ChatDialect = ChatDialect {
    reasoning_in: ReasoningField::Details,
    reasoning_out: ReasoningField::Details,
    effort_param: EffortParam::OpenRouterReasoning,
    include_usage: false,
    extra: r#"{"plugins":[{"enabled":false,"id":"context-compression"}]}"#,
    never_send: &["usage", "stream_options", "transforms"],
    // openrouter.ai/docs/api-reference/overview ("Finish Reason"): normalized to `tool_calls`, `stop`, `length`,
    // `content_filter`, `error`; "some models and providers may have additional finish reasons" (the unknown rule).
    finish_reasons: &[("error", FinishMeaning::ServerError)],
    ..openai_like("openrouter")
};

/// Ollama's `/v1`: `reasoning` (W-B-42); no `tool_choice`, `logit_bias`, `user` or `n`.
pub const OLLAMA: ChatDialect = ChatDialect {
    never_send: &["tool_choice", "logit_bias", "user", "n"],
    ..local("ollama", ReasoningField::Reasoning)
};

/// llama.cpp's server: `reasoning_content` with `--reasoning-format deepseek` (W-B-46); parallel calls
/// are off unless asked for.
pub const LLAMA_SERVER: ChatDialect = ChatDialect {
    parallel_tool_calls: Some(true),
    overflow: &["exceeds the available context size", "exceed_context_size"],
    ..local("llama-server", ReasoningField::ReasoningContent)
};

/// vLLM: `reasoning` (renamed from `reasoning_content`, which older servers still send; W-B-47).
pub const VLLM: ChatDialect = local("vllm", ReasoningField::AnyPlain);

/// SGLang: `reasoning_content` with a reasoning parser (W-B-48).
pub const SGLANG: ChatDialect = local("sglang", ReasoningField::ReasoningContent);

/// LM Studio: `reasoning` on gpt-oss and parsed models (W-B-49).
pub const LMSTUDIO: ChatDialect = local("lmstudio", ReasoningField::Reasoning);

/// Jan, LocalAI and MLX-LM: an inline `<think>` block in the content (UNVERIFIED per server).
pub const JAN: ChatDialect = ChatDialect {
    think_tags: true,
    ..local("jan", ReasoningField::None)
};
pub const LOCALAI: ChatDialect = ChatDialect {
    think_tags: true,
    ..local("localai", ReasoningField::None)
};
pub const MLX_LM: ChatDialect = ChatDialect {
    think_tags: true,
    ..local("mlx-lm", ReasoningField::None)
};

/// Every Chat Completions dialect this body implements.
pub const ROWS: [&ChatDialect; 21] = [
    &DEEPSEEK,
    &GENERIC,
    &OPENAI,
    &DEEPSEEK_HOST,
    &DEEPSEEK_TOGETHER,
    &KIMI,
    &QWEN,
    &GLM,
    &MINIMAX,
    &XAI,
    &MISTRAL,
    &GPT_OSS,
    &OPENROUTER,
    &OLLAMA,
    &LLAMA_SERVER,
    &VLLM,
    &SGLANG,
    &LMSTUDIO,
    &JAN,
    &LOCALAI,
    &MLX_LM,
];

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

impl IdRule {
    /// The id as this server must see it. Pure: the same id always maps to the same one, so a call and
    /// its result still pair, and the bytes of a closed message never change.
    pub fn apply(self, id: &str) -> String {
        match self {
            IdRule::Verbatim => id.to_string(),
            IdRule::Alnum9 if id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric()) => id.to_string(),
            IdRule::Alnum9 => {
                let d = crate::sha256::digest(id.as_bytes());
                // Nine base62 digits of the digest's first 8 bytes (62^9 < 2^64, so they all vary).
                let mut n = u64::from_be_bytes(d[..8].try_into().unwrap_or([0; 8]));
                let mut out = [0u8; 9];
                for c in out.iter_mut().rev() {
                    *c = BASE62[(n % 62) as usize];
                    n /= 62;
                }
                String::from_utf8_lossy(&out).into_owned()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_unique_and_consistent() {
        let mut ids: Vec<&str> = ROWS.iter().map(|d| d.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ROWS.len());
        for d in ROWS {
            // A replayed carrier is one the decoder also reads.
            match d.reasoning_out {
                ReasoningField::None => assert!(!d.empty_reasoning, "{}", d.id),
                out => assert_eq!(out, d.reasoning_in, "{}", d.id),
            }
            assert_ne!(d.reasoning_out, ReasoningField::AnyPlain, "{}: AnyPlain is read-only", d.id);
            assert!(matches!(d.max_tokens_field, "max_tokens" | "max_completion_tokens"));
            if !d.extra.is_empty() {
                let v: serde_json::Value = serde_json::from_str(d.extra).unwrap();
                assert!(v.is_object(), "{}", d.id);
                for k in v.as_object().unwrap().keys() {
                    assert!(!d.never_send.contains(&k.as_str()), "{}: extra sends {k}", d.id);
                }
            }
            if d.include_usage {
                assert!(!d.never_send.contains(&"stream_options"), "{}", d.id);
            }
        }
    }

    #[test]
    fn mistral_id_rule() {
        let r = IdRule::Alnum9;
        assert_eq!(r.apply("D681PevKs"), "D681PevKs", "a Mistral id is kept");
        let a = r.apply("call_00_mock1");
        assert_eq!(a.len(), 9);
        assert!(a.bytes().all(|b| b.is_ascii_alphanumeric()), "{a}");
        assert_eq!(a, r.apply("call_00_mock1"), "pure");
        assert_ne!(a, r.apply("call_01_mock1"));
        assert_eq!(IdRule::Verbatim.apply("call_x"), "call_x");
    }
}
