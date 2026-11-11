//! The Root's published model catalog, `INIT_HOME/root/catalog.json` (providers v2 §3.6; the format is lane CAT's
//! contract v1, docs/root/catalog.md §5). The kernel reads routes, billing and measurement prices from it and nothing
//! else; the view carries no host, base path, key or OAuth setting. Unknown keys are ignored, so the view can grow
//! under `v: 1`; a newer `v` is refused and the kernel keeps its own tables.

use crate::config::{ModelTable, Prices, Schedule, Window};
use crate::routes::Route;
use crate::tap::Family;
use crate::time::parse_offset;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// The view's path under `INIT_HOME`.
pub const FILE: &str = "root/catalog.json";
/// A view larger than this is refused (lane D's full catalog is about 0.2 MB).
const MAX_BYTES: u64 = 8 << 20;

#[derive(Clone, Debug, Deserialize)]
pub struct View {
    pub v: u64,
    pub catalog_version: String,
    #[serde(default)]
    pub providers: Vec<ViewProvider>,
    #[serde(default)]
    pub models: Vec<ViewModel>,
    #[serde(default)]
    pub schedules: BTreeMap<String, ViewSchedule>,
    #[serde(default)]
    pub calendars: BTreeMap<String, ViewCalendar>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewProvider {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub routes: Vec<ViewRoute>,
}

/// A zone-facing route: `path` follows `/<provider id>/` on the wire.
#[derive(Clone, Debug, Deserialize)]
pub struct ViewRoute {
    #[serde(default)]
    pub api: Option<String>,
    pub meter: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewModel {
    pub provider: String,
    pub model: String,
    pub enabled: bool,
    pub billing: String,
    #[serde(default)]
    pub shadow_price: Option<String>,
    pub max_out: u64,
    #[serde(default)]
    pub default_max_tokens: Option<u64>,
    #[serde(default)]
    pub price: Option<ViewPrice>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewPrice {
    pub priced_by: String,
    #[serde(default)]
    pub schedule: Option<String>,
    pub windows: BTreeMap<String, ViewWindow>,
    #[serde(default)]
    pub tiers: Vec<ViewTier>,
    #[serde(default)]
    pub changes: Vec<ViewChange>,
    /// `"<field>:<value>"` → factor in ppm, or null for a value the Root refuses.
    #[serde(default)]
    pub multipliers: BTreeMap<String, Option<u64>>,
    #[serde(default = "ppm_one")]
    pub fee_ppm: u64,
}

fn ppm_one() -> u64 {
    1_000_000
}

/// Prices in µUSD per million tokens, which is pico-USD per token: the integers carry over unchanged.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ViewWindow {
    pub input: u64,
    pub cached_input: u64,
    pub cache_write_5m: u64,
    pub cache_write_30m: u64,
    pub cache_write_1h: u64,
    pub cache_write_12h: u64,
    pub output: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewTier {
    pub above_prompt_tokens: u64,
    #[serde(default)]
    pub measure: String,
    pub windows: BTreeMap<String, ViewWindow>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewChange {
    /// `YYYY-MM-DD`.
    pub effective: String,
    #[serde(default)]
    pub tiers: Vec<ViewTier>,
    pub windows: BTreeMap<String, ViewWindow>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewSchedule {
    pub tz: String,
    pub default: String,
    #[serde(default)]
    pub windows: Vec<ViewRule>,
    #[serde(default)]
    pub holiday_window: Option<String>,
    #[serde(default)]
    pub dearest: Option<String>,
    #[serde(default)]
    pub doubt_calendar: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewRule {
    pub days: String,
    pub from: String,
    pub to: String,
    #[serde(rename = "use")]
    pub use_: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ViewCalendar {
    pub tz: String,
    #[serde(default)]
    pub dates: Vec<String>,
}

/// Read the view: `Ok(None)` when there is none, `Err` when it is unreadable, too large, not the format or newer.
pub fn read(home: &Path) -> Result<Option<View>, String> {
    let p = home.join(FILE);
    let meta = match std::fs::metadata(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{FILE}: {e}")),
    };
    if meta.len() > MAX_BYTES {
        return Err(format!("{FILE}: {} bytes, over {MAX_BYTES}", meta.len()));
    }
    let bytes = std::fs::read(&p).map_err(|e| format!("{FILE}: {e}"))?;
    parse(&bytes).map(Some)
}

/// Parse a view; a format other than `v: 1` is refused.
pub fn parse(bytes: &[u8]) -> Result<View, String> {
    let v: View = serde_json::from_slice(bytes).map_err(|e| format!("{FILE}: {e}"))?;
    if v.v != 1 {
        return Err(format!("{FILE}: format v{} is not v1 (this kernel reads v1)", v.v));
    }
    Ok(v)
}

/// The kernel family of a view route's `api`; `None` for an api this kernel does not meter (`converse`, PV-15b).
pub fn family(api: Option<&str>) -> Option<Family> {
    match api {
        None => Some(Family::None),
        Some("chat_completions") => Some(Family::OpenAiChat),
        Some("messages") => Some(Family::Anthropic),
        Some("responses") => Some(Family::OpenAiResponses),
        Some("gemini_generate") => Some(Family::Gemini),
        Some("gemini_interactions") => Some(Family::GeminiInteractions),
        Some(_) => None,
    }
}

impl View {
    pub fn provider(&self, id: &str) -> Option<&ViewProvider> {
        self.providers.iter().find(|p| p.id == id)
    }

    pub fn model(&self, key: &str) -> Option<&ViewModel> {
        let (p, m) = key.split_once('/')?;
        self.models.iter().find(|x| x.provider == p && x.model == m)
    }

    /// A provider's kernel routes. Free routes are unmetered and of family `none`, as in the presets; a billed route
    /// needs a family this kernel meters. Skipped routes are named in `notes`.
    pub fn routes(&self, p: &ViewProvider, notes: &mut Vec<String>) -> Vec<Route> {
        let mut out = Vec::new();
        for r in &p.routes {
            let family = match r.meter.as_str() {
                "free" => Some(Family::None),
                "billed" => family(r.api.as_deref()).filter(|f| *f != Family::None),
                _ => None,
            };
            let method = r.method.to_ascii_uppercase();
            match family {
                Some(family) if matches!(method.as_str(), "GET" | "POST") && !crate::routes::bad_path(&r.path) => out.push(Route {
                    method,
                    path: r.path.clone(),
                    family,
                    metered: r.meter == "billed",
                    query: r.query.clone(),
                }),
                _ => notes.push(format!(
                    "{FILE}: {} route {} {} ({}, api {:?}) is not in the kernel's table",
                    p.id, r.method, r.path, r.meter, r.api
                )),
            }
        }
        out
    }

    /// The measurement table of one view row; `None` for a disabled row, or a priced row without a price.
    pub fn table(&self, m: &ViewModel) -> Option<ModelTable> {
        if !m.enabled {
            return None;
        }
        let reserve = m.default_max_tokens.unwrap_or(m.max_out).max(1);
        if m.billing != "tokens" {
            // Plan and local rows cost nothing; `cost_ref` comes from the row their `shadow_price` names.
            let shadow = m.shadow_price.as_deref().and_then(|k| self.model(k)).and_then(|s| self.priced(s, reserve));
            return Some(ModelTable {
                prices: [("standard".to_string(), Prices::default())].into(),
                reference_window: "standard".into(),
                reserve_output_tokens: reserve,
                plan: m.billing == "plan",
                shadow: shadow.map(Box::new),
                ..ModelTable::default()
            });
        }
        self.priced(m, reserve)
    }

    fn priced(&self, m: &ViewModel, reserve: u64) -> Option<ModelTable> {
        let p = m.price.as_ref()?;
        let sched = p.schedule.as_ref().and_then(|s| self.schedules.get(s));
        let schedule = sched.and_then(|s| self.schedule(s));
        let reference_window = match (&schedule, sched.and_then(|s| s.dearest.clone())) {
            (Some(_), Some(d)) => d,
            (Some(_), None) => dearest(&p.windows),
            (None, _) => p.windows.keys().next().cloned().unwrap_or_else(|| "standard".into()),
        };
        let mut changes = Vec::new();
        for c in &p.changes {
            let Some(day) = crate::time::parse_rfc3339(&format!("{}T00:00:00Z", c.effective)) else {
                continue;
            };
            changes.push(crate::config::PriceChange {
                // An increase applies from the date's first instant on Earth (UTC+14), a decrease from its last (UTC−12);
                // between the two the dearer of both is measured, as the Root bills (docs/root/catalog.md §3).
                from_ms: day.saturating_sub(14 * 3_600_000),
                until_ms: day + 36 * 3_600_000,
                prices: windows(&c.windows),
                tiers: tiers(&c.tiers),
            });
        }
        Some(ModelTable {
            prices: windows(&p.windows),
            tiers: tiers(&p.tiers),
            reserve_output_tokens: reserve,
            reference_window,
            tier_uncached: p.tiers.iter().any(|t| t.measure == "uncached"),
            multipliers: Some(p.multipliers.iter().filter_map(|(k, v)| Some((k.clone(), (*v)?))).collect()),
            fee_ppm: p.fee_ppm,
            schedule: Some(schedule),
            changes,
            from_view: true,
            catalog_priced: p.priced_by == "catalog",
            ..ModelTable::default()
        })
    }

    /// A schedule as the kernel measures it: the vendor's official windows, holidays from the doubt calendar on the
    /// holiday window. (The Root's conservative rule bills peak on doubt; measurement follows the vendor's rule.)
    fn schedule(&self, s: &ViewSchedule) -> Option<Schedule> {
        let offset_min = parse_offset(&s.tz)?;
        let cal = s.doubt_calendar.as_ref().and_then(|c| self.calendars.get(c));
        let mut ws = Vec::new();
        for w in &s.windows {
            let (Some(days), Some(from_min), Some(to_min)) = (crate::config::parse_days(&w.days), crate::config::parse_hhmm(&w.from), crate::config::parse_hhmm(&w.to)) else {
                return None;
            };
            ws.push(Window { days, from_min, to_min, use_: w.use_.clone() });
        }
        Some(Schedule {
            offset_min,
            default: s.default.clone(),
            windows: ws,
            dates_offset_min: cal.and_then(|c| parse_offset(&c.tz)).unwrap_or(offset_min),
            default_dates: cal.map(|c| c.dates.iter().cloned().collect()).unwrap_or_default(),
            holiday_window: s.holiday_window.clone().unwrap_or_else(|| s.default.clone()),
        })
    }
}

fn prices(w: &ViewWindow) -> Prices {
    // The kernel's tap has two write classes: the short one (Anthropic's 5-minute, OpenAI's 30-minute writes; a class
    // the provider does not price carries the input price, so the larger is the one that is priced) and the long one.
    Prices {
        input: w.input,
        cache_read: w.cached_input,
        cache_write: w.cache_write_5m.max(w.cache_write_30m),
        cache_write_1h: w.cache_write_1h.max(w.cache_write_12h),
        output: w.output,
    }
}

fn windows(w: &BTreeMap<String, ViewWindow>) -> BTreeMap<String, Prices> {
    w.iter().map(|(k, v)| (k.clone(), prices(v))).collect()
}

fn tiers(t: &[ViewTier]) -> Vec<(u64, BTreeMap<String, Prices>)> {
    let mut v: Vec<_> = t.iter().map(|t| (t.above_prompt_tokens, windows(&t.windows))).collect();
    v.sort_by_key(|t| t.0);
    v
}

/// The window with the dearest output price (a view without `dearest`).
fn dearest(w: &BTreeMap<String, ViewWindow>) -> String {
    w.iter().max_by_key(|(_, p)| (p.output, p.input)).map(|(k, _)| k.clone()).unwrap_or_else(|| "standard".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PriceChange;

    fn fixture() -> View {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/view/catalog-embedded.json");
        parse(&std::fs::read(p).unwrap()).unwrap()
    }

    fn ms(s: &str) -> u64 {
        crate::time::parse_rfc3339(s).unwrap()
    }

    /// The format: `v` other than 1 and garbage are refused; unknown keys are not.
    #[test]
    fn parse_refuses_newer_formats_only() {
        assert!(parse(br#"{"v":2,"catalog_version":"x"}"#).unwrap_err().contains("v2"));
        assert!(parse(b"[").is_err());
        let v = parse(br#"{"v":1,"catalog_version":"2026.11.03.1","later":{"x":1},"providers":[{"id":"p","routes":[],"new":1}]}"#).unwrap();
        assert_eq!(v.providers[0].id, "p");
    }

    /// The fixture is the Root's own view (root/crates/init-root/src/models.rs keeps it so).
    #[test]
    fn routes_families_and_the_stricter_subset() {
        let v = fixture();
        let mut notes = Vec::new();
        let sorted = |mut r: Vec<Route>| {
            r.sort_by(|a, b| (&a.method, &a.path).cmp(&(&b.method, &b.path)));
            r
        };
        for (id, preset) in [("deepseek", crate::routes::Preset::Deepseek), ("anthropic", crate::routes::Preset::Anthropic), ("openai", crate::routes::Preset::Openai)] {
            assert_eq!(sorted(v.routes(v.provider(id).unwrap(), &mut notes)), sorted(preset.routes()), "{id}'s view routes are its preset's");
        }
        let g = v.routes(v.provider("google").unwrap(), &mut notes);
        let fams: Vec<(&str, Family, bool, Option<&str>)> = g.iter().map(|r| (r.path.as_str(), r.family, r.metered, r.query.as_deref())).collect();
        assert_eq!(fams, [
            ("v1beta/models/{model}:streamGenerateContent", Family::Gemini, true, Some("alt=sse")),
            ("v1beta/models/{model}:generateContent", Family::Gemini, true, None),
            ("v1beta/models/{model}:countTokens", Family::None, false, None),
            ("v1beta/interactions", Family::GeminiInteractions, true, None),
            ("v1beta/models", Family::None, false, None),
        ]);
        assert!(notes.is_empty(), "{notes:?}");
        // A billed api this kernel does not meter (converse, PV-15b) stays out, and is said.
        let p = ViewProvider { id: "b".into(), kind: "cloud".into(), routes: vec![
            ViewRoute { api: Some("converse".into()), meter: "billed".into(), method: "POST".into(), path: "model/{model}/converse".into(), query: None },
            ViewRoute { api: None, meter: "metered".into(), method: "GET".into(), path: "x".into(), query: None },
            ViewRoute { api: Some("messages".into()), meter: "billed".into(), method: "PUT".into(), path: "y".into(), query: None },
        ] };
        assert!(v.routes(&p, &mut notes).is_empty());
        assert_eq!(notes.len(), 3, "{notes:?}");
    }

    /// Measurement tables: the scheduled DeepSeek row with its holidays, a plan row measured by its shadow, a
    /// disabled row out, Argon's dated change at the Root's instants.
    #[test]
    fn tables_from_the_view() {
        let v = fixture();
        let flash = v.table(v.model("deepseek/deepseek-flash").unwrap()).unwrap();
        assert_eq!(flash.prices["peak"], Prices { input: 300_000, cache_read: 6_000, cache_write: 300_000, cache_write_1h: 300_000, output: 1_200_000 });
        assert_eq!((flash.reference_window.as_str(), flash.reserve_output_tokens, flash.catalog_priced), ("peak", 65_536, true));
        let s = flash.schedule.clone().unwrap().unwrap();
        assert_eq!((s.default.as_str(), s.holiday_window.as_str(), s.dates_offset_min, s.windows.len()), ("offpeak", "offpeak", 480, 2));
        assert!(s.default_dates.contains("2026-10-01"));
        // 2026-11-03 is a Tuesday: 02:00Z is peak, 05:00Z off-peak; 2026-10-01 (a holiday) 02:00Z off-peak.
        let p = crate::config::Provider { id: "deepseek".into(), preset: None, anthropic_shaped: false, plan: false, enabled: true, routes: vec![],
            multipliers: Default::default(), schedule: None, models: Default::default() };
        let w = |t: &str| crate::pricing::window_for(&p, &flash, ms(t));
        assert_eq!((w("2026-11-03T02:00:00Z"), w("2026-11-03T05:00:00Z"), w("2026-10-01T02:00:00Z")), ("peak".into(), "offpeak".into(), "offpeak".into()));
        // The plan row: free, and `cost_ref` from openai/gpt-6.1-sol.
        let plan = v.table(v.model("openai-chatgpt/gpt-6.1-sol").unwrap()).unwrap();
        assert!(plan.plan && plan.prices["standard"] == Prices::default());
        let shadow = plan.shadow.as_deref().unwrap();
        assert_eq!(shadow.prices["standard"].input, v.table(v.model("openai/gpt-6.1-sol").unwrap()).unwrap().prices["standard"].input);
        assert_eq!(shadow.multipliers.as_ref().unwrap()["service_tier:flex"], 500_000);
        assert!(!shadow.tiers.is_empty(), "the 272K tier");
        // A disabled row has no table.
        let off = v.models.iter().find(|m| !m.enabled).expect("the catalog disables some rows");
        assert!(v.table(off).is_none(), "{}", off.model);
        // Argon doubles on 2026-12-01: old until its first instant on Earth, the dearer of both until its last, new.
        let argon = v.table(v.model("google/gemini-4-argon").unwrap()).unwrap();
        let input = |t: &str| argon.at(ms(t)).prices["standard"].input;
        assert_eq!(input("2026-11-30T09:59:59Z"), 2_000_000);
        assert_eq!(input("2026-11-30T10:00:00Z"), 4_000_000);
        assert_eq!(input("2026-12-02T12:00:00Z"), 4_000_000);
        // A decrease: the old (dearer) price until the date's last instant on Earth.
        let mut down = argon.clone();
        down.changes = vec![PriceChange { prices: [("standard".to_string(), Prices { input: 1_000_000, ..Prices::default() })].into(), ..argon.changes[0].clone() }];
        let input = |t: &str| down.at(ms(t)).prices["standard"].input;
        assert_eq!((input("2026-11-30T10:00:00Z"), input("2026-12-02T11:59:59Z"), input("2026-12-02T12:00:00Z")), (2_000_000, 2_000_000, 1_000_000));
    }
}
