//! Providers v2 (PV-01; docs/root/catalog.md, providers-v2.md §3.2): the model catalog the Root meters with. The
//! source is `root/catalog/models.toml`, built in; the owner may apply a newer signed one (`update.rs`). `load` checks
//! CAT-1…16 and compiles money to integer µUSD per 1M tokens (`price.rs` resolves it); `view` is the zone's read-only
//! copy, `INIT_HOME/root/catalog.json`. Nothing here reads a path the zone can write.

pub mod floors;
pub mod price;
mod update;
#[cfg(test)]
pub(crate) mod tests;

pub use update::{apply_req, approve_req, cli, status, status_req};

use crate::util::{self, icj, parse_rfc3339, rfc3339};
use price::{Calendar, Era, Prices, Rate, Schedule, Tier, Win};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The catalog this Root release carries (PV-02 writes it, PV-03 verifies it).
pub const EMBEDDED: &str = include_str!("../../../../catalog/models.toml");
/// The wire apis a route may name, and those this Root build has a usage parser for (§3.5.7; PV-04 adds the rest).
const APIS: [&str; 6] = ["chat_completions", "responses", "messages", "gemini_generate", "gemini_interactions", "converse"];
pub const PARSED: [&str; 4] = ["chat_completions", "responses", "messages", "gemini_generate"];
/// The ToS denylist (§3.4.7): host, path prefix, reason. `api.anthropic.com` is denied with an OAuth kind.
/// Verdicts as lane D re-read them on 2026-11-02 (build/status/lanes-060/D-verdicts.md).
pub const DENY: [(&str, &str, &str); 12] = [("chatgpt.com", "backend-api/", "the ChatGPT backend (PROHIBITED)"),
    ("api.z.ai", "api/coding/", "the GLM Coding Plan (PROHIBITED)"), ("coding-intl.dashscope.aliyuncs.com", "", "the Alibaba Coding Plan (GRAY)"),
    ("coding.dashscope.aliyuncs.com", "", "the Alibaba Coding Plan (GRAY)"), ("api.kimi.com", "coding/", "Kimi Code (GRAY)"),
    ("api.kimi.ai", "coding/", "Kimi Code (GRAY)"), ("api.githubcopilot.com", "", "GitHub Copilot (GRAY)"),
    ("api.individual.githubcopilot.com", "", "GitHub Copilot (GRAY)"), ("api.business.githubcopilot.com", "", "GitHub Copilot (GRAY)"),
    ("api.enterprise.githubcopilot.com", "", "GitHub Copilot (GRAY)"), ("api.github.com", "copilot_internal/", "the Copilot token exchange (GRAY)"),
    ("cloudcode-pa.googleapis.com", "", "the Gemini CLI login (PROHIBITED)")];
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// v0.6.0: INIT's default effort for the six models v0.5.6 shipped, whatever the vendor's `default_effort` in the row
/// says. With no `effort` line, v0.5.6 ran each at its body table's default (the kernel sent no effort): DeepSeek, Opus
/// and Sonnet 5.5 at high, the two OpenAI models at medium (gpt-6.1-sol was qualified live there). An upgrade must not
/// change how an install runs (quality, cost, the qualified request), so these rows keep those defaults in every view
/// the Root reads and publishes (the body runs the published row's default). Lane D's vendor default for
/// claude-opus-5-5 is medium. A model not listed here takes its row's own default. The catalog has one `default_effort`
/// field, which is the vendor's, so INIT's own default for these rows lives here, in one place.
pub const INIT_DEFAULT_EFFORT: [(&str, &str); 6] = [("deepseek/deepseek-flash", "high"), ("deepseek/deepseek-v4-pro", "high"),
    ("anthropic/claude-opus-5-5", "high"), ("anthropic/claude-sonnet-5-5", "high"), ("openai/gpt-6.1-sol", "medium"),
    ("openai/gpt-6-astra", "medium")];

// ------------------------------------------------------------------------------------------------
// The file (§3.2.2, §4.1)
// ------------------------------------------------------------------------------------------------

// One struct per table of the file; `deny_unknown_fields` makes any other key a CAT-1 error. Absent optional keys
// take the defaults CAT.md lists (build/status/lanes-060).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Src {
    schema: i64, version: String, verified_through: String,
    #[serde(default)] calendars: BTreeMap<String, CalSrc>,
    #[serde(default)] schedules: BTreeMap<String, SchedSrc>,
    #[serde(default)] providers: BTreeMap<String, ProvSrc>,
    #[serde(default)] models: BTreeMap<String, ModelSrc>,
    #[serde(default)] server_kinds: BTreeMap<String, KindSrc>,
    local_recommendations: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CalSrc {
    tz: String, known_through: String, #[serde(default)] dates: Vec<String>, #[serde(default)] workdays: Vec<String>,
    source_url: String, verified_date: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WinSrc { days: String, from: String, to: String, #[serde(rename = "use")] use_: String }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SchedSrc {
    tz: String, default: String, #[serde(default)] windows: Vec<WinSrc>, holiday_window: Option<String>, dearest: String,
    cheap: Option<String>, margin_s: Option<i64>, doubt_calendar: Option<String>, source_url: String, verified_date: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteSrc {
    method: String, path: String, api: Option<String>, meter: String, dialect: Option<String>, query: Option<String>,
    #[serde(default)] balance: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProvSrc {
    display: Option<String>, kind: String, host: Option<String>,
    #[serde(default)] host_by_param: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)] base_path: String, #[serde(default)] params: Vec<String>, #[serde(default)] auth: Vec<String>,
    key_hint: Option<String>, dialect: Option<String>, default_model: Option<String>, tos: String,
    /// The AWS service name `aws_sigv4` signs with (PV-15a): `bedrock-mantle`, `bedrock`.
    sigv4_service: Option<String>,
    #[serde(default)] routes: Vec<RouteSrc>, #[serde(default)] geo: BTreeMap<String, String>, account_fee_permille: Option<u64>,
    oauth: Option<toml::Table>, source_url: Option<String>, verified_date: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KindSrc {
    default_port: u16, dialect: String, #[serde(default)] apis: Vec<String>,
    #[allow(dead_code)] // LOCAL (PV-16): Root-internal probes, never published
    ctx_probe: Option<toml::Table>,
    #[allow(dead_code)]
    fingerprint: Option<toml::Table>,
}

/// A price block: the four keys every level of a price may carry.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    input: Option<String>, cached_input: Option<String>, output: Option<String>, #[serde(default)] cache_write: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TierSrc {
    above_prompt_tokens: u64, measure: Option<String>, whole_request: Option<bool>,
    input: Option<String>, cached_input: Option<String>, output: Option<String>, #[serde(default)] cache_write: BTreeMap<String, String>,
    #[serde(default)] windows: BTreeMap<String, Block>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeSrc {
    effective: String,
    input: Option<String>, cached_input: Option<String>, output: Option<String>, #[serde(default)] cache_write: BTreeMap<String, String>,
    #[serde(default)] windows: BTreeMap<String, Block>, tiers: Option<Vec<TierSrc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PriceSrc {
    schedule: Option<String>, reasoning: Option<String>,
    input: Option<String>, cached_input: Option<String>, output: Option<String>, #[serde(default)] cache_write: BTreeMap<String, String>,
    #[serde(default)] windows: BTreeMap<String, Block>, #[serde(default)] multipliers: BTreeMap<String, String>,
    #[serde(default)] tiers: Vec<TierSrc>, #[serde(default)] changes: Vec<ChangeSrc>,
    valid_until: Option<String>, from: Option<String>, #[serde(default)] geo: BTreeMap<String, String>, account_fee_permille: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GatewaySrc { only: Vec<String> }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelSrc {
    served_as: Option<String>, display: Option<String>, status: String,
    context: u64, #[serde(default = "yes")] ctx_known: bool, max_out: u64, default_max_tokens: u64, #[serde(default)] apis: Vec<String>,
    tools: bool, #[serde(default)] forced_tool_choice: bool, #[serde(default)] parallel_tools: bool, images: bool,
    reasoning: String, replay: Option<String>, edit_rule: Option<String>,
    /// OpenAI's `reasoning.context` to send (lane BODY, D-facts W-A-18); absent: not sent.
    reasoning_context: Option<String>,
    #[serde(default)] effort: BTreeMap<String, toml::Value>, default_effort: Option<String>,
    caching: Option<String>, #[serde(default)] min_cache_tokens: u64, tier: String,
    /// Overrides the provider's dialect for this model (a host serving several families, §3.3.6).
    dialect: Option<String>,
    billing: String, confidence: String, wire_verified: String, source_url: String, verified_date: String,
    #[serde(default = "yes")] enabled: bool, why_disabled: Option<String>,
    shadow_price: Option<String>, gateway: Option<GatewaySrc>, price: Option<PriceSrc>,
}

fn yes() -> bool {
    true
}

// ------------------------------------------------------------------------------------------------
// The compiled catalog
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // the registry (PV-05) matches requests on them
pub struct Route {
    pub method: String, pub path: String, pub query: Option<String>, pub api: Option<String>, pub dialect: Option<String>,
    pub billed: bool, pub balance: bool,
}

/// A provider: what the registry (PV-05) compiles with the charter. `host`, `base_path` and `params` stay in the Root.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // the registry (PV-05) and the auth lanes read the Root-side fields
pub struct Provider {
    pub kind: String,
    pub host: Option<String>,
    pub host_by_param: BTreeMap<String, BTreeMap<String, String>>,
    pub base_path: String,
    pub params: Vec<String>,
    pub auth: Vec<String>,
    pub routes: Vec<Route>,
    pub oauth: Option<toml::Table>,
    /// `aws_sigv4`'s service name (PV-15a); never published.
    pub sigv4_service: Option<String>,
    /// As published (the registry, PV-05, reads its `dialect`).
    pub view: Value,
}

#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)] // the meter (PV-04) and the registry (PV-05) read `apis` and `billing`
pub struct Model {
    pub key: String,
    pub provider: String,
    pub id: String,
    pub apis: Vec<String>,
    pub billing: String,
    /// `confidence = "3p"` or no verified date: disabled unless the charter accepts it (CAT-11).
    pub unverified: bool,
    /// `enabled = false` with its `why_disabled`: off whatever the charter accepts (lane D's rows it cannot verify).
    pub disabled: Option<String>,
    pub verified: Option<i64>,
    pub rate: Option<Rate>,
    /// The price lists OpenAI's 12-hour writes (`cache_write."12h"`) somewhere: the Root may admit a request for them.
    pub ttl12: bool,
    /// The capability keys, as published (the registry, PV-05, reads `gateway.only` and `dialect`).
    pub caps: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Catalog {
    pub version: String,
    pub sha256: String,
    pub verified_through: String,
    pub schedules: BTreeMap<String, Schedule>,
    pub calendars: BTreeMap<String, Calendar>,
    pub providers: BTreeMap<String, Provider>,
    pub models: BTreeMap<String, Model>,
    pub warnings: Vec<Issue>,
    extra: Value,
}

/// A finding with its key path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub rule: &'static str,
    pub path: String,
    pub msg: String,
    pub warn: bool,
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {} {}{}", if self.path.is_empty() { "(file)" } else { &self.path }, self.rule, self.msg, if self.warn { " (warning)" } else { "" })
    }
}

impl Model {
    /// The capability keys, as published in the view (`view`'s row without its price and enabled flags).
    pub fn caps(&self) -> &Value {
        &self.caps
    }
}

/// `INIT_DEFAULT_EFFORT`'s level for row `key`, when the row's `effort` map has it (a catalog that drops the level
/// leaves the row's own default).
fn init_default_effort(key: &str, effort: &serde_json::Map<String, Value>) -> Option<String> {
    INIT_DEFAULT_EFFORT.iter().find(|(k, _)| *k == key).map(|(_, e)| e.to_string()).filter(|e| effort.contains_key(e))
}

/// v0.6.0: the one reader of a row's reasoning effort, for a compiled row (`Model::caps`) or the view's row (the same
/// keys): the INIT levels its `effort` map has, low to high (a level the map lacks is not offered; one mapped to
/// `false` is offered and sends nothing), and its `default_effort`, which is what the body runs with no `effort` line.
pub fn effort_levels(row: &Value) -> (Vec<String>, Option<String>) {
    let levels = row["effort"].as_object().map_or_else(Vec::new, |e| EFFORTS.iter().filter(|l| e.contains_key(**l)).map(|l| l.to_string()).collect());
    (levels, row["default_effort"].as_str().map(String::from))
}

impl Catalog {
    pub fn model(&self, provider: &str, id: &str) -> Option<&Model> {
        self.models.get(&format!("{provider}/{id}"))
    }
    /// CAT-11: a verified row, or one the charter's `catalog.accept_unverified` names (`<p>/<m>` or `<p>/*`).
    pub fn enabled(m: &Model, accept: &[String]) -> bool {
        m.disabled.is_none() && (!m.unverified || accept.iter().any(|a| *a == m.key || a.strip_suffix("/*") == Some(m.provider.as_str())))
    }
    /// The schedule and doubt calendar a row's rate uses.
    #[allow(dead_code)] // settlement (PV-04)
    pub fn time(&self, r: &Rate) -> (Option<&Schedule>, Option<&Calendar>) {
        let s = r.schedule.as_ref().and_then(|s| self.schedules.get(s));
        (s, s.and_then(|s| s.doubt.as_ref()).and_then(|c| self.calendars.get(c)))
    }
}

/// §3.9 S1: a schema-1 charter's prices for a model are owner prices. They replace the row's price blocks (one
/// window, no tier, no change, no promotion end, no fee), and the row's multipliers stay, so the Root bills what it
/// billed before and still recognises a priced service tier.
pub fn owner_rate(row: Option<&Model>, p: Prices) -> Rate {
    let era = Era { from: None, windows: BTreeMap::from([(price::STANDARD.to_string(), p)]), tiers: Vec::new() };
    let mult = row.and_then(|m| m.rate.as_ref()).map(|r| r.mult.clone()).unwrap_or_default();
    let unlisted_ppm = row.and_then(|m| m.rate.as_ref()).map_or(price::UNLISTED_PPM, |r| r.unlisted_ppm);
    Rate { schedule: None, dearest: price::STANDARD.into(), eras: vec![era], mult, unlisted_ppm, valid_until: None, fee_ppm: 1_000_000, geo: BTreeMap::new(), zero: false }
}

// ------------------------------------------------------------------------------------------------
// Grammar helpers
// ------------------------------------------------------------------------------------------------

/// `^[0-9]{1,ip}(\.[0-9]{1,fp})?$` scaled by 10^6: money (5, 6) in µUSD, factors (2, 4) in ppm.
fn dec(s: &str, ip: usize, fp: usize) -> Option<u64> {
    let (i, f) = s.split_once('.').unwrap_or((s, ""));
    let digits = |x: &str| x.bytes().all(|c| c.is_ascii_digit());
    let ok = (1..=ip).contains(&i.len()) && digits(i) && digits(f) && f.len() <= fp && (!f.is_empty() || !s.contains('.'));
    ok.then(|| i.parse::<u64>().ok().zip(format!("{f:0<6}").parse::<u64>().ok()).map(|(i, f)| i * 1_000_000 + f))?
}

/// `YYYY-MM-DD` → the day number (days since 1970-01-01), only for a real date.
pub fn day(s: &str) -> Option<i64> {
    let ms = parse_rfc3339(&format!("{s}T00:00:00Z")).filter(|_| s.len() == 10)?;
    (rfc3339(ms).get(..10) == Some(s)).then_some(ms.div_euclid(price::DAY))
}

/// `^[+-](0[0-9]|1[0-4]):[0-5][0-9]$` → ms east of UTC.
fn tz(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let n = |r: std::ops::Range<usize>| s.get(r).filter(|x| x.bytes().all(|c| c.is_ascii_digit()))?.parse::<i64>().ok();
    let (h, m) = (n(1..3)?, n(4..6)?);
    (b.len() == 6 && matches!(b[0], b'+' | b'-') && b[3] == b':' && h <= 14 && m <= 59).then(|| (h * 60 + m) * 60_000 * if b[0] == b'-' { -1 } else { 1 })
}

fn hm(s: &str) -> Option<i64> {
    let (h, m) = s.split_once(':').filter(|(h, m)| h.len() == 2 && m.len() == 2)?;
    let (h, m) = (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?);
    (m < 60 && h * 60 + m <= 1440).then_some(h * 60 + m)
}

fn days(s: &str) -> Option<u8> {
    let one = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"].iter().position(|d| *d == s).map(|i| 1u8 << i);
    match s { "mon-fri" => Some(0x1f), "sat-sun" => Some(0x60), "all" => Some(0x7f), _ => one }
}

fn version(s: &str) -> Option<[u32; 4]> {
    let p: Vec<&str> = s.split('.').collect();
    let ok = p.len() == 4 && p.iter().zip([4..=4, 2..=2, 2..=2, 1..=3]).all(|(x, n)| n.contains(&x.len()) && x.bytes().all(|c| c.is_ascii_digit()));
    ok.then(|| [0, 1, 2, 3].map(|i| p[i].parse().unwrap_or(0)))
}

/// CAT-2: `a` is strictly newer than `b`.
pub fn newer(a: &str, b: &str) -> bool {
    version(a) > version(b)
}

fn model_id_ok(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._:@/+-".contains(&c))
}

/// §3.5.2 path grammar: literal segments (`[A-Za-z0-9._~-]+`, one literal `:action` tail allowed), `{model}`,
/// `{model}:<action>`; `{param}` segments only where `params` allows them (base paths).
fn path_ok(p: &str, params: &[String]) -> bool {
    let lit = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c));
    p.is_empty() || p.split('/').all(|seg| {
        let (head, tail) = seg.split_once(':').map_or((seg, None), |(h, t)| (h, Some(t)));
        let head_ok = lit(head) || head == "{model}" || head.strip_prefix('{').and_then(|x| x.strip_suffix('}')).is_some_and(|x| params.iter().any(|p| p == x));
        head_ok && tail.is_none_or(lit) && seg != "." && seg != ".."
    })
}

/// CAT-13: `name:port`, the name a DNS name or `{param}` pieces of declared params; no IP literal.
fn host_ok(h: &str, params: &[String]) -> bool {
    let Some((name, port)) = h.rsplit_once(':') else { return false };
    let stripped = params.iter().fold(name.to_string(), |n, p| n.replace(&format!("{{{p}}}"), "x"));
    let ip = stripped.bytes().all(|c| c.is_ascii_digit() || c == b'.');
    !stripped.is_empty() && !ip && stripped.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

// ------------------------------------------------------------------------------------------------
// load: CAT-1…16 and the compile
// ------------------------------------------------------------------------------------------------

#[derive(Default)]
struct V {
    out: Vec<Issue>,
}

impl V {
    fn err(&mut self, rule: &'static str, path: &str, msg: impl Into<String>) {
        self.out.push(Issue { rule, path: path.to_string(), msg: msg.into(), warn: false });
    }
    fn warn(&mut self, rule: &'static str, path: &str, msg: impl Into<String>) {
        self.out.push(Issue { rule, path: path.to_string(), msg: msg.into(), warn: true });
    }
    fn one_of(&mut self, path: &str, v: &str, set: &[&str]) {
        if !set.contains(&v) {
            self.err("CAT-1", path, format!("{v:?} is not one of {}", set.join(", ")));
        }
    }
    fn url(&mut self, path: &str, u: &str) {
        if !(u.starts_with("https://") && u.len() > 8 && !u.contains(char::is_whitespace)) {
            self.err("CAT-11", path, "source_url must be an https:// URL");
        }
    }
    fn date(&mut self, rule: &'static str, path: &str, d: &str, empty_ok: bool) -> Option<i64> {
        let n = day(d);
        if n.is_none() && !(empty_ok && d.is_empty()) {
            self.err(rule, path, format!("{d:?} is not a YYYY-MM-DD date{}", if empty_ok { " or \"\"" } else { "" }));
        }
        n
    }
    fn money(&mut self, path: &str, s: &str) -> u64 {
        dec(s, 5, 6).unwrap_or_else(|| {
            self.err("CAT-3", path, format!("{s:?} is not a USD-per-MTok amount (up to 5 digits, 6 decimals)"));
            0
        })
    }
    fn factor(&mut self, path: &str, s: &str) -> u64 {
        dec(s, 2, 4).unwrap_or_else(|| {
            self.err("CAT-3", path, format!("{s:?} is not a factor (up to 2 digits, 4 decimals)"));
            1_000_000
        })
    }
}

/// One block's prices (CAT-3, CAT-4): `input` and `output` required; an absent cache read or write class costs the
/// input price.
fn prices(v: &mut V, path: &str, i: &Option<String>, c: &Option<String>, o: &Option<String>, w: &BTreeMap<String, String>) -> Prices {
    let (Some(i), Some(o)) = (i, o) else {
        v.err("CAT-4", path, "needs input and output");
        return Prices::default();
    };
    let input = v.money(&format!("{path}.input"), i);
    let mut p = Prices { input, cached: c.as_ref().map_or(input, |c| v.money(&format!("{path}.cached_input"), c)), w5: input, w30: input, w60: input,
        w720: input, output: v.money(&format!("{path}.output"), o) };
    for (ttl, s) in w {
        let x = v.money(&format!("{path}.cache_write.{ttl}"), s);
        match ttl.as_str() {
            "5m" => p.w5 = x,
            "30m" => p.w30 = x,
            "1h" => p.w60 = x,
            "12h" => p.w720 = x,
            _ => v.err("CAT-4", &format!("{path}.cache_write.{ttl}"), "a cache-write TTL is \"5m\", \"30m\", \"1h\" or \"12h\""),
        }
        if x < input {
            v.warn("CAT-4", &format!("{path}.cache_write.{ttl}"), "is below the input price");
        }
    }
    if p.cached > input {
        v.warn("CAT-4", &format!("{path}.cached_input"), "is above the input price");
    }
    p
}

/// A level of a price (base, tier or change): flat (every window the same) or one block per window. `wins` is the
/// row's window set; `flat_ok` is false for the base price of a scheduled row.
#[allow(clippy::too_many_arguments)]
fn level(v: &mut V, path: &str, wins: &BTreeSet<String>, flat_ok: bool, i: &Option<String>, c: &Option<String>, o: &Option<String>,
    w: &BTreeMap<String, String>, windows: &BTreeMap<String, Block>) -> BTreeMap<String, Prices> {
    let flat = i.is_some() || c.is_some() || o.is_some() || !w.is_empty();
    if windows.is_empty() {
        if !flat_ok {
            v.err("CAT-4", path, "a scheduled row prices each window under windows.<w>");
        }
        let p = prices(v, path, i, c, o, w);
        return wins.iter().map(|n| (n.clone(), p)).collect();
    }
    if flat {
        v.err("CAT-4", path, "flat prices beside windows");
    }
    for n in windows.keys().filter(|n| !wins.contains(*n)) {
        v.err("CAT-4", &format!("{path}.windows.{n}"), "is not a window the row's schedule can yield");
    }
    wins.iter().map(|n| match windows.get(n) {
        Some(b) => (n.clone(), prices(v, &format!("{path}.windows.{n}"), &b.input, &b.cached_input, &b.output, &b.cache_write)),
        None => {
            v.err("CAT-4", &format!("{path}.windows"), format!("no price for the {n:?} window"));
            (n.clone(), Prices::default())
        }
    }).collect()
}

fn tiers(v: &mut V, path: &str, wins: &BTreeSet<String>, src: &[TierSrc], base: &BTreeMap<String, Prices>) -> Vec<Tier> {
    let mut last = None;
    src.iter().enumerate().map(|(k, t)| {
        let tp = format!("{path}[{k}]");
        if last.is_some_and(|l| t.above_prompt_tokens <= l) {
            v.err("CAT-5", &tp, "above_prompt_tokens must be strictly increasing");
        }
        last = Some(t.above_prompt_tokens);
        let m = t.measure.as_deref().unwrap_or("total_prompt");
        v.one_of(&format!("{tp}.measure"), m, &["total_prompt", "uncached"]);
        if t.whole_request == Some(false) {
            v.warn("CAT-5", &tp, "whole_request = false is billed whole-request (an upper bound)");
        }
        let windows = level(v, &tp, wins, true, &t.input, &t.cached_input, &t.output, &t.cache_write, &t.windows);
        if windows.iter().any(|(n, p)| base.get(n).is_some_and(|b| !p.covers(b))) {
            v.warn("CAT-5", &tp, "is cheaper than the price below it in some class");
        }
        Tier { above: t.above_prompt_tokens, uncached: m == "uncached", windows }
    }).collect()
}

/// The schedule's windows (`default`, each `use`, `holiday_window`, `dearest`, `cheap`).
fn yields(s: &SchedSrc) -> BTreeSet<String> {
    let mut w: BTreeSet<String> = s.windows.iter().map(|x| x.use_.clone()).collect();
    w.extend([Some(&s.default), s.holiday_window.as_ref(), Some(&s.dearest), s.cheap.as_ref()].into_iter().flatten().cloned());
    w
}

fn rate(v: &mut V, path: &str, p: &PriceSrc, sched: Option<(&str, &SchedSrc)>, fee: u64) -> Rate {
    let wins = sched.map_or_else(|| BTreeSet::from([price::STANDARD.to_string()]), |(_, s)| yields(s));
    let base = level(v, path, &wins, sched.is_none(), &p.input, &p.cached_input, &p.output, &p.cache_write, &p.windows);
    let tiers0 = tiers(v, &format!("{path}.tiers"), &wins, &p.tiers, &base);
    let mut eras = vec![Era { from: None, windows: base, tiers: tiers0 }];
    for (k, c) in p.changes.iter().enumerate() {
        let cp = format!("{path}.changes[{k}]");
        let from = v.date("CAT-8", &format!("{cp}.effective"), &c.effective, false);
        if from.is_some_and(|d| eras.last().and_then(|e| e.from).is_some_and(|l| d <= l)) {
            v.err("CAT-8", &format!("{cp}.effective"), "changes must be in strictly increasing date order");
        }
        let windows = level(v, &cp, &wins, sched.is_none(), &c.input, &c.cached_input, &c.output, &c.cache_write, &c.windows);
        let tiers = match &c.tiers {
            Some(t) => tiers(v, &format!("{cp}.tiers"), &wins, t, &windows),
            None => eras.last().map(|e| e.tiers.clone()).unwrap_or_default(),
        };
        eras.push(Era { from, windows, tiers });
    }
    let dearest = sched.map_or(price::STANDARD.to_string(), |(_, s)| s.dearest.clone());
    for e in &eras {
        let blocks = std::iter::once(&e.windows).chain(e.tiers.iter().map(|t| &t.windows));
        if blocks.into_iter().any(|b| b.get(&dearest).is_some_and(|d| b.values().any(|o| !d.covers(o)))) {
            v.err("CAT-6", path, format!("the schedule's dearest window {dearest:?} is not the dearest in every class"));
        }
    }
    let mut mult = BTreeMap::new();
    for (k, f) in &p.multipliers {
        let ok = k.split_once(':').is_some_and(|(a, b)| ["service_tier", "speed", "inference_geo"].contains(&a) && !b.is_empty());
        if !ok {
            v.err("CAT-3", &format!("{path}.multipliers.{k}"), "keys are \"<service_tier|speed|inference_geo>:<value>\"");
        }
        mult.insert(k.clone(), (f != "UNPRICED").then(|| v.factor(&format!("{path}.multipliers.{k}"), f)));
    }
    if p.reasoning.as_deref().is_some_and(|r| r != "output") {
        v.err("CAT-1", &format!("{path}.reasoning"), "reasoning tokens bill as \"output\" (every provider researched)");
    }
    // review §4.3 N3: a block without a 12-hour price would bill 12-hour writes at its input price, below the dearest
    // price a row without one books them at (money.rs `book`), so a row that prices them prices them in every block
    if lists_12h(p) && blocks(p).iter().any(|w| !w.contains_key("12h")) {
        v.err("CAT-4", path, "a row that prices 12-hour cache writes (\"12h\") prices them in every block: base, each window, tier and change");
    }
    let valid_until = p.valid_until.as_ref().and_then(|d| v.date("CAT-9", &format!("{path}.valid_until"), d, false));
    Rate { schedule: sched.map(|(n, _)| n.to_string()), dearest, eras, mult, unlisted_ppm: price::UNLISTED_PPM, valid_until, fee_ppm: 1_000_000 + fee * 1000,
        geo: BTreeMap::new(), zero: false }
}

fn schedule(v: &mut V, path: &str, s: &SchedSrc, calendars: &BTreeMap<String, CalSrc>) -> Schedule {
    let off = tz(&s.tz).unwrap_or_else(|| {
        v.err("CAT-6", &format!("{path}.tz"), "must be ±HH:MM, at most ±14:00");
        0
    });
    let windows = s.windows.iter().enumerate().map(|(k, w)| {
        let (d, f, t) = (days(&w.days), hm(&w.from), hm(&w.to));
        if d.is_none() {
            v.err("CAT-6", &format!("{path}.windows[{k}].days"), "one of mon-fri, sat-sun, mon … sun, all");
        }
        if f.zip(t).is_none_or(|(f, t)| f >= t) {
            v.err("CAT-6", &format!("{path}.windows[{k}]"), "from and to are HH:MM with from < to (to at most 24:00)");
        }
        Win { days: d.unwrap_or(0), from: f.unwrap_or(0), to: t.unwrap_or(0), use_: w.use_.clone() }
    }).collect();
    if let Some(c) = &s.cheap {
        if *c == s.dearest {
            v.err("CAT-6", &format!("{path}.cheap"), "must name another window than dearest");
        }
        if s.margin_s.is_none_or(|m| m < 900) {
            v.err("CAT-6", &format!("{path}.margin_s"), "a schedule with a cheap window needs margin_s ≥ 900");
        }
    }
    if s.doubt_calendar.as_ref().is_some_and(|c| !calendars.contains_key(c)) {
        v.err("CAT-6", &format!("{path}.doubt_calendar"), "names no declared calendar");
    }
    v.url(&format!("{path}.source_url"), &s.source_url);
    v.date("CAT-11", &format!("{path}.verified_date"), &s.verified_date, true);
    Schedule { off, default: s.default.clone(), windows, dearest: s.dearest.clone(), cheap: s.cheap.clone(),
        margin: s.margin_s.unwrap_or(900).max(900) * 1000, doubt: s.doubt_calendar.clone() }
}

fn calendar(v: &mut V, path: &str, c: &CalSrc) -> Calendar {
    let off = tz(&c.tz).unwrap_or_else(|| {
        v.err("CAT-7", &format!("{path}.tz"), "must be ±HH:MM, at most ±14:00");
        0
    });
    let known = v.date("CAT-7", &format!("{path}.known_through"), &c.known_through, true);
    let mut list = |name: &str, xs: &[String]| -> BTreeSet<i64> {
        let ds: Vec<Option<i64>> = xs.iter().map(|d| v.date("CAT-7", &format!("{path}.{name}"), d, false)).collect();
        if ds.windows(2).any(|w| w[0] >= w[1]) {
            v.err("CAT-7", &format!("{path}.{name}"), "must be sorted and unique");
        }
        if ds.iter().flatten().any(|d| known.is_none_or(|k| *d > k)) {
            v.err("CAT-7", &format!("{path}.{name}"), "lists a date after known_through");
        }
        ds.into_iter().flatten().collect()
    };
    let (dates, workdays) = (list("dates", &c.dates), list("workdays", &c.workdays));
    if !dates.is_disjoint(&workdays) {
        v.err("CAT-7", path, "dates and workdays overlap");
    }
    v.url(&format!("{path}.source_url"), &c.source_url);
    v.date("CAT-11", &format!("{path}.verified_date"), &c.verified_date, true);
    Calendar { off, known, dates, workdays }
}

fn provider(v: &mut V, id: &str, p: &ProvSrc) -> Provider {
    let path = format!("providers.{id}");
    if !crate::providers::provider_id_ok(id) {
        v.err("CAT-14", &path, "a provider id matches ^[a-z][a-z0-9_-]{0,31}$");
    }
    v.one_of(&format!("{path}.kind"), &p.kind, &["api", "gateway", "cloud", "plan", "local-template"]);
    if p.tos != "allowed" {
        v.err("CAT-16", &format!("{path}.tos"), "only \"allowed\" providers may be in a shipped catalog");
    }
    for a in &p.auth {
        v.one_of(&format!("{path}.auth"), a, &["bearer", "x-api-key", "api-key", "goog-api-key", "oauth_pkce", "aws_sigv4", "google", "azure_entra", "command", "none"]);
    }
    for x in p.params.iter().filter(|x| !["region", "resource", "project", "location", "workspace"].contains(&x.as_str())) {
        v.err("CAT-13", &format!("{path}.params"), format!("{x:?} is not one of region, resource, project, location, workspace"));
    }
    let hosts: Vec<&String> = p.host.iter().chain(p.host_by_param.values().flat_map(BTreeMap::values)).collect();
    if p.host.is_none() && p.kind != "local-template" {
        v.err("CAT-13", &format!("{path}.host"), "required");
    }
    for h in hosts.iter().filter(|h| !host_ok(h, &p.params)) {
        v.err("CAT-13", &format!("{path}.host"), format!("{h:?} is not an exact name:port (https; no IP literal; {{param}} only for declared params)"));
    }
    if p.host_by_param.keys().any(|k| !p.params.contains(k)) {
        v.err("CAT-13", &format!("{path}.host_by_param"), "keys must be declared params");
    }
    // PV-15a: a SigV4 provider names the service it signs for (1–32 of a-z, 0-9, -, as a charter's `service`), and only it
    let sigv4 = p.auth.iter().any(|a| a == "aws_sigv4");
    if sigv4 != p.sigv4_service.is_some() || p.sigv4_service.as_ref().is_some_and(|x| !(1..=32).contains(&x.len())
        || !x.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')) {
        v.err("CAT-13", &format!("{path}.sigv4_service"), "an aws_sigv4 provider names its AWS service (1–32 of a-z, 0-9 and -), and only such a provider");
    }
    if !path_ok(&p.base_path, &p.params) || p.base_path.starts_with('/') {
        v.err("CAT-12", &format!("{path}.base_path"), "the path grammar of §3.5.2, without a leading /");
    }
    let mut routes = Vec::new();
    for (k, r) in p.routes.iter().enumerate() {
        let rp = format!("{path}.routes[{k}]");
        v.one_of(&format!("{rp}.method"), &r.method, &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]);
        v.one_of(&format!("{rp}.meter"), &r.meter, &["billed", "free"]);
        if !path_ok(&r.path, &[]) || r.path.is_empty() {
            v.err("CAT-12", &format!("{rp}.path"), "the path grammar of §3.5.2 (literal segments, {model}, {model}:<action>)");
        }
        if r.query.as_ref().is_some_and(|q| q.is_empty() || !q.bytes().all(|c| c.is_ascii_alphanumeric() || b"._~=&-".contains(&c))) {
            v.err("CAT-12", &format!("{rp}.query"), "one fixed query of [A-Za-z0-9._~=&-]");
        }
        match (&r.api, r.meter.as_str()) {
            (None, "billed") => v.err("CAT-12", &format!("{rp}.api"), "a billed route names its api"),
            (Some(a), _) if !APIS.contains(&a.as_str()) => v.one_of(&format!("{rp}.api"), a, &APIS),
            (Some(a), "billed") if !PARSED.contains(&a.as_str()) => v.warn("CAT-10", &rp, format!("this Root build has no usage parser for {a}: its requests are refused class.unpriced")),
            _ => {}
        }
        let full = format!("{}{}{}", p.base_path, if p.base_path.is_empty() { "" } else { "/" }, r.path);
        for h in &hosts {
            let name = h.rsplit_once(':').map_or(h.as_str(), |x| x.0);
            if let Some((_, _, why)) = DENY.iter().find(|(dh, pre, _)| *dh == name && full.starts_with(pre)) {
                v.err("CAT-12", &rp, format!("matches the ToS denylist: {why}"));
            }
        }
        routes.push(Route { method: r.method.clone(), path: r.path.clone(), query: r.query.clone(), api: r.api.clone(), dialect: r.dialect.clone(),
            billed: r.meter == "billed", balance: r.balance });
    }
    if hosts.iter().any(|h| h.starts_with("api.anthropic.com:")) && p.auth.iter().any(|a| a == "oauth_pkce") {
        v.err("CAT-12", &format!("{path}.auth"), "matches the ToS denylist: Claude.ai OAuth (PROHIBITED)");
    }
    if let Some(u) = &p.source_url {
        v.url(&format!("{path}.source_url"), u);
    }
    if let Some(d) = &p.verified_date {
        v.date("CAT-11", &format!("{path}.verified_date"), d, true);
    }
    let rv: Vec<Value> = routes.iter().map(|r| json!({"api": r.api, "balance": r.balance, "dialect": r.dialect, "meter": if r.billed { "billed" } else { "free" },
        "method": r.method, "path": r.path, "query": r.query})).collect();
    let view = json!({"default_model": p.default_model, "dialect": p.dialect, "display": p.display.clone().unwrap_or_else(|| id.to_string()),
        "id": id, "key_hint": p.key_hint, "kind": p.kind, "routes": rv});
    Provider { kind: p.kind.clone(), host: p.host.clone(), host_by_param: p.host_by_param.clone(), base_path: p.base_path.clone(), params: p.params.clone(),
        auth: p.auth.clone(), routes, oauth: p.oauth.clone(), sigv4_service: p.sigv4_service.clone(), view }
}

fn model(v: &mut V, key: &str, m: &ModelSrc, src: &Src, provs: &BTreeMap<String, Provider>) -> Model {
    let path = format!("models.\"{key}\"");
    let (pid, id) = key.split_once('/').unwrap_or(("", key));
    if !provs.contains_key(pid) || !model_id_ok(id) {
        v.err("CAT-14", &path, "the key is \"<declared provider>/<model id>\", the id of ^[A-Za-z0-9._:@/+-]{1,128}$");
    }
    let one = |v: &mut V, k: &str, x: &str, set: &[&str]| v.one_of(&format!("{path}.{k}"), x, set);
    one(v, "status", &m.status, &["current", "legacy", "preview", "deprecated"]);
    one(v, "reasoning", &m.reasoning, &["none", "optional", "default_on", "always"]);
    let (replay, edit, caching) = (m.replay.as_deref().unwrap_or("none"), m.edit_rule.as_deref().unwrap_or("free"), m.caching.as_deref().unwrap_or("none"));
    one(v, "replay", replay, &["mandatory", "mandatory_with_tools", "recommended", "drop_after_final", "none"]);
    one(v, "edit_rule", edit, &["free", "closed_round"]);
    if let Some(rc) = &m.reasoning_context {
        one(v, "reasoning_context", rc, &["auto", "current_turn", "all_turns"]);
    }
    one(v, "caching", caching, &["none", "automatic", "anthropic", "openai_explicit", "gemini_implicit", "local_prefix"]);
    one(v, "tier", &m.tier, &["frontier", "strong", "cheap", "local"]);
    one(v, "billing", &m.billing, &["tokens", "plan", "local"]);
    one(v, "confidence", &m.confidence, &["official", "docs", "3p"]);
    one(v, "wire_verified", &m.wire_verified, &["live", "fixture", "docs"]);
    if m.dialect.as_ref().is_some_and(|d| !(1..=32).contains(&d.len()) || !d.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')) {
        v.err("CAT-1", &format!("{path}.dialect"), "a dialect id is [a-z0-9-]{1,32}");
    }
    v.url(&format!("{path}.source_url"), &m.source_url);
    let verified = v.date("CAT-11", &format!("{path}.verified_date"), &m.verified_date, true);
    if m.enabled == m.why_disabled.as_ref().is_some_and(|w| !w.trim().is_empty()) {
        v.err("CAT-11", &format!("{path}.why_disabled"), "a row with enabled = false says why (why_disabled), and only such a row");
    }
    if m.default_max_tokens > m.max_out || m.max_out == 0 || m.context == 0 {
        v.err("CAT-15", &path, "needs 0 < default_max_tokens ≤ max_out and a context");
    }
    let mut effort = serde_json::Map::new();
    for (k, x) in &m.effort {
        let wire = x.as_str().filter(|s| (1..=32).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-'));
        if !EFFORTS.contains(&k.as_str()) || (wire.is_none() && x.as_bool() != Some(false)) {
            v.err("CAT-15", &format!("{path}.effort.{k}"), "keys are low, medium, high, xhigh, max; values a wire string or false");
        }
        effort.insert(k.clone(), wire.map_or(json!(false), |s| json!(s)));
    }
    if m.default_effort.as_ref().map_or(!m.effort.is_empty(), |d| !m.effort.contains_key(d)) {
        v.err("CAT-15", &format!("{path}.default_effort"), "must be a key of effort (and is required with one)");
    }
    let billed: BTreeSet<&str> = provs.get(pid).into_iter().flat_map(|p| p.routes.iter().filter(|r| r.billed).filter_map(|r| r.api.as_deref())).collect();
    for a in m.apis.iter().filter(|a| !billed.contains(a.as_str())) {
        v.err("CAT-10", &format!("{path}.apis"), format!("{a:?} is not an api of a billed route of provider {pid}"));
    }
    let r = match (m.billing.as_str(), &m.price) {
        ("tokens", None) => {
            v.err("CAT-4", &path, "a billing = \"tokens\" row needs a price");
            None
        }
        ("tokens", Some(p)) => {
            let pp = format!("{path}.price");
            let src_price = match &p.from {
                Some(f) => match src.models.get(f).and_then(|x| x.price.as_ref()) {
                    Some(fp) if fp.from.is_none() && p.input.is_none() && p.cached_input.is_none() && p.output.is_none() && p.cache_write.is_empty()
                        && p.windows.is_empty() && p.schedule.is_none() && p.tiers.is_empty() && p.changes.is_empty() && p.multipliers.is_empty()
                        && p.valid_until.is_none() => fp,
                    _ => {
                        v.err("CAT-4", &format!("{pp}.from"), "names a priced row (not itself a from), with no other price keys");
                        p
                    }
                },
                None => p,
            };
            let sched = src_price.schedule.as_ref().map(|s| (s.as_str(), src.schedules.get(s)));
            if sched.is_some_and(|s| s.1.is_none()) {
                v.err("CAT-4", &format!("{pp}.schedule"), "names no declared schedule");
            }
            let fee_p = src.providers.get(pid).and_then(|x| x.account_fee_permille);
            let pgeo = src.providers.get(pid).map(|x| &x.geo).filter(|g| !g.is_empty());
            if (fee_p.is_some() && p.account_fee_permille.is_some()) || (!p.geo.is_empty() && pgeo.is_some()) {
                v.err("CAT-1", &pp, "geo and account_fee_permille go on the provider or under price, not both");
            }
            let fee = fee_p.or(p.account_fee_permille).unwrap_or(0);
            if fee > 1000 {
                v.err("CAT-3", &pp, "account_fee_permille is at most 1000");
            }
            let mut r = rate(v, &pp, src_price, sched.and_then(|(n, s)| s.map(|s| (n, s))), fee.min(1000));
            r.geo = pgeo.unwrap_or(&p.geo).iter().map(|(k, f)| (k.clone(), v.factor(&format!("{pp}.geo.{k}"), f))).collect();
            if let (Some(u), Some(d)) = (r.valid_until, verified) && u < d {
                v.err("CAT-9", &format!("{pp}.valid_until"), "is before verified_date");
            }
            Some(r)
        }
        (_, p) => {
            if p.is_some() {
                v.err("CAT-4", &path, "plan and local rows carry no price (shadow_price names the list price)");
            }
            Some(Rate { schedule: None, dearest: price::STANDARD.into(), eras: Vec::new(), mult: BTreeMap::new(), unlisted_ppm: price::UNLISTED_PPM, valid_until: None,
                fee_ppm: 1_000_000, geo: BTreeMap::new(), zero: true })
        }
    };
    if m.shadow_price.as_ref().is_some_and(|s| src.models.get(s).is_none_or(|x| x.billing != "tokens")) {
        v.err("CAT-4", &format!("{path}.shadow_price"), "names no billing = \"tokens\" row");
    }
    let caps = json!({"apis": m.apis, "caching": caching, "confidence": m.confidence, "context": m.context, "ctx_known": m.ctx_known,
        "default_effort": init_default_effort(key, &effort).or_else(|| m.default_effort.clone()), "default_max_tokens": m.default_max_tokens, "dialect": m.dialect, "display": m.display, "edit_rule": edit, "effort": effort,
        "forced_tool_choice": m.forced_tool_choice, "gateway": m.gateway.as_ref().map(|g| json!({"only": g.only})), "images": m.images,
        "key": key, "max_out": m.max_out, "min_cache_tokens": m.min_cache_tokens, "model": id, "parallel_tools": m.parallel_tools, "provider": pid,
        "reasoning": m.reasoning, "reasoning_context": m.reasoning_context, "replay": replay, "served_as": m.served_as, "shadow_price": m.shadow_price, "status": m.status, "tier": m.tier,
        "billing": m.billing, "tools": m.tools, "verified_date": m.verified_date, "wire_verified": m.wire_verified});
    Model { key: key.to_string(), provider: pid.to_string(), id: id.to_string(), apis: m.apis.clone(), billing: m.billing.clone(),
        ttl12: m.price.as_ref().map(|p| p.from.as_ref().and_then(|f| src.models.get(f)).and_then(|x| x.price.as_ref()).unwrap_or(p)).is_some_and(lists_12h),
        unverified: m.confidence == "3p" || verified.is_none(), disabled: (!m.enabled).then(|| m.why_disabled.clone().unwrap_or_default()), verified, rate: r, caps }
}

/// A price block anywhere in `p` (base, windows, tiers, changes) prices 12-hour writes.
fn lists_12h(p: &PriceSrc) -> bool {
    blocks(p).iter().any(|w| w.contains_key("12h"))
}

/// The cache-write prices of every price block of `p`: each level's windows, or its flat price (CAT-4 refuses both).
fn blocks(p: &PriceSrc) -> Vec<&BTreeMap<String, String>> {
    fn add<'a>(v: &mut Vec<&'a BTreeMap<String, String>>, m: &'a BTreeMap<String, String>, b: &'a BTreeMap<String, Block>) {
        if b.is_empty() { v.push(m) } else { v.extend(b.values().map(|x| &x.cache_write)) }
    }
    let mut v = Vec::new();
    add(&mut v, &p.cache_write, &p.windows);
    for t in p.tiers.iter().chain(p.changes.iter().flat_map(|c| c.tiers.iter().flatten())) {
        add(&mut v, &t.cache_write, &t.windows);
    }
    for c in &p.changes {
        add(&mut v, &c.cache_write, &c.windows);
    }
    v
}

/// CAT-1…16 over one catalog file, then the compile. Errors stop it; warnings ride along in `Catalog::warnings`.
pub fn load(bytes: &[u8]) -> Result<Catalog, Vec<Issue>> {
    let fail = |msg: String| vec![Issue { rule: "CAT-1", path: String::new(), msg, warn: false }];
    let text = std::str::from_utf8(bytes).map_err(|_| fail("the file is not UTF-8".into()))?;
    let src: Src = toml::from_str(text).map_err(|e| {
        let line = e.span().map_or(0, |s| text.as_bytes()[..s.start.min(text.len())].iter().filter(|c| **c == b'\n').count() + 1);
        fail(format!("line {line}: {}", e.message().replace('\n', " ")))
    })?;
    let mut v = V::default();
    if src.schema != 1 {
        v.err("CAT-1", "schema", "must be 1");
    }
    if version(&src.version).is_none() {
        v.err("CAT-2", "version", "must be YYYY.MM.DD.n");
    }
    let vt = v.date("CAT-11", "verified_through", &src.verified_through, false);
    let calendars = src.calendars.iter().map(|(k, c)| (k.clone(), calendar(&mut v, &format!("calendars.{k}"), c))).collect();
    let schedules = src.schedules.iter().map(|(k, s)| (k.clone(), schedule(&mut v, &format!("schedules.{k}"), s, &src.calendars))).collect();
    let providers: BTreeMap<String, Provider> = src.providers.iter().map(|(k, p)| (k.clone(), provider(&mut v, k, p))).collect();
    let mut models: BTreeMap<String, Model> = src.models.iter().map(|(k, m)| (k.clone(), model(&mut v, k, m, &src, &providers))).collect();
    // review §4.3 S3: a reported modifier a row does not list bills at the dearest factor any row lists (price.rs `factor`)
    let dear = models.values().filter_map(|m| m.rate.as_ref()).flat_map(|r| r.mult.values().flatten()).fold(price::UNLISTED_PPM, |a, b| a.max(*b));
    models.values_mut().filter_map(|m| m.rate.as_mut()).for_each(|r| r.unlisted_ppm = dear);
    for (id, p) in &src.providers {
        if p.default_model.as_ref().is_some_and(|d| !models.contains_key(&format!("{id}/{d}"))) {
            v.err("CAT-14", &format!("providers.{id}.default_model"), "names no model row of this provider");
        }
    }
    let oldest = models.values().filter(|m| !m.unverified).filter_map(|m| m.verified).min();
    if vt.zip(oldest).is_some_and(|(t, o)| t > o) {
        v.warn("CAT-11", "verified_through", "is later than the oldest verified_date of an enabled row");
    }
    for (k, s) in &src.server_kinds {
        for a in s.apis.iter().filter(|a| !APIS.contains(&a.as_str())) {
            v.err("CAT-1", &format!("server_kinds.{k}.apis"), format!("{a:?} is not an api"));
        }
    }
    if v.out.iter().any(|i| !i.warn) {
        return Err(v.out);
    }
    let kinds: Vec<Value> = src.server_kinds.iter().map(|(k, s)| json!({"apis": s.apis, "default_port": s.default_port, "dialect": s.dialect, "id": k})).collect();
    let sv: serde_json::Map<String, Value> = src.schedules.iter().map(|(k, s)| (k.clone(), json!({"cheap": s.cheap, "dearest": s.dearest, "default": s.default,
        "doubt_calendar": s.doubt_calendar, "holiday_window": s.holiday_window, "margin_s": s.margin_s, "tz": s.tz,
        "windows": s.windows.iter().map(|w| json!({"days": w.days, "from": w.from, "to": w.to, "use": w.use_})).collect::<Vec<_>>()}))).collect();
    let cv: serde_json::Map<String, Value> = src.calendars.iter().map(|(k, c)| (k.clone(), json!({"dates": c.dates, "known_through": c.known_through,
        "tz": c.tz, "workdays": c.workdays}))).collect();
    let mut extra = json!({"calendars": cv, "schedules": sv, "server_kinds": kinds});
    if let Some(l) = &src.local_recommendations {
        extra["local_recommendations"] = serde_json::to_value(l).unwrap_or_default();
    }
    Ok(Catalog { version: src.version, sha256: util::sha256_hex(bytes), verified_through: src.verified_through, schedules, calendars, providers, models,
        warnings: v.out, extra })
}

// ------------------------------------------------------------------------------------------------
// The published view (docs/root/catalog.md §5)
// ------------------------------------------------------------------------------------------------

fn pv(p: &Prices) -> Value {
    json!({"cache_write_12h": p.w720, "cache_write_1h": p.w60, "cache_write_30m": p.w30, "cache_write_5m": p.w5, "cached_input": p.cached, "input": p.input, "output": p.output})
}

fn wv(w: &BTreeMap<String, Prices>) -> Value {
    w.iter().map(|(k, p)| (k.clone(), pv(p))).collect::<serde_json::Map<_, _>>().into()
}

fn tv(t: &[Tier]) -> Value {
    t.iter().map(|t| json!({"above_prompt_tokens": t.above, "measure": if t.uncached { "uncached" } else { "total_prompt" }, "windows": wv(&t.windows)})).collect()
}

/// A row's price as published: null for plan and local rows.
pub fn price_view(r: &Rate, priced_by: &str) -> Value {
    if r.zero {
        return Value::Null;
    }
    let date = |d: i64| rfc3339(d * price::DAY)[..10].to_string();
    let base = r.eras.first();
    json!({"changes": r.eras.iter().skip(1).map(|e| json!({"effective": e.from.map(date), "tiers": tv(&e.tiers), "windows": wv(&e.windows)})).collect::<Vec<_>>(),
        "fee_ppm": r.fee_ppm, "multipliers": r.mult, "priced_by": priced_by, "schedule": r.schedule, "tiers": base.map_or(json!([]), |e| tv(&e.tiers)),
        "valid_until": r.valid_until.map(date), "windows": base.map_or(json!({}), |e| wv(&e.windows))})
}

/// The view: every provider and model of the active catalog, with the charter's owner prices applied (`owner`, keyed
/// by (provider, model)) and the rows the charter accepts enabled. No host, base path, param, OAuth setting or key.
pub fn view(a: &Active, owner: &BTreeMap<(String, String), Prices>, accept: &[String]) -> Value {
    let c = &a.cat;
    let models: Vec<Value> = c.models.values().map(|m| {
        let mut v = m.caps.clone();
        let o = owner.get(&(m.provider.clone(), m.id.clone()));
        v["price"] = match (o, &m.rate) {
            (Some(p), _) => price_view(&owner_rate(Some(m), *p), "owner"),
            (None, Some(r)) => price_view(r, "catalog"),
            (None, None) => Value::Null,
        };
        let on = Catalog::enabled(m, accept) || o.is_some();
        (v["enabled"], v["why_not"]) = (json!(on), if on { Value::Null } else { json!(m.disabled.as_deref().unwrap_or("unverified")) });
        v
    }).collect();
    let mut out = c.extra.clone();
    out["models"] = json!(models);
    out["providers"] = c.providers.values().map(|p| p.view.clone()).collect();
    (out["catalog_version"], out["sha256"], out["source"], out["verified_through"], out["v"]) =
        (json!(c.version), json!(c.sha256), json!(a.source), json!(c.verified_through), json!(1));
    out
}

// ------------------------------------------------------------------------------------------------
// The active catalog
// ------------------------------------------------------------------------------------------------

/// The catalog in force and where it came from (`embedded` or `active`).
#[derive(Debug)]
pub struct Active {
    pub cat: Catalog,
    pub source: &'static str,
}

/// The Root's handle: the active catalog (a request keeps the `Arc` it was admitted with) and what the last view
/// written was made of (the catalog's hash and the charter's part), so an unchanged view is not rendered again.
pub struct Shared {
    cur: Mutex<Arc<Active>>,
    written: Mutex<String>,
}

fn empty() -> Catalog {
    Catalog { version: "0000.00.00.0".into(), sha256: String::new(), verified_through: String::new(), schedules: BTreeMap::new(), calendars: BTreeMap::new(),
        providers: BTreeMap::new(), models: BTreeMap::new(), warnings: Vec::new(), extra: json!({"calendars": {}, "schedules": {}, "server_kinds": []}) }
}

/// The built-in catalog; an empty one if it fails its own rules (a test keeps that from shipping).
pub fn embedded() -> Catalog {
    load(EMBEDDED.as_bytes()).unwrap_or_else(|_| empty())
}

/// §1 of docs/root/catalog.md: the newer of the built-in catalog and a valid `ROOT_HOME/catalog/active.toml`. The
/// second value is the reason an `active.toml` was ignored, for the alert `catalog_invalid`.
pub fn active(rh: &Path) -> (Active, Option<String>) {
    let built = Active { cat: embedded(), source: "embedded" };
    match std::fs::read(rh.join("catalog/active.toml")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (built, None),
        Err(e) => (built, Some(format!("ROOT_HOME/catalog/active.toml: {e}"))),
        Ok(b) => match load(&b) {
            Ok(c) if newer(&c.version, &built.cat.version) => (Active { cat: c, source: "active" }, None),
            Ok(_) => (built, None),
            Err(es) => (built, Some(format!("ROOT_HOME/catalog/active.toml is invalid ({}); the built-in catalog is used",
                es.iter().take(3).map(ToString::to_string).collect::<Vec<_>>().join("; ")))),
        },
    }
}

impl Shared {
    pub fn load(rh: &Path) -> (Shared, Option<String>) {
        let (a, why) = active(rh);
        (Shared { cur: Mutex::new(Arc::new(a)), written: Mutex::new(String::new()) }, why)
    }
    pub fn get(&self) -> Arc<Active> {
        crate::link::lock(&self.cur).clone()
    }
    pub fn set(&self, a: Active) {
        *crate::link::lock(&self.cur) = Arc::new(a);
    }
    /// Writes `INIT_HOME/root/catalog.json` when its content changed. `charter`: the charter's own providers and models
    /// (`custom`, `local`; lane EGR's PV-16), in the view's shapes, after the catalog's.
    pub fn publish(&self, ih_root: &Path, owner: &BTreeMap<(String, String), Prices>, accept: &[String], charter: &(Vec<Value>, Vec<Value>)) {
        let a = self.get();
        let made_of = format!("{} {} {owner:?} {accept:?} {charter:?}", a.cat.sha256, a.source);
        let mut w = crate::link::lock(&self.written);
        if !ih_root.is_dir() || *w == made_of {
            return;
        }
        let mut v = view(&a, owner, accept);
        for (k, xs) in [("providers", &charter.0), ("models", &charter.1)] {
            v[k].as_array_mut().into_iter().for_each(|arr| arr.extend(xs.iter().cloned()));
        }
        let Ok(s) = icj(&v) else { return };
        if util::write_atomic(&ih_root.join("catalog.json"), format!("{s}\n").as_bytes(), 0o644).is_ok() {
            *w = made_of;
        }
    }
}
