//! PV-01 tests (providers-v2.md §8): CAT-T01…12, the worked vectors MF-01…08 and MF-10 (MF-09's own price; its
//! gateway cross-check is PV-04's), and the upgrade guard: on today's six models the catalog bills exactly what the
//! v0.5.6 charter bills for the same usage.

use super::price::{self, Calendar, Clock, Ctx, Mode, Prices, Tokens, Unpriced};
use super::*;
use crate::util::parse_rfc3339;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha512};

fn t(s: &str) -> i64 {
    parse_rfc3339(s).unwrap_or_else(|| panic!("{s}"))
}

const CAPS: &str = "status = \"current\"\ncontext = 200000\nmax_out = 64000\ndefault_max_tokens = 32000\ntools = true\nimages = true\n\
    reasoning = \"optional\"\ntier = \"strong\"\nbilling = \"tokens\"\nconfidence = \"official\"\nwire_verified = \"docs\"\n\
    source_url = \"https://example.com/pricing\"\nverified_date = \"2026-10-20\"\n";

fn prov(id: &str, host: &str, extra: &str, routes: &[(&str, &str)]) -> String {
    let r: Vec<String> = routes.iter().map(|(p, a)| format!("{{ method = \"POST\", path = \"{p}\", api = \"{a}\", meter = \"billed\" }}")).collect();
    format!("[providers.{id}]\nkind = \"api\"\nhost = \"{host}\"\nauth = [\"bearer\"]\ntos = \"allowed\"\n{extra}routes = [{}, {{ method = \"GET\", path = \"models\", meter = \"free\" }}]\n\n", r.join(", "))
}

fn row(key: &str, apis: &str, price: &str) -> String {
    format!("[models.\"{key}\"]\napis = [\"{apis}\"]\n{CAPS}\n[models.\"{key}\".price]\n{price}\n")
}

/// The research rows of §3.2.4's worked vectors, plus a DeepSeek schedule with a verified calendar.
pub(crate) fn research() -> String {
    let mut s = String::from("schema = 1\nversion = \"2026.10.20.1\"\nverified_through = \"2026-10-20\"\n\n\
        [calendars.cn]\ntz = \"+08:00\"\nknown_through = \"2026-12-31\"\ndates = [\"2026-10-01\", \"2026-10-02\"]\nworkdays = [\"2026-10-10\"]\n\
        source_url = \"https://www.gov.cn/\"\nverified_date = \"2026-10-20\"\n\n\
        [schedules.deepseek]\ntz = \"+00:00\"\ndefault = \"offpeak\"\nwindows = [ { days = \"mon-fri\", from = \"01:00\", to = \"04:00\", use = \"peak\" },\n\
          { days = \"mon-fri\", from = \"06:00\", to = \"10:00\", use = \"peak\" } ]\nholiday_window = \"offpeak\"\ndearest = \"peak\"\ncheap = \"offpeak\"\n\
        margin_s = 900\ndoubt_calendar = \"cn\"\nsource_url = \"https://api-docs.deepseek.com/quick_start/pricing/\"\nverified_date = \"2026-10-20\"\n\n");
    s += &prov("anthropic", "api.anthropic.com:443", "", &[("v1/messages", "messages")]);
    s += &prov("openai", "api.openai.com:443", "", &[("v1/responses", "responses")]);
    s += &prov("deepseek", "api.deepseek.com:443", "", &[("chat/completions", "chat_completions")]);
    s += &prov("google", "generativelanguage.googleapis.com:443", "base_path = \"v1beta\"\n", &[("models/{model}:streamGenerateContent", "gemini_generate")]);
    s += &prov("xai", "api.x.ai:443", "", &[("v1/responses", "responses")]);
    s += &prov("openrouter", "openrouter.ai:443", "base_path = \"api/v1\"\naccount_fee_permille = 55\n", &[("chat/completions", "chat_completions")]);
    s += &row("anthropic/claude-opus-5-5", "messages", "input = \"4.00\"\ncached_input = \"0.20\"\ncache_write = { \"5m\" = \"5.00\", \"1h\" = \"8.00\" }\n\
        output = \"20.00\"\nmultipliers = { \"inference_geo:us\" = \"1.10\", \"speed:fast\" = \"UNPRICED\" }\n");
    s += &row("anthropic/claude-haiku-5-5", "messages", "input = \"0.10\"\ncached_input = \"0.01\"\ncache_write = { \"5m\" = \"0.125\", \"1h\" = \"0.20\" }\n\
        output = \"0.50\"\n[[models.\"anthropic/claude-haiku-5-5\".price.tiers]]\nabove_prompt_tokens = 100_000\nmeasure = \"total_prompt\"\n\
        whole_request = true\ninput = \"0.50\"\ncached_input = \"0.05\"\ncache_write = { \"5m\" = \"0.625\", \"1h\" = \"1.00\" }\noutput = \"2.50\"\n");
    s += &row("anthropic/claude-sonnet-5-5", "messages", "input = \"2.00\"\ncached_input = \"0.10\"\ncache_write = { \"5m\" = \"2.50\", \"1h\" = \"4.00\" }\noutput = \"10.00\"\n");
    s += &row("openai/gpt-6.1-sol", "responses", "input = \"2.00\"\ncached_input = \"0.10\"\ncache_write = { \"30m\" = \"2.50\", \"12h\" = \"5.00\" }\noutput = \"10.00\"\n\
        [[models.\"openai/gpt-6.1-sol\".price.tiers]]\nabove_prompt_tokens = 272_000\ninput = \"4.00\"\ncached_input = \"0.20\"\ncache_write = { \"30m\" = \"5.00\", \"12h\" = \"10.00\" }\noutput = \"15.00\"\n");
    s += &row("openai/gpt-6-astra", "responses", "input = \"10.00\"\ncached_input = \"1.00\"\ncache_write = { \"30m\" = \"12.50\" }\noutput = \"50.00\"\n\
        multipliers = { \"service_tier:flex\" = \"0.5\" }\n[[models.\"openai/gpt-6-astra\".price.tiers]]\nabove_prompt_tokens = 272_000\n\
        input = \"20.00\"\ncached_input = \"2.00\"\ncache_write = { \"30m\" = \"25.00\" }\noutput = \"75.00\"\n");
    s += &row("openai/gpt-5.6-sol", "responses", "input = \"4.00\"\ncached_input = \"0.40\"\ncache_write = { \"30m\" = \"5.00\" }\noutput = \"20.00\"\nvalid_until = \"2026-11-21\"\n");
    s += &row("deepseek/deepseek-flash", "chat_completions", "schedule = \"deepseek\"\nreasoning = \"output\"\n\
        [models.\"deepseek/deepseek-flash\".price.windows.peak]\ninput = \"0.30\"\ncached_input = \"0.006\"\noutput = \"1.20\"\n\
        [models.\"deepseek/deepseek-flash\".price.windows.offpeak]\ninput = \"0.15\"\ncached_input = \"0.003\"\noutput = \"0.60\"\n");
    s += &row("google/gemini-4-argon", "gemini_generate", "input = \"2.00\"\ncached_input = \"0.10\"\noutput = \"10.00\"\n\
        [[models.\"google/gemini-4-argon\".price.changes]]\neffective = \"2026-12-01\"\ninput = \"4.00\"\ncached_input = \"0.20\"\noutput = \"20.00\"\n");
    s += &row("xai/grok-4.7", "responses", "input = \"2.00\"\ncached_input = \"0.50\"\noutput = \"6.00\"\n[[models.\"xai/grok-4.7\".price.tiers]]\n\
        above_prompt_tokens = 199_999\ninput = \"4.00\"\ncached_input = \"1.00\"\noutput = \"12.00\"\n");
    s += &row("openrouter/anthropic/claude-sonnet-5-5", "chat_completions", "from = \"anthropic/claude-sonnet-5-5\"\n");
    s
}

fn cat() -> Catalog {
    load(research().as_bytes()).unwrap_or_else(|e| panic!("{}", e.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")))
}

fn rate<'a>(c: &'a Catalog, key: &str) -> &'a price::Rate {
    c.models[key].rate.as_ref().unwrap()
}

/// A bill at peak (no schedule, or `meter.window = "peak"`), at `at`.
fn bill(c: &Catalog, key: &str, at: &str, tok: Tokens, req: &[&str]) -> Result<u64, Unpriced> {
    let r = rate(c, key);
    let (sched, cal) = c.time(r);
    let req: Vec<String> = req.iter().map(|x| x.to_string()).collect();
    price::cost(r, Ctx { sched, cal, mode: Mode::Peak, clock_ok: false }, t(at), t(at), &tok, &req, &[], 1_000_000).map(|b| b.cost)
}

const AT: &str = "2026-10-21T12:00:00Z";

#[test]
fn the_built_in_catalog_passes_its_rules_and_the_research_rows_compile() {
    let c = load(EMBEDDED.as_bytes()).unwrap_or_else(|e| panic!("{}", e.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")));
    // the six models v0.5.6 prices are rows of it (lane D's full catalog keeps them; PV-02)
    for k in ["deepseek/deepseek-flash", "deepseek/deepseek-v4-pro", "anthropic/claude-opus-5-5", "anthropic/claude-sonnet-5-5", "openai/gpt-6.1-sol", "openai/gpt-6-astra"] {
        assert!(c.models.get(k).is_some_and(|m| Catalog::enabled(m, &[])), "{k}");
    }
    assert!(c.warnings.iter().all(|w| ["CAT-4", "CAT-5", "CAT-10"].contains(&w.rule)), "{:?}", c.warnings);
    // every api the research rows use has a usage parser in this build (generateContent since PV-04)
    let r = cat();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    // a billed route whose api has none (Interactions) loads with a CAT-10 warning; its requests are refused at run time
    let route = "api = \"gemini_generate\", meter = \"billed\" }";
    let src = research().replacen(route, &format!("{route}, {{ method = \"POST\", path = \"interactions\", api = \"gemini_interactions\", meter = \"billed\" }}"), 1);
    let w = load(src.as_bytes()).unwrap_or_else(|e| panic!("{e:?}")).warnings;
    assert_eq!(w.iter().map(|w| (w.rule, w.path.as_str())).collect::<Vec<_>>(), [("CAT-10", "providers.google.routes[1]")], "{w:?}");
}

/// MF-01…08, MF-10 and MF-09's own price (§3.2.4), exact to the µUSD.
#[test]
fn the_worked_vectors_bill_exactly() {
    let c = cat();
    let tok = |u, r, w5, w30, w60, o| Tokens { u, r, w5, w30, w60, w720: 0, o };
    assert_eq!(bill(&c, "anthropic/claude-opus-5-5", AT, tok(10_000, 200_000, 5_000, 0, 2_000, 3_000), &["inference_geo:us"]), Ok(199_100), "MF-01");
    assert_eq!(bill(&c, "anthropic/claude-haiku-5-5", AT, tok(29_999, 70_001, 0, 0, 0, 1_000), &[]), Ok(4_200), "MF-02 (a)");
    assert_eq!(bill(&c, "anthropic/claude-haiku-5-5", AT, tok(30_000, 70_001, 0, 0, 0, 1_000), &[]), Ok(21_001), "MF-02 (b)");
    assert_eq!(bill(&c, "openai/gpt-6.1-sol", AT, tok(40_000, 250_000, 0, 10_000, 0, 2_000), &[]), Ok(290_000), "MF-03");
    let w12 = Tokens { u: 1_000, w720: 10_000, o: 100, ..Tokens::default() };
    assert_eq!(bill(&c, "openai/gpt-6.1-sol", AT, w12, &[]), Ok(53_000), "12-hour writes at their price: 1,000×2 + 10,000×5 + 100×10");
    assert_eq!(bill(&c, "openai/gpt-6-astra", AT, tok(40_000, 250_000, 0, 10_000, 0, 2_000), &["service_tier:flex"]), Ok(850_000), "MF-04");
    assert_eq!(bill(&c, "google/gemini-4-argon", "2026-11-30T09:59:59Z", tok(10_000, 40_000, 0, 0, 0, 4_000), &[]), Ok(64_000), "MF-06 (a)");
    assert_eq!(bill(&c, "google/gemini-4-argon", "2026-11-30T10:00:00Z", tok(10_000, 40_000, 0, 0, 0, 4_000), &[]), Ok(128_000), "MF-06 (b)");
    assert_eq!(bill(&c, "anthropic/claude-sonnet-5-5", AT, tok(1_000, 0, 0, 0, 20_000, 500), &[]), Ok(87_000), "MF-07");
    assert_eq!(bill(&c, "xai/grok-4.7", AT, tok(99_999, 100_000, 0, 0, 0, 1_000), &[]), Ok(255_998), "MF-08 (a)");
    assert_eq!(bill(&c, "xai/grok-4.7", AT, tok(100_000, 100_000, 0, 0, 0, 1_000), &[]), Ok(512_000), "MF-08 (b)");
    assert_eq!(bill(&c, "openrouter/anthropic/claude-sonnet-5-5", AT, tok(1_000, 0, 0, 0, 0, 1_000), &[]), Ok(12_660), "MF-09, own price");
    assert_eq!(price::reserve(rate(&c, "anthropic/claude-sonnet-5-5"), t(AT), 40_000, 64_000, &[], 1_000_000), Ok(800_000), "MF-10");
    // MF-05: DeepSeek at peak, and off-peak when the conservative rule grants it
    let r = rate(&c, "deepseek/deepseek-flash");
    let (sched, cal) = c.time(r);
    let ds = tok(2_000, 8_000, 0, 0, 0, 500);
    let at = |mode, s: &str| price::cost(r, Ctx { sched, cal, mode, clock_ok: true }, t(s), t(s), &ds, &[], &[], 1_000_000).unwrap();
    assert_eq!((at(Mode::Peak, "2026-10-24T12:00:00Z").cost, at(Mode::Conservative, "2026-10-24T12:00:00Z").cost), (1_248, 624), "MF-05");
}

fn win(c: &Catalog, a: &str, e: &str, clock_ok: bool, mode: Mode) -> (String, &'static str) {
    let r = rate(c, "deepseek/deepseek-flash");
    let (sched, cal) = c.time(r);
    price::window(r, Ctx { sched, cal, mode, clock_ok }, t(a), t(e))
}

/// CAT-T01, CAT-T02, CAT-T02d: the shrunken spans of a weekday and a weekend (2026-10-21 is a Wednesday).
#[test]
fn the_conservative_rule_grants_off_peak_only_inside_a_shrunken_span() {
    let c = cat();
    let w = |a: &str, e: &str| win(&c, a, e, true, Mode::Conservative).0;
    let d = "2026-10-21T";
    for (a, e, want) in [("00:44:00", "00:44:59", "offpeak"), ("00:44:30", "00:45:01", "peak"), ("04:14:59", "04:20:00", "peak"),
        ("04:15:00", "05:45:00", "offpeak"), ("05:45:00", "05:45:01", "peak"), ("10:15:00", "10:20:00", "offpeak"), ("00:30:00", "04:30:00", "peak")] {
        assert_eq!(w(&format!("{d}{a}Z"), &format!("{d}{e}Z")), want, "CAT-T01 [{a}, {e}]");
    }
    assert_eq!(win(&c, "2026-10-21T00:30:00Z", "2026-10-21T04:30:00Z", true, Mode::Conservative).1, "peak_overlap");
    assert_eq!(win(&c, "2026-10-21T04:14:59Z", "2026-10-21T04:20:00Z", true, Mode::Conservative).1, "margin");
    // Friday 2026-10-23 10:15 to Monday 2026-10-26 00:45
    for s in ["2026-10-23T10:15:00Z", "2026-10-24T02:00:00Z", "2026-10-26T00:44:00Z"] {
        assert_eq!(w(s, s), "offpeak", "CAT-T02 {s}");
    }
    assert_eq!(w("2026-10-26T00:46:00Z", "2026-10-26T00:46:00Z"), "peak", "CAT-T02 Monday 00:46");
    assert_eq!(win(&c, "2026-10-24T02:00:00Z", "2026-10-24T02:00:00Z", true, Mode::Peak), ("peak".into(), "meter_peak"), "CAT-T02d");
}

/// CAT-T02b: holiday doubt at the calendar's offset, a make-up workday, a date after `known_through`, nothing known.
#[test]
fn holidays_workdays_and_unknown_calendars_bill_peak() {
    let c = cat();
    // 2026-10-01 is a holiday at +08:00: 2026-09-30T16:00Z is already that date there (a Wednesday, off-peak in UTC)
    assert_eq!(win(&c, "2026-09-30T16:00:00Z", "2026-09-30T16:00:00Z", true, Mode::Conservative), ("peak".into(), "holiday_doubt"));
    assert_eq!(win(&c, "2026-09-30T15:00:00Z", "2026-09-30T15:00:00Z", true, Mode::Conservative).0, "offpeak", "the hour before it");
    assert_eq!(win(&c, "2026-10-10T12:00:00Z", "2026-10-10T12:00:00Z", true, Mode::Conservative), ("peak".into(), "holiday_doubt"), "a make-up Saturday");
    assert_eq!(win(&c, "2027-01-02T12:00:00Z", "2027-01-02T12:00:00Z", true, Mode::Conservative), ("peak".into(), "calendar_unknown"), "after known_through");
    let unknown = load(research().replacen("known_through = \"2026-12-31\"\ndates = [\"2026-10-01\", \"2026-10-02\"]\nworkdays = [\"2026-10-10\"]",
        "known_through = \"\"\ndates = []\nworkdays = []", 1).as_bytes()).unwrap();
    let r = rate(&unknown, "deepseek/deepseek-flash");
    let (sched, cal) = unknown.time(r);
    assert_eq!(price::window(r, Ctx { sched, cal, mode: Mode::Conservative, clock_ok: true }, t("2026-10-24T02:00:00Z"), t("2026-10-24T02:00:00Z")),
        ("peak".into(), "calendar_unknown"), "known_through = \"\" (v0.6.0's start): peak on every date");
    let no_cal = Calendar { off: 0, known: None, dates: Default::default(), workdays: Default::default() };
    assert_eq!(price::window(r, Ctx { sched, cal: Some(&no_cal), mode: Mode::Conservative, clock_ok: true }, t("2026-10-24T02:00:00Z"),
        t("2026-10-24T02:00:00Z")).1, "calendar_unknown");
}

/// CAT-T02c: the clock check.
#[test]
fn a_doubtful_clock_bills_peak_until_a_fresh_good_sample() {
    let c = cat();
    let (h, s) = (3_600_000, "2026-10-24T02:00:00Z");
    let w = t(s);
    let ok = |clock: &Clock, wall: i64, mono: i64| win(&c, s, s, clock.trusted(wall, mono), Mode::Conservative);
    let mut clock = Clock::default();
    assert_eq!(ok(&clock, w, 0), ("peak".into(), "clock_doubt"), "no sample since start");
    clock.sample(w - 7 * h, w - 7 * h, 0);
    assert_eq!(ok(&clock, w, 7 * h).1, "clock_doubt", "a sample 7 h old");
    clock.sample(w + 61_000, w, 10 * h);
    assert_eq!(ok(&clock, w, 10 * h).1, "clock_doubt", "skew 61 s");
    clock.sample(w, w, 20 * h);
    assert_eq!(ok(&clock, w + 3_000 + 60_000, 20 * h + 60_000).1, "clock_doubt", "the wall clock jumped 3 s");
    assert_eq!(ok(&clock, w + 60_000, 20 * h + 60_000), ("offpeak".into(), "cheap"), "a fresh good sample");
    clock.sample(w - 60_000, w, 30 * h);
    assert!(clock.trusted(w, 30 * h), "60 s of skew is within the bound");
}

/// CAT-T03, CAT-T04, CAT-T05, CAT-T06, CAT-T07.
#[test]
fn tiers_changes_promotions_multipliers_and_rounding() {
    let c = cat();
    let tok = |u, r, o| Tokens { u, r, o, ..Tokens::default() };
    // CAT-T03: 100,000 prompt tokens, cache reads included, is the base; 100,001 the tier, for every class
    assert_eq!(bill(&c, "anthropic/claude-haiku-5-5", AT, tok(1, 99_999, 0), &[]), Ok(1_001), "⌈1×0.10 + 99,999×0.01⌉ µUSD");
    assert_eq!(bill(&c, "anthropic/claude-haiku-5-5", AT, tok(2, 99_999, 0), &[]), Ok(5_001), "every class at the tier: ⌈2×0.50 + 99,999×0.05⌉");
    // CAT-T04: the increase applies from 2026-12-01 00:00 at UTC+14; a reservation an hour before already uses it
    let argon = rate(&c, "google/gemini-4-argon");
    let r = |s: &str| price::reserve(argon, t(s), 1_000, 1_000, &[], 1_000_000).unwrap();
    assert_eq!((r("2026-11-30T08:59:59Z"), r("2026-11-30T09:00:00Z")), (12_000, 24_000));
    // a request admitted before the change and ending after it pays the new price; a decrease waits for UTC−12
    let span = |a: &str, e: &str| price::cost(argon, Ctx { sched: None, cal: None, mode: Mode::Peak, clock_ok: false }, t(a), t(e), &tok(1_000, 0, 0), &[], &[], 1_000_000).unwrap().cost;
    assert_eq!((span("2026-11-30T09:59:00Z", "2026-11-30T09:59:59Z"), span("2026-11-30T09:59:00Z", "2026-11-30T10:00:01Z")), (2_000, 4_000));
    // CAT-T05: GPT-5.6 Sol's promotion "through 2026-11-21" ends at 23:59:59 of that date at UTC+14
    assert!(bill(&c, "openai/gpt-5.6-sol", "2026-11-21T09:59:59Z", tok(1, 0, 0), &[]).is_ok());
    assert!(matches!(bill(&c, "openai/gpt-5.6-sol", "2026-11-21T10:00:00Z", tok(1, 0, 0), &[]), Err(Unpriced::PromotionEnded(_))));
    assert!(price::admit(rate(&c, "openai/gpt-5.6-sol"), t("2026-11-21T10:00:00Z"), &[]).is_err(), "refused at admission too");
    // CAT-T06: a priced modifier, an UNPRICED one, an unlisted one, a neutral one
    let opus = rate(&c, "anthropic/claude-opus-5-5");
    let f = |m: &str| price::factor(opus, &[m.to_string()], &[], 1_000_000);
    assert_eq!(f("inference_geo:us"), Ok((1_100_000, false)));
    assert_eq!(f("speed:fast"), Err(Unpriced::Modifier("speed:fast".into())));
    assert_eq!(f("service_tier:priority"), Err(Unpriced::Modifier("service_tier:priority".into())));
    assert_eq!(f("service_tier:auto"), Ok((1_000_000, false)));
    // a reported value overrides the requested one; an unlisted reported value bills at the dearest factor known, flagged
    // (review §4.3 S3: at least 2×; the row's own largest, ×1.1 here, was the bill, and ×1.0 on astra's flex-only row)
    assert_eq!(price::factor(opus, &["inference_geo:global".into()], &["inference_geo:us".into()], 1_000_000), Ok((1_100_000, false)));
    assert_eq!(price::factor(opus, &[], &["service_tier:priority".into()], 1_000_000), Ok((price::UNLISTED_PPM, true)));
    let astra = rate(&c, "openai/gpt-6-astra");
    assert_eq!(price::factor(astra, &[], &["service_tier:priority".into()], 1_000_000), Ok((2_000_000, true)), "was ×1.0");
    let mut dear = astra.clone();
    dear.unlisted_ppm = 3_000_000; // a catalog whose dearest listed factor is 3×
    assert_eq!(price::factor(&dear, &[], &["service_tier:priority".into()], 1_000_000), Ok((3_000_000, true)));
    let reload = load(research().replacen("\"service_tier:flex\" = \"0.5\"", "\"service_tier:flex\" = \"0.5\", \"service_tier:priority\" = \"2.5\"", 1)
        .as_bytes()).unwrap();
    assert_eq!(rate(&reload, "anthropic/claude-opus-5-5").unlisted_ppm, 2_500_000, "the catalog's dearest factor, on every row");
    // CAT-T07: each class price rounds up after the factor; the sum rounds up once
    let p = Prices { input: 3, cached: 1, w5: 7, w30: 0, w60: 9, w720: 0, output: 11 };
    let n = Tokens { u: 333_333, r: 1, w5: 2, w30: 0, w60: 3, w720: 0, o: 4 };
    // ⌈3×1.1⌉=4, ⌈1×1.1⌉=2, ⌈7×1.1⌉=8, ⌈9×1.1⌉=10, ⌈11×1.1⌉=13: (1,333,332 + 2 + 16 + 30 + 52) / 10^6 → 2
    assert_eq!(price::charge(&p, 1_100_000, &n), 2);
    assert_eq!(price::charge(&p, 1_000_000, &Tokens { u: 1, ..Tokens::default() }), 1, "one token at 3 µUSD/MTok rounds up to 1 µUSD");
    let one = Prices { input: 1, ..Prices::default() };
    assert_eq!(price::charge(&one, 1_100_000, &Tokens { u: 10_000_000, ..Tokens::default() }), 20, "⌈1 × 1.1⌉ = 2 µUSD/MTok, not 1.1");
    assert_eq!(price::charge(&p, 1_000_000, &Tokens::default()), 0);
    // what the agent reads in a class.unpriced refusal
    for (u, says) in [(Unpriced::NoRow, "no catalog row"), (Unpriced::Disabled, "not verified"), (Unpriced::PromotionEnded(20_413), "ended (2025-11-21)"),
        (Unpriced::Modifier("speed:fast".into()), "\"speed:fast\""), (Unpriced::NoParser("converse".into()), "no usage parser for the converse api"),
        (Unpriced::Window("peak".into()), "\"peak\" window")] {
        assert!(u.to_string().contains(says), "{u}");
    }
}

/// The v0.5.6 tap's split of a usage into classes, as `Usage::cost_with` clamps it (unsplit writes in the dearer
/// class; each class at most what is left of the input). PV-04 makes the tap report classes; this is the old shape.
fn split(u: &crate::egress::TapUsage, w5_dearer: bool, responses: bool) -> Tokens {
    let (w5, w1) = if w5_dearer { (u.cache_write + u.cache_write_unsplit, u.cache_write_1h) } else { (u.cache_write, u.cache_write_1h + u.cache_write_unsplit) };
    let cr = u.cache_read.min(u.input);
    let w1 = w1.min(u.input - cr);
    let w5 = w5.min(u.input - cr - w1);
    let rest = u.input - cr - w1 - w5;
    if responses { Tokens { u: rest, r: cr, w30: w5, w60: w1, o: u.output, ..Tokens::default() } } else { Tokens { u: rest, r: cr, w5, w60: w1, o: u.output, ..Tokens::default() } }
}

/// The upgrade guard (the lane's hard constraint): for today's six models, the same usage costs the same. (1) A
/// v0.5.6 charter's prices (`providers add`) as owner prices over the catalog row bill exactly what v0.5.6 bills, on
/// every usage class. (2) The built-in catalog's own rows, at the window the Root bills today (peak) and below their
/// long-context tier, bill the same on every class the provider reports (DeepSeek no cache writes; Anthropic 5-minute,
/// 1-hour and unsplit writes; OpenAI its one write class); above the tier (gpt-6.1-sol's and gpt-6-astra's 272K in lane
/// D's catalog, which v0.5.6 cannot represent) they bill more, never less. They differ otherwise only where v0.5.6
/// used a fallback for a class the provider never reports (DeepSeek writes at 2× input, OpenAI's 1-hour writes), which
/// a catalog row prices at the input price.
#[test]
fn an_upgrade_bills_today_s_six_models_exactly_as_before() {
    let seed = load(EMBEDDED.as_bytes()).unwrap();
    let mut seen = 0;
    let mut x = 0x5EED_0C0D_E5EE_D002u64;
    let mut next = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if x.is_multiple_of(7) { 0 } else { x % (n + 1) }
    };
    for p in crate::providers::CATALOG.iter().filter(|p| p.host.is_some()) {
        for m in p.models {
            let spec = crate::providers::spec(&crate::providers::AddReq { preset: p.id.into(), model: Some(m.id.into()), ..Default::default() }).unwrap();
            let (_, md) = crate::providers::charter_fragment(&spec);
            let user = toml::Value::Table(toml::Table::from_iter([("providers".to_string(), toml::Value::Table(toml::Table::from_iter([("models".to_string(),
                toml::Value::Table(toml::Table::from_iter([(m.id.to_string(), toml::Value::Table(md))])))])))]));
            let mut e = Vec::new();
            let today = crate::egress::tap_compile(&crate::egress::effective_actions(Some(&user), false, &mut e))["providers"].models[m.id].clone();
            assert!(e.is_empty(), "{e:?}");
            let row = seed.model(p.id, m.id).unwrap_or_else(|| panic!("{}/{} is not in the built-in catalog", p.id, m.id));
            let (sched, cal) = seed.time(row.rate.as_ref().unwrap());
            let owner = owner_rate(Some(row), crate::egress::owner_block(&today));
            for _ in 0..2_000 {
                let input = next(2_000_000);
                let mut u = crate::egress::TapUsage { input, cache_read: next(input), output: next(500_000), ..Default::default() };
                match p.api {
                    "messages" => (u.cache_write, u.cache_write_1h, u.cache_write_unsplit) = (next(input), next(input), next(input)),
                    "responses" => u.cache_write = next(input),
                    _ => {}
                }
                let want = u.cost(&today);
                let at = t("2026-10-24T02:00:00Z"); // a Saturday, off-peak for DeepSeek's schedule: v0.5.6 bills peak
                let cx = Ctx { sched, cal, mode: Mode::Peak, clock_ok: true };
                let toks = split(&u, today.cache_write > today.cache_write_1h, p.api == "responses");
                let by_owner = price::cost(&owner, Ctx { sched: None, cal: None, ..cx }, at, at, &toks, &[], &[], 1_000_000).unwrap();
                let by_row = price::cost(row.rate.as_ref().unwrap(), cx, at, at, &toks, &[], &[], 1_000_000).unwrap();
                assert_eq!(by_owner.cost, want, "{}/{} {u:?}", p.id, m.id);
                if by_row.tier.is_none() {
                    assert_eq!(by_row.cost, want, "{}/{} {u:?}", p.id, m.id);
                } else {
                    assert!(by_row.cost >= want, "{}/{} {u:?}: a tier only raises the bill", p.id, m.id);
                }
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 6 * 2_000, "today's six models");
}

/// CAT-T08: each rule broken once, reported with its rule and key path.
#[test]
fn each_rule_is_reported_with_its_key_path() {
    let base = research();
    let cases: &[(&str, &str, &str, &str)] = &[
        ("schema = 1", "schema = 2", "CAT-1", "schema"),
        ("verified_through = \"2026-10-20\"\n", "verified_through = \"2026-10-20\"\nbogus = 1\n", "CAT-1", ""),
        ("version = \"2026.10.20.1\"", "version = \"2026.10.20\"", "CAT-2", "version"),
        ("output = \"20.00\"\nmultipliers", "output = \"20.0.0\"\nmultipliers", "CAT-3", "models.\"anthropic/claude-opus-5-5\".price.output"),
        ("\"inference_geo:us\" = \"1.10\"", "\"inference_geo:us\" = \"1.12345\"", "CAT-3", "price.multipliers.inference_geo:us"),
        ("input = \"2.00\"\ncached_input = \"0.50\"\noutput = \"6.00\"\n", "input = \"2.00\"\ncached_input = \"0.50\"\n", "CAT-4", "models.\"xai/grok-4.7\".price"),
        ("above_prompt_tokens = 199_999\ninput = \"4.00\"\ncached_input = \"1.00\"\noutput = \"12.00\"\n", "above_prompt_tokens = 199_999\ninput = \"4.00\"\n\
            cached_input = \"1.00\"\noutput = \"12.00\"\n[[models.\"xai/grok-4.7\".price.tiers]]\nabove_prompt_tokens = 1\ninput = \"5.00\"\noutput = \"13.00\"\n", "CAT-5", "price.tiers[1]"),
        ("tz = \"+00:00\"", "tz = \"+15:00\"", "CAT-6", "schedules.deepseek.tz"),
        ("cheap = \"offpeak\"", "cheap = \"peak\"", "CAT-6", "schedules.deepseek.cheap"),
        ("margin_s = 900", "margin_s = 600", "CAT-6", "schedules.deepseek.margin_s"),
        ("output = \"0.60\"", "output = \"1.60\"", "CAT-6", "models.\"deepseek/deepseek-flash\".price"),
        ("input = \"0.15\"", "input = \"0.35\"", "CAT-6", "models.\"deepseek/deepseek-flash\".price"),
        ("dates = [\"2026-10-01\", \"2026-10-02\"]", "dates = [\"2026-10-02\", \"2026-10-01\"]", "CAT-7", "calendars.cn.dates"),
        ("workdays = [\"2026-10-10\"]", "workdays = [\"2027-10-10\"]", "CAT-7", "calendars.cn.workdays"),
        ("effective = \"2026-12-01\"\ninput = \"4.00\"\ncached_input = \"0.20\"\noutput = \"20.00\"\n",
            "effective = \"2026-12-01\"\ninput = \"4.00\"\ncached_input = \"0.20\"\noutput = \"20.00\"\n[[models.\"google/gemini-4-argon\".price.changes]]\neffective = \"2026-11-01\"\ninput = \"5.00\"\noutput = \"25.00\"\n",
            "CAT-8", "price.changes[1].effective"),
        ("valid_until = \"2026-11-21\"", "valid_until = \"2026-10-19\"", "CAT-9", "models.\"openai/gpt-5.6-sol\".price.valid_until"),
        ("[models.\"xai/grok-4.7\"]\napis = [\"responses\"]", "[models.\"xai/grok-4.7\"]\napis = [\"messages\"]", "CAT-10", "models.\"xai/grok-4.7\".apis"),
        ("source_url = \"https://www.gov.cn/\"", "source_url = \"http://www.gov.cn/\"", "CAT-11", "calendars.cn.source_url"),
        ("[providers.xai]\nkind = \"api\"\nhost = \"api.x.ai:443\"\nauth = [\"bearer\"]\ntos = \"allowed\"\nroutes = [{ method = \"POST\"",
            "[providers.xai]\nkind = \"api\"\nhost = \"api.x.ai:443\"\nauth = [\"bearer\"]\ntos = \"allowed\"\nroutes = [{ method = \"post\"", "CAT-1", "providers.xai.routes[0].method"),
        ("api.openai.com:443\"\nauth = [\"bearer\"]\ntos = \"allowed\"\nroutes = [{ method = \"POST\", path = \"v1/responses\"",
            "api.openai.com:443\"\nauth = [\"bearer\"]\ntos = \"allowed\"\nroutes = [{ method = \"POST\", path = \"v1/../responses\"", "CAT-12", "providers.openai.routes[0].path"),
        ("host = \"api.x.ai:443\"", "host = \"chatgpt.com:443\"\nbase_path = \"backend-api\"", "CAT-12", "providers.xai.routes[0]"),
        ("host = \"api.openai.com:443\"", "host = \"1.2.3.4:443\"", "CAT-13", "providers.openai.host"),
        ("host = \"api.x.ai:443\"", "host = \"api.business.githubcopilot.com:443\"", "CAT-12", "providers.xai.routes[0]"),
        ("\"30m\" = \"2.50\", \"12h\" = \"5.00\"", "\"30m\" = \"2.50\", \"24h\" = \"5.00\"", "CAT-4", "price.cache_write.24h"),
        // review §4.3 N3: 12-hour writes priced in the base block and not in the 272K tier
        ("\"30m\" = \"5.00\", \"12h\" = \"10.00\"", "\"30m\" = \"5.00\"", "CAT-4", "models.\"openai/gpt-6.1-sol\".price"),
        ("[models.\"xai/grok-4.7\"]\n", "[models.\"xai/grok-4.7\"]\nenabled = false\n", "CAT-11", "models.\"xai/grok-4.7\".why_disabled"),
        ("[models.\"xai/grok-4.7\"]\n", "[models.\"xai/grok-4.7\"]\nwhy_disabled = \"x\"\n", "CAT-11", "models.\"xai/grok-4.7\".why_disabled"),
        ("[models.\"xai/grok-4.7\"]\n", "[models.\"xai/grok-4.7\"]\ndialect = \"Not A Dialect\"\n", "CAT-1", "models.\"xai/grok-4.7\".dialect"),
        ("[models.\"xai/grok-4.7\"]\n", "[models.\"xai/grok-4.7\"]\nreasoning_context = \"every_turn\"\n", "CAT-1", "models.\"xai/grok-4.7\".reasoning_context"),
        ("host = \"api.x.ai:443\"", "host = \"{region}.x.ai:443\"", "CAT-13", "providers.xai.host"),
        ("[models.\"xai/grok-4.7\"]\napis = [\"responses\"]\nstatus = \"current\"\ncontext = 200000\nmax_out = 64000\n",
            "[models.\"xai/grok-4.7\"]\napis = [\"responses\"]\nstatus = \"current\"\ncontext = 200000\nmax_out = 1000\n", "CAT-15", "models.\"xai/grok-4.7\""),
        ("[models.\"xai/grok-4.7\"]\n", "[models.\"xai/grok-4.7\"]\neffort = { ultra = \"u\" }\ndefault_effort = \"ultra\"\n", "CAT-15", "models.\"xai/grok-4.7\".effort.ultra"),
        ("[models.\"xai/grok-4.7\"]\n", "[models.\"xai/grok-4.7\"]\neffort = { high = \"high\" }\n", "CAT-15", "models.\"xai/grok-4.7\".default_effort"),
        ("host = \"api.x.ai:443\"\nauth = [\"bearer\"]\ntos = \"allowed\"", "host = \"api.x.ai:443\"\nauth = [\"bearer\"]\ntos = \"gray\"", "CAT-16", "providers.xai.tos"),
        // PV-15a: a SigV4 provider names its AWS service, as a charter's `service` reads, and only such a provider
        ("host = \"api.x.ai:443\"\nauth = [\"bearer\"]\ntos", "host = \"api.x.ai:443\"\nauth = [\"aws_sigv4\"]\ntos", "CAT-13", "providers.xai.sigv4_service"),
        ("host = \"api.x.ai:443\"\nauth = [\"bearer\"]\ntos", "host = \"api.x.ai:443\"\nauth = [\"bearer\"]\nsigv4_service = \"bedrock\"\ntos", "CAT-13", "providers.xai.sigv4_service"),
        ("host = \"api.x.ai:443\"\nauth = [\"bearer\"]\ntos", "host = \"api.x.ai:443\"\nauth = [\"aws_sigv4\"]\nsigv4_service = \"bedrock.us\"\ntos", "CAT-13", "providers.xai.sigv4_service"),
    ];
    let renamed = ("models.\"xai/grok-4.7\"", "models.\"nope/grok-4.7\"", "CAT-14", "models.\"nope/grok-4.7\"");
    for (from, to, rule, path) in cases.iter().chain([&renamed]) {
        let all = *rule == "CAT-14";
        assert!(all || base.matches(from).count() == 1, "the case {rule} {path} edits one place: {from}");
        let errs = load(base.replacen(from, to, if all { usize::MAX } else { 1 }).as_bytes()).err().unwrap_or_else(|| panic!("{rule} {path}: accepted"));
        assert!(errs.iter().any(|e| e.rule == *rule && !e.warn && e.path.contains(path)), "{rule} {path}: {}",
            errs.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"));
    }
    // the TOML 1.1 forms the doc's examples use parse: a multi-line inline table
    let multi = base.replacen("auth = [\"bearer\"]\ntos = \"allowed\"\nbase_path = \"api/v1\"", "auth = [\"bearer\"]\ntos = \"allowed\"\noauth = { issuer = \"https://x.example\",\n  scopes = \"a b\" }\nbase_path = \"api/v1\"", 1);
    assert_ne!(multi, base);
    assert!(load(multi.as_bytes()).is_ok());
}

/// CAT-T09 (the signature part; the version rules run through the CLI in tests/catalog.rs).
#[test]
fn a_catalog_signature_verifies_and_every_change_is_refused() {
    let key = || {
        let sk = SigningKey::from_bytes(&crate::util::random::<32>().unwrap());
        let blob = [11u32.to_be_bytes().as_slice(), b"ssh-ed25519", &32u32.to_be_bytes(), sk.verifying_key().as_bytes()].concat();
        (sk, format!("ssh-ed25519 {} INIT TEST KEY", STANDARD.encode(blob)))
    };
    let wire = |f: &[&[u8]]| -> Vec<u8> { f.iter().flat_map(|x| (x.len() as u32).to_be_bytes().into_iter().chain(x.iter().copied())).collect() };
    let sign = |sk: &SigningKey, msg: &[u8], ns: &str| {
        let signed = [b"SSHSIG".as_slice(), &wire(&[ns.as_bytes(), b"", b"sha512", &Sha512::digest(msg)])].concat();
        let pk = wire(&[b"ssh-ed25519", sk.verifying_key().as_bytes()]);
        let sig = wire(&[b"ssh-ed25519", &sk.sign(&signed).to_bytes()]);
        let blob = [b"SSHSIG".as_slice(), &[0, 0, 0, 1], &wire(&[&pk, ns.as_bytes(), b"", b"sha512", &sig])].concat();
        format!("-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n", STANDARD.encode(blob))
    };
    let ((sk, line), (other, _)) = (key(), key());
    let file = EMBEDDED.as_bytes();
    let v = |msg: &[u8], sig: &str| crate::release::verify_file_with(msg, sig, update::NAMESPACE, "catalog-x.toml", std::slice::from_ref(&line));
    assert!(v(file, &sign(&sk, file, "init-catalog")).is_ok(), "{:?}", v(file, &sign(&sk, file, "init-catalog")));
    let mut flipped = file.to_vec();
    flipped[100] ^= 1;
    assert!(v(&flipped, &sign(&sk, file, "init-catalog")).unwrap_err().contains("changed after it was signed"));
    assert!(v(file, &sign(&other, file, "init-catalog")).unwrap_err().contains("does not trust"));
    assert!(v(file, &sign(&sk, file, "init-release")).unwrap_err().contains("not for \"init-catalog\""), "a release signature is not a catalog signature");
}

/// CAT-T10: a holder of the catalog in force keeps it across an update; the next one gets the new one.
#[test]
fn an_update_leaves_what_was_admitted_under_the_old_catalog() {
    let dir = std::env::temp_dir().join(format!("init-cat-t10-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("catalog")).unwrap();
    let (shared, why) = Shared::load(&dir);
    assert!(why.is_none());
    let admitted = shared.get();
    let built = embedded().version;
    let line = format!("version = \"{built}\"");
    let newer_text = EMBEDDED.replacen(&line, "version = \"2099.01.01.0\"", 1);
    std::fs::write(dir.join("catalog/active.toml"), &newer_text).unwrap();
    shared.set(active(&dir).0);
    assert_eq!((admitted.cat.version.as_str(), admitted.source), (built.as_str(), "embedded"));
    assert_eq!((shared.get().cat.version.as_str(), shared.get().source), ("2099.01.01.0", "active"));
    // an older active.toml never shadows the built-in catalog; an invalid one is reported
    std::fs::write(dir.join("catalog/active.toml"), EMBEDDED.replacen(&line, "version = \"2001.01.01.0\"", 1)).unwrap();
    assert_eq!(active(&dir).0.source, "embedded");
    std::fs::write(dir.join("catalog/active.toml"), "schema = 2\n").unwrap();
    assert!(active(&dir).1.is_some_and(|w| w.contains("invalid")));
    std::fs::remove_dir_all(&dir).unwrap(); // exact path, made above
}

/// CAT-T11, CAT-T12: the view carries no host, base path, param, OAuth setting or key; its prices are what the Root
/// resolves; an owner price shows its effect only; a `3p` row is disabled unless the charter accepts it.
#[test]
fn the_view_publishes_prices_and_capabilities_only() {
    let mut src = research().replacen("[providers.openrouter]\n", "[providers.openrouter]\noauth = { issuer = \"https://secret.example\" }\nparams = [\"region\"]\n", 1);
    src = src.replacen("confidence = \"official\"\nwire_verified = \"docs\"\nsource_url = \"https://example.com/pricing\"\nverified_date = \"2026-10-20\"\n\n[models.\"xai/grok-4.7\".price]",
            "confidence = \"3p\"\nwire_verified = \"docs\"\nsource_url = \"https://example.com/pricing\"\nverified_date = \"2026-10-20\"\n\n[models.\"xai/grok-4.7\".price]", 1);
    src = src.replacen("[models.\"openai/gpt-6-astra\"]\n", "[models.\"openai/gpt-6-astra\"]\nenabled = false\nwhy_disabled = \"trusted access only\"\nreasoning_context = \"all_turns\"\n", 1)
        .replacen("[models.\"xai/grok-4.7\"]\n", "[models.\"xai/grok-4.7\"]\ndialect = \"grok-cc\"\n", 1);
    let c = load(src.as_bytes()).unwrap();
    let a = Active { cat: c, source: "active" };
    let owner = BTreeMap::from([(("anthropic".to_string(), "claude-sonnet-5-5".to_string()), Prices { input: 1, cached: 1, w5: 1, w30: 1, w60: 1, w720: 1, output: 2 })]);
    let v = view(&a, &owner, &[]);
    let text = icj(&v).unwrap();
    for leak in ["api.anthropic.com", "generativelanguage", "openrouter.ai", "\"host\"", "base_path", "v1beta", "api/v1", "secret.example", "oauth", "params", "region"] {
        assert!(!text.contains(leak), "the view carries {leak:?}");
    }
    let m = |k: &str| v["models"].as_array().unwrap().iter().find(|x| x["key"] == k).unwrap().clone();
    let ds = m("deepseek/deepseek-flash");
    assert_eq!((ds["price"]["windows"]["peak"]["input"].as_u64(), ds["price"]["windows"]["offpeak"]["output"].as_u64(), ds["price"]["priced_by"].as_str()),
        (Some(300_000), Some(600_000), Some("catalog")));
    let haiku = m("anthropic/claude-haiku-5-5");
    assert_eq!((haiku["price"]["tiers"][0]["above_prompt_tokens"].as_u64(), haiku["price"]["tiers"][0]["windows"]["standard"]["cache_write_1h"].as_u64()),
        (Some(100_000), Some(1_000_000)));
    assert_eq!(m("google/gemini-4-argon")["price"]["changes"][0]["effective"], "2026-12-01");
    assert_eq!(m("openai/gpt-6-astra")["price"]["multipliers"]["service_tier:flex"], 500_000);
    assert_eq!(m("openai/gpt-6.1-sol")["price"]["windows"]["standard"]["cache_write_12h"], 5_000_000);
    assert_eq!((m("xai/grok-4.7")["dialect"].as_str(), m("openai/gpt-6.1-sol")["dialect"].as_str()), (Some("grok-cc"), None), "a model's own dialect");
    assert_eq!((m("openai/gpt-6-astra")["reasoning_context"].as_str(), m("openai/gpt-6.1-sol")["reasoning_context"].as_str()), (Some("all_turns"), None));
    assert_eq!(m("openai/gpt-6-astra")["price"]["windows"]["standard"]["cache_write_12h"], 10_000_000, "an absent class at the input price");
    let astra = m("openai/gpt-6-astra");
    assert_eq!((astra["enabled"].as_bool(), astra["why_not"].as_str()), (Some(false), Some("trusted access only")));
    for accept in ["openai/gpt-6-astra", "openai/*"] {
        assert!(!Catalog::enabled(&a.cat.models["openai/gpt-6-astra"], &[accept.to_string()]), "accept_unverified does not enable a disabled row");
    }
    assert_eq!(m("anthropic/claude-opus-5-5")["price"]["multipliers"]["speed:fast"], Value::Null);
    assert_eq!(m("openrouter/anthropic/claude-sonnet-5-5")["price"]["fee_ppm"], 1_055_000);
    let sonnet = m("anthropic/claude-sonnet-5-5");
    assert_eq!((sonnet["price"]["priced_by"].as_str(), sonnet["price"]["windows"]["standard"]["output"].as_u64()), (Some("owner"), Some(2)));
    // CAT-T12
    let grok = m("xai/grok-4.7");
    assert_eq!((grok["enabled"].as_bool(), grok["why_not"].as_str()), (Some(false), Some("unverified")));
    assert!(!Catalog::enabled(&a.cat.models["xai/grok-4.7"], &[]));
    for accept in ["xai/grok-4.7", "xai/*"] {
        assert!(Catalog::enabled(&a.cat.models["xai/grok-4.7"], &[accept.to_string()]));
        assert_eq!(view(&a, &owner, &[accept.to_string()])["models"].as_array().unwrap().iter().find(|x| x["key"] == "xai/grok-4.7").unwrap()["enabled"], true);
    }
    assert_eq!((v["catalog_version"].as_str(), v["source"].as_str(), v["v"].as_u64()), (Some("2026.10.20.1"), Some("active"), Some(1)));
    assert_eq!(v["schedules"]["deepseek"]["windows"][1]["from"], "06:00");
    assert_eq!(v["providers"].as_array().unwrap().iter().find(|p| p["id"] == "google").unwrap()["routes"][0]["path"], "models/{model}:streamGenerateContent");
}

/// The grammar helpers: money and factor strings, dates, offsets, times, versions.
#[test]
fn strings_compile_to_exact_integers() {
    assert_eq!([dec("0.30", 5, 6), dec("0.006", 5, 6), dec("99999.999999", 5, 6), dec("1.10", 2, 4)], [Some(300_000), Some(6_000), Some(99_999_999_999), Some(1_100_000)]);
    for bad in ["", ".5", "5.", "1.1234567", "123456", "-1", "1e3", " 1"] {
        assert_eq!(dec(bad, 5, 6), None, "{bad:?}");
    }
    assert_eq!((day("1970-01-02"), day("2026-02-30"), day("2026-2-03")), (Some(1), None, None));
    assert_eq!((tz("+08:00"), tz("-12:00"), tz("+15:00"), tz("08:00")), (Some(8 * 3_600_000), Some(-12 * 3_600_000), None, None));
    assert_eq!((hm("24:00"), hm("24:01"), hm("9:00")), (Some(1440), None, None));
    assert!(newer("2026.10.20.10", "2026.10.20.9") && !newer("2026.10.20.1", "2026.10.20.1") && version("2026.10.20.1000").is_none());
}
