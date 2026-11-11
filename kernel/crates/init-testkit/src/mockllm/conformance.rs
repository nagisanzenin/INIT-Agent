//! The conformance request set of docs/providers-v2.md §3.3.6 (PV-18; docs/testing.md §3.4.10): parallel
//! calls, a nested-JSON argument, four chained calls, reasoning interleaved with tools, a max-tokens stop,
//! a 400 shape and a context overflow.
//!
//! Three parts:
//! - **the request set**: each case is a user message starting `[init:conformance <case>]` plus an
//!   instruction a real model can follow, sent with the tools `bash`, `read` and `write_json`;
//! - **the responder** (`--conformance-responder`, on by default with `--server`): the mock answers each case
//!   deterministically, by the number of assistant turns since the case's message, in whatever family and
//!   dialect the request uses;
//! - **the runner** ([`run`]): drives the set against a target (the in-process mock, a running mock, or the
//!   owner's own local server at $0), replays each turn the way the dialect requires, checks the answers
//!   structurally (so a real server can pass), and records every exchange. Its records of the mock, per api
//!   and dialect, are the fixture corpus `fixtures/conformance/<target>.jsonl`.

use super::assemble::{self, Assembled};
use super::client::HttpResponse;
use super::dialect::{self, Dialect, ReasoningOut};
use super::script::{Call, Reply, Stop, UsageSpec};
use super::sse::parse_all;
use super::wire::{Family, Kind, NMsg, Role};
use super::{MockRequest, canon};
use serde_json::{Value, json};
use std::io;

/// The case marker at the start of a conformance user message.
pub const MARKER: &str = "[init:conformance ";

/// One conformance case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// Two calls in one response.
    Parallel,
    /// One call whose argument is a nested JSON object (arrays, nulls, escapes, non-ASCII).
    NestedJson,
    /// Four chained calls, each answered, reasoning replayed every time, then a final answer.
    Chain4,
    /// Reasoning, text and a call; reasoning and a call; reasoning and the answer.
    Interleaved,
    /// The output limit stops the answer (`max_tokens` 16).
    MaxTokens,
    /// An invalid request (no messages): the provider's 400 body.
    Error400,
    /// A context overflow: the provider's overflow 400 (the mock's marker only; a live target skips it).
    Overflow,
}

impl Case {
    pub const ALL: [Case; 7] = [
        Case::Parallel,
        Case::NestedJson,
        Case::Chain4,
        Case::Interleaved,
        Case::MaxTokens,
        Case::Error400,
        Case::Overflow,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Case::Parallel => "parallel",
            Case::NestedJson => "nested-json",
            Case::Chain4 => "chain-4",
            Case::Interleaved => "interleaved",
            Case::MaxTokens => "max-tokens",
            Case::Error400 => "error-400",
            Case::Overflow => "overflow",
        }
    }

    pub fn parse(s: &str) -> Option<Case> {
        Case::ALL.into_iter().find(|c| c.name() == s)
    }

    /// The instruction after the marker (for a real model).
    pub fn instruction(self) -> &'static str {
        match self {
            Case::Parallel => {
                "In one response, call bash with command `ls` and read with path `README.md` in parallel. \
                 After the results, answer `parallel done`."
            }
            Case::NestedJson => {
                "Call write_json once with path `x.json` and exactly the data object given in the tool's \
                 description. After the result, answer `nested done`."
            }
            Case::Chain4 => {
                "Call bash four times, one call per response, with `echo step 1` … `echo step 4`, waiting for \
                 each result. Then answer `chain done`."
            }
            Case::Interleaved => {
                "Think, say `Looking first.` and call bash with `ls`; after its result think again and call read \
                 with path `a.txt`; after that result answer `interleaved done`."
            }
            Case::MaxTokens => "Write a long essay about the sea.",
            Case::Error400 => "",
            Case::Overflow => "Overflow the context.",
        }
    }

    /// The user message text of the case.
    pub fn prompt(self) -> String {
        format!("{MARKER}{}] {}", self.name(), self.instruction())
    }
}

/// The nested-JSON argument (escapes, non-ASCII, null, nesting three deep).
pub fn nested_data() -> Value {
    json!({"list": [1, 2.5, {"deep": {"q": "a \"quoted\" é ✓ \\ / \n line"}}], "none": null, "t": true})
}

/// The tools the request set declares: (name, description, JSON Schema).
pub fn tools() -> Vec<(&'static str, String, Value)> {
    vec![
        (
            "bash",
            "Run a shell command.".into(),
            json!({"properties": {"command": {"type": "string"}}, "required": ["command"], "type": "object"}),
        ),
        (
            "read",
            "Read a file.".into(),
            json!({"properties": {"path": {"type": "string"}}, "required": ["path"], "type": "object"}),
        ),
        (
            "write_json",
            format!(
                "Write a JSON file. Use data = {}",
                canon::to_string(&nested_data())
            ),
            json!({"properties": {"data": {"type": "object"}, "path": {"type": "string"}}, "required": ["data", "path"],
                   "type": "object"}),
        ),
    ]
}

/// The conformance case of a request: the latest user message carrying the marker, and the number of
/// assistant messages after it.
pub fn detect(msgs: &[NMsg]) -> Option<(Case, usize)> {
    let (i, m) = msgs
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| m.role == Role::User && m.text.contains(MARKER))?;
    let rest = &m.text[m.text.find(MARKER)? + MARKER.len()..];
    let case = Case::parse(rest.split(']').next()?)?;
    let k = msgs[i + 1..]
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .count();
    Some((case, k))
}

fn reply(think: &str, text: &str, calls: Vec<(&str, Value)>, stop: Stop) -> Reply {
    Reply {
        think: Some(think.into()),
        text: text.into(),
        calls: calls
            .into_iter()
            .map(|(n, input)| Call {
                name: n.into(),
                input,
            })
            .collect(),
        stop,
        usage: UsageSpec::default(),
    }
}

/// The responder's reply to step `k` of a streaming case (None for the error cases, which are HTTP errors).
pub fn responder_reply(case: Case, k: usize) -> Option<Reply> {
    let done = |t: &str| reply("The results are in.", t, vec![], Stop::EndTurn);
    Some(match (case, k) {
        (Case::Parallel, 0) => reply(
            "Two independent calls.",
            "",
            vec![
                ("bash", json!({"command": "ls"})),
                ("read", json!({"path": "README.md"})),
            ],
            Stop::ToolUse,
        ),
        (Case::Parallel, _) => done("parallel done"),
        (Case::NestedJson, 0) => reply(
            "Write the nested object.",
            "",
            vec![(
                "write_json",
                json!({"data": nested_data(), "path": "x.json"}),
            )],
            Stop::ToolUse,
        ),
        (Case::NestedJson, _) => done("nested done"),
        (Case::Chain4, k) if k < 4 => {
            let think = format!("Step {} of 4.", k + 1);
            let cmd = format!("echo step {}", k + 1);
            return Some(reply(
                &think,
                "",
                vec![("bash", json!({ "command": cmd }))],
                Stop::ToolUse,
            ));
        }
        (Case::Chain4, _) => done("chain done"),
        (Case::Interleaved, 0) => reply(
            "First look at the tree.",
            "Looking first.",
            vec![("bash", json!({"command": "ls"}))],
            Stop::ToolUse,
        ),
        (Case::Interleaved, 1) => reply(
            "Then read the file.",
            "",
            vec![("read", json!({"path": "a.txt"}))],
            Stop::ToolUse,
        ),
        (Case::Interleaved, _) => done("interleaved done"),
        (Case::MaxTokens, _) => reply(
            "Plan a long essay.",
            "The sea is wide and the essay is cut off by the output lim",
            vec![],
            Stop::MaxTokens,
        ),
        (Case::Error400 | Case::Overflow, _) => return None,
    })
}

/// `--conformance-fail`: the reply with its calls written into the text, as a model without native tool
/// calling answers (providers-v2 §3.3.9 "malformed calls in content").
pub fn as_text_calls(mut r: Reply) -> Reply {
    for c in std::mem::take(&mut r.calls) {
        r.text.push_str(&format!(
            "[TOOL_CALLS]{}{}",
            c.name,
            canon::to_string(&c.input)
        ));
    }
    if r.stop == Stop::ToolUse {
        r.stop = Stop::EndTurn;
    }
    r
}

// ---------------------------------------------------------------- the runner

/// What the runner talks to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Api {
    /// Chat Completions in a dialect (`deepseek` = the original renderer).
    Chat(String),
    Messages,
    Responses,
    Gemini,
    Interactions,
}

impl Api {
    /// `chat_completions:<dialect>`, `messages`, `responses`, `gemini_generate`, `gemini_interactions`.
    pub fn parse(s: &str) -> Option<Api> {
        Some(match s {
            "messages" => Api::Messages,
            "responses" => Api::Responses,
            "gemini_generate" => Api::Gemini,
            "gemini_interactions" => Api::Interactions,
            _ => {
                let d = s.strip_prefix("chat_completions:")?;
                if !dialect::known(d) {
                    return None;
                }
                Api::Chat(d.into())
            }
        })
    }

    /// The fixture name: `chat-<dialect>`, `messages`, `responses`, `gemini`, `interactions`.
    pub fn target_name(&self) -> String {
        match self {
            Api::Chat(d) => format!("chat-{d}"),
            Api::Messages => "messages".into(),
            Api::Responses => "responses".into(),
            Api::Gemini => "gemini".into(),
            Api::Interactions => "interactions".into(),
        }
    }

    fn kind(&self) -> Kind {
        match self {
            Api::Chat(_) => Kind::Chat,
            Api::Messages => Kind::Messages,
            Api::Responses => Kind::Responses,
            Api::Gemini => Kind::GeminiGenerate,
            Api::Interactions => Kind::GeminiInteractions,
        }
    }

    fn dialect(&self) -> Option<&'static Dialect> {
        match self {
            Api::Chat(d) => dialect::lookup(d),
            _ => None,
        }
    }
}

/// A run's settings.
#[derive(Clone, Debug)]
pub struct Run {
    pub api: Api,
    pub model: String,
    /// The API base path before the api's own path, e.g. `/v1`, `/_dialect/kimi/v1`, `/v1beta`.
    pub base: String,
    /// Headers on every request (e.g. `x-init-session` in socket mode, `anthropic-beta`).
    pub headers: Vec<(String, String)>,
    /// Run the overflow case (the mock's marker; a real server cannot be overflowed at $0).
    pub overflow: bool,
}

/// One request and its response.
#[derive(Clone, Debug, PartialEq)]
pub struct Exchange {
    pub case: Case,
    pub step: usize,
    pub path: String,
    pub request: Value,
    pub status: u16,
    pub response: String,
}

impl Exchange {
    /// One fixture line: `{case, path, request, response, status, step}` (sorted keys).
    pub fn to_line(&self) -> String {
        canon::to_string(
            &json!({"case": self.case.name(), "path": self.path, "request": self.request,
                                 "response": self.response, "status": self.status, "step": self.step}),
        )
    }
}

/// The verdict of one case.
#[derive(Clone, Debug, PartialEq)]
pub struct CaseReport {
    pub case: Case,
    pub pass: bool,
    pub detail: String,
    pub exchanges: Vec<Exchange>,
}

/// Run every case. `send` performs one HTTP request (in process, TCP or Unix).
pub fn run(
    r: &Run,
    send: &mut dyn FnMut(&MockRequest) -> io::Result<HttpResponse>,
) -> Vec<CaseReport> {
    Case::ALL
        .into_iter()
        .filter(|c| r.overflow || *c != Case::Overflow)
        .map(|c| run_case(r, c, send))
        .collect()
}

/// A case's conversation as the runner keeps it: provider-native history items.
struct Conv {
    items: Vec<Value>,
}

fn path(r: &Run) -> String {
    let b = r.base.trim_end_matches('/');
    match r.api {
        Api::Chat(_) => format!("{b}/chat/completions"),
        Api::Messages => format!("{b}/messages"),
        Api::Responses => format!("{b}/responses"),
        Api::Gemini => format!("{b}/models/{}:streamGenerateContent?alt=sse", r.model),
        Api::Interactions => format!("{b}/interactions"),
    }
}

const SYSTEM: &str = "You are a conformance probe. Follow the instruction exactly.";

fn first_user(r: &Run, text: &str) -> Value {
    match r.api {
        Api::Chat(_) | Api::Messages => json!({"content": text, "role": "user"}),
        Api::Responses => {
            json!({"content": [{"text": text, "type": "input_text"}], "role": "user", "type": "message"})
        }
        Api::Gemini => json!({"parts": [{"text": text}], "role": "user"}),
        Api::Interactions => {
            json!({"content": [{"text": text, "type": "text"}], "type": "user_input"})
        }
    }
}

/// The request body for the conversation so far.
fn body(r: &Run, conv: &Conv, max_tokens: u64) -> Value {
    let tools = tools();
    match &r.api {
        Api::Chat(d) => {
            let dl = dialect::lookup(d);
            let mut messages = vec![json!({"content": SYSTEM, "role": "system"})];
            messages.extend(conv.items.iter().cloned());
            let mut b = json!({
                "messages": messages, "model": r.model, "stream": true,
                "tools": tools.iter().map(|(n, d, p)| json!({"function": {"description": d, "name": n, "parameters": p},
                                                              "type": "function"})).collect::<Vec<_>>()
            });
            let field = dl.and_then(|x| x.max_tokens_field).unwrap_or("max_tokens");
            b[field] = json!(max_tokens);
            match dl {
                // DeepSeek (the original renderer) always reports usage; it never takes stream_options.
                None => b["thinking"] = json!({"type": "enabled"}),
                Some(x) => {
                    if !x.never_send.contains(&"stream_options") {
                        b["stream_options"] = json!({"include_usage": true});
                    }
                    if x.thinking_always_on {
                        b["thinking"] = json!({"type": "enabled"});
                    }
                    for (k, v) in x.required {
                        b[*k] = serde_json::from_str(v).unwrap_or(Value::Null);
                    }
                    // Mistral's reasoning models stream their reasoning only when asked (D-facts W-B-36).
                    if x.reasoning == ReasoningOut::MistralChunks {
                        b["reasoning_effort"] = json!("high");
                    }
                }
            }
            b
        }
        Api::Messages => json!({
            "max_tokens": max_tokens, "messages": conv.items, "model": r.model, "stream": true,
            "system": [{"text": SYSTEM, "type": "text"}], "thinking": {"type": "adaptive"},
            "tools": tools.iter().map(|(n, d, p)| json!({"description": d, "input_schema": p, "name": n})).collect::<Vec<_>>()
        }),
        Api::Responses => {
            let mut input = vec![
                json!({"content": [{"text": SYSTEM, "type": "input_text"}], "role": "developer", "type": "message"}),
            ];
            input.extend(conv.items.iter().cloned());
            json!({
                "include": ["reasoning.encrypted_content"], "input": input, "max_output_tokens": max_tokens,
                "model": r.model, "store": false, "stream": true,
                "tools": tools.iter().map(|(n, d, p)| json!({"description": d, "name": n, "parameters": p, "strict": false,
                                                              "type": "function"})).collect::<Vec<_>>()
            })
        }
        Api::Gemini => json!({
            "contents": conv.items,
            "generationConfig": {"maxOutputTokens": max_tokens, "thinkingConfig": {"includeThoughts": false, "thinkingLevel": "high"}},
            "systemInstruction": {"parts": [{"text": SYSTEM}]},
            "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}},
            "tools": [{"functionDeclarations": tools.iter().map(|(n, d, p)| json!({"description": d, "name": n,
                                                                                  "parametersJsonSchema": p})).collect::<Vec<_>>()}]
        }),
        Api::Interactions => json!({
            "generation_config": {"max_output_tokens": max_tokens, "thinking_level": "high"},
            "input": conv.items, "model": r.model, "store": false, "stream": true, "system_instruction": SYSTEM,
            "tools": tools.iter().map(|(n, d, p)| json!({"description": d, "name": n, "parameters": p, "type": "function"})).collect::<Vec<_>>()
        }),
    }
}

/// The deterministic id a client gives a call the server sent without one (providers-v2 §3.3.9).
fn call_id(a: &Assembled, n: usize, i: usize) -> String {
    match a.calls.get(i).map(|c| c.id.as_str()) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => format!("call_{n}_{i}"),
    }
}

/// Append the assistant turn `a` (the `n`-th, answering `sent`) and a result for each of its calls, as the
/// api replays them.
fn append_turn(r: &Run, conv: &mut Conv, a: &Assembled, n: usize, sent: &Value) {
    let results: Vec<(String, String, String)> = (0..a.calls.len())
        .map(|i| {
            (
                call_id(a, n, i),
                a.calls[i].name.clone(),
                format!("ok {}", i + 1),
            )
        })
        .collect();
    match &r.api {
        Api::Chat(d) => {
            let dl = dialect::lookup(d);
            let carrier = dl.map(|x| dialect::reasoning_for(x, sent));
            let mut m = json!({"content": if a.text.is_empty() { Value::Null } else { json!(a.text) }, "role": "assistant"});
            if !a.calls.is_empty() {
                m["tool_calls"] = Value::Array(
                    a.calls
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            json!({"function": {"arguments": c.args, "name": c.name}, "id": results[i].0, "type": "function"})
                        })
                        .collect(),
                );
            }
            match carrier {
                None => m["reasoning_content"] = json!(a.reasoning),
                Some(ReasoningOut::Field(f)) => m[f] = json!(a.reasoning),
                Some(ReasoningOut::Details) => {
                    m["reasoning_details"] = Value::Array(a.details.clone())
                }
                // Mistral: replay the thinking chunk with the text ("Do not strip ThinkChunk").
                Some(ReasoningOut::MistralChunks) if !a.reasoning.is_empty() => {
                    let mut chunks = vec![
                        json!({"thinking": [{"text": a.reasoning, "type": "text"}], "type": "thinking"}),
                    ];
                    if !a.text.is_empty() {
                        chunks.push(json!({"text": a.text, "type": "text"}));
                    }
                    m["content"] = Value::Array(chunks);
                }
                Some(_) => {}
            }
            conv.items.push(m);
            for (id, _, out) in &results {
                conv.items
                    .push(json!({"content": out, "role": "tool", "tool_call_id": id}));
            }
        }
        Api::Messages => {
            let mut blocks = Vec::new();
            if let Some(sig) = &a.signature {
                blocks.push(json!({"signature": sig, "thinking": a.reasoning, "type": "thinking"}));
            }
            if !a.text.is_empty() {
                blocks.push(json!({"text": a.text, "type": "text"}));
            }
            for c in &a.calls {
                let input: Value = serde_json::from_str(&c.args).unwrap_or_else(|_| json!({}));
                blocks
                    .push(json!({"id": c.id, "input": input, "name": c.name, "type": "tool_use"}));
            }
            conv.items
                .push(json!({"content": blocks, "role": "assistant"}));
            if !results.is_empty() {
                let res: Vec<Value> = results
                    .iter()
                    .map(|(id, _, out)| json!({"content": out, "tool_use_id": id, "type": "tool_result"}))
                    .collect();
                conv.items.push(json!({"content": res, "role": "user"}));
            }
        }
        Api::Responses => {
            conv.items.extend(a.items.iter().cloned());
            for (id, _, out) in &results {
                conv.items
                    .push(json!({"call_id": id, "output": out, "type": "function_call_output"}));
            }
        }
        Api::Gemini => {
            conv.items.push(json!({"parts": a.items, "role": "model"}));
            if !results.is_empty() {
                let parts: Vec<Value> = results
                    .iter()
                    .enumerate()
                    .map(|(i, (_, name, out))| {
                        let mut fr = json!({"name": name, "response": {"output": out}});
                        if !a.calls[i].id.is_empty() {
                            fr["id"] = json!(a.calls[i].id);
                        }
                        json!({"functionResponse": fr})
                    })
                    .collect();
                conv.items.push(json!({"parts": parts, "role": "user"}));
            }
        }
        Api::Interactions => {
            conv.items.extend(a.items.iter().cloned());
            for (id, name, out) in &results {
                conv.items.push(
                    json!({"call_id": id, "name": name, "result": [{"text": out, "type": "text"}],
                                       "type": "function_result"}),
                );
            }
        }
    }
}

fn decode(r: &Run, body: &[u8]) -> Result<Assembled, String> {
    let ev = parse_all(body)?;
    match (r.api.kind(), r.api.dialect()) {
        (Kind::Chat, Some(d)) => assemble::chat_dialect(d, &ev),
        (Kind::Chat, None) => assemble::assemble(Family::Chat, &ev),
        (Kind::Messages, _) => assemble::assemble(Family::Messages, &ev),
        (Kind::Responses, _) => assemble::assemble(Family::Responses, &ev),
        (Kind::GeminiGenerate, _) => assemble::gemini(&ev),
        (Kind::GeminiInteractions, _) => assemble::interactions(&ev),
    }
}

/// The error message of a 4xx body in the api's or dialect's shape, if it has one.
pub fn error_message(api: &Api, body: &Value) -> Option<String> {
    let m = match api {
        Api::Chat(d) => match dialect::lookup(d).map(|x| x.error) {
            Some(dialect::ErrorShape::Mistral) => body.get("message"),
            _ => body.pointer("/error/message"),
        },
        Api::Messages => (body.get("type").and_then(Value::as_str) == Some("error"))
            .then(|| body.pointer("/error/message"))
            .flatten(),
        _ => body.pointer("/error/message"),
    };
    m.and_then(Value::as_str).map(String::from)
}

fn run_case(
    r: &Run,
    case: Case,
    send: &mut dyn FnMut(&MockRequest) -> io::Result<HttpResponse>,
) -> CaseReport {
    let mut rep = CaseReport {
        case,
        pass: false,
        detail: String::new(),
        exchanges: Vec::new(),
    };
    let p = path(r);
    let headers: Vec<(&str, &str)> = r
        .headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut exchange =
        |rep: &mut CaseReport, step: usize, req: Value| -> Result<HttpResponse, String> {
            let mr = MockRequest::post(&p, &headers, canon::to_string(&req));
            let resp = send(&mr).map_err(|e| format!("step {step}: {e}"))?;
            rep.exchanges.push(Exchange {
                case,
                step,
                path: p.clone(),
                request: req,
                status: resp.status,
                response: resp.text(),
            });
            Ok(resp)
        };
    let mut conv = Conv {
        items: vec![first_user(r, &case.prompt())],
    };
    if case == Case::Error400 {
        conv.items.clear();
    }
    let max = if case == Case::MaxTokens { 16 } else { 4096 };
    let result: Result<String, String> = (|| {
        if matches!(case, Case::Error400 | Case::Overflow) {
            let resp = exchange(&mut rep, 0, body(r, &conv, max))?;
            if !(400..500).contains(&resp.status) {
                return Err(format!("status {}, want a 4xx", resp.status));
            }
            let v: Value = serde_json::from_slice(&resp.body)
                .map_err(|e| format!("error body is not JSON: {e}"))?;
            let msg = error_message(&r.api, &v)
                .ok_or("no error message where the api's shape puts it")?;
            if case == Case::Overflow && !looks_like_overflow(&msg) {
                return Err(format!("not an overflow message: {msg}"));
            }
            return Ok(format!("{}: {msg}", resp.status));
        }
        let mut turns: Vec<Assembled> = Vec::new();
        for step in 0..8 {
            let sent = body(r, &conv, max);
            let resp = exchange(&mut rep, step, sent.clone())?;
            if resp.status != 200 {
                return Err(format!(
                    "step {step}: status {}: {}",
                    resp.status,
                    resp.text()
                ));
            }
            let a = decode(r, &resp.body).map_err(|e| format!("step {step}: {e}"))?;
            let more = !a.calls.is_empty() && a.stop == "tool_use";
            append_turn(r, &mut conv, &a, step, &sent);
            turns.push(a);
            if !more || case == Case::MaxTokens {
                break;
            }
        }
        verdict(r, case, &turns)
    })();
    match result {
        Ok(d) => {
            rep.pass = true;
            rep.detail = d;
        }
        Err(e) => rep.detail = e,
    }
    rep
}

/// Context-overflow wording across providers (body/provider.md §3.8 overflow patterns).
pub fn looks_like_overflow(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    [
        "context length",
        "context window",
        "too long",
        "exceeds the maximum",
        "maximum context",
        "context_length",
    ]
    .iter()
    .any(|p| m.contains(p))
}

fn has_reasoning(a: &Assembled) -> bool {
    !a.reasoning.is_empty()
        || a.signature.is_some()
        || !a.signatures.is_empty()
        || !a.details.is_empty()
}

fn verdict(r: &Run, case: Case, turns: &[Assembled]) -> Result<String, String> {
    let first = turns.first().ok_or("no response")?;
    let args_ok = |a: &Assembled| {
        a.calls
            .iter()
            .all(|c| serde_json::from_str::<Value>(&c.args).is_ok_and(|v| v.is_object()))
    };
    match case {
        Case::Parallel => {
            if first.calls.len() < 2 || !args_ok(first) {
                return Err(format!(
                    "{} calls in the first response, want 2 with JSON arguments",
                    first.calls.len()
                ));
            }
            Ok(format!(
                "{} parallel calls, {} turns",
                first.calls.len(),
                turns.len()
            ))
        }
        Case::NestedJson => {
            let nested = first.calls.iter().any(|c| {
                serde_json::from_str::<Value>(&c.args).is_ok_and(|v| {
                    v.as_object()
                        .is_some_and(|o| o.values().any(|x| x.is_object() || x.is_array()))
                })
            });
            if !nested {
                return Err("no call with a nested JSON argument".into());
            }
            Ok("nested argument parsed".into())
        }
        Case::Chain4 => {
            let called = turns.iter().take_while(|a| !a.calls.is_empty()).count();
            if called < 4 || turns.len() < 5 {
                return Err(format!("{called} chained calls, want 4 and a final answer"));
            }
            Ok(format!(
                "{called} chained calls, reasoning replayed {} times",
                called
            ))
        }
        Case::Interleaved => {
            let exposed = !matches!(
                r.api.dialect().map(|d| d.reasoning),
                Some(ReasoningOut::None)
            );
            let both = turns
                .iter()
                .filter(|a| has_reasoning(a) && !a.calls.is_empty())
                .count();
            if exposed && both < 1 {
                return Err("no response with both reasoning and a call".into());
            }
            Ok(if exposed {
                format!("{both} responses with reasoning and a call")
            } else {
                "reasoning not exposed on this route".into()
            })
        }
        Case::MaxTokens => {
            if first.stop != "max_tokens" {
                return Err(format!("stop {}, want max_tokens", first.stop));
            }
            Ok("stopped at the output limit".into())
        }
        Case::Error400 | Case::Overflow => Ok(String::new()),
    }
}

/// The 4xx body the mock answers an error case with, in the family's or dialect's shape.
pub fn error_response(kind: Kind, d: Option<&Dialect>, case: Case) -> Value {
    let overflow = case == Case::Overflow;
    match (kind, d) {
        (Kind::Chat, Some(d)) if overflow => dialect::overflow_body(d, 131_072, 200_000),
        (Kind::Chat, Some(d)) => dialect::error_body(
            d,
            400,
            "messages: at least one message is required",
            "invalid_request_error",
            Some("messages"),
            None,
        ),
        (Kind::Messages, _) => super::binding::anthropic_error(if overflow {
            "prompt is too long: 250000 tokens > 200000 maximum"
        } else {
            "messages: at least one message is required"
        }),
        (Kind::GeminiGenerate | Kind::GeminiInteractions, _) => {
            super::binding::gemini_error(if overflow {
                "The input token count (1048577) exceeds the maximum number of tokens allowed (1048576)."
            } else {
                "* GenerateContentRequest.contents: contents is not specified"
            })
        }
        // OpenAI Chat (DeepSeek's renderer) and Responses.
        _ if overflow => json!({"error": {"code": "context_length_exceeded",
            "message": "This model's maximum context length is 131072 tokens. However, your messages resulted in 200000 tokens. Please reduce the length of the messages.",
            "param": "messages", "type": "invalid_request_error"}}),
        _ => {
            json!({"error": {"code": null, "message": "messages: at least one message is required",
                              "param": "messages", "type": "invalid_request_error"}})
        }
    }
}

/// Whether a request is the error-400 probe: no conversation at all.
pub fn is_empty_request(kind: Kind, v: &Value) -> bool {
    let key = match kind {
        Kind::Chat | Kind::Messages => "messages",
        Kind::Responses | Kind::GeminiInteractions => "input",
        Kind::GeminiGenerate => "contents",
    };
    match v.get(key) {
        Some(Value::Array(a)) => {
            // Chat: only the system message.
            a.is_empty()
                || (kind == Kind::Chat
                    && a.iter().all(|m| {
                        matches!(
                            m.get("role").and_then(Value::as_str),
                            Some("system" | "developer")
                        )
                    }))
                || (kind == Kind::Responses
                    && a.iter()
                        .all(|m| m.get("role").and_then(Value::as_str) == Some("developer")))
        }
        None => true,
        _ => false,
    }
}
