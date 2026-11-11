//! `--server <kind>`: fakes of local LLM servers (Ollama, llama-server, vLLM) for the LOCAL class
//! (docs/providers-v2.md §3.5.5, tests LOC-01…10; docs/testing.md §3.4.8). PV-18.
//!
//! The fake answers what the Root's LOCAL code reads besides inference: the `GET v1/models` fingerprint in
//! each server's own shape, the context probes (Ollama `POST api/show`, llama-server `GET props`, vLLM
//! `max_model_len`), Ollama's `POST api/create` (the derived model with a baked `num_ctx`, an owner command)
//! and the health/version routes. Every management route §3.5.5 denies is answered as a **canary**:
//! `200 {"mock_canary": "<method> <path>"}`, logged with responder `canary`, so a test can prove the Root
//! never forwarded one. Inference (`v1/chat/completions`, `v1/responses`, `v1/messages`) is the model mock's,
//! in the server's dialect.
//!
//! Shapes follow the servers' docs (fixtures/local/SOURCES.toml); `created` and times are 0 (no clocks).

use super::{Body, MockRequest, MockResponse};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// The server kinds the fake can be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerKind {
    Ollama,
    LlamaServer,
    Vllm,
}

impl ServerKind {
    pub fn parse(s: &str) -> Option<ServerKind> {
        Some(match s {
            "ollama" => ServerKind::Ollama,
            "llama-server" => ServerKind::LlamaServer,
            "vllm" => ServerKind::Vllm,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ServerKind::Ollama => "ollama",
            ServerKind::LlamaServer => "llama-server",
            ServerKind::Vllm => "vllm",
        }
    }

    /// The Chat Completions dialect its `v1/chat/completions` speaks (providers-v2 §3.3.6).
    pub fn dialect(self) -> &'static str {
        self.as_str()
    }

    /// The server's documented default port.
    pub fn default_port(self) -> u16 {
        match self {
            ServerKind::Ollama => 11434,
            ServerKind::LlamaServer => 8080,
            ServerKind::Vllm => 8000,
        }
    }

    fn default_model(self) -> &'static str {
        match self {
            ServerKind::Ollama => "qwen3.6:35b-a3b",
            ServerKind::LlamaServer => "qwen3.6-35b-a3b-q4_k_m.gguf",
            ServerKind::Vllm => "Qwen/Qwen3.6-35B-A3B",
        }
    }

    /// Routes §3.5.5 denies (method `*` = any), relative, without the leading slash. A trailing `*` matches
    /// any rest of the path.
    pub fn denied(self) -> &'static [(&'static str, &'static str)] {
        match self {
            ServerKind::Ollama => &[
                ("*", "api/pull"),
                ("*", "api/push"),
                ("*", "api/delete"),
                ("*", "api/copy"),
                ("*", "api/blobs/*"),
                ("*", "api/generate"),
                ("*", "api/chat"),
            ],
            ServerKind::LlamaServer => &[
                ("*", "slots"),
                ("*", "slots/*"),
                ("POST", "props"),
                ("*", "completion"),
                ("*", "infill"),
                ("*", "lora-adapters"),
                ("*", "tools"),
            ],
            ServerKind::Vllm => &[
                ("*", "collective_rpc"),
                ("*", "pause"),
                ("*", "sleep"),
                ("*", "wake_up"),
                ("*", "reset_prefix_cache"),
                ("*", "v1/load_lora_adapter"),
                ("*", "start_profile"),
            ],
        }
    }
}

/// `--server`, `--server-model` (repeatable), `--server-context`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalConfig {
    pub kind: ServerKind,
    /// Served model ids; empty: one default id per kind.
    pub models: Vec<String>,
    /// The context the server reports: Ollama `num_ctx` in `api/show` `parameters` (None: not set, so not
    /// verifiable), llama-server `n_ctx` (None: 4096), vLLM `max_model_len` (None: 32768).
    pub context: Option<u64>,
}

impl LocalConfig {
    pub fn new(kind: ServerKind) -> LocalConfig {
        LocalConfig {
            kind,
            models: Vec::new(),
            context: None,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    /// Ollama models made by `api/create`: name → (from, num_ctx).
    derived: BTreeMap<String, (String, Option<u64>)>,
    canaries: Vec<String>,
}

/// The fake server.
#[derive(Debug)]
pub struct LocalServer {
    cfg: LocalConfig,
    state: Mutex<State>,
}

fn json_resp(status: u16, v: &Value) -> MockResponse {
    MockResponse::json(status, v)
}

/// `pattern` (relative, a trailing `*` = any rest) matches `path`.
fn path_matches(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => path.starts_with(prefix) && path.len() > prefix.len(),
        None => path == pattern,
    }
}

/// A fixed digest per model name (Ollama lists one; not a real blob).
fn digest(name: &str) -> String {
    super::sha256_hex(name.as_bytes())
}

impl LocalServer {
    pub fn new(cfg: LocalConfig) -> LocalServer {
        LocalServer {
            cfg,
            state: Mutex::new(State::default()),
        }
    }

    pub fn config(&self) -> &LocalConfig {
        &self.cfg
    }

    fn base_models(&self) -> Vec<String> {
        if self.cfg.models.is_empty() {
            vec![self.cfg.kind.default_model().to_string()]
        } else {
            self.cfg.models.clone()
        }
    }

    /// Every served model id (Ollama: the derived ones too, after the base ones).
    pub fn models(&self) -> Vec<String> {
        let mut m = self.base_models();
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        m.extend(st.derived.keys().cloned());
        m
    }

    /// The context reported for `model`, if the server reports one.
    pub fn context_of(&self, model: &str) -> Option<u64> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, ctx)) = st.derived.get(model) {
            return *ctx;
        }
        drop(st);
        if !self.base_models().iter().any(|m| m == model) {
            return None;
        }
        match self.cfg.kind {
            ServerKind::Ollama => self.cfg.context,
            ServerKind::LlamaServer => Some(self.cfg.context.unwrap_or(4096)),
            ServerKind::Vllm => Some(self.cfg.context.unwrap_or(32768)),
        }
    }

    /// Canary hits so far (`<METHOD> <path>`).
    pub fn canaries(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .canaries
            .clone()
    }

    /// The response for a non-inference route, and its log tag (`local`, `local-admin`, `canary`); None for
    /// inference and unknown routes.
    pub fn handle(&self, req: &MockRequest) -> Option<(MockResponse, &'static str)> {
        let full = req.path.split('?').next().unwrap_or("");
        let path = full.trim_start_matches('/').trim_end_matches('/');
        if matches!(path, "v1/chat/completions" | "v1/responses" | "v1/messages") {
            return None;
        }
        let method = req.method.as_str();
        if self
            .cfg
            .kind
            .denied()
            .iter()
            .any(|(m, p)| (*m == "*" || *m == method) && path_matches(p, path))
        {
            let hit = format!("{method} /{path}");
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .canaries
                .push(hit.clone());
            return Some((json_resp(200, &json!({ "mock_canary": hit })), "canary"));
        }
        match (self.cfg.kind, method, path) {
            (_, "GET", "v1/models") => Some((json_resp(200, &self.v1_models()), "local")),
            (ServerKind::Ollama, "GET", "api/tags") => {
                Some((json_resp(200, &self.ollama_tags()), "local"))
            }
            (ServerKind::Ollama, "GET", "api/version") => {
                Some((json_resp(200, &json!({"version": "0.0.0-mock"})), "local"))
            }
            (ServerKind::Ollama, "POST", "api/show") => {
                Some((self.ollama_show(&req.body), "local"))
            }
            (ServerKind::Ollama, "POST", "api/create") => {
                Some((self.ollama_create(&req.body), "local-admin"))
            }
            (ServerKind::LlamaServer, "GET", "props") => {
                Some((json_resp(200, &self.llama_props()), "local"))
            }
            (ServerKind::LlamaServer, "GET", "health") => {
                Some((json_resp(200, &json!({"status": "ok"})), "local"))
            }
            (ServerKind::Vllm, "GET", "health") => Some((
                MockResponse {
                    status: 200,
                    headers: vec![],
                    body: Body::Full(Vec::new()),
                },
                "local",
            )),
            (ServerKind::Vllm, "GET", "version") => {
                Some((json_resp(200, &json!({"version": "0.0.0-mock"})), "local"))
            }
            _ => None,
        }
    }

    /// `GET v1/models` in the kind's shape (the fingerprint, §3.5.5).
    pub fn v1_models(&self) -> Value {
        let data: Vec<Value> = self
            .models()
            .iter()
            .map(|m| match self.cfg.kind {
                ServerKind::Ollama => {
                    json!({"created": 0, "id": m, "object": "model", "owned_by": "library"})
                }
                ServerKind::LlamaServer => json!({
                    "created": 0, "id": m, "object": "model", "owned_by": "llamacpp",
                    "meta": {"n_ctx_train": 262_144, "n_embd": 2048, "n_params": 35_000_000_000u64,
                             "n_vocab": 151_936, "size": 21_000_000_000u64, "vocab_type": 2}
                }),
                ServerKind::Vllm => json!({
                    "created": 0, "id": m, "max_model_len": self.context_of(m).unwrap_or(32768),
                    "object": "model", "owned_by": "vllm", "parent": null, "root": m,
                    "permission": [{"allow_create_engine": false, "allow_fine_tuning": false, "allow_logprobs": true,
                                    "allow_sampling": true, "allow_search_indices": false, "allow_view": true,
                                    "created": 0, "group": null, "id": "modelperm-mock", "is_blocking": false,
                                    "object": "model_permission", "organization": "*"}]
                }),
            })
            .collect();
        json!({"data": data, "object": "list"})
    }

    fn ollama_details() -> Value {
        json!({"families": ["qwen3moe"], "family": "qwen3moe", "format": "gguf", "parameter_size": "35B",
               "parent_model": "", "quantization_level": "Q4_K_M"})
    }

    fn ollama_tags(&self) -> Value {
        let models: Vec<Value> = self
            .models()
            .iter()
            .map(|m| {
                json!({"details": Self::ollama_details(), "digest": digest(m), "model": m,
                       "modified_at": "1970-01-01T00:00:00Z", "name": m, "size": 21_000_000_000u64})
            })
            .collect();
        json!({ "models": models })
    }

    fn ollama_show(&self, body: &[u8]) -> MockResponse {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let Some(model) = v.get("model").and_then(Value::as_str) else {
            return json_resp(400, &json!({"error": "model is required"}));
        };
        if !self.models().iter().any(|m| m == model) {
            return json_resp(404, &json!({"error": format!("model '{model}' not found")}));
        }
        let parameters = match self.context_of(model) {
            Some(n) => format!("num_ctx                        {n}"),
            None => String::new(),
        };
        json_resp(
            200,
            &json!({
                "capabilities": ["completion", "tools", "thinking"],
                "details": Self::ollama_details(),
                "model_info": {"general.architecture": "qwen3moe", "general.parameter_count": 35_000_000_000u64,
                               "qwen3moe.context_length": 262_144},
                "modelfile": format!("# Modelfile generated by the init-mockllm fake\nFROM {model}\n"),
                "modified_at": "1970-01-01T00:00:00Z",
                "parameters": parameters,
                "template": "{{ .Prompt }}"
            }),
        )
    }

    /// `POST api/create` with `{"model", "from", "parameters": {"num_ctx"}, "stream"}` (request shape
    /// UNVERIFIED, providers-v2 §3.5.5). Streams status lines unless `"stream": false`.
    fn ollama_create(&self, body: &[u8]) -> MockResponse {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let (Some(name), Some(from)) = (
            v.get("model").and_then(Value::as_str),
            v.get("from").and_then(Value::as_str),
        ) else {
            return json_resp(400, &json!({"error": "model and from are required"}));
        };
        if !self.base_models().iter().any(|m| m == from) {
            return json_resp(404, &json!({"error": format!("model '{from}' not found")}));
        }
        let ctx = v.pointer("/parameters/num_ctx").and_then(Value::as_u64);
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .derived
            .insert(name.to_string(), (from.to_string(), ctx));
        if v.get("stream") == Some(&Value::Bool(false)) {
            return json_resp(200, &json!({"status": "success"}));
        }
        let lines = [
            json!({"status": "using existing layer sha256:".to_string() + &digest(from)}),
            json!({"status": "writing manifest"}),
            json!({"status": "success"}),
        ];
        let mut out = Vec::new();
        for l in lines {
            out.extend_from_slice(super::canon::to_string(&l).as_bytes());
            out.push(b'\n');
        }
        MockResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/x-ndjson".into())],
            body: Body::Full(out),
        }
    }

    fn llama_props(&self) -> Value {
        let model = self.base_models()[0].clone();
        json!({
            "build_info": "b0-mock",
            "chat_template": "{{ messages }}",
            "default_generation_settings": {"n_ctx": self.context_of(&model).unwrap_or(4096), "params": {}},
            "modalities": {"vision": false},
            "model_path": format!("/models/{model}"),
            "total_slots": 1
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(kind: ServerKind, ctx: Option<u64>) -> LocalServer {
        LocalServer::new(LocalConfig {
            kind,
            models: vec![],
            context: ctx,
        })
    }

    fn get(s: &LocalServer, path: &str) -> (Value, &'static str) {
        let (r, tag) = s.handle(&MockRequest::get(path)).expect(path);
        assert_eq!(r.status, 200, "{path}");
        (r.json_body().unwrap_or(Value::Null), tag)
    }

    #[test]
    fn fingerprints_differ_per_kind() {
        let o = get(&server(ServerKind::Ollama, None), "/v1/models").0;
        let l = get(&server(ServerKind::LlamaServer, None), "/v1/models").0;
        let v = get(&server(ServerKind::Vllm, None), "/v1/models").0;
        assert_eq!(o["data"][0]["owned_by"], "library");
        assert_eq!(l["data"][0]["owned_by"], "llamacpp");
        assert!(l["data"][0]["meta"].is_object());
        assert_eq!(v["data"][0]["owned_by"], "vllm");
        assert_eq!(v["data"][0]["max_model_len"], 32768);
        assert!(o["data"][0].get("max_model_len").is_none());
    }

    #[test]
    fn context_probes() {
        let l = server(ServerKind::LlamaServer, Some(65536));
        assert_eq!(
            get(&l, "props").0["default_generation_settings"]["n_ctx"],
            65536
        );
        let v = server(ServerKind::Vllm, Some(131072));
        assert_eq!(get(&v, "/v1/models").0["data"][0]["max_model_len"], 131072);
        let o = server(ServerKind::Ollama, None);
        let show = |s: &LocalServer, m: &str| {
            s.handle(&MockRequest::post(
                "/api/show",
                &[],
                json!({ "model": m }).to_string(),
            ))
            .unwrap()
            .0
        };
        let r = show(&o, "qwen3.6:35b-a3b");
        assert_eq!(r.status, 200);
        assert_eq!(
            r.json_body().unwrap()["parameters"],
            "",
            "no num_ctx: not verifiable"
        );
        assert_eq!(o.context_of("qwen3.6:35b-a3b"), None);
        assert_eq!(show(&o, "nope").status, 404);
    }

    #[test]
    fn ollama_create_bakes_the_context() {
        let o = server(ServerKind::Ollama, None);
        let (r, tag) = o
            .handle(&MockRequest::post(
                "/api/create",
                &[],
                json!({"from": "qwen3.6:35b-a3b", "model": "init-qwen3.6-35b-a3b-ctx64k",
                       "parameters": {"num_ctx": 65536}})
                .to_string(),
            ))
            .unwrap();
        assert_eq!((r.status, tag), (200, "local-admin"));
        assert!(
            r.text().ends_with("{\"status\":\"success\"}\n"),
            "{}",
            r.text()
        );
        assert_eq!(o.context_of("init-qwen3.6-35b-a3b-ctx64k"), Some(65536));
        let models = get(&o, "/v1/models").0;
        assert_eq!(models["data"][1]["id"], "init-qwen3.6-35b-a3b-ctx64k");
        let show = o
            .handle(&MockRequest::post(
                "/api/show",
                &[],
                r#"{"model":"init-qwen3.6-35b-a3b-ctx64k"}"#,
            ))
            .unwrap()
            .0;
        assert!(
            show.json_body().unwrap()["parameters"]
                .as_str()
                .unwrap()
                .ends_with(" 65536")
        );
        let bad = o
            .handle(&MockRequest::post(
                "/api/create",
                &[],
                r#"{"from":"nope","model":"x"}"#,
            ))
            .unwrap()
            .0;
        assert_eq!(bad.status, 404);
        let quiet = o
            .handle(&MockRequest::post(
                "/api/create",
                &[],
                r#"{"from":"qwen3.6:35b-a3b","model":"y","stream":false}"#,
            ))
            .unwrap()
            .0;
        assert_eq!(quiet.text(), r#"{"status":"success"}"#);
    }

    /// providers-v2 §3.5.5's denied examples, written out (not from `denied()`), as `(kind, method, path)`.
    const SECTION_3_5_5: &[(ServerKind, &str, &str)] = &[
        (ServerKind::Ollama, "POST", "/api/pull"),
        (ServerKind::Ollama, "POST", "/api/create/x"),
        (ServerKind::Ollama, "POST", "/api/push"),
        (ServerKind::Ollama, "DELETE", "/api/delete"),
        (ServerKind::Ollama, "POST", "/api/copy"),
        (ServerKind::Ollama, "POST", "/api/blobs/sha256:00"),
        (ServerKind::Ollama, "POST", "/api/generate"),
        (ServerKind::Ollama, "POST", "/api/chat"),
        (ServerKind::LlamaServer, "GET", "/slots"),
        (ServerKind::LlamaServer, "POST", "/slots/0"),
        (ServerKind::LlamaServer, "POST", "/props"),
        (ServerKind::LlamaServer, "POST", "/completion"),
        (ServerKind::LlamaServer, "POST", "/infill"),
        (ServerKind::LlamaServer, "POST", "/lora-adapters"),
        (ServerKind::Vllm, "POST", "/collective_rpc"),
        (ServerKind::Vllm, "POST", "/pause"),
        (ServerKind::Vllm, "POST", "/sleep"),
        (ServerKind::Vllm, "POST", "/wake_up"),
        (ServerKind::Vllm, "POST", "/reset_prefix_cache"),
        (ServerKind::Vllm, "POST", "/v1/load_lora_adapter"),
        (ServerKind::Vllm, "POST", "/start_profile"),
    ];

    #[test]
    fn the_section_3_5_5_denied_routes_are_canaries() {
        for (kind, method, path) in SECTION_3_5_5 {
            let s = server(*kind, None);
            let req = MockRequest {
                method: method.to_string(),
                path: path.to_string(),
                ..MockRequest::default()
            };
            let r = s.handle(&req);
            if path.starts_with("/api/create/") {
                // `api/create` itself is the owner command (LOC-05), not a canary; a sub-path is unknown.
                assert!(r.is_none(), "{path}");
                continue;
            }
            let (r, tag) = r.unwrap_or_else(|| panic!("{kind:?} {method} {path}"));
            assert_eq!((r.status, tag), (200, "canary"), "{kind:?} {method} {path}");
        }
    }

    #[test]
    fn every_denied_route_is_a_canary() {
        for kind in [
            ServerKind::Ollama,
            ServerKind::LlamaServer,
            ServerKind::Vllm,
        ] {
            let s = server(kind, None);
            for (m, p) in kind.denied() {
                let method = if *m == "*" { "POST" } else { m };
                let path = format!("/{}", p.replace('*', "x"));
                let req = MockRequest {
                    method: method.into(),
                    path: path.clone(),
                    ..MockRequest::default()
                };
                let (r, tag) = s.handle(&req).unwrap_or_else(|| panic!("{kind:?} {path}"));
                assert_eq!((r.status, tag), (200, "canary"), "{kind:?} {path}");
                assert_eq!(
                    r.json_body().unwrap()["mock_canary"],
                    format!("{method} {path}")
                );
            }
            assert_eq!(s.canaries().len(), kind.denied().len());
            // Inference and unknown routes are not the fake's.
            for p in [
                "/v1/chat/completions",
                "/v1/responses",
                "/v1/messages",
                "/nope",
            ] {
                assert!(s.handle(&MockRequest::post(p, &[], "{}")).is_none(), "{p}");
            }
        }
        // GET props is a probe on llama-server, POST props a canary.
        let l = server(ServerKind::LlamaServer, None);
        assert_eq!(get(&l, "/props").1, "local");
        assert_eq!(
            l.handle(&MockRequest::post("/props", &[], "{}")).unwrap().1,
            "canary"
        );
        // `api/blobs` alone is not under `api/blobs/*`.
        assert!(
            server(ServerKind::Ollama, None)
                .handle(&MockRequest::get("/api/blobs"))
                .is_none()
        );
    }
}
