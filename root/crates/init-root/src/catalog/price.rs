//! Providers v2 §3.2.4 (PV-01): the complete Root money formula, in the hand-reviewed core (root/root.md §4.8). One
//! row's price for one request: the dated change in force, the promotion end, the window (dearest, or cheap only under
//! the conservative rule), the long-context tier, the factor and the cost; and the reservation at admission. Integers
//! only: prices in µUSD per 1M tokens, factors in ppm, instants in ms since the epoch, dates as day numbers.

use std::collections::{BTreeMap, BTreeSet};

pub const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;
const PPM: u64 = 1_000_000;
/// The largest output cap a reservation counts (`2^20`, money.rs `MAX_OUT_TOKENS`).
const MAX_OUT: u64 = 1 << 20;
/// The window of a row without a schedule.
pub const STANDARD: &str = "standard";
/// Modifier values priced at ×1 and never listed (§3.2.2 `price.multipliers`).
const NEUTRAL: [&str; 4] = ["default", "auto", "standard", "global"];
/// Review §4.3 S3: the least factor a modifier the response reports and the row does not list is billed at (with the
/// dearest any catalog row lists, `Rate::unlisted_ppm`): 2×, OpenAI's priority tier and Anthropic's fast mode, the
/// dearest any provider listed in 2026-11. Never ×1: an upstream that upgraded the tier itself is never under-billed.
pub const UNLISTED_PPM: u64 = 2_000_000;

/// µUSD per 1M tokens per class: uncached input, cache reads, cache writes by TTL (5 min, 30 min, 1 h and OpenAI's
/// 12 h of 2026-10-20), output (reasoning included).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prices { pub input: u64, pub cached: u64, pub w5: u64, pub w30: u64, pub w60: u64, pub w720: u64, pub output: u64 }

impl Prices {
    fn max(self, o: Prices) -> Prices {
        Prices { input: self.input.max(o.input), cached: self.cached.max(o.cached), w5: self.w5.max(o.w5), w30: self.w30.max(o.w30),
            w60: self.w60.max(o.w60), w720: self.w720.max(o.w720), output: self.output.max(o.output) }
    }
    /// Every class at least `o`'s (the dearest-window check, CAT-6).
    pub fn covers(&self, o: &Prices) -> bool {
        self.max(*o) == *self
    }
    fn input_side(&self) -> u64 {
        self.input.max(self.cached).max(self.w5).max(self.w30).max(self.w60).max(self.w720)
    }
    /// The dearest class: what a usage class the Root has no price for is booked at.
    pub fn dearest(&self) -> u64 {
        self.input_side().max(self.output)
    }
}

/// Tokens per class, as the usage parsers split them (§3.3.10), in the order of [`Prices`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens { pub u: u64, pub r: u64, pub w5: u64, pub w30: u64, pub w60: u64, pub w720: u64, pub o: u64 }

impl Tokens {
    #[cfg(test)]
    fn prompt(&self) -> u64 {
        [self.r, self.w5, self.w30, self.w60, self.w720].iter().fold(self.u, |s, x| s.saturating_add(*x))
    }
}

/// A long-context tier: a prompt strictly above `above` (all prompt classes, or uncached only) reprices every class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tier {
    pub above: u64,
    pub uncached: bool,
    pub windows: BTreeMap<String, Prices>,
}

/// The price in force from a date on (`from: None`: the row's base price).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Era {
    pub from: Option<i64>,
    pub windows: BTreeMap<String, Prices>,
    pub tiers: Vec<Tier>,
}

/// One row's compiled price. Every era and tier holds a block for every window the row's schedule can yield (the
/// compiler checks it); a block that is missing anyway is unpriced, never zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rate {
    pub schedule: Option<String>,
    /// The schedule's dearest window (`standard` without one): every reservation and peak bill uses it.
    pub dearest: String,
    pub eras: Vec<Era>,
    /// `"<field>:<value>"` → ppm; None: `UNPRICED`.
    pub mult: BTreeMap<String, Option<u64>>,
    /// The dearest factor any row of the catalog lists, at least [`UNLISTED_PPM`]: what a reported modifier this row
    /// does not list is billed at, if the row lists none dearer (review §4.3 S3).
    pub unlisted_ppm: u64,
    pub valid_until: Option<i64>,
    /// The provider's account fee as a factor (1,000,000 = none).
    pub fee_ppm: u64,
    /// Endpoint factors in ppm (`regional_endpoint`, `us_data_zone`); the charter's params choose one (PV-05).
    pub geo: BTreeMap<String, u64>,
    /// `billing = "plan" | "local"`: priced, at zero money.
    pub zero: bool,
}

/// One schedule window: weekdays (bit 0 Monday), `[from, to)` in minutes of the schedule's day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win { pub days: u8, pub from: i64, pub to: i64, pub use_: String }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub off: i64,
    pub default: String,
    pub windows: Vec<Win>,
    pub dearest: String,
    pub cheap: Option<String>,
    pub margin: i64,
    pub doubt: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calendar {
    pub off: i64,
    /// None: nothing is known yet (`known_through = ""`).
    pub known: Option<i64>,
    pub dates: BTreeSet<i64>,
    pub workdays: BTreeSet<i64>,
}

/// `meter.window` (providers-v2.md §4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Conservative,
    Peak,
}

/// The time-of-day inputs of one bill: the row's schedule and doubt calendar, the meter mode, the clock check.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub sched: Option<&'a Schedule>,
    pub cal: Option<&'a Calendar>,
    pub mode: Mode,
    pub clock_ok: bool,
}

/// Why a request has no price (§3.2.5): refused `class.unpriced` before anything is forwarded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unpriced {
    NoRow,
    Disabled,
    PromotionEnded(i64),
    Modifier(String),
    #[allow(dead_code)] // the registry (PV-05) refuses a route whose api this build cannot meter with it
    NoParser(String),
    Window(String),
}

impl std::fmt::Display for Unpriced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unpriced::NoRow => write!(f, "the model has no catalog row and no owner price"),
            Unpriced::Disabled => write!(f, "the model's catalog row is not verified (charter catalog.accept_unverified enables it)"),
            Unpriced::PromotionEnded(d) => write!(f, "the model's promotional price ended ({})", &crate::util::rfc3339(d * DAY)[..10]),
            Unpriced::Modifier(m) => write!(f, "the request sets {m:?}, which the model's row does not price"),
            Unpriced::NoParser(a) => write!(f, "this Root release has no usage parser for the {a} api"),
            Unpriced::Window(w) => write!(f, "the model's row has no price for the {w:?} window"),
        }
    }
}

/// The bill of one request, with what the ledger records about it (§4.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bill {
    pub cost: u64,
    pub window: String,
    pub reason: &'static str,
    pub tier: Option<u64>,
    pub factor_ppm: u64,
    pub prices: Prices,
    /// A response reported a modifier the row does not price: billed at the dearest factor known (`factor`).
    pub unpriced_modifier: bool,
}

/// `⌈a × b / 10^6⌉`, saturating.
fn scale(a: u64, b: u64) -> u64 {
    u64::try_from((u128::from(a) * u128::from(b)).div_ceil(u128::from(PPM))).unwrap_or(u64::MAX)
}

/// An increase from a date's first instant on Earth (00:00 at UTC+14), a decrease from its last (00:00 at UTC−12).
fn inc_at(day: i64) -> i64 {
    day * DAY - 14 * HOUR
}
fn dec_at(day: i64) -> i64 {
    day * DAY + 12 * HOUR
}

/// Step 1: the era fully in force at `t_a`, and every later era whose increases reach `until` (`t_end` for a bill,
/// `t_admit + 1 h` for a reservation). The caller takes the dearest price of each class over them.
fn eras(r: &Rate, t_a: i64, until: i64) -> impl Iterator<Item = &Era> {
    let a = r.eras.iter().rposition(|e| e.from.is_none_or(|d| dec_at(d) <= t_a)).unwrap_or(0);
    r.eras.iter().enumerate().filter(move |(i, e)| *i == a || (*i > a && e.from.is_some_and(|d| inc_at(d) <= until))).map(|(_, e)| e)
}

/// Steps 4–5 for one era: the highest tier the prompt is strictly above, else the base block.
fn block(e: &Era, w: &str, total: u64, uncached: u64) -> Result<(Prices, Option<u64>), Unpriced> {
    let (m, tier) = match e.tiers.iter().rev().find(|t| (if t.uncached { uncached } else { total }) > t.above) {
        Some(t) => (&t.windows, Some(t.above)),
        None => (&e.windows, None),
    };
    m.get(w).map(|p| (*p, tier)).ok_or_else(|| Unpriced::Window(w.to_string()))
}

fn prices(r: &Rate, t_a: i64, until: i64, w: &str, total: u64, uncached: u64) -> Result<(Prices, Option<u64>), Unpriced> {
    if r.eras.is_empty() {
        return Err(Unpriced::NoRow);
    }
    eras(r, t_a, until).try_fold((Prices::default(), None), |(p, t), e| {
        let (q, u) = block(e, w, total, uncached)?;
        Ok((p.max(q), t.max(u)))
    })
}

/// Step 6: the factor in ppm, each step rounded up. A reported modifier overrides the requested value of its field.
/// A requested value that is neither neutral nor priced is unpriced (refused at admission); a reported one is billed
/// at the dearest factor known, the row's or the catalog's and at least [`UNLISTED_PPM`] (review §4.3 S3: the row's
/// own largest was ×1 on a row that lists only a cheaper tier), and flagged. Then the endpoint factor and the account fee.
pub fn factor(r: &Rate, req: &[String], resp: &[String], endpoint_ppm: u64) -> Result<(u64, bool), Unpriced> {
    let mut by: BTreeMap<&str, (&str, bool)> = BTreeMap::new();
    for (m, reported) in req.iter().map(|m| (m, false)).chain(resp.iter().map(|m| (m, true))) {
        let (field, value) = m.split_once(':').unwrap_or((m, ""));
        by.insert(field, (value, reported));
    }
    let largest = r.mult.values().flatten().fold(r.unlisted_ppm.max(UNLISTED_PPM), |a, b| a.max(*b));
    let (mut f, mut flag) = (PPM, false);
    for (field, (value, reported)) in by {
        let p = match r.mult.get(&format!("{field}:{value}")) {
            _ if NEUTRAL.contains(&value) => PPM,
            Some(Some(p)) => *p,
            _ if reported => { flag = true; largest }
            _ => return Err(Unpriced::Modifier(format!("{field}:{value}"))),
        };
        f = scale(f, p);
    }
    Ok((scale(scale(f, endpoint_ppm), r.fee_ppm), flag))
}

/// Step 2 and the request modifiers, at admission (§3.2.5).
pub fn admit(r: &Rate, t_a: i64, req: &[String]) -> Result<(), Unpriced> {
    promotion(r, t_a)?;
    factor(r, req, &[], PPM).map(drop)
}

/// Step 2: past `valid_until` 23:59:59 at UTC+14, the promotional row is unpriced.
fn promotion(r: &Rate, t: i64) -> Result<(), Unpriced> {
    match r.valid_until {
        Some(d) if !r.zero && t > (d + 1) * DAY - 1000 - 14 * HOUR => Err(Unpriced::PromotionEnded(d)),
        _ => Ok(()),
    }
}

/// Step 7: `⌈ Σ tokens[c] × ⌈p[c] × F / 10^6⌉ / 10^6 ⌉`.
pub fn charge(p: &Prices, f: u64, t: &Tokens) -> u64 {
    charge_with(p, f, t, &[])
}

/// `charge` with `extra` (tokens, price) terms in the same sum, each price under the factor too (money.rs books a
/// usage class without a price this way), rounded up once.
pub fn charge_with(p: &Prices, f: u64, t: &Tokens, extra: &[(u64, u64)]) -> u64 {
    let parts = [(t.u, p.input), (t.r, p.cached), (t.w5, p.w5), (t.w30, p.w30), (t.w60, p.w60), (t.w720, p.w720), (t.o, p.output)];
    let s = parts.iter().chain(extra).fold(0u128, |s, &(n, q)| s.saturating_add(u128::from(n) * u128::from(scale(q, f))));
    u64::try_from(s.div_ceil(u128::from(PPM))).unwrap_or(u64::MAX)
}

/// Steps 1–6 for one request admitted at `t_a` that ended at `t_e`, from its prompt total and uncached prompt: all but
/// the token count (`cost` 0). The settlement (money.rs) charges the classes with them.
#[allow(clippy::too_many_arguments)] // the formula's inputs (§3.2.4), each one of them
pub fn resolve(r: &Rate, cx: Ctx, t_a: i64, t_e: i64, total: u64, uncached: u64, req: &[String], resp: &[String], endpoint_ppm: u64)
    -> Result<Bill, Unpriced> {
    let t_e = t_e.max(t_a);
    if r.zero {
        return Ok(Bill { cost: 0, window: r.dearest.clone(), reason: "zero", tier: None, factor_ppm: PPM, prices: Prices::default(), unpriced_modifier: false });
    }
    promotion(r, t_e)?;
    let (window, reason) = window(r, cx, t_a, t_e);
    let (prices, tier) = prices(r, t_a, t_e, &window, total, uncached)?;
    let (factor_ppm, unpriced_modifier) = factor(r, req, resp, endpoint_ppm)?;
    Ok(Bill { cost: 0, window, reason, tier, factor_ppm, prices, unpriced_modifier })
}

/// The settled cost of one request from its provider-reported usage, split into classes (the tests' entry; money.rs
/// `book` resolves and charges itself, to split unsplit writes by the resolved prices).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn cost(r: &Rate, cx: Ctx, t_a: i64, t_e: i64, tok: &Tokens, req: &[String], resp: &[String], endpoint_ppm: u64) -> Result<Bill, Unpriced> {
    let b = resolve(r, cx, t_a, t_e, tok.prompt(), tok.u, req, resp, endpoint_ppm)?;
    Ok(Bill { cost: if r.zero { 0 } else { charge(&b.prices, b.factor_ppm, tok) }, ..b })
}

/// The price a request at `t` pays in window `w` at the tier whose threshold is `tier` (None: below every tier), as
/// `resolve` takes it (the floors of §3.2.6 compare it with what was metered before). None: no such window or tier.
pub fn element(r: &Rate, t: i64, w: &str, tier: Option<u64>) -> Option<Prices> {
    let at = |e: &Era| match tier {
        None => e.windows.get(w).copied(),
        Some(a) => e.tiers.iter().find(|x| x.above == a).and_then(|x| x.windows.get(w)).copied(),
    };
    eras(r, t, t).try_fold(Prices::default(), |p, e| at(e).map(|q| p.max(q)))
}

/// The admission hold: `⌈(in × max(input-side prices) + min(max_out, 2^20) × output) × F / 10^12⌉` at the dearest
/// window, the dearest change within the next hour and the tier implied by one token per request byte.
pub fn reserve(r: &Rate, t_a: i64, in_bytes: u64, max_out: u64, req: &[String], endpoint_ppm: u64) -> Result<u64, Unpriced> {
    admit(r, t_a, req)?;
    if r.zero {
        return Ok(0);
    }
    let (p, _) = prices(r, t_a, t_a + HOUR, &r.dearest, in_bytes, in_bytes)?;
    let (f, _) = factor(r, req, &[], endpoint_ppm)?;
    let s = u128::from(in_bytes) * u128::from(p.input_side()) + u128::from(max_out.min(MAX_OUT)) * u128::from(p.output);
    Ok(u64::try_from((s.saturating_mul(u128::from(f))).div_ceil(u128::from(PPM) * u128::from(PPM))).unwrap_or(u64::MAX))
}

/// The schedule's weekly window at `t` (no holidays): the first window whose day and `[from, to)` hold, else the default.
pub fn weekly(s: &Schedule, t: i64) -> &str {
    let local = t + s.off;
    let (day, min) = (local.div_euclid(DAY), local.rem_euclid(DAY) / 60_000);
    let wd = (day + 3).rem_euclid(7); // 1970-01-01 was a Thursday; Monday = 0
    s.windows.iter().find(|w| w.days & (1 << wd) != 0 && w.from <= min && min < w.to).map_or(s.default.as_str(), |w| w.use_.as_str())
}

/// Every instant of `[a, b)` is in the cheap window: the window at `a`, then at each boundary inside.
fn all_cheap(s: &Schedule, cheap: &str, a: i64, b: i64) -> bool {
    if weekly(s, a) != cheap || b - a > 8 * DAY {
        return false;
    }
    let first = (a + s.off).div_euclid(DAY);
    (first..=(b + s.off).div_euclid(DAY)).all(|d| {
        let start = d * DAY - s.off;
        std::iter::once(start).chain(s.windows.iter().flat_map(|w| [start + w.from * 60_000, start + w.to * 60_000]))
            .all(|t| t <= a || t >= b || weekly(s, t) == cheap)
    })
}

/// Step 3 for the Root: the dearest window, unless every condition of the conservative rule holds (§3.2.4): the
/// interval inside one cheap span shrunk by the margin at both ends, no date of either end (UTC, the schedule's and
/// the calendar's offset) in the doubt calendar, both dates known, and a trusted clock. The reason goes to the ledger.
pub fn window(r: &Rate, cx: Ctx, t_a: i64, t_e: i64) -> (String, &'static str) {
    let (Some(s), Some(cheap)) = (cx.sched, cx.sched.and_then(|s| s.cheap.as_deref())) else {
        return (r.dearest.clone(), if cx.sched.is_some() { "no_cheap_window" } else { "unscheduled" });
    };
    let peak = |why| (r.dearest.clone(), why);
    let days = |off: i64| [t_a, t_e].map(|t| (t + off).div_euclid(DAY));
    let dates: Vec<i64> = [0, s.off, cx.cal.map_or(0, |c| c.off)].into_iter().flat_map(days).collect();
    if cx.mode == Mode::Peak {
        peak("meter_peak")
    } else if !cx.clock_ok {
        peak("clock_doubt")
    } else if !all_cheap(s, cheap, t_a, t_e.max(t_a + 1)) {
        peak("peak_overlap")
    } else if !all_cheap(s, cheap, t_a - s.margin, t_e + s.margin) {
        peak("margin")
    } else if s.doubt.is_some() && cx.cal.is_none_or(|c| dates.iter().any(|d| c.known.is_none_or(|k| *d > k))) {
        peak("calendar_unknown")
    } else if cx.cal.is_some_and(|c| dates.iter().any(|d| c.dates.contains(d) || c.workdays.contains(d))) {
        peak("holiday_doubt")
    } else {
        (cheap.to_string(), "cheap")
    }
}

/// Condition 4, the trusted clock: the newest `Date` sample from an upstream response is at most 6 h old, its skew is
/// at most 60 s, and since it the wall clock moved with the monotonic clock to within 2 s. Before the first sample, and
/// after any failed condition until the next good sample, the clock is in doubt.
#[derive(Clone, Copy, Debug, Default)]
pub struct Clock {
    last: Option<(i64, i64, bool)>,
}

impl Clock {
    /// One `Date` header (ms, whole seconds) seen at wall time `wall` and monotonic time `mono` (both ms).
    pub fn sample(&mut self, date: i64, wall: i64, mono: i64) {
        self.last = Some((wall, mono, (date - wall).abs() <= 60_000));
    }
    pub fn trusted(&self, wall: i64, mono: i64) -> bool {
        self.last.is_some_and(|(w, m, ok)| ok && (0..=6 * HOUR).contains(&(mono - m)) && ((wall - w) - (mono - m)).abs() <= 2_000)
    }
}
