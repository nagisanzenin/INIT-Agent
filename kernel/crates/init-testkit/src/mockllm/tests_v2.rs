//! PV-18 self-tests: the original bytes under every default, the Chat Completions dialects, Gemini and
//! Interactions, strict binding (HE-01/02 shapes), the strict dialect and siwc rules, the conformance
//! runner against every api and dialect, and the `--server` and `--oauth` routes through the mock.

use super::assemble::{self, Assembled};
use super::client::HttpResponse;
use super::conformance::{self, Api, Run};
use super::dialect::{self, DIALECTS, ReasoningOut};
use super::render::{self, RenderCx, Wire};
use super::sse::{SseParser, parse_all};
use super::wire::Gemini;
use super::*;
use serde_json::json;
use std::path::Path;

fn script(text: &str) -> Script {
    Script::parse(text, Path::new(".")).unwrap()
}

fn cfg(mode: Mode, text: &str) -> MockConfig {
    MockConfig::new(mode, script(text))
}

fn replies() -> Vec<Reply> {
    let call = |n: &str, i: Value| Call {
        name: n.into(),
        input: i,
    };
    let r = |think: Option<&str>, text: &str, calls: Vec<Call>, stop: Stop| Reply {
        think: think.map(String::from),
        text: text.into(),
        calls,
        stop,
        usage: UsageSpec::default(),
    };
    vec![
        r(None, "plain text ü 😀", vec![], Stop::EndTurn),
        r(
            Some("Think it over."),
            "Text and calls.",
            vec![
                call("bash", json!({"command": "ls -la", "timeout": 30})),
                call("read", json!({"path": "src/main.rs"})),
            ],
            Stop::ToolUse,
        ),
        r(
            Some(""),
            "",
            vec![call("write_json", conformance::nested_data())],
            Stop::ToolUse,
        ),
        r(Some("Long plan."), "Cut off", vec![], Stop::MaxTokens),
        r(None, "I can't help with that.", vec![], Stop::Refusal),
        r(Some("x"), "", vec![], Stop::EndTurn),
    ]
}

fn cx(family: Family, chunk: usize) -> RenderCx<'static> {
    RenderCx {
        family,
        model: "m",
        label: "turn",
        n: 2,
        chunk,
        thinking_disabled: false,
    }
}

fn want_calls(r: &Reply) -> Vec<(String, String)> {
    r.calls
        .iter()
        .map(|c| (c.name.clone(), render::call_arguments(&c.input)))
        .collect()
}

fn got_calls(a: &Assembled) -> Vec<(String, String)> {
    a.calls
        .iter()
        .map(|c| (c.name.clone(), c.args.clone()))
        .collect()
}

fn want_stop(r: &Reply) -> &'static str {
    match r.stop {
        Stop::EndTurn | Stop::ToolUse if !r.calls.is_empty() => "tool_use",
        s => s.as_str(),
    }
}

/// Feed `bytes` one byte at a time: the same events as all at once.
fn bytewise(bytes: &[u8]) -> Vec<sse::SseEvent> {
    let mut p = SseParser::new();
    let mut out = Vec::new();
    for b in bytes {
        out.extend(p.feed(std::slice::from_ref(b)).unwrap());
    }
    assert_eq!(out, parse_all(bytes).unwrap());
    out
}

#[test]
fn wire_default_renders_the_original_bytes() {
    for family in [Family::Chat, Family::Messages, Family::Responses] {
        for reply in replies() {
            for chunk in [1, 5, 16] {
                let c = cx(family, chunk);
                let w = Wire::default();
                let think = render::effective_think(&c, &reply);
                assert_eq!(render::wire_think(&c, &w, &reply), think);
                let u = render::compute_usage(&reply.usage, 4000, Some(128), &think, &reply);
                let ev = render::render(&c, &reply, &u);
                assert_eq!(render::render_wire(&c, &w, &reply, &u), ev, "{family:?}");
                for f in [
                    Fault::Cut { after_events: 3 },
                    Fault::Stall {
                        after_events: 2,
                        ms: 1,
                    },
                    Fault::StreamError {
                        after_events: 2,
                        error: "overloaded_error".into(),
                    },
                ] {
                    assert_eq!(
                        render::apply_stream_fault_wire(&c, &w, ev.clone(), &f),
                        render::apply_stream_fault(&c, ev.clone(), &f)
                    );
                }
            }
        }
    }
}

#[test]
fn every_dialect_round_trips() {
    let mut checked = 0;
    for d in DIALECTS {
        for include_usage in [false, true] {
            for omit in [false, true] {
                for reply in replies() {
                    for chunk in [2, 16] {
                        let c = cx(Family::Chat, chunk);
                        let w = Wire {
                            dialect: Some(d),
                            include_usage,
                            omit_call_ids: omit,
                            ..Wire::default()
                        };
                        let think = render::wire_think(&c, &w, &reply);
                        let u = render::compute_usage(&reply.usage, 4000, Some(64), &think, &reply);
                        let bytes = render::render_wire(&c, &w, &reply, &u).concat();
                        let a = assemble::chat_dialect(d, &bytewise(&bytes))
                            .unwrap_or_else(|e| panic!("{} {reply:?}: {e}", d.id));
                        assert_eq!(a.text, reply.text, "{}", d.id);
                        assert_eq!(a.reasoning, think, "{}", d.id);
                        assert_eq!(got_calls(&a), want_calls(&reply), "{}", d.id);
                        assert_eq!(a.stop, want_stop(&reply), "{} {reply:?}", d.id);
                        for (i, call) in a.calls.iter().enumerate() {
                            let want = if omit {
                                String::new()
                            } else {
                                dialect::call_id(d.ids, 2, i)
                            };
                            assert_eq!(call.id, want);
                        }
                        // Written out, not through render::usage_chunk: OpenAI sends usage only on request.
                        let has_usage = match d.placement {
                            dialect::UsagePlacement::SeparateIfRequested => include_usage,
                            dialect::UsagePlacement::SeparateAlways
                            | dialect::UsagePlacement::OnFinish => true,
                        };
                        assert_eq!(
                            a.usage.is_some(),
                            has_usage,
                            "{} include_usage={include_usage}",
                            d.id
                        );
                        if let Some(us) = &a.usage {
                            assert_eq!(us["prompt_tokens"], u.input);
                            assert_eq!(us["prompt_tokens_details"]["cached_tokens"], 64);
                        }
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(checked > 900, "{checked}");
}

#[test]
fn dialect_specifics() {
    let c = cx(Family::Chat, 64);
    let reply = Reply::call("bash", json!({"command": "ls"}));
    let render_text = |id: &str, w: Wire| {
        let d = dialect::lookup(id).unwrap();
        let w = Wire {
            dialect: Some(d),
            ..w
        };
        let think = render::wire_think(&c, &w, &reply);
        let u = render::compute_usage(
            &UsageSpec {
                cache_write: Some(5),
                ..UsageSpec::default()
            },
            400,
            None,
            &think,
            &reply,
        );
        String::from_utf8(render::render_wire(&c, &w, &reply, &u).concat()).unwrap()
    };
    let iu = Wire {
        include_usage: true,
        ..Wire::default()
    };
    // DeepSeek-style reasoning by default on always-reasoning dialects.
    assert!(render_text("kimi", iu.clone()).contains(r#""reasoning_content":"Mock reasoning.""#));
    assert!(
        render_text("kimi", iu.clone()).contains(r#""cache_write_tokens":5"#),
        "Kimi's usage"
    );
    assert!(render_text("gpt-oss", iu.clone()).contains(r#""reasoning":"Mock reasoning.""#));
    let oa = render_text("openai", iu.clone());
    assert!(
        !oa.contains(r#""reasoning_content""#) && !oa.contains(r#""reasoning":"#),
        "OpenAI CC returns none"
    );
    let or = render_text("openrouter", Wire::default());
    assert!(or.starts_with(": OPENROUTER PROCESSING\n\n"), "{or}");
    assert!(or.contains(r#""native_finish_reason":"tool_calls""#) && or.contains(r#""cost":"#));
    assert!(
        or.contains(r#""signature":"mock-rd-2""#),
        "the details carry a signature"
    );
    let ll = render_text("llama-server", iu.clone());
    assert!(ll.contains(r#""timings":{"cache_n":0"#), "{ll}");
    assert!(render_text("mistral", Wire::default()).contains(r#""id":"mk0002x00""#));
    // MiniMax and Mistral depend on the request.
    let mm = dialect::lookup("minimax").unwrap();
    let split = dialect::reasoning_for(mm, &json!({"reasoning_split": true}));
    assert_eq!(split, ReasoningOut::Field("reasoning_content"));
    assert_eq!(
        dialect::reasoning_for(mm, &json!({})),
        ReasoningOut::ThinkTags
    );
    assert!(render_text("minimax", Wire::default()).contains(r#""content":"<think>Mock re"#));
    let mi = dialect::lookup("mistral").unwrap();
    let on = Wire {
        reasoning: Some(dialect::reasoning_for(
            mi,
            &json!({"reasoning_effort": "high"}),
        )),
        ..Wire::default()
    };
    let t = render_text("mistral", on.clone());
    assert!(t.contains(r#"{"content":[{"thinking":[{"text":"Mock reasoning.","type":"text"}],"type":"thinking"}]}"#), "{t}");
    let a = assemble::chat_dialect(mi, &parse_all(t.as_bytes()).unwrap()).unwrap();
    assert_eq!(a.reasoning, "Mock reasoning.");
    assert_eq!(
        dialect::reasoning_for(mi, &json!({"reasoning_effort": "none"})),
        ReasoningOut::None
    );
    // Stream faults on a dialect route end in the dialect's error chunk.
    let d = dialect::lookup("openrouter").unwrap();
    let w = Wire {
        dialect: Some(d),
        ..Wire::default()
    };
    let ev = render::render_wire(&c, &w, &Reply::text("hello there"), &Usage::default());
    let parts = render::apply_stream_fault_wire(
        &c,
        &w,
        ev,
        &Fault::StreamError {
            after_events: 3,
            error: "server_error".into(),
        },
    );
    let bytes: Vec<u8> = parts
        .iter()
        .filter_map(|p| {
            if let Part::Event(e) = p {
                Some(e.clone())
            } else {
                None
            }
        })
        .flatten()
        .collect();
    assert_eq!(
        assemble::chat_dialect(d, &parse_all(&bytes).unwrap())
            .unwrap()
            .stop,
        "stream:server_error"
    );
}

#[test]
fn gemini_and_interactions_round_trip() {
    for reply in replies() {
        for include_thoughts in [false, true] {
            for omit in [false, true] {
                let c = cx(Family::Chat, 3);
                let w = Wire {
                    gemini: Some(Gemini::Generate),
                    include_thoughts,
                    omit_call_ids: omit,
                    ..Wire::default()
                };
                let think = render::wire_think(&c, &w, &reply);
                let u = render::compute_usage(&reply.usage, 4000, Some(128), &think, &reply);
                let bytes = render::render_wire(&c, &w, &reply, &u).concat();
                let a = assemble::gemini(&bytewise(&bytes)).unwrap();
                assert_eq!(a.text, reply.text);
                assert_eq!(got_calls(&a), want_calls(&reply));
                assert_eq!(
                    a.signatures,
                    vec!["mock-ts-2".to_string()],
                    "one signature per turn"
                );
                let stop = if reply.stop == Stop::Refusal {
                    "refusal"
                } else {
                    want_stop(&reply)
                };
                assert_eq!(a.stop, stop);
                assert_eq!(
                    a.reasoning,
                    if include_thoughts {
                        think.clone()
                    } else {
                        String::new()
                    }
                );
                let us = a.usage.clone().unwrap();
                let out = us["candidatesTokenCount"].as_u64().unwrap()
                    + us["thoughtsTokenCount"].as_u64().unwrap_or(0);
                assert_eq!(out, u.output, "Gemini bills candidates + thoughts");
                assert_eq!(us["cachedContentTokenCount"], 128);
                if !reply.calls.is_empty() {
                    assert!(
                        a.items
                            .iter()
                            .position(|p| p.get("thoughtSignature").is_some())
                            == a.items.iter().position(|p| p.get("functionCall").is_some()),
                        "the first call is signed"
                    );
                    assert_eq!(a.calls[0].id.is_empty(), omit);
                }
                let full = render::gemini_full(&c, &w, &reply, &u);
                let parts = full["candidates"][0]["content"]["parts"]
                    .as_array()
                    .unwrap();
                assert_eq!(
                    parts
                        .iter()
                        .filter(|p| p.get("thoughtSignature").is_some())
                        .count(),
                    1
                );
                assert_eq!(full["candidates"][0]["finishReason"], a.finish_raw.as_str());

                let w = Wire {
                    gemini: Some(Gemini::Interactions),
                    include_thoughts,
                    ..Wire::default()
                };
                let bytes = render::render_wire(&c, &w, &reply, &u).concat();
                let ev = bytewise(&bytes);
                assert_eq!(ev.last().unwrap().data, "[DONE]");
                let a = assemble::interactions(&ev).unwrap();
                assert_eq!(
                    (a.text.as_str(), got_calls(&a)),
                    (reply.text.as_str(), want_calls(&reply))
                );
                assert_eq!(a.signatures, vec!["mock-ts-2".to_string()]);
                let want = match reply.stop {
                    Stop::MaxTokens => "max_tokens",
                    _ if !reply.calls.is_empty() => "tool_use",
                    _ => "end_turn",
                };
                assert_eq!(a.stop, want);
                assert_eq!(a.usage.unwrap()["total_thought_tokens"], u.reasoning);
            }
        }
    }
}

fn respond(m: &Mock, path: &str, headers: &[(&str, &str)], body: &Value) -> MockResponse {
    m.respond(&MockRequest::post(path, headers, body.to_string()))
}

fn chat(messages: Value) -> Value {
    json!({"messages": messages, "model": "m-1", "stream": true, "stream_options": {"include_usage": true},
           "tools": [{"function": {"name": "bash", "parameters": {}}, "type": "function"}]})
}

const TWO_TURNS: &str = r#"{"v":1,"kind":"turn","reply":{"think":"plan","calls":[{"name":"bash","input":{"command":"ls"}}]}}
{"v":1,"kind":"turn","reply":{"text":"done"}}"#;

#[test]
fn dialect_routing() {
    let sock = Mock::new(cfg(Mode::Socket, TWO_TURNS)).unwrap();
    let h = [("x-init-session", "s"), ("x-init-purpose", "turn")];
    let body = chat(json!([{"content": "go", "role": "user"}]));
    // A dialect provider id picks its dialect; the original four keep the original renderer.
    let k = respond(
        &sock,
        "/kimi/chat/completions",
        &[("x-init-session", "k"), ("x-init-purpose", "turn")],
        &body,
    );
    assert!(
        k.text().contains(r#""choices":[],"#) && k.text().contains(r#""reasoning_content":"plan""#),
        "{}",
        k.text()
    );
    let a = respond(
        &sock,
        "/openai/chat/completions",
        &[("x-init-session", "a"), ("x-init-purpose", "turn")],
        &body,
    );
    let b = respond(
        &sock,
        "/deepseek/chat/completions",
        &[("x-init-session", "b"), ("x-init-purpose", "turn")],
        &body,
    );
    assert_eq!(
        a.text().replace("\"m-1\"", ""),
        b.text().replace("\"m-1\"", "")
    );
    assert!(
        b.text().contains("prompt_cache_hit_tokens"),
        "the original DeepSeek shape"
    );
    assert_eq!(
        respond(&sock, "/nope/chat/completions", &h, &body).status,
        404,
        "unknown ids stay 404"
    );
    assert_eq!(
        respond(&sock, "/acme/chat/completions", &h, &body).status,
        404
    );
    let mut c = cfg(Mode::Socket, TWO_TURNS);
    c.socket_providers = vec!["acme".into()];
    assert_eq!(
        respond(&Mock::new(c).unwrap(), "/acme/chat/completions", &h, &body).status,
        200
    );
    // The path prefix, in upstream mode, and `--dialect`.
    let up = Mock::new(cfg(Mode::Upstream, TWO_TURNS)).unwrap();
    let r = respond(
        &up,
        "/_dialect/openrouter/api/v1/chat/completions",
        &[],
        &body,
    );
    assert!(
        r.text().starts_with(": OPENROUTER PROCESSING"),
        "{}",
        r.text()
    );
    assert_eq!(
        respond(&up, "/_dialect/nope/v1/chat/completions", &[], &body).status,
        404
    );
    let mut c = cfg(Mode::Upstream, TWO_TURNS);
    c.dialect = Some("gpt-oss".into());
    let r = respond(&Mock::new(c).unwrap(), "/v1/chat/completions", &[], &body);
    assert!(r.text().contains(r#""reasoning":"plan""#), "{}", r.text());
    // A dialect route answers an empty conversation with the dialect's 400 (the error-400 probe).
    let e = respond(
        &up,
        "/_dialect/mistral/v1/chat/completions",
        &[],
        &chat(json!([])),
    );
    assert_eq!(
        (e.status, e.json_body().unwrap()["object"].as_str()),
        (400, Some("error"))
    );
}

#[test]
fn gemini_routes() {
    let m = Mock::new(cfg(Mode::Socket, TWO_TURNS)).unwrap();
    let body = json!({"contents": [{"parts": [{"text": "go"}], "role": "user"}],
                      "tools": [{"functionDeclarations": [{"name": "bash"}]}]});
    let h = |s: &'static str| [("x-init-session", s), ("x-init-purpose", "turn")];
    let r = respond(
        &m,
        "/google/v1beta/models/gemini-x:streamGenerateContent?alt=sse",
        &h("g1"),
        &body,
    );
    let a = assemble::gemini(&parse_all(&r.body_bytes()).unwrap()).unwrap();
    assert_eq!(
        (a.model.as_deref(), a.stop.as_str()),
        (Some("gemini-x"), "tool_use")
    );
    let r = respond(
        &m,
        "/google/v1beta/models/gemini-x:streamGenerateContent",
        &h("g2"),
        &body,
    );
    assert!(
        r.json_body().unwrap().is_array(),
        "no alt=sse: a JSON array"
    );
    let r = respond(
        &m,
        "/vertex/v1/projects/p/locations/global/publishers/google/models/gemini-y:generateContent",
        &h("g3"),
        &body,
    );
    let v = r.json_body().unwrap();
    assert_eq!(v["modelVersion"], "gemini-y");
    assert_eq!(v["candidates"][0]["finishReason"], "STOP");
    let r = respond(
        &m,
        "/google/v1beta/interactions",
        &h("i1"),
        &json!({"input": "go", "model": "gemini-z", "store": false, "stream": true}),
    );
    let a = assemble::interactions(&parse_all(&r.body_bytes()).unwrap()).unwrap();
    assert_eq!(a.model.as_deref(), Some("gemini-z"));
    // Anthropic on Vertex: the model comes from the URL.
    let r = respond(
        &m,
        "/vertex/v1/projects/p/locations/global/publishers/anthropic/models/claude-v:streamRawPredict",
        &h("v1"),
        &json!({"anthropic_version": "vertex-2023-10-16", "max_tokens": 10, "messages": [{"content": "go", "role": "user"}], "stream": true}),
    );
    assert_eq!(
        assemble::anthropic(&parse_all(&r.body_bytes()).unwrap())
            .unwrap()
            .model
            .as_deref(),
        Some("claude-v")
    );
}

/// Set `k` (null: remove it).
fn set(b: &mut Value, k: &str, v: &Value) {
    match v {
        Value::Null => {
            b.as_object_mut().unwrap().remove(k);
        }
        v => b[k] = v.clone(),
    }
}

#[test]
fn strict_dialect_rules() {
    let mut c = cfg(Mode::Upstream, "");
    c.strict_dialect = true;
    c.conformance_responder = true;
    let m = Mock::new(c).unwrap();
    let go = |text: &str| json!([{"content": format!("{}parallel] x", conformance::MARKER) + text, "role": "user"}]);
    let base = |id: &str, extra: Value| {
        let mut b = chat(go(""));
        for (k, v) in extra.as_object().unwrap() {
            set(&mut b, k, v);
        }
        (format!("/_dialect/{id}/v1/chat/completions"), b)
    };
    let check = |id: &str, extra: Value, want: Option<&str>| {
        let (p, b) = base(id, extra);
        let r = respond(&m, &p, &[], &b);
        match want {
            None => assert_eq!(r.status, 200, "{id}: {}", r.text()),
            Some(w) => {
                assert_eq!(r.status, 400, "{id}");
                assert!(r.text().contains(w), "{id}: {}", r.text());
            }
        }
    };
    check("openai", json!({"max_completion_tokens": 10}), None);
    check(
        "openai",
        json!({"max_tokens": 10}),
        Some("Use 'max_completion_tokens' instead"),
    );
    check(
        "deepseek-host",
        json!({"temperature": 0.2}),
        Some("'temperature'"),
    );
    check(
        "qwen",
        json!({"stream_options": null}),
        Some("include_usage"),
    );
    check("minimax", json!({}), Some("reasoning_split must be true"));
    check("minimax", json!({"reasoning_split": true}), None);
    check(
        "generic",
        json!({"tool_choice": "auto"}),
        Some("'tool_choice'"),
    );
    check(
        "glm",
        json!({"thinking": {"type": "disabled"}}),
        Some("cannot be disabled"),
    );
    // Replay rules on a history.
    let hist = |m_: Value| {
        json!([{"content": "go", "role": "user"}, m_, {"content": "ok", "role": "tool", "tool_call_id": "mk0000x00"},
               {"content": format!("{}max-tokens] x", conformance::MARKER), "role": "user"}])
    };
    let asst = json!({"content": null, "role": "assistant", "tool_calls": [{"function": {"arguments": "{}", "name": "bash"}, "id": "mk0000x00", "type": "function"}]});
    let run = |id: &str, msgs: Value, extra: Value| {
        let mut b = chat(msgs);
        for (k, v) in extra.as_object().unwrap() {
            set(&mut b, k, v);
        }
        respond(&m, &format!("/_dialect/{id}/v1/chat/completions"), &[], &b)
    };
    let r = run("kimi", hist(asst.clone()), json!({}));
    assert!(
        r.text()
            .contains("reasoning_content missing in assistant message 1"),
        "{}",
        r.text()
    );
    // Mistral takes no stream_options (usage arrives on the last chunk).
    let no_so = json!({"stream_options": null});
    assert_eq!(
        run("mistral", hist(asst.clone()), no_so.clone()).status,
        200
    );
    assert_eq!(run("mistral", hist(asst.clone()), json!({})).status, 400);
    let mut bad_id = asst.clone();
    bad_id["tool_calls"][0]["id"] = json!("call_1");
    let r = run("mistral", hist(bad_id), no_so);
    assert!(
        r.json_body().unwrap()["message"]
            .as_str()
            .unwrap()
            .contains("length of 9"),
        "{}",
        r.text()
    );
    let r = run(
        "openrouter",
        hist(asst.clone()),
        json!({"stream_options": null}),
    );
    assert!(
        r.text().contains("reasoning_details missing"),
        "{}",
        r.text()
    );
    assert_eq!(
        run(
            "glm",
            hist(asst.clone()),
            json!({"stream_options": null, "thinking": {"type": "enabled"}})
        )
        .status,
        200,
        "GLM replays nothing unless clear_thinking is false"
    );
    let r = run(
        "glm",
        hist(asst),
        json!({"stream_options": null, "thinking": {"clear_thinking": false, "type": "enabled"}}),
    );
    assert_eq!(r.status, 400);
}

#[test]
fn strict_siwc_rules() {
    let mut c = cfg(Mode::Upstream, TWO_TURNS);
    c.strict_siwc = true;
    let m = Mock::new(c).unwrap();
    let ok = json!({"input": [{"content": "go", "role": "user"}], "model": "gpt-6.1-sol", "store": false, "stream": true,
                    "tools": [{"name": "bash", "type": "function"}]});
    assert_eq!(respond(&m, "/v1/responses", &[], &ok).status, 200);
    for (k, v, param) in [
        ("max_output_tokens", json!(100), "max_output_tokens"),
        ("store", json!(true), "store"),
        ("user", json!("u"), "user"),
        ("tools", json!([{"type": "web_search"}]), "tools"),
        ("truncation", json!("auto"), "truncation"),
        (
            "input",
            json!([{"content": "rules", "role": "system"}]),
            "input",
        ),
    ] {
        let mut b = ok.clone();
        b[k] = v;
        let r = respond(&m, "/v1/responses", &[], &b);
        let e = r.json_body().unwrap();
        assert_eq!((r.status, e["error"]["param"].as_str()), (400, Some(param)));
        assert_eq!(
            e["error"]["code"],
            "subscription_sharing_unsupported_capability"
        );
    }
}

const ONE_CALL: &str = r#"{"v":1,"kind":"turn","reply":{"think":"","calls":[{"name":"bash","input":{"command":"ls"}}]}}
{"v":1,"kind":"turn","reply":{"think":"","calls":[{"name":"bash","input":{"command":"pwd"}}]}}
{"v":1,"kind":"turn","reply":{"think":"","text":"done"}}
{"v":1,"kind":"turn","reply":{"think":"","text":"again"}}"#;

fn messages_body(msgs: &[Value], mode: &str) -> Value {
    json!({"max_tokens": 100, "messages": msgs, "model": "claude-opus-5-5", "stream": true,
           "system": [{"text": "S", "type": "text"}], "tools": [{"input_schema": {}, "name": "bash"}],
           "thinking": {"block_binding": {"prefix_mismatch_behavior": mode}, "type": "adaptive"}})
}

/// The assistant message a client replays for a Messages reply.
fn messages_replay(a: &Assembled) -> Value {
    let mut blocks = vec![json!({"signature": a.signature, "thinking": "", "type": "thinking"})];
    for c in &a.calls {
        blocks.push(json!({"id": c.id, "input": serde_json::from_str::<Value>(&c.args).unwrap(), "name": c.name, "type": "tool_use"}));
    }
    if !a.text.is_empty() {
        blocks.push(json!({"text": a.text, "type": "text"}));
    }
    json!({"content": blocks, "role": "assistant"})
}

#[test]
fn strict_binding_through_the_mock() {
    let mut c = cfg(Mode::Upstream, ONE_CALL);
    c.strict_binding = true;
    let m = Mock::new(c).unwrap();
    let beta = [("anthropic-beta", binding::BETA)];
    let mut msgs = vec![json!({"content": "go", "role": "user"})];
    let r = respond(&m, "/v1/messages", &beta, &messages_body(&msgs, "error"));
    let a = assemble::anthropic(&parse_all(&r.body_bytes()).unwrap()).unwrap();
    assert!(
        a.signature.as_deref().unwrap().starts_with("mock-sig-0-0-"),
        "{:?}",
        a.signature
    );
    assert_eq!(a.calls[0].id, "toolu_mock0_0_t");
    msgs.push(messages_replay(&a));
    msgs.push(json!({"content": [{"content": "a long listing", "tool_use_id": "toolu_mock0_0_t", "type": "tool_result"}], "role": "user"}));
    let r = respond(&m, "/v1/messages", &beta, &messages_body(&msgs, "error"));
    assert_eq!(r.status, 200, "{}", r.text());
    let a2 = assemble::anthropic(&parse_all(&r.body_bytes()).unwrap()).unwrap();
    msgs.push(messages_replay(&a2));
    msgs.push(json!({"content": [{"content": "/w", "tool_use_id": "toolu_mock1_0_t", "type": "tool_result"}], "role": "user"}));
    // HE-02: a mask epoch inside the open round, no round-close: 400 in Anthropic's shape, the turn not spent.
    let mut masked = msgs.clone();
    masked[2]["content"][0]["content"] = json!("[init:masked]");
    let r = respond(&m, "/v1/messages", &beta, &messages_body(&masked, "error"));
    assert_eq!(r.status, 400);
    let e = r.json_body().unwrap();
    assert_eq!(e["type"], "error");
    assert!(
        e["error"]["message"]
            .as_str()
            .unwrap()
            .contains("bound to a different conversation")
    );
    assert!(m.log().last().unwrap().protocol_error.is_some());
    // HE-01: strip every block and close the round: accepted.
    let mut closed = masked.clone();
    for i in [1, 3] {
        closed[i]["content"]
            .as_array_mut()
            .unwrap()
            .retain(|b| b["type"] != "thinking");
    }
    closed[3] = json!({"content": [{"text": "[called bash {\"command\":\"pwd\"}]", "type": "text"}], "role": "assistant"});
    closed[4] = json!({"content": [{"text": "[result of bash (toolu_mock1_0_t)]\n/w", "type": "text"}], "role": "user"});
    let r = respond(&m, "/v1/messages", &beta, &messages_body(&closed, "error"));
    assert_eq!(r.status, 200, "{}", r.text());
    // drop_block on a closed round: dropped and reported in message_start.
    let mut edited = closed.clone();
    let a3 = assemble::anthropic(&parse_all(&r.body_bytes()).unwrap()).unwrap();
    edited.push(messages_replay(&a3));
    edited.push(json!({"content": "and now?", "role": "user"}));
    edited[0] = json!({"content": "go (edited)", "role": "user"});
    let r = respond(
        &m,
        "/v1/messages",
        &beta,
        &messages_body(&edited, "drop_block"),
    );
    assert!(r.text().contains(r#""input_transformations":[{"path":"messages.5.content.0","reason":"prefix_binding_mismatch""#), "{}", r.text());
}

/// A runner transport over an in-process mock.
fn in_process(m: &Mock) -> impl FnMut(&MockRequest) -> std::io::Result<HttpResponse> + '_ {
    |req| {
        let r = m.respond(req);
        Ok(HttpResponse {
            status: r.status,
            headers: r.headers.clone(),
            body: r.body_bytes(),
            complete: !r.is_cut(),
        })
    }
}

/// Every api and dialect target with its base path (upstream mode).
pub(crate) fn targets() -> Vec<(Api, String)> {
    let mut t = vec![(Api::Chat("deepseek".into()), "".to_string())];
    t.extend(
        DIALECTS
            .iter()
            .map(|d| (Api::Chat(d.id.into()), format!("/_dialect/{}/v1", d.id))),
    );
    t.push((Api::Messages, "/v1".into()));
    t.push((Api::Responses, "/v1".into()));
    t.push((Api::Gemini, "/v1beta".into()));
    t.push((Api::Interactions, "/v1beta".into()));
    t
}

/// The mock the fixture corpus is recorded against: every strict mode on.
pub(crate) fn corpus_mock() -> Arc<Mock> {
    let mut c = cfg(Mode::Upstream, "");
    c.conformance_responder = true;
    c.strict_deepseek = true;
    c.strict_dialect = true;
    c.strict_binding = true;
    Mock::new(c).unwrap()
}

#[test]
fn conformance_passes_for_every_target() {
    for (api, base) in targets() {
        let m = corpus_mock();
        let run = Run {
            api: api.clone(),
            model: "conf-model".into(),
            base,
            headers: vec![],
            overflow: true,
        };
        let reports = conformance::run(&run, &mut in_process(&m));
        assert_eq!(reports.len(), 7);
        for r in &reports {
            assert!(r.pass, "{api:?} {}: {}", r.case.name(), r.detail);
        }
        assert_eq!(
            m.summary().protocol_errors,
            0,
            "{api:?}: the runner renders each dialect's rules"
        );
    }
}

#[test]
fn conformance_fails_without_native_tool_calls() {
    let mut c = cfg(Mode::Upstream, "");
    c.server = Some(local::LocalConfig::new(local::ServerKind::Ollama));
    c.conformance_fail = true;
    let m = Mock::new(c).unwrap();
    let run = Run {
        api: Api::Chat("ollama".into()),
        model: "qwen3.6:35b-a3b".into(),
        base: "/v1".into(),
        headers: vec![],
        overflow: false,
    };
    let reports = conformance::run(&run, &mut in_process(&m));
    let failed: Vec<&str> = reports
        .iter()
        .filter(|r| !r.pass)
        .map(|r| r.case.name())
        .collect();
    assert_eq!(
        failed,
        vec!["parallel", "nested-json", "chain-4", "interleaved"]
    );
}

#[test]
fn local_server_routes_through_the_mock() {
    let mut c = cfg(Mode::Upstream, "");
    c.server = Some(local::LocalConfig {
        kind: local::ServerKind::Ollama,
        models: vec![],
        context: Some(65536),
    });
    let m = Mock::new(c).unwrap();
    let r = m.respond(&MockRequest::get("/v1/models"));
    assert_eq!(r.json_body().unwrap()["data"][0]["owned_by"], "library");
    assert_eq!(
        m.respond(&MockRequest::post("/api/pull", &[], "{}")).status,
        200
    );
    let log = m.log();
    assert_eq!(
        log.iter()
            .map(|l| l.responder.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec!["local", "canary"]
    );
    assert_eq!(m.local().unwrap().canaries(), vec!["POST /api/pull"]);
    // Inference speaks Ollama's dialect, and the probe is answered.
    let run = Run {
        api: Api::Chat("ollama".into()),
        model: "qwen3.6:35b-a3b".into(),
        base: "/v1".into(),
        headers: vec![],
        overflow: false,
    };
    assert!(
        conformance::run(&run, &mut in_process(&m))
            .iter()
            .all(|r| r.pass)
    );
    let r = respond(
        &m,
        "/v1/chat/completions",
        &[],
        &json!({"messages": [{"content": format!("{}max-tokens] x", conformance::MARKER), "role": "user"}],
                                                          "model": "m", "stream": true}),
    );
    let a = assemble::chat_dialect(
        dialect::lookup("ollama").unwrap(),
        &parse_all(&r.body_bytes()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (a.reasoning.as_str(), a.stop.as_str()),
        ("Plan a long essay.", "max_tokens")
    );
    assert!(
        r.text().contains(r#""reasoning":"Plan a long essa""#),
        "Ollama's field"
    );
}

#[test]
fn oauth_routes_and_bearer_checks() {
    let mut c = cfg(Mode::Upstream, TWO_TURNS);
    c.oauth = Some(oauth::OAuthConfig::default());
    let m = Mock::new(c).unwrap();
    let body = json!({"input": [{"content": "go", "role": "user"}], "model": "gpt-6.1-sol", "store": false, "stream": true});
    assert_eq!(
        respond(&m, "/v1/responses", &[], &body).status,
        200,
        "no token: allowed unless required"
    );
    let r = respond(
        &m,
        "/v1/responses",
        &[("authorization", "Bearer mock-at-77")],
        &body,
    );
    assert_eq!(
        (r.status, r.json_body().unwrap()["error"]["code"].as_str()),
        (401, Some("invalid_token"))
    );
    let jwks = m.respond(&MockRequest::get("/.well-known/jwks.json"));
    assert_eq!(jwks.json_body().unwrap()["keys"][0]["kty"], "RSA");
    assert_eq!(
        m.log().len(),
        2,
        "OAuth routes are not model calls: not logged"
    );
    let mut c = cfg(Mode::Upstream, TWO_TURNS);
    c.oauth = Some(oauth::OAuthConfig::default());
    c.oauth_require_bearer = true;
    let strict = Mock::new(c).unwrap();
    assert_eq!(respond(&strict, "/v1/responses", &[], &body).status, 401);
    // Without --oauth the same routes are 404 and tokens are not looked at.
    let plain = Mock::new(cfg(Mode::Upstream, TWO_TURNS)).unwrap();
    assert_eq!(
        plain
            .respond(&MockRequest::get("/.well-known/jwks.json"))
            .status,
        404
    );
    assert_eq!(
        respond(
            &plain,
            "/v1/responses",
            &[("authorization", "Bearer mock-at-77")],
            &body
        )
        .status,
        200
    );
}

#[test]
fn wire_parses_gemini_and_interactions() {
    let g = json!({"contents": [
        {"parts": [{"text": "go"}], "role": "user"},
        {"parts": [{"text": "", "thought": true, "thoughtSignature": "s"}, {"functionCall": {"args": {}, "id": "fc_1", "name": "bash"}}], "role": "model"},
        {"parts": [{"functionResponse": {"id": "fc_1", "name": "bash", "response": {"output": "x"}}}], "role": "user"}],
        "systemInstruction": {"parts": [{"text": "S"}]}, "tools": [{"functionDeclarations": [{"name": "bash"}, {"name": "read"}]}]});
    let raw = g.to_string();
    let v = wire::parse_kind(wire::Kind::GeminiGenerate, raw.as_bytes()).unwrap();
    let roles: Vec<wire::Role> = v.msgs.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        vec![
            wire::Role::System,
            wire::Role::User,
            wire::Role::Assistant,
            wire::Role::Tool
        ]
    );
    assert_eq!(v.tool_names, vec!["bash", "read"]);
    assert!(v.msgs[2].has_reasoning && v.msgs[2].call_ids == vec!["fc_1"]);
    assert_eq!(v.msgs[3].tool_call_id.as_deref(), Some("fc_1"));
    assert!(v.prefix_bytes.starts_with(br#"{"parts":[{"text":"S"}]}"#));
    assert!(strict::check_pairing(&v).is_none());
    let i = json!({"input": [{"content": [{"text": "go", "type": "text"}], "type": "user_input"},
                             {"signature": "s", "type": "thought"}, {"arguments": {}, "id": "c1", "name": "bash", "type": "function_call"},
                             {"call_id": "c1", "name": "bash", "result": [{"text": "x", "type": "text"}], "type": "function_result"}],
                   "system_instruction": "S", "tools": [{"name": "bash", "type": "function"}]});
    let v = wire::parse_kind(wire::Kind::GeminiInteractions, i.to_string().as_bytes()).unwrap();
    let roles: Vec<wire::Role> = v.msgs.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        vec![
            wire::Role::System,
            wire::Role::User,
            wire::Role::Assistant,
            wire::Role::Tool
        ]
    );
    assert!(v.msgs[2].has_reasoning && v.msgs[2].call_ids == vec!["c1"]);
    assert_eq!(
        wire::model_from_path("/v1beta/models/gemini%2Dx:streamGenerateContent?alt=sse").as_deref(),
        Some("gemini-x")
    );
    assert_eq!(
        wire::Gemini::from_api_path("/v1beta/models/x:countTokens"),
        None
    );
    assert_eq!(
        Family::from_api_path("/v1beta/models/x:streamGenerateContent"),
        None,
        "Family keeps its three APIs"
    );
}
