//! PV-04 (providers-v2 §3.2.4–§3.2.6, §8 MT-01…09, CAT-T10, CAT-T14): settlement of recorded streams through catalog
//! rows, per usage parser; the cheap window only with a trusted clock; decrease floors and approvals; plan and local
//! rows; the gateway cross-check; and the egress's admission of a model the charter lists without prices.

use super::classes::{self, Class};
use super::money::{self, Ask, Priced, Settled};
use super::tap::{Family, Tap};
use super::*;
use crate::catalog::{Active, floors::Floors, load};
use crate::util::parse_rfc3339;

fn t(s: &str) -> i64 {
    parse_rfc3339(s).unwrap()
}

fn research() -> Catalog {
    load(crate::catalog::tests::research().as_bytes()).unwrap()
}

/// A catalog row as `Cfg::priced` prices a model the charter lists without prices.
fn row(c: &Catalog, key: &str) -> Priced {
    let m = &c.models[key];
    let rate = m.rate.clone().unwrap();
    let (sched, cal) = c.time(&rate);
    let billing = match m.billing.as_str() { "plan" => "plan", "local" => "local", _ => "tokens" };
    Priced { sched: sched.cloned(), cal: cal.cloned(), rate, owner: None, row: Some(key.into()), ttl12: m.ttl12, billing, version: c.version.clone(),
        mode: price::Mode::Conservative, endpoint_ppm: 1_000_000 }
}

/// One recorded stream through the tap and the settlement, at `at`.
fn settle(p: &Priced, family: Family, stream: &str, at: &str, clock_ok: bool, floors: Option<&Floors>) -> (Settled, Vec<String>) {
    settle_as(p, family, stream, at, clock_ok, floors, false)
}

/// `settle` for a request that asked for 12-hour writes (`ttl12`), as the egress passes it (`Ask.w12`).
fn settle_as(p: &Priced, family: Family, stream: &str, at: &str, clock_ok: bool, floors: Option<&Floors>, ttl12: bool) -> (Settled, Vec<String>) {
    let mut tap = Tap::new(family, true);
    tap.feed(stream.as_bytes());
    let (reported, split) = (tap.mods(), tap.ttl_split());
    let (usage, _) = tap.finish();
    let s = money::book(usage.as_ref(), p, &Ask { family, t_admit: t(at), t_end: t(at), mods: &[], reported: &reported, hold: 1_000_000_000,
        max_out: 32_768, ok: true, clock_ok, floors, w12: ttl12 && !split });
    (s, reported)
}

const SAT: &str = "2026-10-24T02:00:00Z"; // off-peak for DeepSeek, an ordinary day of the research calendar

fn resp(details: &str, input: u64) -> String {
    format!("data: {{\"type\":\"response.completed\",\"response\":{{\"status\":\"completed\",\"usage\":{{\"input_tokens\":{input},\
        \"input_tokens_details\":{details},\"output_tokens\":83}}}}}}\n\n")
}

fn chat(usage: &str) -> String {
    format!("data: {{\"choices\":[{{\"finish_reason\":\"stop\"}}],\"usage\":{{{usage}}}}}\n\n")
}

/// MT-01 (Messages, cumulative fields), MT-02 (Responses, 30-minute and 12-hour writes), MT-03 (DeepSeek hit and miss,
/// peak and off-peak), MT-07 (the 272K tier), MT-09 (each write TTL at its price): hand-computed costs.
#[test]
fn recorded_streams_settle_at_their_catalog_prices() {
    let c = research();
    // MT-01: the fixture's usage (input 3, writes 20,000 at 5 minutes and 1,504 at 1 hour, output 87) at Sonnet's row
    let (s, _) = settle(&row(&c, "anthropic/claude-sonnet-5-5"), Family::Messages, include_str!("tap/testdata/anthropic-cache-write-ttl.sse"), SAT, true, None);
    assert_eq!((s.cost, s.window.as_str(), s.flags.len()), (3 * 2 + 20_000 * 5 / 2 + 1_504 * 4 + 87 * 10, "standard", 0), "56,892 µUSD");
    // MT-02: 48 uncached + 4,000 at 30 minutes + 2,001 at 12 hours + 83 out: 96 + 10,000 + 10,005 + 830 µUSD, no drift
    let sol = row(&c, "openai/gpt-6.1-sol");
    assert!(sol.ttl12);
    let (s, _) = settle(&sol, Family::Responses, &resp("{\"cached_tokens\":0,\"cache_write_tokens\":6001,\"cache_write_tokens_details\":\
        {\"ttl_30m_tokens\":4000,\"ttl_12h_tokens\":2001}}", 6049), SAT, true, None);
    assert_eq!((s.cost, s.flags.clone()), (20_931, vec![]), "a charter tariff books the 12-hour part as drift: 30,936");
    // MT-02b (review §4.3 S6): a 12-hour request answered with no TTL breakdown (the API reference's usage schema has none,
    // D-facts W-A-21): its 6,001 writes may all be 12-hour ones, so at the dearer price, 5.00: 96 + 30,005 + 830 µUSD; a
    // 30-minute request's at 2.50, and a 12-hour request's breakdown is taken as it is
    let unsplit = resp("{\"cached_tokens\":0,\"cache_write_tokens\":6001}", 6049);
    assert_eq!(settle_as(&sol, Family::Responses, &unsplit, SAT, true, None, true).0.cost, 96 + 30_005 + 830, "was 15,929, at 2.50");
    assert_eq!(settle_as(&sol, Family::Responses, &unsplit, SAT, true, None, false).0.cost, 15_929, "96 + 15,002.5 + 830");
    let split = resp("{\"cached_tokens\":0,\"cache_write_tokens\":6001,\"cache_write_tokens_details\":{\"ttl_30m_tokens\":4000,\"ttl_12h_tokens\":2001}}", 6049);
    assert_eq!(settle_as(&sol, Family::Responses, &split, SAT, true, None, true).0.cost, 20_931);
    // MT-07: above 272K the whole request at the tier (MF-03: 300,000 incl. 250,000 cached and 10,000 written, 2,000 out)
    let big = resp("{\"cached_tokens\":250000,\"cache_write_tokens\":10000}", 300_000).replace("\"output_tokens\":83", "\"output_tokens\":2000");
    let (s, _) = settle(&sol, Family::Responses, &big, SAT, true, None);
    assert_eq!((s.cost, s.tier), (290_000, Some(272_000)));
    // MT-03: DeepSeek's fixture (4,002 in, 3,840 hit, 5 out): peak 77.64 → 78; off-peak only with a trusted clock: 38.82 → 39
    let ds = row(&c, "deepseek/deepseek-flash");
    let fixture = include_str!("tap/testdata/deepseek-cache-hit.sse");
    let (s, _) = settle(&ds, Family::Chat, fixture, SAT, true, None);
    assert_eq!((s.cost, s.window.as_str(), s.reason), (39, "offpeak", "cheap"));
    let (s, _) = settle(&ds, Family::Chat, fixture, SAT, false, None);
    assert_eq!((s.cost, s.window.as_str(), s.reason), (78, "peak", "clock_doubt"));
    let (s, _) = settle(&ds, Family::Chat, fixture, "2026-10-21T02:00:00Z", true, None);
    assert_eq!((s.cost, s.reason), (78, "peak_overlap"), "a weekday's peak window");
}

/// MT-06 (Gemini generateContent, §3.3.10, D-facts W-A-06/07): the latest value of each `usageMetadata` field, the
/// prompt with its cached part, thoughts counted as output; MF-06 through the parser. A stream cut before its output
/// count is partial (the output at the wire cap). `meter.window = "peak"` and an endpoint factor apply.
#[test]
fn gemini_usage_and_the_meter_settings() {
    let c = research();
    let argon = row(&c, "google/gemini-4-argon");
    let chunk = |u: &str, fin: &str| format!("data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"x\"}}]}}{fin}}}],\"usageMetadata\":{{{u}}}}}\n\n");
    let stream = chunk("\"promptTokenCount\":50000", "") + &chunk("\"promptTokenCount\":50000,\"cachedContentTokenCount\":40000,\"candidatesTokenCount\":1000,\
        \"thoughtsTokenCount\":3000,\"totalTokenCount\":54000", ",\"finishReason\":\"STOP\"");
    let mut tap = Tap::new(Family::of("v1beta/models/gemini-4-argon:streamGenerateContent"), true);
    tap.feed(stream.as_bytes());
    let (u, fin) = tap.finish();
    assert_eq!((u.unwrap().input, u.unwrap().cache_read, u.unwrap().output, u.unwrap().partial, fin), (50_000, 40_000, 4_000, false, Some("stop")));
    assert_eq!(settle(&argon, Family::Gemini, &stream, "2026-11-30T09:59:59Z", true, None).0.cost, 64_000, "MF-06 (a)");
    assert_eq!(settle(&argon, Family::Gemini, &stream, "2026-11-30T10:00:00Z", true, None).0.cost, 128_000, "MF-06 (b)");
    // cut after the first chunk: the prompt as reported, the output at the cap (32,768 × 10.00)
    let (s, _) = settle(&argon, Family::Gemini, &chunk("\"promptTokenCount\":50000", ""), "2026-11-01T00:00:00Z", true, None);
    assert_eq!((s.cost, s.flags.clone()), (50_000 * 2 + 32_768 * 10, vec!["usage_partial"]));
    // meter.window = "peak": DeepSeek's dearest window even when the conservative rule would grant the cheap one
    let mut ds = row(&c, "deepseek/deepseek-flash");
    ds.mode = price::Mode::Peak;
    let (s, _) = settle(&ds, Family::Chat, include_str!("tap/testdata/deepseek-cache-hit.sse"), SAT, true, None);
    assert_eq!((s.cost, s.reason), (78, "meter_peak"));
    // an endpoint factor (a regional endpoint, ×1.10): each class price rounded up after it
    let mut sol = row(&c, "openai/gpt-6.1-sol");
    sol.endpoint_ppm = 1_100_000;
    let (s, _) = settle(&sol, Family::Responses, &resp("{\"cached_tokens\":0}", 1000), SAT, true, None);
    assert_eq!((s.cost, s.factor_ppm), (1000 * 22 / 10 + 83 * 11, 1_100_000));
}

/// Review §4.3 S5: Gemini audio input (counted in `promptTokenCount`, broken down in `promptTokensDetails`) was billed at
/// the text input price; its tokens are drift now, booked at the dearest price on top (`price_drift`): 1,500 × 2.00 +
/// 40 × 10.00 + 1,000 × 10.00 µUSD, where the text price alone was 3,400.
#[test]
fn gemini_audio_is_billed_at_the_dearest_price() {
    let argon = row(&research(), "google/gemini-4-argon");
    let stream = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"x\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1500,\
        \"candidatesTokenCount\":40,\"promptTokensDetails\":[{\"modality\":\"TEXT\",\"tokenCount\":500},{\"modality\":\"AUDIO\",\"tokenCount\":1000}],\
        \"totalTokenCount\":1540}}\n\n";
    let (s, _) = settle(&argon, Family::Gemini, stream, "2026-11-01T00:00:00Z", true, None);
    assert_eq!((s.cost, s.flags.clone()), (1500 * 2 + 40 * 10 + 1000 * 10, vec!["price_drift"]));
}

/// CAT-T12 at admission: a `3p` row is refused until the charter's `catalog.accept_unverified` names it (`Cfg.accept`).
#[test]
fn an_unverified_row_needs_the_charter_to_accept_it() {
    let src = crate::catalog::tests::research().replacen("confidence = \"official\"\nwire_verified = \"docs\"\nsource_url = \"https://example.com/pricing\"\n\
        verified_date = \"2026-10-20\"\n\n[models.\"deepseek/deepseek-flash\".price]", "confidence = \"3p\"\nwire_verified = \"docs\"\n\
        source_url = \"https://example.com/pricing\"\nverified_date = \"2026-10-20\"\n\n[models.\"deepseek/deepseek-flash\".price]", 1);
    let (e, _) = egress("[providers.models.\"deepseek-flash\"]\nmin_level = 0\n", load(src.as_bytes()).unwrap());
    let body = r#"{"model":"deepseek-flash","max_tokens":10}"#;
    assert_eq!(admit(&e, "/deepseek/chat/completions", body).err().map(|x| x.0), Some("class.unpriced"));
    lock(&e.st).0.accept = vec!["deepseek/*".into()];
    assert!(admit(&e, "/deepseek/chat/completions", body).is_ok());
}

/// MT-04: the gateway's figure (OpenRouter `usage.cost`, credits of 1 USD) raises the settlement above the Root's by
/// more than 2 %, never lowers it; MF-09: own 12,660 (Sonnet's price, the 5.5 % fee), reported 0.0130 → 13,000.
#[test]
fn a_gateway_figure_raises_a_settlement_and_never_lowers_it() {
    let c = research();
    let or = row(&c, "openrouter/anthropic/claude-sonnet-5-5");
    let at = |cost: &str| settle(&or, Family::Chat, &chat(&format!("\"prompt_tokens\":1000,\"completion_tokens\":1000,\"cost\":{cost}")), SAT, true, None).0;
    let s = at("0.0130");
    assert_eq!((s.cost, s.own, s.flags.clone()), (13_000, 12_660, vec!["reported_above"]));
    let s = at("0.0120");
    assert_eq!((s.cost, s.own, s.flags.clone()), (12_660, 12_660, vec!["reported_below"]));
    assert_eq!(at("0.0127").flags, Vec::<&str>::new(), "within 2 %: nothing to say");
    assert_eq!((at("0.012913").cost, at("0.012914").cost), (12_660, 12_914), "the bound is 1.02 × 12,660 = 12,913.2 µUSD");
    assert_eq!(at("0.0129131").cost, 12_914, "a fraction of a µUSD rounds up: 12,913.1 is 12,914, above the bound");
    assert_eq!(at("-1").cost, 12_660, "a figure that is not a cost is ignored");
}

/// MT-05, MT-06, MT-08: no usage (the hold), plan and local rows (zero money, usage kept), a modifier the response
/// reports that the row does not price (the row's largest factor, flagged).
#[test]
fn holds_plan_and_local_rows_and_reported_modifiers() {
    let mut src = crate::catalog::tests::research();
    for (key, billing) in [("openai/gpt-plan", "plan"), ("openai/gpt-local", "local")] {
        src += &format!("[models.\"{key}\"]\napis = [\"responses\"]\nstatus = \"current\"\ncontext = 200000\nmax_out = 64000\ndefault_max_tokens = 32000\n\
            tools = true\nimages = true\nreasoning = \"optional\"\ntier = \"strong\"\nbilling = \"{billing}\"\nconfidence = \"official\"\n\
            wire_verified = \"docs\"\nsource_url = \"https://example.com/p\"\nverified_date = \"2026-10-20\"\n{}\n",
            if billing == "plan" { "shadow_price = \"openai/gpt-6.1-sol\"" } else { "" });
    }
    let c = load(src.as_bytes()).unwrap_or_else(|e| panic!("{e:?}"));
    let stream = resp("{\"cached_tokens\":0}", 6049);
    for key in ["openai/gpt-plan", "openai/gpt-local"] {
        let p = row(&c, key);
        assert_eq!(p.hold(5000, Some(100), &[], t(SAT)), 0, "{key}: nothing held");
        let (s, _) = settle(&p, Family::Responses, &stream, SAT, true, None);
        assert_eq!((s.cost, p.billing), (0, &key[11..]), "{key}");
    }
    // no usage: the hold on a 2xx, nothing on a refusal
    let sol = row(&c, "openai/gpt-6.1-sol");
    let none = |ok| money::book(None, &sol, &Ask { family: Family::Responses, t_admit: 0, t_end: 0, mods: &[], reported: &[], hold: 4_321, max_out: 1,
        ok, clock_ok: true, floors: None, w12: false });
    assert_eq!((none(true).cost, none(true).flags, none(false).cost), (4_321, vec!["usage_estimated"], 0));
    // a reported `service_tier` the row does not list: billed at the dearest factor known, at least ×2 (review §4.3 S3; was
    // the row's own largest, Opus's inference_geo:us × 1.1), flagged
    let opus = row(&c, "anthropic/claude-opus-5-5");
    let msg = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1000,\"output_tokens\":1,\"service_tier\":\"priority\"}}}\n\n\
        data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":100}}\n\n";
    let (s, reported) = settle(&opus, Family::Messages, msg, SAT, true, None);
    assert_eq!(reported, vec!["service_tier:priority".to_string()]);
    assert_eq!((s.cost, s.factor_ppm, s.flags.clone()), (1000 * 8 + 100 * 40, 2_000_000, vec!["unpriced_modifier"]));
    // S3's case: a row that lists only `flex` (astra), the upstream answering at priority: ×2, not the ×1.0 of before
    let astra = row(&c, "openai/gpt-6-astra");
    let prio = stream.replace("\"status\":\"completed\"", "\"status\":\"completed\",\"service_tier\":\"priority\"");
    let (s, reported) = settle(&astra, Family::Responses, &prio, SAT, true, None);
    let (plain, _) = settle(&astra, Family::Responses, &stream, SAT, true, None);
    assert_eq!(reported, vec!["service_tier:priority".to_string()]);
    assert_eq!((s.factor_ppm, s.flags.clone()), (2_000_000, vec!["unpriced_modifier"]));
    assert!(s.cost >= 2 * plain.cost - 1 && plain.factor_ppm == 1_000_000, "{} at ×2 against {} at ×1", s.cost, plain.cost);
    // a reported neutral value is ×1
    let (s, _) = settle(&opus, Family::Messages, &msg.replace("priority", "standard"), SAT, true, None);
    assert_eq!((s.cost, s.factor_ppm), (1000 * 4 + 100 * 20, 1_000_000));
}

/// CAT-T14 (providers-v2 §3.2.6, Q1): a catalog that lowers a price is metered at the old one (`floored`) until the
/// owner approves the row for that catalog's version; an increase applies at once; a scheduled decrease waits too.
#[test]
fn decreases_wait_for_the_owner_and_increases_do_not() {
    let c1 = research();
    let lower = crate::catalog::tests::research().replacen("version = \"2026.10.20.1\"", "version = \"2026.10.21.1\"", 1)
        .replacen("input = \"2.00\"\ncached_input = \"0.10\"\ncache_write = { \"5m\" = \"2.50\", \"1h\" = \"4.00\" }\noutput = \"10.00\"",
            "input = \"1.00\"\ncached_input = \"0.10\"\ncache_write = { \"5m\" = \"2.50\", \"1h\" = \"4.00\" }\noutput = \"12.00\"", 1);
    let c2 = load(lower.as_bytes()).unwrap();
    let key = "anthropic/claude-sonnet-5-5";
    let msg = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1000,\"output_tokens\":1}}}\n\n\
        data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":100}}\n\n";
    let mut fl = Floors::default();
    // metered once at 2.00 / 10.00: the floors remember it
    let (s, _) = settle(&row(&c1, key), Family::Messages, msg, SAT, true, Some(&fl));
    assert_eq!((s.cost, s.floored), (2_000 + 1_000, false));
    assert!(fl.record(key, &s.window, s.tier, &s.prices));
    // the new catalog: input down to 1.00 (held at 2.00), output up to 12.00 (at once)
    let (s, _) = settle(&row(&c2, key), Family::Messages, msg, SAT, true, Some(&fl));
    assert_eq!((s.cost, s.floored), (2_000 + 1_200, true));
    // the classes the row prices at its input price (30-minute and 12-hour writes) fell with it
    assert_eq!(fl.pending(&c2, t(SAT)).iter().map(|p| (p.1.as_str(), p.2, p.3)).collect::<Vec<_>>(), vec![("standard/base/input", 2_000_000, 1_000_000),
        ("standard/base/w30", 2_000_000, 1_000_000), ("standard/base/w720", 2_000_000, 1_000_000)]);
    fl.record(key, &s.window, s.tier, &s.prices);
    // approving an older version does not count; approving the catalog in force does
    fl.approve(key, &c1.version);
    assert!(settle(&row(&c2, key), Family::Messages, msg, SAT, true, Some(&fl)).0.floored);
    fl.approve(key, &c2.version);
    let (s, _) = settle(&row(&c2, key), Family::Messages, msg, SAT, true, Some(&fl));
    assert_eq!((s.cost, s.floored), (1_000 + 1_200, false));
    assert!(fl.pending(&c2, t(SAT)).is_empty());
    // a charter tariff has no floor
    let owner = Priced::owner(&classes::Model { min_level: 0, input: 1, cache_read: 1, cache_write: 1, cache_write_1h: 1, output: 1, reserve_out: 1 },
        c2.model("anthropic", "claude-sonnet-5-5"), &c2.version, "tokens");
    assert!(!settle(&owner, Family::Messages, msg, SAT, true, Some(&Floors::default())).0.floored);
    // a scheduled decrease (Argon's change lowered instead): held after its date until approved
    let sched = crate::catalog::tests::research().replacen("effective = \"2026-12-01\"\ninput = \"4.00\"", "effective = \"2026-12-01\"\ninput = \"1.00\"", 1);
    let c3 = load(sched.as_bytes()).unwrap();
    let mut fl = Floors::default();
    let g = row(&c3, "google/gemini-4-argon");
    let mut b = money::book(Some(&tap::Usage { input: 1000, ..tap::Usage::default() }), &g, &Ask { family: Family::Chat, t_admit: t("2026-11-01T00:00:00Z"),
        t_end: t("2026-11-01T00:00:00Z"), mods: &[], reported: &[], hold: u64::MAX, max_out: 1, ok: true, clock_ok: true, floors: Some(&fl), w12: false });
    fl.record("google/gemini-4-argon", &b.window, b.tier, &b.prices);
    b = money::book(Some(&tap::Usage { input: 1000, ..tap::Usage::default() }), &g, &Ask { family: Family::Chat, t_admit: t("2026-12-02T00:00:00Z"),
        t_end: t("2026-12-02T00:00:00Z"), mods: &[], reported: &[], hold: u64::MAX, max_out: 1, ok: true, clock_ok: true, floors: Some(&fl), w12: false });
    assert_eq!((b.cost, b.floored), (2_000, true), "after the date: still 2.00, not 1.00");
    // the file round-trips
    let dir = std::env::temp_dir().join(format!("init-floors-{}", std::process::id()));
    fl.approve("google/gemini-4-argon", &c3.version);
    fl.save(&dir).unwrap();
    assert_eq!(Floors::load(&dir), fl);
    std::fs::remove_dir_all(&dir).unwrap(); // exact path, made above
}

/// CAT-T10: a request settles at the price it was admitted with, whatever the catalog in force by its end.
#[test]
fn a_request_settles_at_its_admitted_price() {
    let c1 = research();
    let c2 = load(crate::catalog::tests::research().replacen("version = \"2026.10.20.1\"", "version = \"2026.10.22.1\"", 1)
        .replacen("input = \"0.30\"", "input = \"0.90\"", 1).as_bytes()).unwrap();
    let admitted = row(&c1, "deepseek/deepseek-flash");
    let _reloaded = row(&c2, "deepseek/deepseek-flash"); // what the next admission gets
    let (s, _) = settle(&admitted, Family::Chat, include_str!("tap/testdata/deepseek-cache-hit.sse"), SAT, false, None);
    assert_eq!(s.cost, 78, "settled under catalog {}", c1.version);
    assert_eq!(settle(&_reloaded, Family::Chat, include_str!("tap/testdata/deepseek-cache-hit.sse"), SAT, false, None).0.cost, 175);
}

fn egress(extra: &str, cat: Catalog) -> (Egress, BTreeMap<String, Class>) {
    let user: toml::Value = toml::from_str::<toml::Table>(extra).unwrap().into();
    let mut f = Vec::new();
    let classes = classes::compile(&effective_actions(Some(&user), false, &mut f));
    assert!(f.iter().all(|x| x.warn), "{f:?}");
    let e = tests_bare(classes.clone());
    lock(&e.st).0.catalog = Arc::new(Active { cat, source: "active" });
    (e, classes)
}

fn tests_bare(classes: BTreeMap<String, Class>) -> Egress {
    let keys = BTreeMap::from([("deepseek".to_string(), Arc::new(Secret::new(b"test-k".to_vec()))), ("openai".to_string(), Arc::new(Secret::new(b"test-k".to_vec())))]);
    Egress { root: Weak::new(), rh: PathBuf::new(), ledger: Ledger { dir: PathBuf::new() },
        st: Mutex::new((Cfg { benchmark: Ok(None), classes, keys, key_state: BTreeMap::from([("deepseek".into(), "present")]), test_mode: false,
            catalog: Arc::new(catalog::active(Path::new("/init-no-catalog-fixture")).0), mode: price::Mode::Conservative, accept: Vec::new(),
            default: None, allow_full: false },
            Money::new(Limits { day: 1_000_000, total: 1_000_000, reserve: 0, offset_ms: 0 }, 0))),
        level: AtomicI64::new(0), safe: AtomicBool::new(false), panicked: AtomicBool::new(false), inflight: AtomicUsize::new(0),
        open: AtomicUsize::new(0), seq: AtomicU64::new(0), boot: "b".into(), conns: Mutex::new(BTreeMap::new()), agent: ureq::Agent::new_with_defaults(),
        alerted: Mutex::new(BTreeMap::new()), clock: Mutex::new(price::Clock::default()), mono: Instant::now(), floors: Mutex::new(Floors::default()), tokens: crate::auth::Tokens::new(Path::new("/x"), Path::new("/x"), Path::new("/x"), true) }
}

fn admit(e: &Egress, target: &str, body: &str) -> Result<Admit, (&'static str, String)> {
    let h = http::Head { method: "POST".into(), target: target.into(), headers: Vec::new(), close: true };
    let mut g = lock(&e.st);
    let (cfg, m) = &mut *g;
    e.check(cfg, m, &h, body.as_bytes(), t(SAT)).map_err(|(_, r)| (r.code, r.msg))
}

/// The egress prices a model the charter lists without prices by its catalog row (reserved by §3.2.4, settled through
/// it), refuses one without an enabled row `class.unpriced`, and admits 12-hour cache writes only where the price lists
/// them; a charter tariff is reserved exactly as before.
#[test]
fn a_model_without_a_charter_price_is_priced_by_the_catalog() {
    let (e, _) = egress("[providers]\ndestinations = [\"api.deepseek.com:443\", \"api.openai.com:443\"]\npaths = [\"chat/completions\", \"v1/responses\"]\n\
        [providers.providers.deepseek]\nhost = \"api.deepseek.com:443\"\n[providers.providers.openai]\nhost = \"api.openai.com:443\"\n\
        [providers.models.\"deepseek-flash\"]\nmin_level = 0\n[providers.models.\"gpt-6.1-sol\"]\nmin_level = 0\n\
        [providers.models.\"gpt-6-astra\"]\nmin_level = 0\ninput_musd_per_mtok = 10000000\noutput_musd_per_mtok = 50000000\n\
        [providers.models.\"no-row\"]\nmin_level = 0\n", research());
    let a = admit(&e, "/deepseek/chat/completions", r#"{"model":"deepseek-flash","max_tokens":10}"#).unwrap();
    let p = a.price.as_ref().unwrap();
    assert_eq!((p.owner.is_none(), p.row.as_deref(), p.billing), (true, Some("deepseek/deepseek-flash"), "tokens"));
    // §3.2.4's hold: 42 bytes at the dearest input-side class (0.30) and 10 out at 1.20, the dearest window
    assert_eq!(a.reserved, (42 * 300_000u64 + 10 * 1_200_000).div_ceil(1_000_000));
    let err = |target: &str, body: &str| admit(&e, target, body).err().map(|x| x.0);
    assert_eq!(err("/deepseek/chat/completions", r#"{"model":"no-row","max_tokens":10}"#), Some("class.unpriced"));
    // 12-hour writes: the catalog's gpt-6.1-sol lists them; the charter's gpt-6-astra tariff cannot
    let ttl = r#"{"model":"M","max_output_tokens":10,"prompt_cache_options":{"ttl":"12h"},"store":false}"#; // store: §3.5.3 (PV-05)
    assert!(admit(&e, "/openai/v1/responses", &ttl.replace('M', "gpt-6.1-sol")).is_ok());
    let r = admit(&e, "/openai/v1/responses", &ttl.replace('M', "gpt-6-astra")).err().unwrap();
    assert!(r.0 == "class.unpriced" && r.1.contains("12-hour"), "{r:?}");
    let deep = r#"{"model":"gpt-6-astra","max_output_tokens":10,"input":[{"content":[{"type":"input_text","text":"x","prompt_cache_breakpoint":{"ttl":"12h"}}]}],"store":false}"#;
    assert_eq!(err("/openai/v1/responses", deep), Some("class.unpriced"), "a breakpoint's ttl too");
    assert!(admit(&e, "/openai/v1/responses", &deep.replace("12h", "30m")).is_ok());
    assert!(admit(&e, "/openai/v1/responses", &deep.replace("\"ttl\":\"12h\"", "\"note\":\"12h\"")).is_ok(), "the word alone is not a TTL");
    // the charter tariff: v0.5.6's hold (bytes at the input price)
    let body = r#"{"model":"gpt-6-astra","max_output_tokens":10,"store":false}"#;
    let a = admit(&e, "/openai/v1/responses", body).unwrap();
    assert_eq!(a.reserved, money::reservation(body.len() as u64, Some(10), &lock(&e.st).0.classes["providers"].models["gpt-6-astra"]).0);
    // ceilings.json (providers-v2 §4.3): where each price comes from, the window in force, the catalog version, ready
    let c = e.ceilings();
    let m = |id: &str| c["models"].as_array().unwrap().iter().find(|x| x["model"] == id && x["provider"] == if id.starts_with("gpt") { "openai" } else { "deepseek" }).cloned().unwrap();
    assert_eq!((m("deepseek-flash")["priced_by"].as_str(), m("deepseek-flash")["window"].as_str(), m("deepseek-flash")["input_musd_per_mtok"].as_u64()),
        (Some("catalog"), Some("peak"), Some(300_000)), "no clock sample yet: peak");
    assert_eq!((m("gpt-6-astra")["priced_by"].as_str(), m("gpt-6-astra")["billing"].as_str(), m("gpt-6-astra")["catalog_version"].as_str()),
        (Some("owner"), Some("tokens"), Some("2026.10.20.1")));
    assert_eq!((m("deepseek-flash")["ready"].as_bool(), m("gpt-6.1-sol")["ready"].as_bool()), (Some(true), Some(false)));
    assert_eq!(c["models"].as_array().unwrap().iter().find(|x| x["model"] == "no-row").unwrap()["routable"], false);
}

/// The clock samples (§3.2.4 condition 4): an HTTP `Date` header is read; anything else is not a sample.
#[test]
fn an_http_date_is_a_clock_sample() {
    assert_eq!(http_date("Sun, 06 Nov 1994 08:49:37 GMT"), parse_rfc3339("1994-11-06T08:49:37Z"));
    assert_eq!(http_date("Tue, 03 Nov 2026 01:02:03 GMT"), parse_rfc3339("2026-11-03T01:02:03Z"));
    for bad in ["Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994", "Sun, 06 Nov 1994 08:49:37 UTC", "Sun, 6 Nov 1994 08:49:37 GMT", ""] {
        assert_eq!(http_date(bad), None, "{bad:?}");
    }
}
