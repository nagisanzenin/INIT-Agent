//! Route allowlists and the routing algorithm (kernel/proxy.md §3.5; providers v2 §3.5.2, §3.6: the routes come
//! from the Root's published view when it lists the provider, `{model}` templates, fixed queries). The presets
//! remain the table of a provider the view does not list.

use crate::errors::ProxyError;
use crate::tap::Family;

/// A built-in route table (the fallback when the Root's view does not list the provider).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Deepseek,
    Anthropic,
    Openai,
}

/// One allowlisted (method, upstream path) pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub method: String,
    /// Upstream path without the leading `/`.
    pub path: String,
    pub family: Family,
    pub metered: bool,
    /// The one query string a request on this route may carry (`alt=sse`); `None`: none on a POST, any on a GET.
    pub query: Option<String>,
}

fn r(method: &str, path: &str, family: Family, metered: bool) -> Route {
    Route {
        method: method.into(),
        path: path.into(),
        family,
        metered,
        query: None,
    }
}

impl Route {
    /// Whether `rest` (the path after `/<provider>/`, not decoded) is this route; `Some(model)` for a `{model}`
    /// segment, with `%3A` decoded to `:` (providers v2 §3.5.2: one segment of `[A-Za-z0-9._@-]`).
    pub fn matches(&self, rest: &str) -> Option<Option<String>> {
        if !self.path.contains("{model}") {
            return (self.path == rest).then_some(None);
        }
        let (want, have): (Vec<&str>, Vec<&str>) = (self.path.split('/').collect(), rest.split('/').collect());
        if want.len() != have.len() {
            return None;
        }
        let mut model = None;
        for (w, h) in want.iter().zip(&have) {
            match w.strip_prefix("{model}") {
                None if w == h => {}
                None => return None,
                Some(action) => {
                    let raw = h.strip_suffix(action)?;
                    let m = model_segment(raw)?;
                    if model.replace(m).is_some() {
                        return None;
                    }
                }
            }
        }
        Some(model)
    }
}

/// A `{model}` segment: `[A-Za-z0-9._@-]` and `%3A` (as `:`; the Root's grammar names only the upper-case escape),
/// nothing else, not empty.
fn model_segment(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        if let Some(t) = rest.strip_prefix("%3A") {
            out.push(':');
            rest = t;
        } else if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '-') {
            out.push(c);
            rest = &rest[1..];
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

impl Preset {
    pub fn parse(s: &str) -> Option<Preset> {
        match s {
            "deepseek" => Some(Preset::Deepseek),
            "anthropic" => Some(Preset::Anthropic),
            "openai" => Some(Preset::Openai),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Preset::Deepseek => "deepseek",
            Preset::Anthropic => "anthropic",
            Preset::Openai => "openai",
        }
    }
    /// proxy.md §3.5 "Built-in route tables".
    pub fn routes(self) -> Vec<Route> {
        use Family::*;
        match self {
            Preset::Deepseek => vec![
                r("POST", "chat/completions", OpenAiChat, true),
                r("POST", "beta/chat/completions", OpenAiChat, true),
                r("POST", "responses", OpenAiResponses, true),
                r("POST", "anthropic/v1/messages", Anthropic, true),
                r("GET", "models", None, false),
                r("GET", "user/balance", None, false),
            ],
            Preset::Anthropic => vec![
                r("POST", "v1/messages", Anthropic, true),
                r("POST", "v1/messages/count_tokens", None, false),
                r("GET", "v1/models", None, false),
            ],
            Preset::Openai => vec![
                r("POST", "v1/responses", OpenAiResponses, true),
                r("POST", "v1/chat/completions", OpenAiChat, true),
                r("GET", "v1/models", None, false),
            ],
        }
    }
    /// Which error shape a `none`-family route of this preset uses (§4.2).
    pub fn anthropic_shaped(self) -> bool {
        self == Preset::Anthropic
    }
}

/// `..`, `//`, `%2e`, `%2f` (case-insensitive) anywhere in the path.
pub fn bad_path(p: &str) -> bool {
    let l = p.to_ascii_lowercase();
    l.contains("..") || l.contains("//") || l.contains("%2e") || l.contains("%2f")
}

fn valid_provider_segment(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

/// Where a request goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Routed {
    /// `GET /_init/*`, answered by the proxy.
    Local(String),
    Upstream {
        provider: String,
        /// Upstream path without the leading `/` (e.g. `chat/completions`).
        rest: String,
        /// `/<provider>/<rest>[?query]` on the egress socket.
        egress_path: String,
        route: Route,
        /// The model a `{model}` route's path names (decoded).
        path_model: Option<String>,
    },
}

/// The provider facts `route` needs.
pub trait RouteTable {
    /// `(enabled in kernel config, routes)` of a configured provider.
    fn provider(&self, id: &str) -> Option<(bool, &[Route])>;
    /// Does the Root forward this provider?
    fn root_forwards(&self, id: &str) -> bool;
}

/// proxy.md §3.5 "Routing algorithm". `path` is the request path without the query.
pub fn route(
    method: &str,
    path: &str,
    query: Option<&str>,
    t: &dyn RouteTable,
) -> Result<Routed, ProxyError> {
    if let Some(rest) = path.strip_prefix("/_init/") {
        return Ok(Routed::Local(rest.to_string()));
    }
    let trimmed = path.trim_start_matches('/');
    let Some((pid, rest)) = trimmed.split_once('/') else {
        return Err(ProxyError::new(
            404,
            "route.unknown",
            "no route: expected /<provider_id>/<path>",
        ));
    };
    if !valid_provider_segment(pid) {
        return Err(ProxyError::new(
            404,
            "route.unknown",
            "no route: bad provider id",
        ));
    }
    let Some((enabled, routes)) = t.provider(pid) else {
        return Err(ProxyError::new(
            404,
            "route.unknown_provider",
            format!("unknown provider {pid:?}"),
        ));
    };
    if !enabled || !t.root_forwards(pid) {
        return Err(ProxyError::new(
            503,
            "provider.disabled",
            format!("provider {pid:?} is disabled or not forwarded by the Root"),
        ));
    }
    if bad_path(rest) {
        return Err(ProxyError::new(
            400,
            "route.bad_path",
            "path contains .., //, %2e or %2f",
        ));
    }
    let Some((route, path_model)) = routes
        .iter()
        .filter(|r| r.method == method)
        .find_map(|r| r.matches(rest).map(|m| (r, m)))
    else {
        return Err(ProxyError::new(
            403,
            "route.not_allowed",
            format!("{method} {rest} is not an allowed route of {pid:?}"),
        ));
    };
    let q = query.filter(|q| !q.is_empty());
    match (&route.query, q) {
        (Some(fixed), Some(q)) if fixed == q => {}
        (Some(fixed), _) => {
            return Err(ProxyError::new(
                400,
                "route.query_not_allowed",
                format!("this route takes exactly the query {fixed:?}"),
            ));
        }
        (None, Some(_)) if method == "POST" => {
            return Err(ProxyError::new(
                400,
                "route.query_not_allowed",
                "a query string is not allowed on POST routes",
            ));
        }
        _ => {}
    }
    let egress_path = match q {
        Some(q) => format!("/{pid}/{rest}?{q}"),
        None => format!("/{pid}/{rest}"),
    };
    Ok(Routed::Upstream {
        provider: pid.to_string(),
        rest: rest.to_string(),
        egress_path,
        route: route.clone(),
        path_model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct T(BTreeMap<String, (bool, Vec<Route>)>, Vec<String>);
    impl RouteTable for T {
        fn provider(&self, id: &str) -> Option<(bool, &[Route])> {
            self.0.get(id).map(|(e, r)| (*e, r.as_slice()))
        }
        fn root_forwards(&self, id: &str) -> bool {
            self.1.iter().any(|x| x == id)
        }
    }

    fn table() -> T {
        let mut m = BTreeMap::new();
        m.insert("deepseek".to_string(), (true, Preset::Deepseek.routes()));
        m.insert("anthropic".to_string(), (true, Preset::Anthropic.routes()));
        m.insert("openai".to_string(), (true, Preset::Openai.routes()));
        m.insert("off".to_string(), (false, Preset::Deepseek.routes()));
        T(
            m,
            vec![
                "deepseek".into(),
                "anthropic".into(),
                "openai".into(),
                "off".into(),
            ],
        )
    }

    fn code(r: Result<Routed, ProxyError>) -> (u16, String) {
        let e = r.unwrap_err();
        (e.status, e.code)
    }

    /// Providers v2 §3.5.2 (KP-02): `{model}` and `{model}:<action>` segments, the model's grammar, `%3A`.
    #[test]
    fn kp02_templates() {
        let t = Route { method: "POST".into(), path: "v1beta/models/{model}:streamGenerateContent".into(), family: Family::Gemini, metered: true, query: Some("alt=sse".into()) };
        let m = |rest: &str| t.matches(rest);
        assert_eq!(m("v1beta/models/gemini-4-argon:streamGenerateContent"), Some(Some("gemini-4-argon".into())));
        assert_eq!(m("v1beta/models/us.anthropic.claude@2026%3A1:streamGenerateContent"), Some(Some("us.anthropic.claude@2026:1".into())));
        for bad in ["v1beta/models/a%3ab:streamGenerateContent","v1beta/models/:streamGenerateContent", "v1beta/models/a b:streamGenerateContent", "v1beta/models/a%20b:streamGenerateContent",
            "v1beta/models/a:generateContent", "v1beta/models/a/b:streamGenerateContent", "v1/models/a:streamGenerateContent", "v1beta/models/a"] {
            assert_eq!(m(bad), None, "{bad}");
        }
        let b = Route { path: "model/{model}/converse".into(), ..t.clone() };
        assert_eq!(b.matches("model/anthropic.claude-v2%3A1/converse"), Some(Some("anthropic.claude-v2:1".into())));
        assert_eq!(b.matches("model/x/converse-stream"), None);
        let plain = Route { path: "chat/completions".into(), ..t };
        assert_eq!((plain.matches("chat/completions"), plain.matches("chat/completions/x")), (Some(None), None));
    }

    /// P-01.
    #[test]
    fn p01_routing_table() {
        let t = table();
        for p in [Preset::Deepseek, Preset::Anthropic, Preset::Openai] {
            for rt in p.routes() {
                let path = format!("/{}/{}", p.as_str(), rt.path);
                match route(&rt.method, &path, None, &t).unwrap() {
                    Routed::Upstream {
                        egress_path, route, ..
                    } => {
                        assert_eq!(egress_path, path);
                        assert_eq!(route, rt);
                    }
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(
            route("GET", "/_init/stats", None, &t).unwrap(),
            Routed::Local("stats".into())
        );
        assert_eq!(
            code(route("POST", "/nope/chat/completions", None, &t)),
            (404, "route.unknown_provider".into())
        );
        assert_eq!(
            code(route("POST", "/deepseek", None, &t)),
            (404, "route.unknown".into())
        );
        assert_eq!(
            code(route("GET", "/deepseek/chat/completions", None, &t)),
            (403, "route.not_allowed".into())
        );
        assert_eq!(
            code(route("POST", "/deepseek/v1/files", None, &t)),
            (403, "route.not_allowed".into())
        );
        assert_eq!(
            code(route("POST", "/deepseek/../chat/completions", None, &t)),
            (400, "route.bad_path".into())
        );
        assert_eq!(
            code(route("POST", "/deepseek/%2E%2e/x", None, &t)),
            (400, "route.bad_path".into())
        );
        assert_eq!(
            code(route("POST", "/deepseek/a//b", None, &t)),
            (400, "route.bad_path".into())
        );
        assert_eq!(
            code(route("POST", "/deepseek/chat/completions", Some("a=1"), &t)),
            (400, "route.query_not_allowed".into())
        );
        assert_eq!(
            code(route("POST", "/off/chat/completions", None, &t)),
            (503, "provider.disabled".into())
        );
        match route("GET", "/deepseek/models", Some("x=1"), &t).unwrap() {
            Routed::Upstream { egress_path, .. } => assert_eq!(egress_path, "/deepseek/models?x=1"),
            other => panic!("{other:?}"),
        }
        let mut t2 = table();
        t2.1.retain(|x| x != "openai");
        assert_eq!(
            code(route("POST", "/openai/v1/responses", None, &t2)),
            (503, "provider.disabled".into())
        );
    }
}
