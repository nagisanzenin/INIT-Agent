//! Request layout per provider (log-context.md §3.10; body/provider.md §3.8 field rules), for every
//! api: Chat Completions here, adjusted by the target's dialect (providers-v2 §3.3.6; DeepSeek and
//! `mock` first); Messages and Responses through their adapters' own per-message renderers, so both
//! paths send the same bytes. Bytes are ICJ; each wire message's bytes are cached per epoch, and a
//! request is the concatenation of cached bytes plus new ones (§6 rank 7, T-CTX-4).

use std::path::Path;

use serde_json::{Map, Value, json};

use super::head::Head;
use super::model::{Api, Target};
use super::project::Msg;
use crate::log::event::Block;
use crate::log::icj::{self, IcjError};

/// `messages[0]` content: `core + "\n" + self_`.
pub fn system_text(head: &Head) -> String {
    format!("{}\n{}", head.core, head.self_)
}

/// A registry `ToolSpec` → Chat Completions tool object.
pub fn chat_tool(spec: &Value) -> Value {
    json!({"function": {"description": spec["description"], "name": spec["name"], "parameters": spec["input_schema"]},
           "type": "function"})
}

/// Everything except `max_tokens` and `messages`: the head params, model, stream flag and tools.
pub fn head_fields(head: &Head, t: &Target) -> Result<Map<String, Value>, IcjError> {
    match t.dialect.chat() {
        Some(d) => {
            // The same dialect fields as the adapter's own request (`chat::params`).
            let mut m = crate::provider::chat::params(
                d,
                t.effort.as_deref(),
                crate::provider::models::chat_stream_usage(&t.provider, &t.model),
                &t.extra,
            );
            m.insert("model".into(), t.model.clone().into());
            m.insert("stream".into(), true.into());
            m.insert(
                "tools".into(),
                Value::Array(head.tools.iter().map(chat_tool).collect()),
            );
            Ok(m)
        }
        None => Err(IcjError::Serialize(format!(
            "render: {} requests are rendered by `native_request`",
            t.api.as_str()
        ))),
    }
}

/// A whole Messages or Responses request through the adapter's own `build` (no byte cache). The
/// running body renders through `Layout` and `Renderer::piece` instead; this is their reference
/// (`layout` takes its fixed fields from it) and the tests' cross-check. The adapter's `wire` step
/// still runs in `Client`, so all I/O and auth stay on the Root-owned proxy route.
pub fn native_request(
    head: &Head,
    target: &Target,
    home: &Path,
    session: &str,
    messages: &[Msg],
    max_tokens: u32,
) -> Result<Vec<u8>, IcjError> {
    use crate::model::{Origin, ToolSpec};
    use crate::provider::{self, Prompt, PromptHead, handoff, models};
    let error = |s: String| IcjError::Serialize(s);
    let info = models::lookup(&target.provider, &target.model)
        .filter(|info| info.api == target.api)
        .ok_or_else(|| error(format!("no matching adapter model for {}/{}", target.provider, target.model)))?;
    let effort = info
        .effort
        .level_of(target.effort.as_deref())
        .ok_or_else(|| error(format!("effort {:?} is not in the model's map", target.effort)))?;
    let tools = head.tools.iter().map(|t| {
        Ok(ToolSpec {
            name: t["name"].as_str().ok_or_else(|| error("tool name is missing".into()))?.into(),
            description: t["description"].as_str().ok_or_else(|| error("tool description is missing".into()))?.into(),
            input_schema: t["input_schema"].clone(),
        })
    }).collect::<Result<Vec<_>, IcjError>>()?;
    let origin = Origin {
        provider: target.provider.clone(), api: target.api,
        model: target.model.clone(), response_id: None,
    };
    let messages = handoff::from_msgs(messages, Some(home), &origin);
    let prompt = Prompt {
        head: PromptHead { core: &head.core, self_: &head.self_ },
        tools: &tools, messages: &messages, b3: None,
        max_tokens, effort, session,
    };
    provider::for_model(info).build(&prompt).map(|r| r.body).map_err(|e| error(e.to_string()))
}

/// What stays fixed in a request for one target and head (log-context §3.10): every field but the
/// message list and the output limit, those two keys' names, and the list's leading element (Chat:
/// the system message; Responses: the developer message with the head; Messages: none, the head is
/// the `system` field).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub fields: Map<String, Value>,
    pub list_key: &'static str,
    /// None: the dialect sends no output limit (the ChatGPT plan, W-D-06).
    pub max_key: Option<MaxKey>,
    pub lead: Vec<u8>,
}

/// Where a request carries its output limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaxKey {
    /// A top-level field (`max_tokens`, `max_output_tokens`).
    Top(&'static str),
    /// A field of a top-level object (Gemini's `generationConfig.maxOutputTokens`).
    In(&'static str, &'static str),
}

impl Layout {
    /// A request from the pieces of `Renderer::piece` (the lead first).
    pub fn request(&self, max_tokens: u32, pieces: &[&[u8]]) -> Result<Vec<u8>, IcjError> {
        assemble_as(&self.fields, self.max_key, max_tokens, self.list_key, pieces)
    }
}

/// The `Layout` of `t`. Messages and Responses take their fields from the adapter's request with no
/// messages, so the cached render and the adapter's `build` cannot drift.
pub fn layout(head: &Head, t: &Target, home: &Path, session: &str) -> Result<Layout, IcjError> {
    if let Some(d) = t.dialect.chat() {
        return Ok(Layout {
            fields: head_fields(head, t)?,
            list_key: "messages",
            max_key: Some(MaxKey::Top(d.max_tokens_field)),
            lead: icj::to_vec(&system_message(head))?,
        });
    }
    let (list_key, max_key) = match t.api {
        Api::Messages => ("messages", MaxKey::Top("max_tokens")),
        Api::GeminiGenerate => ("contents", MaxKey::In("generationConfig", "maxOutputTokens")),
        _ => ("input", MaxKey::Top("max_output_tokens")),
    };
    let body = native_request(head, t, home, session, &[], t.max_tokens)?;
    let mut fields = match serde_json::from_slice(&body) {
        Ok(Value::Object(m)) => m,
        _ => return Err(IcjError::Serialize("render: the adapter's request is not an object".into())),
    };
    let removed = match max_key {
        MaxKey::Top(k) => fields.remove(k),
        MaxKey::In(o, k) => fields.get_mut(o).and_then(Value::as_object_mut).and_then(|m| m.remove(k)),
    };
    let max_key = removed.map(|_| max_key);
    let lead = match fields.remove(list_key) {
        Some(Value::Array(items)) => match items.first() {
            Some(first) => icj::to_vec(first)?,
            None => Vec::new(),
        },
        _ => return Err(IcjError::Serialize(format!("render: the adapter's request has no {list_key}"))),
    };
    Ok(Layout {
        fields,
        list_key,
        max_key,
        lead,
    })
}

/// The system message, as its own wire message.
pub fn system_message(head: &Head) -> Value {
    json!({"content": system_text(head), "role": "system"})
}

fn media_ext(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    }
}

/// Standard base64 with padding (RFC 4648), std only.
pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(A[(n >> 18) as usize & 63] as char);
        s.push(A[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            A[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            A[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

/// Renders messages for one target. `home` resolves image blobs (`state/blobs/<hex>.<ext>`).
pub struct Renderer<'a> {
    pub target: &'a Target,
    pub home: &'a Path,
}

impl Renderer<'_> {
    fn image_part(&self, media_type: &str, blob: &str) -> Value {
        if !self.target.images {
            return json!({"text": format!("[image omitted: {} has no image input]", self.target.model), "type": "text"});
        }
        let hex = blob.strip_prefix("sha256:").unwrap_or(blob);
        let p = self
            .home
            .join("state")
            .join("blobs")
            .join(format!("{hex}.{}", media_ext(media_type)));
        match std::fs::read(&p) {
            Ok(bytes) => {
                json!({"image_url": {"url": format!("data:{media_type};base64,{}", base64(&bytes))}, "type": "image_url"})
            }
            Err(_) => {
                json!({"text": format!("[image unavailable: blob {blob} is missing]"), "type": "text"})
            }
        }
    }

    /// `content`: a string when only text (joined with `sep`), else a content-part array.
    fn content(&self, blocks: &[Block], sep: &str) -> Value {
        let has_image = blocks.iter().any(|b| matches!(b, Block::Image { .. }));
        if !has_image || !self.target.images {
            let parts: Vec<String> = blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text { text } => Some(text.clone()),
                    Block::Image { .. } => Some(format!(
                        "[image omitted: {} has no image input]",
                        self.target.model
                    )),
                    _ => None,
                })
                .collect();
            return Value::String(parts.join(sep));
        }
        Value::Array(
            blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text { text } => Some(json!({"text": text, "type": "text"})),
                    Block::Image {
                        media_type, blob, ..
                    } => Some(self.image_part(media_type, blob)),
                    _ => None,
                })
                .collect(),
        )
    }

    /// One `Msg` → its Chat Completions wire messages.
    pub fn chat_messages(&self, m: &Msg) -> Vec<Value> {
        self.chat_messages_with(m, true)
    }

    /// One `Msg` → its Chat Completions wire messages; `keep_reasoning: false` sends this model's
    /// reasoning as if it had none (gpt-oss `drop_after_final`: a turn up to the last final answer).
    pub fn chat_messages_with(&self, m: &Msg, keep_reasoning: bool) -> Vec<Value> {
        use crate::provider::chat::{OwnReasoning, assistant_message, tool_call, tool_message};
        let t = self.target;
        let d = t.dialect.chat().unwrap_or(&crate::provider::dialect::GENERIC);
        match m {
            Msg::User { blocks, .. } => vec![json!({"content": self.content(blocks, "\n\n"), "role": "user"})],
            Msg::Note { text, .. } => vec![json!({"content": text, "role": "user"})],
            Msg::Assistant { blocks, .. } => {
                let mut text = String::new();
                let mut own = OwnReasoning::default();
                let mut calls = Vec::new();
                for b in blocks {
                    match b {
                        Block::Text { text: x } => text.push_str(x),
                        Block::Thinking { provider, model, text: r, native }
                            if keep_reasoning && *provider == t.provider && *model == t.model =>
                        {
                            own.add(r, native.as_ref());
                        }
                        Block::ToolUse { call_id, name, input, raw_arguments } => {
                            let args = match (raw_arguments, t.profile.replay_raw_arguments) {
                                (Some(r), true) => r.clone(),
                                _ => icj::to_string(&Value::Object(input.clone())).unwrap_or_default(),
                            };
                            calls.push(tool_call(d, call_id, name, args));
                        }
                        _ => {} // thinking of another model, opaque blocks of another api: dropped
                    }
                }
                // The dialect decides where the reasoning goes (`chat::assistant_message`; DeepSeek:
                // `reasoning_content`, "" on a message with none of this model's thinking, live V-DS-3).
                vec![assistant_message(d, text, own, calls)]
            }
            Msg::ToolResults(rs) => rs
                .iter()
                .map(|r| tool_message(d, &r.call_id, self.content(&r.content, "\n")))
                .collect(),
        }
    }

    /// ICJ bytes of one `Msg`'s wire messages, comma-joined (no surrounding brackets).
    pub fn msg_bytes(&self, m: &Msg) -> Result<Vec<u8>, IcjError> {
        self.msg_bytes_with(m, true)
    }

    /// `msg_bytes` with the reasoning kept or dropped (`chat_messages_with`).
    pub fn msg_bytes_with(&self, m: &Msg, keep_reasoning: bool) -> Result<Vec<u8>, IcjError> {
        join(&self.chat_messages_with(m, keep_reasoning))
    }

    /// The bytes `msgs[i]` adds to the request's message list, for any api. Messages and Responses
    /// render each run of user-side messages between two assistant messages as one piece, on its
    /// first message (the others are empty): Messages merges what follows tool results into the
    /// results' wire message (a steer after results). A run never crosses an assistant message, so
    /// a closed message's piece can be cached for the epoch. `keep_reasoning` is the Chat dialects'
    /// `drop_after_final` (`msg_bytes_with`); the other apis' adapters decide their own replay.
    pub fn piece(&self, msgs: &[Msg], i: usize, keep_reasoning: bool) -> Result<Vec<u8>, IcjError> {
        use crate::provider::{anthropic, gemini, handoff, openai};
        let t = self.target;
        if t.dialect.chat().is_some() {
            return self.msg_bytes_with(&msgs[i], keep_reasoning);
        }
        let end = if msgs[i].is_assistant() {
            i + 1
        } else if i > 0 && !msgs[i - 1].is_assistant() {
            return Ok(Vec::new()); // in the run's first piece
        } else {
            msgs[i..].iter().position(Msg::is_assistant).map_or(msgs.len(), |n| i + n)
        };
        let error = |s: String| IcjError::Serialize(s);
        let info = crate::provider::models::lookup(&t.provider, &t.model)
            .filter(|info| info.api == t.api)
            .ok_or_else(|| error(format!("no matching adapter model for {}/{}", t.provider, t.model)))?;
        let origin = crate::model::Origin {
            provider: t.provider.clone(),
            api: t.api,
            model: t.model.clone(),
            response_id: None,
        };
        let conv = handoff::filter(&handoff::from_msgs(&msgs[i..end], Some(self.home), &origin), info);
        let wire: Vec<Value> = match t.api {
            Api::Messages => anthropic::wire_messages(&conv, None, anthropic::messages_dialect(info)),
            // A function response names its call: the run's piece is rendered after its assistant
            // message, which is then dropped (it is the previous piece).
            Api::GeminiGenerate if i > 0 && msgs[i - 1].is_assistant() && !msgs[i].is_assistant() => {
                let with = handoff::filter(&handoff::from_msgs(&msgs[i - 1..end], Some(self.home), &origin), info);
                gemini::parts::contents(&with, info).into_iter().skip(1).collect()
            }
            Api::GeminiGenerate => gemini::parts::contents(&conv, info),
            _ => conv.iter().flat_map(|m| openai::input_items(m, info)).collect(),
        };
        join(&wire)
    }
}

fn join(items: &[Value]) -> Result<Vec<u8>, IcjError> {
    let mut out = Vec::new();
    for (i, v) in items.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(&icj::to_vec(v)?);
    }
    Ok(out)
}

/// Assembles a Chat Completions request body from the head fields, `max_tokens` and pre-rendered
/// message pieces (`system` first).
pub fn assemble(
    fields: &Map<String, Value>,
    max_tokens: u32,
    pieces: &[&[u8]],
) -> Result<Vec<u8>, IcjError> {
    assemble_as(fields, Some(MaxKey::Top("max_tokens")), max_tokens, "messages", pieces)
}

/// Assembles a request body from the fixed fields, the output limit under `max_key` (if any) and the
/// pre-rendered pieces of the list under `list_key`. Keys stay sorted: the list is spliced in
/// byte-wise order, so the bytes equal the whole body's ICJ.
pub fn assemble_as(
    fields: &Map<String, Value>,
    max_key: Option<MaxKey>,
    max_tokens: u32,
    list_key: &str,
    pieces: &[&[u8]],
) -> Result<Vec<u8>, IcjError> {
    let mut all = fields.clone();
    match max_key {
        Some(MaxKey::Top(k)) => {
            all.insert(k.into(), max_tokens.into());
        }
        Some(MaxKey::In(o, k)) => {
            if let Some(m) = all.get_mut(o).and_then(Value::as_object_mut) {
                m.insert(k.into(), max_tokens.into());
            }
        }
        None => {}
    }
    let mut out = Vec::with_capacity(pieces.iter().map(|p| p.len() + 1).sum::<usize>() + 4096);
    out.push(b'{');
    let mut first = true;
    let mut messages_done = false;
    let put_messages = |out: &mut Vec<u8>, first: &mut bool| -> Result<(), IcjError> {
        if !*first {
            out.push(b',');
        }
        *first = false;
        out.extend_from_slice(&icj::to_vec(&Value::String(list_key.into()))?);
        out.extend_from_slice(b":[");
        let mut f = true;
        for p in pieces {
            if p.is_empty() {
                continue;
            }
            if !f {
                out.push(b',');
            }
            f = false;
            out.extend_from_slice(p);
        }
        out.push(b']');
        Ok(())
    };
    for (k, v) in &all {
        if !messages_done && k.as_bytes() > list_key.as_bytes() {
            put_messages(&mut out, &mut first)?;
            messages_done = true;
        }
        if !first {
            out.push(b',');
        }
        first = false;
        out.extend_from_slice(&icj::to_vec(&Value::String(k.clone()))?);
        out.push(b':');
        out.extend_from_slice(&icj::to_vec(v)?);
    }
    if !messages_done {
        put_messages(&mut out, &mut first)?;
    }
    out.push(b'}');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        // RFC 4648 §10.
        for (i, o) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn assemble_equals_full_serialization() {
        let mut f = Map::new();
        f.insert("model".into(), "m".into());
        f.insert("stream".into(), true.into());
        f.insert("tools".into(), json!([]));
        let a = icj::to_vec(&json!({"content":"s","role":"system"})).unwrap();
        let b = icj::to_vec(&json!({"content":"u","role":"user"})).unwrap();
        let got = assemble(&f, 7, &[&a, &b]).unwrap();
        let full = json!({"max_tokens":7,"messages":[{"content":"s","role":"system"},{"content":"u","role":"user"}],"model":"m","stream":true,"tools":[]});
        assert_eq!(got, icj::to_vec(&full).unwrap());
    }
}
