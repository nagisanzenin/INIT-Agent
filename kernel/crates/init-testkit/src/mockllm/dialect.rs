//! Chat Completions dialect profiles of the mock (docs/providers-v2.md §3.3.6; docs/testing.md §3.4.9).
//!
//! The body's dialect table says how INIT *talks* to a provider; this one says how the mock *answers* as that
//! provider: where the stream carries reasoning, how usage is shaped and placed, how call ids look, how a 400
//! reads, and (with `--strict dialect`) which request fields the provider refuses. The `deepseek` dialect is
//! not here: it is the mock's original Chat Completions renderer (render.rs), byte for byte.
//!
//! Sources are the vendors' references named per row (`source`); a fact the research could not source is in
//! `unverified` and stays synthetic until lane D (PV-03) verifies it. fixtures/dialects/SOURCES.toml repeats
//! both for every rendered fixture.

/// Where a reply's reasoning goes in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningOut {
    /// Not streamed (the provider returns none on this route).
    None,
    /// A plain string field of `delta`, e.g. `reasoning_content` or `reasoning`.
    Field(&'static str),
    /// OpenRouter: `delta.reasoning` (text) and `delta.reasoning_details` (`reasoning.text` objects).
    Details,
    /// Inline `<think>…</think>` at the start of `content`.
    ThinkTags,
    /// MiniMax: `reasoning_content` when the request sets `reasoning_split: true`, else inline `<think>` tags.
    MiniMax,
    /// Mistral: with `reasoning_effort` other than `none`, `delta.content` is a list of chunks and the
    /// reasoning arrives as `{"type":"thinking","thinking":[{"type":"text","text"}]}`; otherwise none.
    MistralChunks,
}

/// The usage object's shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageShape {
    /// `prompt_tokens` (cache included), `prompt_tokens_details.cached_tokens`, `completion_tokens`
    /// (reasoning included), `completion_tokens_details.reasoning_tokens`, `total_tokens`.
    OpenAi,
    /// OpenAi plus `cost`, `is_byok` and `prompt_tokens_details.cache_write_tokens`.
    OpenRouter,
    /// OpenAi plus llama.cpp's `timings` object on the same chunk.
    LlamaCpp,
    /// OpenAi plus `prompt_tokens_details.cache_write_tokens` (Moonshot; reads, writes and the uncached rest
    /// are disjoint and sum to `prompt_tokens`).
    Kimi,
}

/// Where the usage object travels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsagePlacement {
    /// One extra chunk with `"choices": []` before `[DONE]`, only when the request set
    /// `stream_options.include_usage`; every earlier chunk then carries `"usage": null` (OpenAI).
    SeparateIfRequested,
    /// The extra chunk is always sent (OpenRouter: usage is always included).
    SeparateAlways,
    /// On the finish chunk, always.
    OnFinish,
}

/// Tool-call ids in the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdStyle {
    /// `call_mock<n>_<i>`.
    Call,
    /// Mistral: exactly 9 ASCII alphanumerics, `mk<nnnn>x<ii>`.
    Alnum9,
}

/// The JSON shape of an HTTP error body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorShape {
    /// `{"error":{"code","message","param","type"}}`.
    OpenAi,
    /// `{"code","message","object":"error","param","type"}` at the top level (Mistral).
    Mistral,
    /// `{"error":{"code":<http status>,"message","metadata"}}` (OpenRouter).
    OpenRouter,
    /// `{"error":{"code":"<string code>","message"}}` (Z.ai).
    Zai,
}

/// What `--strict dialect` requires of the history (providers-v2 §3.3.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayRule {
    /// No check.
    Free,
    /// With tools in the request, every earlier assistant message carries this string field (DeepSeek's rule).
    FieldWithTools(&'static str),
    /// Every earlier assistant message carries this string field, tools or not (Kimi K3, Qwen 3.8, MiniMax).
    FieldAlways(&'static str),
    /// Like `FieldAlways`, but only when the request keeps the thinking (`thinking.clear_thinking: false`, GLM).
    FieldIfPreserved(&'static str),
    /// Every earlier assistant message with `tool_calls` carries `reasoning_details` (an array).
    DetailsInToolLoops,
}

/// One dialect profile.
#[derive(Clone, Copy, Debug)]
pub struct Dialect {
    pub id: &'static str,
    pub reasoning: ReasoningOut,
    /// A reply without `think` still reasons (`render::DEFAULT_REASONING`), as an always-on thinking model does.
    pub always_reasons: bool,
    pub usage: UsageShape,
    pub placement: UsagePlacement,
    pub ids: IdStyle,
    /// OpenRouter: `native_finish_reason` beside `finish_reason`.
    pub native_finish: bool,
    /// OpenRouter: an SSE comment line before the first chunk.
    pub comment: Option<&'static str>,
    pub error: ErrorShape,
    /// The context-overflow 400 message (`{max}` and `{got}` are filled in).
    pub overflow: &'static str,
    /// The overflow error's `code` where the shape has one.
    pub overflow_code: Option<&'static str>,
    // ---- `--strict dialect` request rules
    /// Top-level request fields the provider refuses or ignores (400 here).
    pub never_send: &'static [&'static str],
    /// The output-limit field the provider takes; the other one of `max_tokens` / `max_completion_tokens` is
    /// refused. None: either.
    pub max_tokens_field: Option<&'static str>,
    /// The request must set `stream_options.include_usage = true` (the only way to get usage).
    pub require_include_usage: bool,
    /// Top-level fields the request must carry with exactly this JSON value (e.g. MiniMax `reasoning_split`).
    pub required: &'static [(&'static str, &'static str)],
    /// Accepted `tool_choice` values; empty: the field must not be sent.
    pub tool_choice: &'static [&'static str],
    /// `thinking.type` must not be `"disabled"` (the model cannot turn reasoning off).
    pub thinking_always_on: bool,
    pub replay: ReplayRule,
    /// Tool-call ids replayed in the history must match the dialect's id rule (Mistral).
    pub strict_ids: bool,
    /// The vendor reference the row follows.
    pub source: &'static str,
    /// Facts in this row not confirmed by an official reference (lane D verifies them, PV-03).
    pub unverified: &'static [&'static str],
}

const OPENAI_OVERFLOW: &str = "This model's maximum context length is {max} tokens. However, your messages resulted in {got} tokens. Please reduce the length of the messages.";
const ALL_CHOICES: &[&str] = &["auto", "none", "required"];

const fn base(id: &'static str, source: &'static str) -> Dialect {
    Dialect {
        id,
        reasoning: ReasoningOut::None,
        always_reasons: false,
        usage: UsageShape::OpenAi,
        placement: UsagePlacement::SeparateIfRequested,
        ids: IdStyle::Call,
        native_finish: false,
        comment: None,
        error: ErrorShape::OpenAi,
        overflow: OPENAI_OVERFLOW,
        overflow_code: Some("context_length_exceeded"),
        never_send: &[],
        max_tokens_field: None,
        require_include_usage: true,
        required: &[],
        tool_choice: ALL_CHOICES,
        thinking_always_on: false,
        replay: ReplayRule::Free,
        strict_ids: false,
        source,
        unverified: &[],
    }
}

/// Every dialect of providers-v2 §3.3.6 except `deepseek` (the original renderer).
pub const DIALECTS: &[Dialect] = &[
    Dialect {
        max_tokens_field: Some("max_completion_tokens"),
        ..base(
            "openai",
            "https://platform.openai.com/docs/api-reference/chat-streaming",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning_content"),
        always_reasons: true,
        never_send: &[
            "temperature",
            "top_p",
            "presence_penalty",
            "frequency_penalty",
            "tool_choice",
        ],
        tool_choice: &[],
        replay: ReplayRule::FieldWithTools("reasoning_content"),
        unverified: &[
            "DeepInfra's field (Fireworks's is reasoning_content, D-facts W-B-32)",
            "error body shape",
        ],
        ..base(
            "deepseek-host",
            "https://api-docs.deepseek.com/guides/thinking_mode",
        )
    },
    // DeepSeek models on Together: `reasoning` both ways and the `reasoning: {enabled}` toggle (D-facts
    // W-B-34; the body's `deepseek-together` row).
    Dialect {
        reasoning: ReasoningOut::Field("reasoning"),
        always_reasons: true,
        never_send: &[
            "temperature",
            "top_p",
            "presence_penalty",
            "frequency_penalty",
            "tool_choice",
        ],
        tool_choice: &[],
        required: &[("reasoning", r#"{"enabled":true}"#)],
        replay: ReplayRule::FieldWithTools("reasoning"),
        unverified: &["error body shape"],
        ..base(
            "deepseek-together",
            "https://docs.together.ai/docs/reasoning-models",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning_content"),
        always_reasons: true,
        never_send: &[
            "temperature",
            "top_p",
            "n",
            "presence_penalty",
            "frequency_penalty",
        ],
        usage: UsageShape::Kimi,
        replay: ReplayRule::FieldAlways("reasoning_content"),
        unverified: &["error body shape"],
        ..base("kimi", "https://platform.moonshot.ai/docs/api/chat")
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning_content"),
        tool_choice: &["auto", "none"],
        replay: ReplayRule::FieldAlways("reasoning_content"),
        unverified: &["error body shape"],
        ..base(
            "qwen",
            "https://www.alibabacloud.com/help/en/model-studio/compatibility-of-openai-with-dashscope",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning_content"),
        always_reasons: true,
        thinking_always_on: true,
        placement: UsagePlacement::OnFinish,
        require_include_usage: false,
        tool_choice: &["auto"],
        replay: ReplayRule::FieldIfPreserved("reasoning_content"),
        error: ErrorShape::Zai,
        overflow_code: Some("1261"),
        unverified: &["error code for a context overflow"],
        ..base("glm", "https://docs.z.ai/api-reference/llm/chat-completion")
    },
    Dialect {
        reasoning: ReasoningOut::MiniMax,
        always_reasons: true,
        required: &[("reasoning_split", "true")],
        replay: ReplayRule::FieldAlways("reasoning_content"),
        unverified: &["error body shape"],
        ..base(
            "minimax",
            "https://platform.minimax.io/docs/api-reference/text-openai-api",
        )
    },
    Dialect {
        never_send: &["stop", "presence_penalty", "frequency_penalty"],
        max_tokens_field: Some("max_completion_tokens"),
        unverified: &[
            "error body shape",
            "reasoning_content deltas on Chat Completions (display only)",
        ],
        ..base(
            "xai",
            "https://docs.x.ai/docs/api-reference#chat-completions",
        )
    },
    Dialect {
        reasoning: ReasoningOut::MistralChunks,
        always_reasons: true,
        ids: IdStyle::Alnum9,
        error: ErrorShape::Mistral,
        overflow_code: None,
        tool_choice: &["auto", "any", "none"],
        strict_ids: true,
        // Usage on the last chunk without asking; `stream_options` is not in Mistral's API.
        placement: UsagePlacement::OnFinish,
        require_include_usage: false,
        never_send: &["stream_options"],
        unverified: &[
            "the 9-alphanumeric id rule (third-party sources; the official example id fits it)",
            "usage on the last chunk, and no stream_options",
            "overflow message text",
            "error body shape",
        ],
        ..base(
            "mistral",
            "https://docs.mistral.ai/api/#tag/chat/operation/chat_completion_v1_chat_completions_post",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning"),
        always_reasons: true,
        unverified: &["error body shape per host"],
        ..base(
            "gpt-oss",
            "https://cookbook.openai.com/articles/gpt-oss/handle-raw-cot",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Details,
        always_reasons: true,
        usage: UsageShape::OpenRouter,
        placement: UsagePlacement::SeparateAlways,
        native_finish: true,
        comment: Some(": OPENROUTER PROCESSING"),
        error: ErrorShape::OpenRouter,
        overflow_code: None,
        never_send: &["usage", "stream_options"],
        require_include_usage: false,
        replay: ReplayRule::DetailsInToolLoops,
        unverified: &[
            "usage chunk has empty choices",
            "cost formula (the mock prices at a fixed synthetic rate)",
        ],
        ..base(
            "openrouter",
            "https://openrouter.ai/docs/api-reference/streaming",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning_content"),
        tool_choice: &[],
        never_send: &["tool_choice", "parallel_tool_calls"],
        ..base(
            "generic",
            "https://platform.openai.com/docs/api-reference/chat-streaming",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning"),
        never_send: &["tool_choice", "logit_bias", "user", "n"],
        tool_choice: &[],
        ..base(
            "ollama",
            "https://github.com/ollama/ollama/blob/main/docs/openai.md",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning_content"),
        usage: UsageShape::LlamaCpp,
        unverified: &["usage needs include_usage", "timings on the usage chunk"],
        ..base(
            "llama-server",
            "https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning"),
        unverified: &["older vLLM servers send reasoning_content"],
        ..base(
            "vllm",
            "https://docs.vllm.ai/en/latest/serving/openai_compatible_server.html",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning_content"),
        ..base(
            "sglang",
            "https://docs.sglang.ai/basic_usage/openai_api_completions.html",
        )
    },
    Dialect {
        reasoning: ReasoningOut::Field("reasoning"),
        unverified: &["non-native tool formats may land in content"],
        ..base(
            "lmstudio",
            "https://lmstudio.ai/docs/app/api/endpoints/openai",
        )
    },
    Dialect {
        reasoning: ReasoningOut::ThinkTags,
        unverified: &["think tags left in content"],
        ..base("jan", "https://jan.ai/docs/api-server")
    },
    Dialect {
        reasoning: ReasoningOut::ThinkTags,
        unverified: &["think tags left in content"],
        ..base("localai", "https://localai.io/features/text-generation/")
    },
    Dialect {
        reasoning: ReasoningOut::ThinkTags,
        unverified: &[
            "think tags left in content",
            "tool calling (no documented API)",
        ],
        ..base(
            "mlx-lm",
            "https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/SERVER.md",
        )
    },
];

/// The profile for `id`, if it is one of [`DIALECTS`].
pub fn lookup(id: &str) -> Option<&'static Dialect> {
    DIALECTS.iter().find(|d| d.id == id)
}

/// Whether `id` names a dialect the mock knows: `deepseek` (the original renderer) or one of [`DIALECTS`].
pub fn known(id: &str) -> bool {
    id == "deepseek" || lookup(id).is_some()
}

/// The reasoning carrier a request gets from `d` (MiniMax and Mistral depend on the request).
pub fn reasoning_for(d: &Dialect, v: &serde_json::Value) -> ReasoningOut {
    match d.reasoning {
        ReasoningOut::MiniMax => {
            if v.get("reasoning_split") == Some(&serde_json::Value::Bool(true)) {
                ReasoningOut::Field("reasoning_content")
            } else {
                ReasoningOut::ThinkTags
            }
        }
        ReasoningOut::MistralChunks => match v.get("reasoning_effort").and_then(|e| e.as_str()) {
            Some(e) if e != "none" => ReasoningOut::MistralChunks,
            _ => ReasoningOut::None,
        },
        r => r,
    }
}

/// The tool-call id of call `i` in reply `n` under `style`.
pub fn call_id(style: IdStyle, n: usize, i: usize) -> String {
    match style {
        IdStyle::Call => format!("call_mock{n}_{i}"),
        IdStyle::Alnum9 => format!("mk{:04}x{:02}", n % 10_000, i % 100),
    }
}

/// Whether `id` satisfies `style`'s rule (only Mistral's is checked).
pub fn id_ok(style: IdStyle, id: &str) -> bool {
    match style {
        IdStyle::Call => !id.is_empty(),
        IdStyle::Alnum9 => id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric()),
    }
}

/// The dialect's HTTP error body for `status`, `message`, `ty` (OpenAI `type`), `param` and `code`.
pub fn error_body(
    d: &Dialect,
    status: u16,
    message: &str,
    ty: &str,
    param: Option<&str>,
    code: Option<&str>,
) -> serde_json::Value {
    use serde_json::json;
    match d.error {
        ErrorShape::OpenAi => {
            json!({"error": {"code": code, "message": message, "param": param, "type": ty}})
        }
        ErrorShape::Mistral => {
            json!({"code": code, "message": message, "object": "error", "param": param, "type": ty})
        }
        ErrorShape::OpenRouter => {
            json!({"error": {"code": status, "message": message, "metadata": {"provider_name": "mock"}}})
        }
        ErrorShape::Zai => json!({"error": {"code": code.unwrap_or("1210"), "message": message}}),
    }
}

/// The dialect's context-overflow 400 body.
pub fn overflow_body(d: &Dialect, max: u64, got: u64) -> serde_json::Value {
    let msg = d
        .overflow
        .replace("{max}", &max.to_string())
        .replace("{got}", &got.to_string());
    error_body(
        d,
        400,
        &msg,
        "invalid_request_error",
        Some("messages"),
        d.overflow_code,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_3_3_6_dialect_is_known() {
        for id in [
            "openai",
            "deepseek",
            "deepseek-host",
            "deepseek-together",
            "kimi",
            "qwen",
            "glm",
            "minimax",
            "xai",
            "mistral",
            "gpt-oss",
            "openrouter",
            "generic",
            "ollama",
            "llama-server",
            "vllm",
            "sglang",
            "lmstudio",
            "jan",
            "localai",
            "mlx-lm",
        ] {
            assert!(known(id), "{id}");
        }
        assert!(!known("nope"));
        let mut ids: Vec<&str> = DIALECTS.iter().map(|d| d.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), DIALECTS.len(), "dialect ids are unique");
        assert!(
            lookup("deepseek").is_none(),
            "deepseek is the original renderer"
        );
    }

    #[test]
    fn mistral_ids_are_nine_alphanumerics() {
        for (n, i) in [(0, 0), (3, 1), (9999, 99), (123_456, 7)] {
            let id = call_id(IdStyle::Alnum9, n, i);
            assert!(id_ok(IdStyle::Alnum9, &id), "{id}");
        }
        assert!(!id_ok(IdStyle::Alnum9, "call_mock1_0"));
        assert_ne!(
            call_id(IdStyle::Alnum9, 1, 0),
            call_id(IdStyle::Alnum9, 1, 1)
        );
    }

    #[test]
    fn error_shapes() {
        let o = lookup("openai").unwrap();
        let b = overflow_body(o, 1000, 1200);
        assert_eq!(b["error"]["code"], "context_length_exceeded");
        assert!(
            b["error"]["message"]
                .as_str()
                .unwrap()
                .contains("1000 tokens")
        );
        let m = error_body(
            lookup("mistral").unwrap(),
            400,
            "x",
            "invalid_request_error",
            None,
            None,
        );
        assert_eq!(m["object"], "error");
        let r = error_body(lookup("openrouter").unwrap(), 400, "x", "t", None, None);
        assert_eq!(r["error"]["code"], 400);
        let z = overflow_body(lookup("glm").unwrap(), 1, 2);
        assert_eq!(z["error"]["code"], "1261");
    }
}
