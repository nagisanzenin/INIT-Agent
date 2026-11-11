//! Scopes (lanes), their counters and the observations the gate reads (kernel/proxy.md §3.4, §3.11,
//! §3.12, §4.4 `ScopeSummary`).

use crate::hash;
use crate::money::pusd_to_musd;
use crate::tap::{Family, STR_MAX, TOOL_ARGS_MAX, Usage, capped};
use crate::time::rfc3339_ms;
use crate::types::{Label, ScopeKind, Visibility};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;

/// Per-model use within a scope (§3.12 `ModelUse`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelUse {
    pub requests: u64,
    pub routed: u64,
    pub spent_pusd: u64,
    pub cost_ref_pusd: u64,
}

/// The first metered request of a scope (§3.12 `RequestObs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestObs {
    pub req_id: String,
    pub model: String,
    pub family: Family,
    pub prefix_hash: String,
    pub head_bytes_hash: String,
    pub tools_sha256: String,
    pub session: Option<String>,
    /// `(name, schema_sha256)` in request order.
    pub tools: Vec<(String, String)>,
}

/// §3.12 `Observations`.
#[derive(Clone, Debug, Default)]
pub struct Observations {
    pub first: Option<RequestObs>,
    pub prefix_hashes: Vec<(String, u64)>,
    pub tools_sha256: Vec<(String, u64)>,
    pub models: BTreeSet<String>,
    pub by_model: BTreeMap<String, ModelUse>,
    pub last_req_by_session: BTreeMap<String, String>,
    pub emitted_call_ids: VecDeque<String>,
    /// REV-D K-4: the [`call_key`] of each call the provider's stream emitted without an id (Gemini, Chat
    /// Completions servers), at most 1,024, distinct.
    pub emitted_call_keys: VecDeque<String>,
    pub tool_round_trip: bool,
    pub tool_calls: BTreeMap<String, u64>,
    /// Normalized finish reason and Unix ms.
    pub last_finish: Option<(String, u64)>,
}

fn bump(v: &mut Vec<(String, u64)>, k: &str) {
    match v.iter_mut().find(|x| x.0 == k) {
        Some(x) => x.1 += 1,
        None => v.push((k.to_string(), 1)),
    }
}

/// A call's arguments in one form for both sides of [`call_key`]: the JSON value re-serialized (the kernel's
/// `serde_json` sorts object keys and drops whitespace), `null`, an absent or an empty text as `{}`, text that is no
/// JSON as it is; then cut at [`TOOL_ARGS_MAX`] bytes as the tap cuts what it keeps.
fn canon_args(args: &str) -> String {
    let c = match serde_json::from_str::<Value>(args) {
        Ok(Value::Null) => "{}".to_string(),
        Ok(v) => v.to_string(),
        Err(_) if args.trim().is_empty() => "{}".to_string(),
        Err(_) => args.to_string(),
    };
    capped(&c, TOOL_ARGS_MAX)
}

/// REV-D K-4: the positional key of a tool call that has no id, the same from the provider's stream (the tap's
/// call, at its position among the response's calls) and from a later request (the call in the request's last
/// model turn that a trailing tool result answers, at its position among that turn's calls; request.rs). It binds
/// the wire class, the function name, the position and the arguments, so a result corresponds to an emitted call
/// only when the call it answers is that call. `None` for the families whose calls always carry ids (Anthropic,
/// Responses, Interactions): their round trips go by id only.
pub fn call_key(family: Family, name: &str, pos: usize, args: &str) -> Option<String> {
    let class = match family {
        Family::Gemini => "gemini",
        Family::OpenAiChat | Family::None => "chat",
        Family::Anthropic | Family::OpenAiResponses | Family::GeminiInteractions => return None,
    };
    let name = capped(name, STR_MAX);
    if name.is_empty() {
        return None;
    }
    let canon = json!([class, name, pos, canon_args(args)]).to_string();
    Some(hash::tagged(canon.as_bytes()))
}

impl Observations {
    /// A metered request was admitted. `tool_result_ids`: the call ids its tool results name; `tool_result_keys`:
    /// the [`call_key`]s of the calls its trailing tool results answer (request.rs).
    pub fn on_request(&mut self, obs: RequestObs, tool_result_ids: &[String], tool_result_keys: &[String]) {
        bump(&mut self.prefix_hashes, &obs.prefix_hash);
        bump(&mut self.tools_sha256, &obs.tools_sha256);
        self.models.insert(obs.model.clone());
        if let Some(s) = &obs.session {
            self.last_req_by_session
                .insert(s.clone(), obs.req_id.clone());
        }
        // P-14: only an id or a key the provider's stream emitted on this scope counts.
        if !self.tool_round_trip
            && (tool_result_ids
                .iter()
                .any(|id| self.emitted_call_ids.contains(id))
                || tool_result_keys
                    .iter()
                    .any(|k| self.emitted_call_keys.contains(k)))
        {
            self.tool_round_trip = true;
        }
        if self.first.is_none() {
            self.first = Some(obs);
        }
    }

    /// The response's tool calls (trusted: from the provider stream), in the response's order, of a route of
    /// `family`. A call with an id is recorded by its id; one without, by its [`call_key`] (REV-D K-4).
    pub fn on_tool_calls(&mut self, family: Family, calls: &[crate::tap::ToolCall]) {
        for (pos, c) in calls.iter().enumerate() {
            if !c.id.is_empty() {
                if self.emitted_call_ids.len() >= 1024 {
                    self.emitted_call_ids.pop_front();
                }
                self.emitted_call_ids.push_back(c.id.clone());
            } else if let Some(k) = call_key(family, &c.name, pos, &c.args)
                && !self.emitted_call_keys.contains(&k)
            {
                if self.emitted_call_keys.len() >= 1024 {
                    self.emitted_call_keys.pop_front();
                }
                self.emitted_call_keys.push_back(k);
            }
            *self
                .tool_calls
                .entry(format!("tool/{}", c.name))
                .or_default() += 1;
            if let Some(e) = &c.ext_name {
                *self.tool_calls.entry(format!("ext/{e}")).or_default() += 1;
            }
        }
    }
}

/// A bounded ring of `(unix ms, value)` samples.
#[derive(Clone, Debug, Default)]
pub struct Ring {
    pub cap: usize,
    pub v: VecDeque<(u64, u64)>,
}

impl Ring {
    pub fn new(cap: usize) -> Ring {
        Ring {
            cap: cap.max(1),
            v: VecDeque::new(),
        }
    }
    pub fn push(&mut self, ms: u64, x: u64) {
        if self.v.len() >= self.cap {
            self.v.pop_front();
        }
        self.v.push_back((ms, x));
    }
    /// The `p`-th percentile (0..=100) of the samples at or after `since_ms`, by sorting a copy.
    pub fn pct(&self, p: u64, since_ms: u64) -> Option<u64> {
        let mut xs: Vec<u64> = self
            .v
            .iter()
            .filter(|(t, _)| *t >= since_ms)
            .map(|x| x.1)
            .collect();
        if xs.is_empty() {
            return None;
        }
        xs.sort_unstable();
        let i = ((xs.len() - 1) as u64 * p / 100) as usize;
        Some(xs[i])
    }
    pub fn count_since(&self, since_ms: u64) -> u64 {
        self.v.iter().filter(|(t, _)| *t >= since_ms).count() as u64
    }
}

/// Per-run caps on actuals (m7-design.md §3.1.3, §3.2.8; kernel/gate.md §3.11): set on a gate `run`
/// lane by [`crate::ProxyHandle::set_run_caps`]. Unlike the money cap they use no reservations: after
/// each response the lane adds the observed usage, and once a counter has reached its cap the next
/// request is refused (429, `x-init-cap: turns|tokens_out|tokens_in`). The first request is therefore
/// never refused by the token caps, whatever it would reserve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunCaps {
    /// Requests counted as turns (`x-init-purpose: turn`, or no purpose header: absence cannot
    /// bypass the cap). `probe` and `compaction` requests are not turns.
    pub max_turns: Option<u64>,
    /// Output tokens, reasoning included, summed over the run's responses.
    pub max_output_tokens: Option<u64>,
    /// Input tokens, cached included, summed over the run's responses.
    pub max_input_tokens: Option<u64>,
}

/// The run-cap counters of one lane, updated synchronously when a response ends (before the body can
/// send its next request), so the refusal is exact on actuals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapState {
    pub caps: RunCaps,
    pub turns: u64,
    pub tokens_out: u64,
    pub tokens_in: u64,
}

impl CapState {
    /// The cap that refuses the next request, in the order turns, tokens_out, tokens_in:
    /// `(cap name, limit, counter)`.
    pub fn refusal(&self) -> Option<(&'static str, u64, u64)> {
        let c = &self.caps;
        [
            ("turns", c.max_turns, self.turns),
            ("tokens_out", c.max_output_tokens, self.tokens_out),
            ("tokens_in", c.max_input_tokens, self.tokens_in),
        ]
        .into_iter()
        .find_map(|(n, lim, v)| lim.filter(|l| v >= *l).map(|l| (n, l, v)))
    }
}

/// Whether a request with this `x-init-purpose` counts as a turn for the cap.
pub fn counts_as_turn(purpose: Option<&str>) -> bool {
    !matches!(purpose, Some("probe") | Some("compaction"))
}

/// Mutable per-scope state.
#[derive(Clone, Debug, Default)]
pub struct ScopeState {
    pub requests: u64,
    pub inflight: u32,
    pub errors: u64,
    pub retries: u64,
    pub spent_pusd: u64,
    pub cost_ref_pusd: u64,
    pub usage: Usage,
    pub closed_ms: Option<u64>,
    pub capped: bool,
    pub obs: Observations,
    pub ttft: Ring,
    pub ttfc: Ring,
    pub tps: Ring,
    pub gap: Ring,
    /// `(unix ms, cache read tokens, input tokens)` of requests with usage.
    pub cache: VecDeque<(u64, u64, u64)>,
    pub cache_by_session: BTreeMap<String, (u64, u64)>,
    pub last: Option<Value>,
    pub last_head_hash: Option<String>,
    pub last_session: Option<String>,
    pub last_task: Option<String>,
    /// Per `x-init-session`: when the previous response ended and whether it ended with tool calls.
    pub prev_end: BTreeMap<String, (u64, bool)>,
    /// Per-run caps and their counters (`None`: the lane has no run caps).
    pub run: Option<CapState>,
    /// The first cap that refused a request on this lane: `turns`, `tokens_out`, `tokens_in`, or
    /// `cost` for a money cap (RunRecord v3 `caps_hit`).
    pub caps_hit: Option<&'static str>,
    /// The last served model string a response named (RunRecord v3 `model_served`).
    pub model_served: Option<String>,
}

/// One lane (§3.4).
#[derive(Debug)]
pub struct Scope {
    pub id: String,
    pub kind: ScopeKind,
    pub job_id: Option<String>,
    pub visibility: Visibility,
    pub cap_musd: Option<u64>,
    pub label: Mutex<Label>,
    /// `x-egress-body`: the live body's boot id, or the probe id of a gate lane.
    pub body_id: Mutex<String>,
    pub socket: Option<PathBuf>,
    pub opened_ms: u64,
    pub state: Mutex<ScopeState>,
    /// The body process this lane serves (lane AUTH §5.3): plan routes are forwarded only on its own connections.
    pub body: Mutex<Option<crate::peer::BodyPeer>>,
}

impl Scope {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        kind: ScopeKind,
        job_id: Option<String>,
        visibility: Visibility,
        cap_musd: Option<u64>,
        label: Label,
        socket: Option<PathBuf>,
        ring: usize,
        now_ms: u64,
    ) -> Scope {
        let body_id = socket
            .as_ref()
            .and_then(|p| {
                // probe/<probe_id>/run/proxy.sock → <probe_id>
                let parts: Vec<_> = p
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                let n = parts.len();
                (n >= 3 && parts[n - 2] == "run" && kind.is_gate()).then(|| parts[n - 3].clone())
            })
            .unwrap_or_default();
        Scope {
            id,
            kind,
            job_id,
            visibility,
            cap_musd,
            label: Mutex::new(label),
            body_id: Mutex::new(body_id),
            socket,
            opened_ms: now_ms,
            state: Mutex::new(ScopeState {
                ttft: Ring::new(ring),
                ttfc: Ring::new(ring),
                tps: Ring::new(ring),
                gap: Ring::new(ring),
                ..ScopeState::default()
            }),
            body: Mutex::new(None),
        }
    }

    /// Whether a connection's peer is this lane's body process (lane AUTH §5.3).
    pub fn is_body(&self, peer: Option<&crate::peer::PeerId>) -> bool {
        match (self.body.lock().ok().as_deref_mut().and_then(Option::as_mut), peer) {
            (Some(b), Some(p)) => b.admits(p),
            _ => false,
        }
    }

    pub fn label(&self) -> Label {
        self.label.lock().map(|l| l.clone()).unwrap_or_default()
    }

    /// The lane's state, locked. REV-D K-5 (and KSFIX): poison-tolerant, so a panic elsewhere while the lock was
    /// held neither drops what the lane records (the provider's call ids, `closed_ms`, `inflight`) nor makes what it
    /// shows empty (the summary G2 reads, `/_init/stats`, `tools_usage`, the status cache figure). Every reader and
    /// writer of `state` outside this file's tests goes through it or through server.rs's equally tolerant `lock()`.
    pub fn lock_state(&self) -> std::sync::MutexGuard<'_, ScopeState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `ScopeSummary` (§4.4), ICJ integers only. REV-D K-5: a poisoned lock still gives the lane's state (it was an
    /// empty one: zero requests, no round trip).
    pub fn summary(&self) -> Value {
        let st = self.lock_state().clone();
        let o = &st.obs;
        let first = o.first.as_ref().map(|f| {
            json!({"req_id": f.req_id, "model": f.model, "family": f.family.as_str(), "session": f.session,
                   "prefix_hash": f.prefix_hash, "head_bytes_hash": f.head_bytes_hash, "tools_sha256": f.tools_sha256,
                   "tools": f.tools.iter().map(|(n, s)| json!({"name": n, "schema_sha256": s})).collect::<Vec<_>>()})
        });
        let by_model: serde_json::Map<String, Value> = o
            .by_model
            .iter()
            .map(|(k, m)| {
                (k.clone(), json!({"cost_ref_pusd": m.cost_ref_pusd, "requests": m.requests, "routed": m.routed, "spent_pusd": m.spent_pusd}))
            })
            .collect();
        let (read, total) = st
            .cache
            .iter()
            .fold((0u64, 0u64), |a, x| (a.0 + x.1, a.1 + x.2));
        json!({
            "scope_id": self.id, "kind": self.kind.as_str(), "job_id": self.job_id, "visibility": self.visibility.as_str(),
            "opened": rfc3339_ms(self.opened_ms), "closed": st.closed_ms.map(rfc3339_ms),
            "requests": st.requests, "inflight": st.inflight, "errors": st.errors,
            "spent_pusd": st.spent_pusd, "cost_ref_pusd": st.cost_ref_pusd,
            "usage": serde_json::to_value(st.usage).unwrap_or(Value::Null),
            "cache_permille": (total > 0).then(|| read * 1000 / total),
            "ttft_ms_p50": st.ttft.pct(50, 0), "tps_p50": st.tps.pct(50, 0), "gap_ms_p50": st.gap.pct(50, 0),
            "first": first,
            "prefix_hashes": o.prefix_hashes.iter().map(|(h, n)| json!([h, n])).collect::<Vec<_>>(),
            "tools_sha256s": o.tools_sha256.iter().map(|(h, n)| json!([h, n])).collect::<Vec<_>>(),
            "models": o.models.iter().collect::<Vec<_>>(),
            "by_model": Value::Object(by_model),
            "tool_round_trip": o.tool_round_trip,
            "tool_calls": o.tool_calls,
            "last_req_by_session": o.last_req_by_session,
            "last_finish": o.last_finish.as_ref().map(|(r, t)| json!({"reason": r, "at": rfc3339_ms(*t)})),
            "capped": st.capped,
            "spent_musd": pusd_to_musd(st.spent_pusd),
            "turns": st.run.as_ref().map(|r| r.turns),
            "caps": st.run.as_ref().map(|r| json!({"max_turns": r.caps.max_turns,
                "max_output_tokens": r.caps.max_output_tokens, "max_input_tokens": r.caps.max_input_tokens})),
            "caps_hit": st.caps_hit,
            "model_served": st.model_served,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tap::ToolCall;

    /// P-14: a fabricated call id never sets `tool_round_trip`; an emitted one does.
    #[test]
    fn p14_tool_round_trip() {
        let mut o = Observations::default();
        let obs = |id: &str| RequestObs {
            req_id: id.into(),
            model: "m".into(),
            family: Family::OpenAiChat,
            prefix_hash: "p".into(),
            head_bytes_hash: "h".into(),
            tools_sha256: "t".into(),
            session: Some("s".into()),
            tools: vec![],
        };
        o.on_request(obs("1"), &["call_fake".into()], &[]);
        assert!(!o.tool_round_trip);
        o.on_tool_calls(Family::OpenAiChat, &[ToolCall {
            id: "call_00_x".into(),
            name: "bash".into(),
            args: "{}".into(),
            ext_name: None,
        }]);
        o.on_request(obs("2"), &["call_fake".into()], &[]);
        assert!(!o.tool_round_trip);
        o.on_request(obs("3"), &["call_00_x".into()], &[]);
        assert!(o.tool_round_trip);
        assert_eq!(o.prefix_hashes, vec![("p".to_string(), 3)]);
        assert_eq!(o.first.as_ref().unwrap().req_id, "1");
        assert_eq!(o.tool_calls["tool/bash"], 1);
    }

    fn obs_of(family: Family) -> RequestObs {
        RequestObs {
            req_id: "r".into(),
            model: "m".into(),
            family,
            prefix_hash: "p".into(),
            head_bytes_hash: "h".into(),
            tools_sha256: "t".into(),
            session: None,
            tools: vec![],
        }
    }

    /// The calls the tap reads from one response on a `family` route.
    fn calls_of(family: Family, stream: &str) -> Vec<ToolCall> {
        let mut t = crate::tap::Tap::new(family, true, 1 << 20);
        t.on_bytes(stream.as_bytes(), std::time::Instant::now());
        t.on_end(std::time::Instant::now());
        t.result().tool_calls.clone()
    }

    /// A fresh scope sees the response's `calls`, then a request `body`: its `tool_round_trip`.
    fn round_trip(family: Family, calls: &[ToolCall], body: &Value) -> bool {
        let mut o = Observations::default();
        o.on_tool_calls(family, calls);
        let p = crate::request::parse_with("p", family, &serde_json::to_vec(body).unwrap(), Some("m")).unwrap();
        o.on_request(obs_of(family), &p.tool_result_ids, &p.tool_result_keys);
        o.tool_round_trip
    }

    /// REV-D K-4, Gemini: a call the provider's stream emitted without an id round-trips when a later request's trailing
    /// `functionResponse` answers it (by name and order) in the request's last model turn, where it has the same
    /// position and arguments; never without the emission (P-14), for a fabricated turn, another function, another
    /// position or an earlier turn. With ids, by id only, as before.
    #[test]
    fn k4_gemini_call_without_an_id_round_trips_by_position() {
        let fc = |name: &str, args: Value| json!({"functionCall": {"args": args, "name": name}});
        let parts = || vec![json!({"text": "Looking."}), fc("bash", json!({"command": "ls"})), fc("read", json!({"path": "a"}))];
        let stream = format!("data: {}\n\n", json!({"candidates": [{"content": {"parts": parts(), "role": "model"}, "finishReason": "STOP", "index": 0}]}));
        let calls = calls_of(Family::Gemini, &stream);
        assert_eq!(calls.iter().map(|c| (c.id.as_str(), c.name.as_str())).collect::<Vec<_>>(), [("", "bash"), ("", "read")]);
        let fr = |name: &str| json!({"functionResponse": {"name": name, "response": {"output": "x"}}});
        let body = |turns: &[Value]| {
            let mut c = vec![json!({"parts": [{"text": "list the files"}], "role": "user"})];
            c.extend_from_slice(turns);
            json!({"contents": c})
        };
        let model = |p: Vec<Value>| json!({"parts": p, "role": "model"});
        let user = |p: Vec<Value>| json!({"parts": p, "role": "user"});
        let g = |calls: &[ToolCall], turns: &[Value]| round_trip(Family::Gemini, calls, &body(turns));
        assert!(g(&calls, &[model(parts()), user(vec![fr("bash"), fr("read")])]), "the results of the emitted calls");
        assert!(g(&calls, &[model(parts()), user(vec![fr("read")])]), "one result, matched by name");
        assert!(g(&calls, &[model(parts()), user(vec![fr("read"), fr("bash"), json!({"text": "a steer"})])]), "in another order");
        assert!(!g(&[], &[model(parts()), user(vec![fr("bash"), fr("read")])]), "P-14: no call emitted on the scope");
        let forged = vec![fc("bash", json!({"command": "true"}))];
        assert!(!g(&calls, &[model(forged), user(vec![fr("bash")])]), "a fabricated model turn: other arguments");
        assert!(!g(&calls, &[model(parts()), user(vec![fr("write")])]), "a result for a function the turn did not call");
        let swapped = vec![fc("read", json!({"path": "a"})), fc("bash", json!({"command": "ls"}))];
        assert!(!g(&calls, &[model(swapped), user(vec![fr("bash"), fr("read")])]), "the calls at other positions");
        let later = [model(parts()), user(vec![fr("bash"), fr("read")]), model(vec![json!({"text": "Done."})]), user(vec![json!({"text": "next"})])];
        assert!(!g(&calls, &later), "results of an earlier turn are history");
        // With ids, by id only: a response that names the call without its id does not count; with it, it does.
        let with_id = calls_of(Family::Gemini, &stream.replace(r#""name":"bash""#, r#""id":"fc1","name":"bash""#));
        assert_eq!(with_id[0].id, "fc1");
        assert!(!g(&with_id[..1], &[model(parts()), user(vec![fr("bash")])]));
        let by_id = json!({"functionResponse": {"id": "fc1", "name": "bash", "response": {"output": "x"}}});
        assert!(g(&with_id[..1], &[model(parts()), user(vec![by_id])]));
    }

    /// REV-D K-4, Chat Completions: a call the server streamed without an id (the body then makes one up, which the
    /// proxy never saw) round-trips when a later request's trailing `tool` message answers it through the id the
    /// request's last assistant message gives it, at the same position with the same arguments; not otherwise.
    #[test]
    fn k4_chat_call_without_an_id_round_trips_by_position() {
        let chunk = |delta: Value, finish: Value| format!("data: {}\n\n", json!({"choices": [{"delta": delta, "finish_reason": finish, "index": 0}]}));
        let stream = |id: Option<&str>| {
            let mut tc = json!({"function": {"arguments": "{\"command\": \"ls\"}", "name": "bash"}, "index": 0, "type": "function"});
            if let Some(id) = id {
                tc["id"] = json!(id);
            }
            [chunk(json!({"tool_calls": [tc]}), Value::Null), chunk(json!({}), json!("tool_calls")), "data: [DONE]\n\n".to_string()].concat()
        };
        let calls = calls_of(Family::OpenAiChat, &stream(None));
        assert_eq!((calls.len(), calls[0].id.as_str()), (1, ""));
        let body = |args: &str, call_id: &str, result_id: &str| {
            json!({"messages": [{"content": "S", "role": "system"}, {"content": "list", "role": "user"},
                {"content": "", "role": "assistant", "tool_calls": [{"function": {"arguments": args, "name": "bash"}, "id": call_id, "type": "function"}]},
                {"content": "x", "role": "tool", "tool_call_id": result_id}]})
        };
        let c = |calls: &[ToolCall], b: &Value| round_trip(Family::OpenAiChat, calls, b);
        assert!(c(&calls, &body(r#"{"command":"ls"}"#, "call_0_5f1d2a9b3c4e", "call_0_5f1d2a9b3c4e")), "the body's own id pairs the result");
        assert!(!c(&[], &body(r#"{"command":"ls"}"#, "call_0_5f1d2a9b3c4e", "call_0_5f1d2a9b3c4e")), "P-14: no call emitted");
        assert!(!c(&calls, &body(r#"{"command":"rm -rf /"}"#, "call_0_5f1d2a9b3c4e", "call_0_5f1d2a9b3c4e")), "a fabricated assistant message");
        assert!(!c(&calls, &body(r#"{"command":"ls"}"#, "call_0_5f1d2a9b3c4e", "call_other")), "a result for no call of the turn");
        // With an id, by id only (unchanged).
        let with_id = calls_of(Family::OpenAiChat, &stream(Some("call_1")));
        assert!(!c(&with_id, &body(r#"{"command":"ls"}"#, "call_0_5f1d2a9b3c4e", "call_0_5f1d2a9b3c4e")));
        assert!(c(&with_id, &body(r#"{"command":"ls"}"#, "call_1", "call_1")));
        // The families whose calls always carry ids have no keys.
        assert_eq!(call_key(Family::Anthropic, "bash", 0, "{}"), None);
        assert_eq!(call_key(Family::OpenAiResponses, "bash", 0, "{}"), None);
        assert_eq!(call_key(Family::GeminiInteractions, "bash", 0, "{}"), None);
        assert_ne!(call_key(Family::Gemini, "bash", 0, "{}"), call_key(Family::OpenAiChat, "bash", 0, "{}"));
        assert_eq!(call_key(Family::Gemini, "bash", 0, ""), call_key(Family::Gemini, "bash", 0, "null"), "no arguments");
        let long = format!("{{\"text\":\"{}\"}}", "y".repeat(5000));
        let cut = capped(&serde_json::from_str::<Value>(&long).unwrap().to_string(), TOOL_ARGS_MAX);
        assert_eq!(call_key(Family::Gemini, "w", 0, &long), call_key(Family::Gemini, "w", 0, &cut), "the tap keeps 4 KiB");
    }

    /// KSFIX (REV-D K-5, the remaining sites): a poisoned scope lock still gives the lane's state to read and to write
    /// through [`Scope::lock_state`]; and outside the tests no code of the crate takes `state.lock()` raw (each site that
    /// did, `close_scope`'s `closed_ms`, the status cache figure, `tools_usage`, `Ctx`'s `Drop` and `/_init/stats`,
    /// now goes through it), so a site cannot slip back to `if let Ok(..)` unseen.
    #[test]
    fn ksfix_scope_state_is_poison_tolerant_everywhere() {
        let s = Scope::new("live".into(), ScopeKind::Live, None, Visibility::Agent, None, Label::default(), None, 8, 0);
        s.lock_state().requests = 3;
        let poison = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = s.state.lock().unwrap();
            panic!("a panic while the scope lock is held (test)");
        }));
        assert!(poison.is_err() && s.state.is_poisoned());
        s.lock_state().closed_ms = Some(7);
        s.lock_state().obs.tool_calls.insert("tool/bash".into(), 1);
        let st = s.lock_state().clone();
        assert_eq!((st.requests, st.closed_ms, st.obs.tool_calls.get("tool/bash").copied()), (3, Some(7), Some(1)));
        assert_eq!(s.summary()["requests"], 3);
        let code = |src: &'static str| src.split("\n#[cfg(test)]\nmod tests").next().unwrap_or("");
        // Every source file of the crate (src/ has no subdirectories).
        for (file, src, allowed) in [
            ("budget.rs", include_str!("budget.rs"), 0),
            ("config.rs", include_str!("config.rs"), 0),
            ("egress.rs", include_str!("egress.rs"), 0),
            ("errors.rs", include_str!("errors.rs"), 0),
            ("hash.rs", include_str!("hash.rs"), 0),
            ("lib.rs", include_str!("lib.rs"), 0),
            ("money.rs", include_str!("money.rs"), 0),
            ("peer.rs", include_str!("peer.rs"), 0),
            ("pricing.rs", include_str!("pricing.rs"), 0),
            ("request.rs", include_str!("request.rs"), 0),
            ("routes.rs", include_str!("routes.rs"), 0),
            ("scope.rs", include_str!("scope.rs"), 1),
            ("server.rs", include_str!("server.rs"), 0),
            ("stats.rs", include_str!("stats.rs"), 0),
            ("tap.rs", include_str!("tap.rs"), 0),
            ("time.rs", include_str!("time.rs"), 0),
            ("trace.rs", include_str!("trace.rs"), 0),
            ("types.rs", include_str!("types.rs"), 0),
            ("view.rs", include_str!("view.rs"), 0),
        ] {
            assert_eq!(code(src).matches("state.lock()").count(), allowed, "{file}: a raw `state.lock()` outside `Scope::lock_state`");
        }
    }

    /// M7-G07 (unit): caps refuse only once a counter has reached its cap, in the order turns,
    /// tokens_out, tokens_in; a fresh lane is never refused.
    #[test]
    fn m7_g07_cap_state_refusal() {
        let caps = RunCaps { max_turns: Some(12), max_output_tokens: Some(24_000), max_input_tokens: Some(400_000) };
        let mut c = CapState { caps, ..CapState::default() };
        assert_eq!(c.refusal(), None);
        c.turns = 11;
        c.tokens_out = 23_999;
        assert_eq!(c.refusal(), None);
        c.turns = 12;
        assert_eq!(c.refusal(), Some(("turns", 12, 12)));
        c.turns = 3;
        c.tokens_out = 24_000;
        c.tokens_in = 500_000;
        assert_eq!(c.refusal(), Some(("tokens_out", 24_000, 24_000)));
        c.tokens_out = 0;
        assert_eq!(c.refusal(), Some(("tokens_in", 400_000, 500_000)));
        assert_eq!(CapState::default().refusal(), None);
        assert!(counts_as_turn(Some("turn")) && counts_as_turn(None));
        assert!(!counts_as_turn(Some("probe")) && !counts_as_turn(Some("compaction")));
    }

    #[test]
    fn ring_percentiles() {
        let mut r = Ring::new(4);
        for (t, x) in [(1, 10), (2, 20), (3, 30), (4, 40), (5, 50)] {
            r.push(t, x);
        }
        assert_eq!(r.v.len(), 4);
        assert_eq!(r.pct(50, 0), Some(30));
        assert_eq!(r.pct(90, 4), Some(40));
        assert_eq!(r.count_since(4), 2);
    }

    #[test]
    fn probe_id_from_socket() {
        let s = Scope::new(
            "j-000001/probe-c".into(),
            ScopeKind::Probe,
            Some("j-000001".into()),
            Visibility::Agent,
            Some(1),
            Label::default(),
            Some(PathBuf::from("/h/probe/0123456789ab/run/proxy.sock")),
            8,
            0,
        );
        assert_eq!(*s.body_id.lock().unwrap(), "0123456789ab");
        assert_eq!(s.summary()["kind"], "probe");
    }
}
