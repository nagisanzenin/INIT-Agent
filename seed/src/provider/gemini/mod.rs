//! The Gemini generateContent adapter (providers-v2 §3.3.5, PV-13, with lane D's verified facts
//! D-facts.md W-A-01…10): request bytes, the SSE decoder (`?alt=sse`), finish-reason and usage
//! mapping, error classification, and the one-shot thought-signature recovery. AI Studio and
//! Vertex differ only in their route and auth (the catalog's and the Root's), so both dialects send
//! the same body. `parts.rs` maps messages to `Content` and back.
//!
//! Replay (W-A-01/02): a model turn is kept as its native `parts` array (`Thinking.native`) and sent
//! back verbatim, signatures included, to the same model. Gemini validates signatures only in the
//! current turn (after the newest user message with text), so stripping them before an epoch is
//! valid once round-close has ended the request with a user text message (§3.3.12).

pub mod parts;

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::chat::dialects::Undocumented;
use super::http::HttpRequest;
use super::sse::SseEvent;
use super::{Decoder, Prompt, Provider, base_kind, handoff, jstr, mentions_overflow};
use crate::log::icj;
use crate::model::{
    Api, AssistantMessage, ContentBlock, ErrorKind, ModelInfo, Origin, ProviderError, StopReason,
    StreamEvent, Thinking, ToolCall, Usage,
};

/// The documented value that skips signature validation for a function call the API did not
/// generate (W-A-03): the one-shot recovery after a 400 naming a missing signature.
pub const SKIP_SIGNATURE: &str = "skip_thought_signature_validator";
pub const CAUSE_SKIP_SIGNATURE: &str = "gemini_skip_thought_signature";

pub struct Generate {
    info: &'static ModelInfo,
}

impl Generate {
    pub fn new(info: &'static ModelInfo) -> Self {
        Generate { info }
    }
}

/// A tool declaration: `parametersJsonSchema` only, never with `parameters` (W-A-05).
fn declaration(name: &str, description: &str, schema: &Value) -> Value {
    json!({"description": description, "name": name, "parametersJsonSchema": schema})
}

/// The full request body (ICJ bytes). Never `temperature`, `topP`, `topK` or `candidateCount`
/// (W-A-10); thoughts are not requested (`includeThoughts: false`), signatures come anyway.
pub fn build_body(p: &Prompt, info: &ModelInfo) -> Result<Vec<u8>, ProviderError> {
    let msgs = handoff::filter(p.messages, info);
    let mut system = vec![json!({"text": p.head.core})];
    if !p.head.self_.is_empty() {
        system.push(json!({"text": p.head.self_}));
    }
    let decls: Vec<Value> = p
        .tools
        .iter()
        .map(|t| declaration(&t.name, &t.description, &t.input_schema))
        .collect();
    let mut generation = json!({
        "maxOutputTokens": super::models::request_tokens(info.provider, info.id, p.max_tokens),
    });
    let mut thinking = json!({"includeThoughts": false});
    if let Some(level) = info.effort.wire(p.effort) {
        thinking["thinkingLevel"] = level.into();
    }
    generation["thinkingConfig"] = thinking;
    let body = json!({
        "contents": parts::contents(&msgs, info),
        "generationConfig": generation,
        "systemInstruction": {"parts": system},
        "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}},
        "tools": [{"functionDeclarations": decls}],
    });
    icj::to_vec(&body).map_err(|e| ProviderError::Protocol(format!("request: {e}")))
}

/// The recovery after a 400 (or `MISSING_THOUGHT_SIGNATURE`) naming a thought signature: the first
/// `functionCall` part of each model step that lacks one gets the documented skip value (W-A-03),
/// once. None when there is nothing to add.
pub fn skip_signatures(body: &[u8]) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let mut changed = false;
    for c in v.get_mut("contents")?.as_array_mut()? {
        if c.get("role").and_then(Value::as_str) != Some("model") {
            continue;
        }
        if let Some(part) = c
            .get_mut("parts")
            .and_then(Value::as_array_mut)
            .and_then(|ps| ps.iter_mut().find(|p| p.get("functionCall").is_some()))
            && part.get("thoughtSignature").is_none()
            && let Some(o) = part.as_object_mut()
        {
            o.insert("thoughtSignature".into(), SKIP_SIGNATURE.into());
            changed = true;
        }
    }
    changed.then(|| icj::to_vec(&v).ok()).flatten()
}

impl Provider for Generate {
    fn info(&self) -> &ModelInfo {
        self.info
    }

    fn build(&self, p: &Prompt) -> Result<HttpRequest, ProviderError> {
        Ok(self.wire(build_body(p, self.info)?))
    }

    /// The key goes in a header the Root adds (`x-goog-api-key`, never `?key=`): nothing here.
    fn wire(&self, body: Vec<u8>) -> HttpRequest {
        HttpRequest {
            path: self.info.route.into(),
            headers: Vec::new(),
            body,
        }
    }

    fn decoder(&self) -> Box<dyn Decoder> {
        Box::new(GenDecoder::new(self.info.provider, self.info.id))
    }

    fn classify(
        &self,
        status: u16,
        _headers: &[(String, String)],
        body: Option<&Value>,
        message: &str,
    ) -> ErrorKind {
        let st = body.and_then(|v| jstr(v, "/error/status")).unwrap_or("");
        match status {
            400 if mentions_overflow(message) || message.contains("exceeds the maximum number of tokens") => {
                ErrorKind::ContextOverflow
            }
            429 if st == "RESOURCE_EXHAUSTED" && message.to_ascii_lowercase().contains("billing") => {
                ErrorKind::Billing
            }
            s => base_kind(s),
        }
    }

    fn fallback(
        &self,
        req: &HttpRequest,
        err: &ProviderError,
        used: &[&'static str],
    ) -> Option<(HttpRequest, &'static str)> {
        let names_signature = match err {
            ProviderError::Http { status: 400, message, .. } => message.contains("thought_signature"),
            ProviderError::Stream { message, .. } => message.contains("MISSING_THOUGHT_SIGNATURE"),
            _ => false,
        };
        if !names_signature || used.contains(&CAUSE_SKIP_SIGNATURE) {
            return None;
        }
        Some((self.wire(skip_signatures(&req.body)?), CAUSE_SKIP_SIGNATURE))
    }
}

// ---------------------------------------------------------------------------------------------
// Stream decoder
// ---------------------------------------------------------------------------------------------

pub struct GenDecoder {
    provider: String,
    model: String,
    id: Option<String>,
    /// The model's parts in order, adjacent unsigned text of the same kind merged (W-A-01: never
    /// merge a signed part, keep an empty text part that carries only a signature).
    parts: Vec<Value>,
    finish: Option<String>,
    /// Usage fields, the last non-null value of each (W-A-06).
    usage: BTreeMap<&'static str, u64>,
    calls_sent: usize,
}

const USAGE_FIELDS: [&str; 5] = [
    "promptTokenCount",
    "toolUsePromptTokenCount",
    "cachedContentTokenCount",
    "candidatesTokenCount",
    "thoughtsTokenCount",
];

fn proto(m: impl Into<String>) -> ProviderError {
    ProviderError::Protocol(m.into())
}

impl GenDecoder {
    pub fn new(provider: &str, model: &str) -> Self {
        GenDecoder {
            provider: provider.into(),
            model: model.into(),
            id: None,
            parts: Vec::new(),
            finish: None,
            usage: BTreeMap::new(),
            calls_sent: 0,
        }
    }

    fn origin(&self) -> Origin {
        Origin {
            provider: self.provider.clone(),
            api: Api::GeminiGenerate,
            model: self.model.clone(),
            response_id: self.id.clone(),
        }
    }

    /// `usageMetadata` → `Usage` (§3.3.5: output = candidates + thoughts, the one Gemini meter trap).
    fn usage(&self) -> Usage {
        let f = |k: &str| self.usage.get(k).copied().unwrap_or(0);
        Usage {
            input: f("promptTokenCount") + f("toolUsePromptTokenCount"),
            cache_read: f("cachedContentTokenCount"),
            cache_write: 0,
            output: f("candidatesTokenCount") + f("thoughtsTokenCount"),
            reasoning: f("thoughtsTokenCount"),
        }
    }

    fn push_part(&mut self, part: &Value, out: &mut Vec<StreamEvent>) {
        let mergeable = |p: &Value| p.get("text").is_some() && p.get("thoughtSignature").is_none();
        if let Some(t) = part.get("text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                out.push(StreamEvent::ThinkingDelta(t.into()));
            } else {
                out.push(StreamEvent::TextDelta(t.into()));
            }
        }
        if let Some(prev) = self.parts.last_mut()
            && mergeable(prev)
            && mergeable(part)
            && prev.get("thought") == part.get("thought")
        {
            let joined = format!(
                "{}{}",
                prev["text"].as_str().unwrap_or(""),
                part["text"].as_str().unwrap_or("")
            );
            prev["text"] = joined.into();
            return;
        }
        self.parts.push(part.clone());
    }

    fn calls(&self) -> Vec<ToolCall> {
        let resp = self.id.as_deref().map(handoff::sanitize_id).unwrap_or_default();
        self.parts
            .iter()
            .filter_map(|p| p.get("functionCall"))
            .enumerate()
            .map(|(i, fc)| {
                let id = jstr(fc, "/id")
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{}{resp}_{i}", parts::SYNTH_ID_PREFIX));
                ToolCall {
                    id,
                    name: jstr(fc, "/name").unwrap_or("").into(),
                    input: fc.get("args").and_then(Value::as_object).cloned().unwrap_or_default(),
                    raw_arguments: None,
                }
            })
            .collect()
    }

    fn blocks(&self) -> Vec<ContentBlock> {
        let mut out = Vec::new();
        let thought: String = self
            .parts
            .iter()
            .filter(|p| p.get("thought").and_then(Value::as_bool) == Some(true))
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect();
        if !self.parts.is_empty() {
            out.push(ContentBlock::Thinking(Thinking {
                provider: self.provider.clone(),
                model: self.model.clone(),
                text: thought,
                native: Some(Value::Array(self.parts.clone())),
            }));
        }
        let text: String = self
            .parts
            .iter()
            .filter(|p| p.get("thought").and_then(Value::as_bool) != Some(true))
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect();
        if !text.is_empty() {
            out.push(ContentBlock::Text { text });
        }
        out.extend(self.calls().into_iter().map(ContentBlock::ToolCall));
        out
    }
}

/// `finishReason` → stop (W-A-08). Err for the reasons that end the turn as an error. `has_answer`: the reply has text
/// or a call (an empty reply with an unmapped reason is not a complete one, REV-F F-S1).
fn stop_of(finish: &str, has_calls: bool, has_answer: bool) -> Result<StopReason, ProviderError> {
    let invalid = |m: &str| ProviderError::Stream { kind: ErrorKind::InvalidRequest, message: format!("finishReason {m}") };
    Ok(match finish {
        "STOP" if has_calls => StopReason::ToolUse,
        "STOP" => StopReason::EndTurn,
        "MAX_TOKENS" | "CONTINUATION" => StopReason::MaxTokens,
        "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "LANGUAGE"
        | "IMAGE_SAFETY" | "IMAGE_PROHIBITED_CONTENT" | "ESCALATION" => StopReason::Refusal {
            category: Some(finish.to_ascii_lowercase()),
        },
        "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "TOO_MANY_TOOL_CALLS"
        | "MALFORMED_RESPONSE" | "MISSING_THOUGHT_SIGNATURE" => return Err(invalid(finish)),
        "PUP_LIMITED_DISABLED" => {
            return Err(ProviderError::Stream { kind: ErrorKind::Permission, message: format!("finishReason {finish}") });
        }
        // Google's `OTHER` ("unknown reason"): in practice an abnormal or blocked end, never a complete reply; a refusal
        // (no call runs, nothing is retried into the same block), not EndTurn (REV-F F-S1).
        "OTHER" => StopReason::Refusal { category: Some("other".into()) },
        // Any other value (one newer than this body): read conservatively by its name, as the Chat decoder does
        // (`dialects::undocumented`); `feed` said so in a Warning. Only a name that says neither failure nor filter, on
        // a reply with an answer, ends as `STOP` would.
        other => match super::chat::dialects::undocumented(other) {
            Undocumented::Failure => {
                return Err(ProviderError::Stream { kind: ErrorKind::Server, message: format!("finishReason {other} (undocumented; read as a server failure)") });
            }
            Undocumented::Filtered => StopReason::Refusal { category: Some(other.to_ascii_lowercase()) },
            Undocumented::Stop if !has_answer => {
                return Err(ProviderError::Stream { kind: ErrorKind::Server, message: format!("finishReason {other} with an empty reply") });
            }
            Undocumented::Stop if has_calls => StopReason::ToolUse,
            Undocumented::Stop => StopReason::EndTurn,
        },
    })
}

/// The `finishReason` values `stop_of` maps by name; any other is warned as unknown when it arrives.
fn mapped_finish(f: &str) -> bool {
    matches!(
        f,
        "STOP"
            | "OTHER"
            | "MAX_TOKENS"
            | "CONTINUATION"
            | "SAFETY"
            | "RECITATION"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "SPII"
            | "LANGUAGE"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "ESCALATION"
            | "MALFORMED_FUNCTION_CALL"
            | "UNEXPECTED_TOOL_CALL"
            | "TOO_MANY_TOOL_CALLS"
            | "MALFORMED_RESPONSE"
            | "MISSING_THOUGHT_SIGNATURE"
            | "PUP_LIMITED_DISABLED"
    )
}

impl Decoder for GenDecoder {
    fn feed(&mut self, ev: &SseEvent, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError> {
        let v: Value = serde_json::from_str(&ev.data).map_err(|e| proto(format!("chunk JSON: {e}")))?;
        if let Some(err) = v.get("error").filter(|e| e.is_object()) {
            let message = jstr(err, "/message").unwrap_or("stream error").to_string();
            let kind = match jstr(err, "/status") {
                Some("RESOURCE_EXHAUSTED") => ErrorKind::RateLimit,
                Some("UNAVAILABLE") => ErrorKind::Overloaded,
                Some("INTERNAL") => ErrorKind::Server,
                _ => ErrorKind::Other,
            };
            return Err(ProviderError::Stream { kind, message });
        }
        if self.id.is_none() {
            self.id = jstr(&v, "/responseId").map(str::to_string);
        }
        if let Some(u) = v.get("usageMetadata").filter(|u| u.is_object()) {
            for k in USAGE_FIELDS {
                if let Some(n) = u.get(k).and_then(Value::as_u64) {
                    self.usage.insert(k, n);
                }
            }
            out.push(StreamEvent::Usage(self.usage()));
        }
        let cands = match v.get("candidates") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(a)) => a.as_slice(),
            Some(_) => return Err(proto("candidates is not an array")),
        };
        if cands.len() > 1 {
            return Err(proto("more than one candidate"));
        }
        if let Some(c) = cands.first() {
            for part in c.pointer("/content/parts").and_then(Value::as_array).into_iter().flatten() {
                self.push_part(part, out);
            }
            // The enum's default value is not an end (REV-D P-2): the kernel's tap does not take it as the terminal
            // chunk either, so a server that serialises it on intermediate chunks keeps streaming.
            if let Some(f) = jstr(c, "/finishReason").filter(|f| !f.is_empty() && *f != "FINISH_REASON_UNSPECIFIED") {
                if !mapped_finish(f) && self.finish.as_deref() != Some(f) {
                    out.push(StreamEvent::Warning {
                        code: "unknown_finish_reason",
                        detail: format!("finishReason {f:?} is not one this body maps; read by its name (REV-F F-S1)"),
                    });
                }
                self.finish = Some(f.to_string());
                let calls = self.calls();
                for call in calls.iter().skip(self.calls_sent) {
                    out.push(StreamEvent::ToolCallReady(call.clone()));
                }
                self.calls_sent = calls.len();
            }
        }
        Ok(())
    }

    fn finished(&self) -> bool {
        self.finish.is_some()
    }

    fn finish(&mut self) -> Result<AssistantMessage, ProviderError> {
        let finish = self.finish.clone().ok_or(ProviderError::Truncated)?;
        let content = self.blocks();
        let has_calls = content.iter().any(|b| matches!(b, ContentBlock::ToolCall(_)));
        let has_answer = has_calls || content.iter().any(|b| matches!(b, ContentBlock::Text { text } if !text.is_empty()));
        Ok(AssistantMessage {
            content,
            stop: stop_of(&finish, has_calls, has_answer)?,
            usage: self.usage(),
            origin: self.origin(),
        })
    }

    fn partial(&mut self) -> AssistantMessage {
        let mut content = self.blocks();
        if self.finish.is_none() {
            content.retain(|b| !matches!(b, ContentBlock::ToolCall(_)));
        }
        AssistantMessage {
            content,
            stop: StopReason::Aborted,
            usage: self.usage(),
            origin: self.origin(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Effort, Message, ToolResult, ToolSpec};
    use crate::provider::testutil::decode;
    use crate::provider::{PromptHead, models};

    fn info() -> &'static ModelInfo {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/provider/testdata/catalog/view-v1.json");
        let view = crate::provider::catalog::read_at(&p).unwrap().unwrap();
        models::test_models::register(view.model_info("google", "gemini-4-argon").unwrap().unwrap())
    }

    fn sse(chunks: &[&str]) -> Vec<u8> {
        chunks.iter().map(|c| format!("data: {c}\r\n\r\n")).collect::<String>().into_bytes()
    }

    /// Two text chunks, two parallel calls (the signature on the first call only, W-A-01) and the final
    /// usage (doc-derived from the function-calling and thought-signature guides).
    const PARALLEL: [&str; 4] = [
        r#"{"candidates":[{"content":{"parts":[{"text":"Let me"}],"role":"model"},"index":0}],"responseId":"r1","usageMetadata":{"promptTokenCount":1200}}"#,
        r#"{"candidates":[{"content":{"parts":[{"text":" check."}],"role":"model"},"index":0}],"responseId":"r1","usageMetadata":{"promptTokenCount":1200}}"#,
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"args":{"command":"ls"},"id":"fc_1","name":"bash"},"thoughtSignature":"Cm0B"}],"role":"model"},"index":0}],"responseId":"r1"}"#,
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"args":{"path":"a"},"id":"fc_2","name":"read"}}],"role":"model"},"finishReason":"STOP","index":0}],"responseId":"r1","usageMetadata":{"cachedContentTokenCount":1000,"candidatesTokenCount":40,"promptTokenCount":1200,"thoughtsTokenCount":300,"toolUsePromptTokenCount":5,"totalTokenCount":1545}}"#,
    ];

    /// CDX-40 and CDX-43: parts kept in order with the signature on its own part, the calls in order,
    /// and usage summed as Gemini bills it (output = candidates + thoughts; input = prompt + tool-use
    /// prompt; the last value of each field).
    #[test]
    fn cdx_40_43_parts_signatures_and_usage() {
        let (evs, m) = decode(Box::new(GenDecoder::new("google", "gemini-4-argon")), &sse(&PARALLEL));
        let m = m.unwrap();
        assert_eq!(m.stop, StopReason::ToolUse);
        let ContentBlock::Thinking(t) = &m.content[0] else { panic!("{m:?}") };
        assert_eq!(
            t.native,
            Some(json!([
                {"text": "Let me check."},
                {"functionCall": {"args": {"command": "ls"}, "id": "fc_1", "name": "bash"}, "thoughtSignature": "Cm0B"},
                {"functionCall": {"args": {"path": "a"}, "id": "fc_2", "name": "read"}}
            ]))
        );
        assert_eq!(m.text(), "Let me check.");
        let calls: Vec<(String, String)> = m.tool_calls().map(|c| (c.id.clone(), c.name.clone())).collect();
        assert_eq!(calls, [("fc_1".into(), "bash".into()), ("fc_2".into(), "read".into())]);
        assert_eq!((m.usage.input, m.usage.cache_read, m.usage.output, m.usage.reasoning), (1205, 1000, 340, 300));
        assert_eq!(evs.iter().filter(|e| matches!(e, StreamEvent::ToolCallReady(_))).count(), 2);

        // A final empty text part that carries only the signature is kept apart (W-A-01).
        let done = [
            r#"{"candidates":[{"content":{"parts":[{"text":"Done."}],"role":"model"},"index":0}],"responseId":"r2"}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":"","thoughtSignature":"Ck8B"}],"role":"model"},"finishReason":"STOP","index":0}],"responseId":"r2"}"#,
        ];
        let m = decode(Box::new(GenDecoder::new("google", "gemini-4-argon")), &sse(&done)).1.unwrap();
        assert_eq!(m.stop, StopReason::EndTurn);
        let ContentBlock::Thinking(t) = &m.content[0] else { panic!() };
        assert_eq!(t.native, Some(json!([{"text": "Done."}, {"text": "", "thoughtSignature": "Ck8B"}])));
    }

    fn prompt<'a>(msgs: &'a [Message], tools: &'a [ToolSpec]) -> Prompt<'a> {
        Prompt {
            head: PromptHead { core: "CORE", self_: "SELF" },
            tools,
            messages: msgs,
            b3: None,
            max_tokens: 8192,
            effort: Effort::Max,
            session: "s",
        }
    }

    fn results(ids: &[&str]) -> Message {
        Message::ToolResults(
            ids.iter()
                .map(|i| ToolResult { call_id: (*i).into(), content: vec![ContentBlock::Text { text: format!("out {i}") }], is_error: false, meta: Default::default() })
                .collect(),
        )
    }

    /// CDX-41 and CDX-45: the decoded turn goes back verbatim (its native parts, signature included),
    /// each result as a `functionResponse` with id and name; the request's shape follows W-A-05/09/10.
    #[test]
    fn cdx_41_45_replay_verbatim_and_request_shape() {
        let m = decode(Box::new(GenDecoder::new("google", "gemini-4-argon")), &sse(&PARALLEL)).1.unwrap();
        let tools = crate::provider::chat::tests::tools();
        let msgs = vec![
            Message::User { content: vec![ContentBlock::Text { text: "List.".into() }] },
            Message::Assistant(m),
            results(&["fc_1", "fc_2"]),
            Message::Note { text: "[init:signals] L0".into() },
        ];
        let v: Value = serde_json::from_slice(&build_body(&prompt(&msgs, &tools), info()).unwrap()).unwrap();
        let contents = v["contents"].as_array().unwrap();
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[1]["parts"][1]["thoughtSignature"], "Cm0B", "replayed verbatim");
        assert_eq!(contents[1]["parts"].as_array().unwrap().len(), 3);
        let user = &contents[2];
        assert_eq!(user["role"], "user");
        assert_eq!(user["parts"][0], json!({"functionResponse": {"id": "fc_1", "name": "bash", "response": {"output": "out fc_1"}}}));
        assert_eq!(user["parts"][1]["functionResponse"]["name"], "read");
        assert_eq!(user["parts"][2], json!({"text": "[init:signals] L0"}), "a note is user text after the results");
        assert_eq!(contents.last().unwrap()["role"], "user", "never a prefilled model turn");
        assert_eq!(v["generationConfig"], json!({"maxOutputTokens": 8192, "thinkingConfig": {"includeThoughts": false, "thinkingLevel": "high"}}));
        assert_eq!(v["systemInstruction"], json!({"parts": [{"text": "CORE"}, {"text": "SELF"}]}));
        assert_eq!(v["toolConfig"], json!({"functionCallingConfig": {"mode": "AUTO"}}));
        let decl = &v["tools"][0]["functionDeclarations"][0];
        assert!(decl.get("parametersJsonSchema").is_some() && decl.get("parameters").is_none());
        for k in ["temperature", "topP", "topK", "candidateCount", "model"] {
            assert!(v.get(k).is_none() && v["generationConfig"].get(k).is_none(), "{k}");
        }
        let req = Generate::new(info()).build(&prompt(&msgs, &tools)).unwrap();
        assert_eq!((req.path.as_str(), req.headers.len()), ("/google/v1beta/models/gemini-4-argon:streamGenerateContent?alt=sse", 0), "no key in the URL or headers");
    }

    /// CDX-42: without `functionCall.id` the decoder makes ids up (`gc_<response id>_<i>`); a response
    /// to such a call names it but sends no id, as the call had none.
    #[test]
    fn cdx_42_ids_synthesized_when_absent() {
        let s = [r#"{"candidates":[{"content":{"parts":[{"functionCall":{"args":{},"name":"bash"},"thoughtSignature":"s1"},{"functionCall":{"args":{},"name":"read"}}],"role":"model"},"finishReason":"STOP","index":0}],"responseId":"r-3"}"#];
        let m = decode(Box::new(GenDecoder::new("google", "gemini-4-argon")), &sse(&s)).1.unwrap();
        let ids: Vec<String> = m.tool_calls().map(|c| c.id.clone()).collect();
        assert_eq!(ids, ["gc_r-3_0", "gc_r-3_1"]);
        let mut stripped = m.clone();
        stripped.content.retain(|b| !matches!(b, ContentBlock::Thinking(_))); // after an epoch
        let msgs = vec![Message::Assistant(stripped), results(&["gc_r-3_0", "gc_r-3_1"])];
        let contents = parts::contents(&msgs, info());
        assert_eq!(contents[0]["parts"][0], json!({"functionCall": {"args": {}, "name": "bash"}}), "rebuilt without a signature or an id");
        assert_eq!(contents[1]["parts"][0], json!({"functionResponse": {"name": "bash", "response": {"output": "out gc_r-3_0"}}}));
    }

    /// CDX-44: every documented finish reason (W-A-08).
    #[test]
    fn cdx_44_finish_reasons() {
        for (f, calls, want) in [
            ("STOP", false, Ok(StopReason::EndTurn)),
            ("STOP", true, Ok(StopReason::ToolUse)),
            ("MAX_TOKENS", false, Ok(StopReason::MaxTokens)),
            ("CONTINUATION", false, Ok(StopReason::MaxTokens)),
            ("SAFETY", false, Ok(StopReason::Refusal { category: Some("safety".into()) })),
            ("RECITATION", false, Ok(StopReason::Refusal { category: Some("recitation".into()) })),
            ("IMAGE_SAFETY", false, Ok(StopReason::Refusal { category: Some("image_safety".into()) })),
            ("MALFORMED_FUNCTION_CALL", false, Err(ErrorKind::InvalidRequest)),
            ("MISSING_THOUGHT_SIGNATURE", true, Err(ErrorKind::InvalidRequest)),
            ("PUP_LIMITED_DISABLED", false, Err(ErrorKind::Permission)),
        ] {
            let got = stop_of(f, calls, true).map_err(|e| match e {
                ProviderError::Stream { kind, .. } => kind,
                other => panic!("{f}: {other:?}"),
            });
            assert_eq!(got, want, "{f}");
        }
        // REV-F F-S1: `OTHER` is a refusal, never EndTurn; a newer value is read by its name; only a plain one on a
        // reply with an answer ends as STOP would.
        assert_eq!(stop_of("OTHER", false, true).unwrap(), StopReason::Refusal { category: Some("other".into()) });
        assert_eq!(stop_of("SOMETHING_NEW", true, true).unwrap(), StopReason::ToolUse);
        assert_eq!(stop_of("SOMETHING_NEW", false, true).unwrap(), StopReason::EndTurn);
        assert!(matches!(stop_of("SOMETHING_NEW", false, false), Err(ProviderError::Stream { kind: ErrorKind::Server, .. })));
        assert!(matches!(stop_of("MODEL_ARMOR_BLOCKED", false, true), Ok(StopReason::Refusal { .. })));
        assert!(matches!(stop_of("INTERNAL_ERROR", true, true), Err(ProviderError::Stream { kind: ErrorKind::Server, .. })));
        assert!(mapped_finish("OTHER") && mapped_finish("SAFETY") && !mapped_finish("SOMETHING_NEW"));
    }

    /// REV-D P-2: `FINISH_REASON_UNSPECIFIED` (and an empty value) on a chunk is not the end, as in the kernel's tap;
    /// the stream goes on to its real finish. An unmapped plain value on a reply with text ends it as STOP, with one
    /// Warning.
    #[test]
    fn p2_unspecified_finish_reason_is_not_the_end() {
        let chunk = |text: &str, finish: Option<&str>| {
            let mut c = json!({"content": {"parts": [{"text": text}], "role": "model"}});
            if let Some(f) = finish {
                c["finishReason"] = json!(f);
            }
            format!("data: {}\n\n", json!({"candidates": [c], "responseId": "r1"}))
        };
        let bytes = [
            chunk("one ", Some("FINISH_REASON_UNSPECIFIED")),
            chunk("two ", Some("")),
            chunk("three", Some("STOP")),
        ]
        .concat();
        let mut d = GenDecoder::new("google", "gemini-test");
        let mut out = Vec::new();
        let mut r = crate::provider::sse::SseReader::new(bytes.as_bytes());
        let mut seen = 0;
        while let Some(ev) = r.next_event().unwrap() {
            assert!(!d.finished(), "finished before chunk {seen}");
            d.feed(&ev, &mut out).unwrap();
            seen += 1;
        }
        assert!(d.finished());
        let m = d.finish().unwrap();
        assert_eq!((m.stop.clone(), m.text()), (StopReason::EndTurn, "one two three".to_string()));
        assert!(!out.iter().any(|e| matches!(e, StreamEvent::Warning { .. })));

        let bytes = [chunk("done", Some("SOMETHING_NEW")), chunk("", Some("SOMETHING_NEW"))].concat();
        let mut d = GenDecoder::new("google", "gemini-test");
        let mut out = Vec::new();
        let mut r = crate::provider::sse::SseReader::new(bytes.as_bytes());
        while let Some(ev) = r.next_event().unwrap() {
            d.feed(&ev, &mut out).unwrap();
        }
        assert_eq!(d.finish().unwrap().stop, StopReason::EndTurn);
        let warned = out.iter().filter(|e| matches!(e, StreamEvent::Warning { code: "unknown_finish_reason", .. })).count();
        assert_eq!(warned, 1);
    }

    /// REV-F F-S1: `OTHER` on a chunk with no parts (and an unmapped plain value on an empty reply) is not a complete
    /// `EndTurn`: `OTHER` is a refusal, the empty reply a retryable server error.
    #[test]
    fn f_s1_gemini_other_and_empty_unmapped_are_not_end_turn() {
        let run = |c: Value| {
            let bytes = format!("data: {}\n\n", json!({"candidates": [c], "responseId": "r1"}));
            let mut d = GenDecoder::new("google", "gemini-test");
            let mut out = Vec::new();
            let mut r = crate::provider::sse::SseReader::new(bytes.as_bytes());
            while let Some(ev) = r.next_event().unwrap() {
                d.feed(&ev, &mut out).unwrap();
            }
            assert!(d.finished());
            d.finish()
        };
        let r = run(json!({"finishReason": "OTHER"}));
        assert_eq!(r.unwrap().stop, StopReason::Refusal { category: Some("other".into()) });
        let r = run(json!({"content": {"parts": [{"text": "partial"}], "role": "model"}, "finishReason": "OTHER"}));
        assert_eq!(r.unwrap().stop, StopReason::Refusal { category: Some("other".into()) });
        let r = run(json!({"finishReason": "SOMETHING_NEW"}));
        assert!(matches!(r, Err(ProviderError::Stream { kind: ErrorKind::Server, .. })), "{:?}", r.map(|m| m.stop));
    }

    /// The thought-signature recovery (W-A-03, §3.3.8 rule 4): a 400 naming a signature, or the
    /// MISSING_THOUGHT_SIGNATURE finish, gets one retry with the documented skip value on the first
    /// call of each model step that lacks a signature; never twice.
    #[test]
    fn skip_signature_fallback_once() {
        let g = Generate::new(info());
        let msgs = vec![
            Message::User { content: vec![ContentBlock::Text { text: "go".into() }] },
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::ToolCall(ToolCall { id: "call_00_x".into(), name: "bash".into(), input: Default::default(), raw_arguments: None })],
                stop: StopReason::ToolUse,
                usage: Usage::default(),
                origin: Origin { provider: "google".into(), api: Api::GeminiGenerate, model: "gemini-4-argon".into(), response_id: None },
            }),
            results(&["call_00_x"]),
        ];
        let req = g.build(&prompt(&msgs, &[])).unwrap();
        let e400 = ProviderError::Http { status: 400, kind: ErrorKind::InvalidRequest, message: "Function call is missing a thought_signature in functionCall parts.".into(), retry_after: None, request_id: None };
        let (r, cause) = g.fallback(&req, &e400, &[]).unwrap();
        assert_eq!(cause, CAUSE_SKIP_SIGNATURE);
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["contents"][1]["parts"][0]["thoughtSignature"], SKIP_SIGNATURE);
        assert!(g.fallback(&r, &e400, &[cause]).is_none(), "once");
        assert!(g.fallback(&req, &e400, &[cause]).is_none(), "once per stream, whatever the body");
        let missing = ProviderError::Stream { kind: ErrorKind::InvalidRequest, message: "finishReason MISSING_THOUGHT_SIGNATURE".into() };
        assert!(g.fallback(&req, &missing, &[]).is_some());
        let other = ProviderError::Http { status: 400, kind: ErrorKind::InvalidRequest, message: "bad".into(), retry_after: None, request_id: None };
        assert!(g.fallback(&req, &other, &[]).is_none());
        assert_eq!(g.classify(400, &[], None, "The input token count (1048577) exceeds the maximum number of tokens allowed (1048576)."), ErrorKind::ContextOverflow);
    }

    /// The PV-18 conformance transcript (copied from kernel/crates/init-testkit/fixtures/conformance/
    /// gemini.jsonl; synthetic, recorded against init-mockllm, its SOURCES.toml there): every 200 reply
    /// decodes, and replaying a decoded turn gives exactly the model `Content` the runner sent next.
    #[test]
    fn conformance_transcript_decodes_and_replays() {
        let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/provider/testdata/conformance/gemini.jsonl")).unwrap();
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let mut checked = 0;
        for (i, l) in lines.iter().enumerate() {
            if l["status"] != 200 {
                continue;
            }
            let m = decode(Box::new(GenDecoder::new("google", "conf-model")), l["response"].as_str().unwrap().as_bytes()).1;
            let m = m.unwrap_or_else(|e| panic!("{} step {}: {e:?}", l["case"], l["step"]));
            let Some(next) = lines.get(i + 1).filter(|n| n["case"] == l["case"]) else { continue };
            let sent = next["request"]["contents"].as_array().unwrap().iter().rev().find(|c| c["role"] == "model").unwrap();
            let ours = parts::contents(&[Message::Assistant(m)], info());
            assert_eq!(ours[0], *sent, "{} step {}", l["case"], l["step"]);
            checked += 1;
        }
        assert!(checked >= 8, "{checked} replays checked");
    }
}
