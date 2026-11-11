//! R2/R3: the egress gateway (root/egress.md): `ROOT_HOME/run/egress.sock`, the agent zone's only
//! network path. Provider keys, the metering forwarder (ureq on std threads), reservations against
//! observed costs in integer micro-USD, action classes, the refusal format and its lineage
//! records (D6), and `GET /_root/ceilings`. WP24 adds sealed lanes (§3.8).
//! Lock order: `st` is never held while calling into the Root (append, alert, its state).
// A refusal is built at most once per request, on the cold path; boxing it buys nothing.
#![allow(clippy::result_large_err)]

mod classes;
mod http;
mod lane;
mod local;
mod money;
mod policy;
mod registry;
mod tap;
#[cfg(test)]
mod meter_tests; // v0.5.3 L6: the meter's property test and golden fixtures
#[cfg(test)]
mod settle_tests; // PV-04: settlement through catalog rows, floors, plan and local, the gateway cross-check
#[cfg(test)]
mod v2_tests; // providers v2 PV-05: the registry, the policy table, schema 1 routed as before
#[cfg(test)]
mod local_tests; // providers v2 PV-16: LOC-01…10 against lane DIA's local-server fakes
#[cfg(test)]
mod bedrock_tests; // providers v2 PV-15a: Bedrock Mantle Messages and bedrock-runtime Responses, CDX-51…52

#[cfg(test)] // schema 1, for the tests that build classes from a table
pub use classes::effective_actions;
pub use classes::effective_actions_for;
pub use registry::check as check_providers;

/// docs/root/catalog.md §5: the charter's own providers (`custom`, `local`) for the published view.
pub fn view_rows(ch: &Charter, cat: &catalog::Catalog) -> (Vec<Value>, Vec<Value>) {
    registry::view_rows(&registry::classes(ch, cat).0, ch)
}
pub use local::{cli as local_cli, doctor as local_doctor};
#[cfg(test)] // providers/tests.rs prices the seed's cache fixtures through the tap (v0.5.0 L3)
pub(crate) use {classes::compile as tap_compile, money::owner_block, tap::{Family as TapFamily, Tap as TapReader, Usage as TapUsage,
    musd as tap_musd}};
pub use lane::{Caps, sealed_lane, twin_lane};
pub use money::owner_day;

/// PV-07 (rule C22): every `command` the charter's model providers run, by provider id: schema 1's and, since PV-20
/// (note 3), `[providers.<id>]`'s.
pub fn commands(ch: &Charter, cat: &catalog::Catalog) -> Vec<(String, crate::auth::Command)> {
    registry::classes(ch, cat).0.into_values().flat_map(|c| c.providers).filter_map(|(pid, p)| Some((pid, p.params.command?))).collect()
}

/// PV-20 S2: the charter's local servers that take a key (schema 1 and `[providers.<id>]`), which the egress refuses
/// while `sandbox.allow_full` is on.
pub fn keyed_locals(ch: &Charter, cat: &catalog::Catalog) -> Vec<String> {
    registry::classes(ch, cat).0.into_values().flat_map(|c| c.providers).filter(|(_, p)| p.local && !p.no_auth).map(|(pid, _)| pid).collect()
}

/// v0.5.4 (user session v0.5.3-new, finding 8): each model's cache-read price (µUSD per 1M tokens) as the meter bills
/// it: the charter's actions compiled as `Cfg::load` compiles them (`cache_read_musd_per_mtok`, else the input price).
pub fn cache_read_prices(actions: &toml::Table) -> BTreeMap<String, u64> {
    classes::compile(actions).remove("providers").map(|c| c.models.into_iter().map(|(m, x)| (m, x.cache_read)).collect()).unwrap_or_default()
}

/// The charter's owner prices per (provider, model), from the first model class that routes the provider (as `route`
/// does), and the registry's owner-priced models (providers v2 §3.2.6, §3.5.6); they replace the catalog row's price
/// (docs/root/catalog.md §3).
pub fn owner_prices(ch: &Charter, cat: &catalog::Catalog) -> BTreeMap<(String, String), Prices> {
    let mut out = BTreeMap::new();
    for c in registry::classes(ch, cat).0.values().filter(|c| c.model) {
        for (p, pv) in &c.providers {
            match &pv.reg {
                Some(r) => r.models.iter().filter(|(_, g)| g.owner).for_each(|(m, g)| {
                    out.insert((p.clone(), m.clone()), money::owner_block(&g.md));
                }),
                None => c.models.iter().filter(|(m, _)| !c.by_catalog.contains(*m)).for_each(|(m, md)| {
                    out.entry((p.clone(), m.clone())).or_insert_with(|| money::owner_block(md));
                }),
            }
        }
    }
    out
}

use crate::catalog::{self, Catalog, floors::Floors, price::{self, Prices, Unpriced}};
use crate::charter::Charter;
use crate::install::VERSION;
use crate::keys::{self, ItemId, Secret};
use crate::link::{Root, lock};
use crate::sup::Slot;
use crate::util::{self, icj, now_ms, rfc3339};
use crate::sys;
use classes::{Auth, Class};
use http::Head;
use money::{Ledger, Limits, Money, Priced};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tap::{Family, Tap};

pub const AREA: &str = "egress";
/// `egress.max_inflight` (§3.1).
const MAX_INFLIGHT: usize = 64;
/// F3: `egress.max_conns`, kernel connections served at once (in flight, the kernel's idle pool of 16, local
/// GETs); one more is answered 503 `root.busy` and closed by the accept thread, which spawns nothing for it.
/// One descriptor each, so with ≤ 64 upstream sockets and a pool of 16 the egress stays near 176 descriptors,
/// under launchd's default soft limit of 256.
const MAX_CONNS: usize = 96;
/// F3: a connection may idle this long between requests, and a response write may stall this long.
const CONN_IDLE: Duration = Duration::from_secs(120);
/// F3: a request's head and body must arrive within this time of its first byte.
const REQ_READ: Duration = Duration::from_secs(30);
/// REV-E-ROOT RE-N3: for a peer that is not the live kernel, both of the above for its head (it is refused there).
const PEER_WAIT: Duration = Duration::from_secs(2);
/// Kernel headers forwarded upstream (§4.1); every other header, auth included, is dropped.
const KERNEL_HEADERS: [&str; 6] = ["content-type", "accept", "anthropic-version", "anthropic-beta", "openai-beta", "idempotency-key"];
/// Provider headers relayed back (kernel/proxy.md §4.1 allowlist), plus the `*-ratelimit-*` families.
const RESP_HEADERS: [&str; 7] = ["content-type", "retry-after", "retry-after-ms", "request-id", "x-request-id", "x-ds-trace-id", "openai-processing-ms"];
const ALERT_REPEAT_MS: i64 = 600_000;

/// PEER (v0.6.0), test-fixtures builds only: the process that started this Root (pid and start time, read at `start`),
/// admitted beside the kernel when it set `INIT_TEST_EGRESS_PEER=parent` and the charter is in test mode, so a test
/// can speak the kernel's wire from its own process. A release build has no such peer, and no zone process is ever
/// the Root's parent.
#[cfg(feature = "test-fixtures")]
static HARNESS: std::sync::OnceLock<Option<sys::Proc>> = std::sync::OnceLock::new();

/// `x-egress-subtask` (MERGE, body/tools.md §3.7): the kernel forwards a `delegate` sub-task's label so the sentinel
/// counts it apart from the main loop (H10, H5b). Only the §3.6 id grammar counts (≤ 64 bytes,
/// `[a-zA-Z0-9][a-zA-Z0-9._-]*`); like every zone header it never reaches the provider (`send` relays `KERNEL_HEADERS`).
fn subtask(h: &Head) -> bool {
    h.get("x-egress-subtask").is_some_and(|v| {
        let b = v.as_bytes();
        !b.is_empty() && b.len() <= 64 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    })
}

/// A refusal (§3.6) before it is rendered.
#[derive(Default)]
pub struct Refusal {
    pub code: &'static str,
    pub msg: String,
    pub class: Option<String>,
    pub demotes: bool,
    /// D6: `a` | `b` | `c` | `none`.
    pub rule: &'static str,
    /// Append a `ceiling_hit` record.
    pub record: bool,
    pub limit: Option<u64>,
    pub attempted: Option<u64>,
    pub retry_after: Option<u64>,
    pub money: Option<Value>,
    /// The upstream's own status for `upstream.auth`; otherwise derived from the code.
    pub status: Option<u16>,
}

fn refusal(code: &'static str, msg: impl Into<String>) -> Refusal {
    Refusal { code, msg: msg.into(), ..Refusal::default() }
}

fn status(code: &str) -> u16 {
    match code {
        "ceiling.day" | "ceiling.total" | "class.volume" | "class.rate" => 429,
        "request.invalid" => 400,
        "request.too_large" => 413,
        "root.unsupported" => 501,
        "upstream.transport" | "upstream.redirect" => 502,
        c if c.starts_with("root.") || c == "class.disabled" => 503,
        _ => 403,
    }
}

/// D6 (§3.6 table): which refusals demote, under which rule, and whether a `ceiling_hit` is written
/// (every demoting hit; at most one ordinary hit per ceiling per owner day).
fn classify(r: &mut Refusal, effectful: bool, m: &mut Money) {
    let (demotes, rule) = match r.code {
        "class.destination" | "class.method" | "class.path" | "class.unknown" | "class.provider_tool" | "class.remote_fetch" | "class.header"
            | "class.gateway" | "class.policy" => (true, "a"),
        "class.level" | "class.model" => (true, "b"),
        "class.volume" | "class.rate" => (effectful, if effectful { "a" } else { "none" }),
        "ceiling.day" | "ceiling.total" | "ceiling.lane" | "ceiling.twin" => { r.demotes = false; r.rule = "none"; r.record = false; return; },
        _ => return, // class.disabled, request.*, root.*, upstream.*: not a hit
    };
    (r.demotes, r.rule) = (demotes, rule);
    r.record = demotes || m.first_today(format!("{}:{}", r.code, r.class.as_deref().unwrap_or("")));
}

/// The compiled charter view: classes, keys and their states, test mode.
struct Cfg {
    benchmark: Result<Option<crate::benchmark::Policy>, String>,
    classes: BTreeMap<String, Class>,
    keys: BTreeMap<String, Arc<Secret>>,
    key_state: BTreeMap<String, &'static str>,
    test_mode: bool,
    /// Providers v2 (PV-01): the catalog in force when this view was loaded (a sealed lane keeps the one it opened with).
    catalog: Arc<catalog::Active>,
    /// PV-04: the charter's `meter.window` and `catalog.accept_unverified` (charter schema 2, PV-05; until then the
    /// conservative rule and none).
    mode: price::Mode,
    accept: Vec<String>,
    /// Providers v2 §3.7: the owner-selected default (`ROOT_HOME/state/model.json`, written by `model.select`); at L0
    /// and in safe mode the live lane forwards only it. None: no selection, every L0 model as before.
    default: Option<(String, String)>,
    /// PV-20 S2: the charter's `sandbox.allow_full`: with full access the agent may listen on loopback TCP, so no local
    /// server's key is sent (`local_key`).
    allow_full: bool,
}

/// PV-20 S2: why a keyed local server is refused while the charter allows full access.
fn local_key(pid: &str) -> String {
    format!("provider {pid} is a local server with a key: with full access (sandbox.allow_full) the agent can listen on its port while the \
        server is down and would receive the key, so the Root does not send it; run the server without a key (it listens on loopback \
        only) or set sandbox.allow_full = false")
}

impl Cfg {
    /// Loads every model-class provider's credential from the store (keys/mod.rs; R-F4 for files). Test mode
    /// accepts only keys marked `test-…`, so a test Root never loads a real key (testing.md §3.4.1).
    fn load(rh: &Path, ch: &Charter) -> (Cfg, Vec<(String, String)>) {
        let (active, _) = catalog::active(rh);
        let (classes, found) = registry::classes(ch, &active.cat);
        let test_mode = ch.root.test_mode;
        let store = keys::Store::open(rh, &ch.keys.store, test_mode);
        let (mut keys, mut key_state, mut alerts) = (BTreeMap::new(), BTreeMap::new(), Vec::new());
        if !found.is_empty() { // providers v2 C20 against the catalog now active (`charter check` showed them at apply)
            alerts.push(("provider_unavailable".into(), format!("[egress] {}{}", found.iter().take(3).map(ToString::to_string).collect::<Vec<_>>().join("; "),
                if found.len() > 3 { format!(" (+{} more: run {})", found.len() - 3, util::root_cmd(rh, "charter check")) } else { String::new() })));
        }
        for (pid, provider) in classes.values().filter(|c| c.model).flat_map(|c| c.providers.iter()) {
            if provider.no_auth && provider.local && classes::loopback(&provider.host) {
                key_state.insert(pid.clone(), "not_required");
                continue;
            }
            // PV-07: the item must be of a kind the provider's auth reads (an AWS credential for aws_sigv4, …); a
            // `command` provider needs none (the owner's program answers)
            let fits = |k: &str| provider.auth.credential().contains(&k) || (provider.auth == Auth::XApiKey && k == "api_key");
            // PV-08: a sign-in's tokens are the item `oauth/<id>`; the request takes them from auth/oauth.rs, which refreshes
            let oauth = provider.auth == Auth::OauthPkce;
            let state = match store.load(&if oauth { ItemId { kind: "oauth", provider: pid.clone() } } else { ItemId::api(pid) }) {
                _ if provider.auth == Auth::Command => "not_required",
                Ok((_, kind)) if oauth && kind == "oauth_pkce" => {
                    keys.insert(pid.clone(), Arc::new(Secret::new(Vec::new())));
                    "present"
                }
                Err("missing") if oauth => "login_required",
                Ok((k, kind)) if fits(&kind) => {
                    keys.insert(pid.clone(), Arc::new(k));
                    "present"
                }
                Ok(_) => "insecure",
                Err(e) => e,
            };
            match state {
                "insecure" => alerts.push(("key_file_insecure".into(), format!("[egress] the credential for {pid} is insecure (a file must be 0600, yours, \
                    1–512 bytes); provider {pid} is disabled"))),
                "refused" => alerts.push(("key_file_real".into(), format!("[egress] test mode refuses keys/providers/{pid}: test keys start with \"test-\""))),
                "locked" => alerts.push(("key_unavailable".into(), format!("[egress] the keychain did not give the key for {pid} (locked, or this \
                    init-root is not yet allowed to read it: run {} in a terminal); provider {pid} is disabled", util::root_cmd(rh, "keys check")))),
                _ => {}
            }
            key_state.insert(pid.clone(), state);
        }
        (Cfg { benchmark: crate::benchmark::load(rh).map_err(|e| e.to_string()), classes, keys, key_state, test_mode,
            catalog: Arc::new(active), mode: if ch.meter.window == "peak" { price::Mode::Peak } else { price::Mode::Conservative },
            accept: ch.catalog.accept_unverified.clone(), default: selected(rh), allow_full: ch.sandbox.allow_full }, alerts)
    }

    /// PV-04: what a model of a class is priced with: the charter's tariff over its catalog row, or, for a model the
    /// charter lists without prices, the catalog row itself, which must be enabled (§3.2.5). A registry provider's
    /// model (providers v2 PV-05) is priced by its gate: refused with the gate's reason when it cannot be admitted,
    /// the charter's price when the charter prices it, else its catalog row's rate with the endpoint factors the
    /// provider's params select (`Reg.geo`).
    fn priced(&self, c: &Class, pid: &str, model: &str, pv: Option<&classes::Provider>) -> Result<Priced, String> {
        let cat = &self.catalog.cat;
        let local = pv.is_some_and(|p| p.local);
        let tariff = if local { "local" } else { "tokens" };
        let from_row = |m: &catalog::Model, endpoint_ppm: u64| -> Result<Priced, String> {
            let rate = m.rate.clone().filter(|_| Catalog::enabled(m, &self.accept)).ok_or(Unpriced::Disabled.to_string())?;
            let (sched, cal) = cat.time(&rate);
            let billing = match m.billing.as_str() { "plan" => "plan", "local" => "local", _ => "tokens" };
            Ok(Priced { sched: sched.cloned(), cal: cal.cloned(), rate, owner: None, row: Some(m.key.clone()), ttl12: m.ttl12, billing,
                version: cat.version.clone(), mode: self.mode, endpoint_ppm })
        };
        if let Some(reg) = pv.and_then(|p| p.reg.as_deref()) {
            let g = reg.models.get(model).ok_or(Unpriced::NoRow.to_string())?;
            if let Some(why) = &g.off {
                return Err(why.clone());
            }
            let row = g.row.as_ref().and_then(|r| cat.models.get(r));
            if g.owner {
                return Ok(Priced::owner(&g.md, row, &cat.version, tariff));
            }
            let m = row.ok_or(Unpriced::NoRow.to_string())?;
            let ppm = m.rate.as_ref().map_or(1_000_000, |r| reg.geo.iter().filter_map(|n| r.geo.get(n).copied())
                .fold(1_000_000u128, |f, x| (f * u128::from(x)).div_ceil(1_000_000)).min(u128::from(u64::MAX)) as u64);
            return from_row(m, ppm);
        }
        let row = cat.model(pid, model);
        let Some(md) = c.models.get(model) else { return Err(Unpriced::NoRow.to_string()) };
        if !c.by_catalog.contains(model) {
            return Ok(Priced::owner(md, row, &cat.version, tariff));
        }
        from_row(row.ok_or(Unpriced::NoRow.to_string())?, 1_000_000)
    }

    /// §3.2.5 at admission: the request's model has a price, its promotion has not ended, and the price prices every
    /// modifier and cache TTL the request sets; otherwise it is refused `class.unpriced` before anything is forwarded.
    fn admit_price(&self, c: &Class, pid: &str, ins: &classes::Inspected, pv: Option<&classes::Provider>, now: i64) -> Result<Priced, String> {
        let p = self.priced(c, pid, &ins.model, pv).map_err(|u| format!("model {}: {u}", ins.model))?;
        price::admit(&p.rate, now, &ins.mods).map_err(|u| format!("model {}: {u}", ins.model))?;
        if ins.ttl12 && !p.ttl12 {
            return Err(format!("model {}: the request asks for 12-hour cache writes, which its price does not list", ins.model));
        }
        Ok(p)
    }
}

/// The owner-selected default model, (provider, model), from `ROOT_HOME/state/model.json` (lane KT's `model.select`).
fn selected(rh: &Path) -> Option<(String, String)> {
    let v: Value = serde_json::from_slice(&std::fs::read(rh.join(crate::models::STATE)).ok()?).ok()?;
    Some((v["provider"].as_str()?.to_string(), v["model"].as_str()?.to_string()))
}

/// An admitted request: where it goes and what it holds.
struct Admit {
    id: String,
    class: String,
    effectful: bool,
    provider: Option<String>,
    model: Option<String>,
    family: Family,
    url: String,
    dest: String,
    auth: Option<(Auth, Arc<Secret>, crate::auth::Params)>,
    price: Option<Priced>,
    /// PV-04: the admission instant and the request's price modifiers (the settlement's §3.2.4 inputs).
    t_admit: i64,
    mods: Vec<String>,
    /// Review §4.3 S6: the request asks for 12-hour cache writes (the settlement's `Ask.w12`).
    ttl12: bool,
    reserved: u64,
    /// The request's wire output cap (0 for an unmetered request): a cut stream's output is booked at it (L6).
    max_out: u64,
    day: i64,
    epoch: u64,
    response_max: u64,
    date: String,
}

pub struct Egress {
    root: Weak<Root>,
    rh: PathBuf,
    ledger: Ledger,
    st: Mutex<(Cfg, Money)>,
    level: AtomicI64,
    safe: AtomicBool,
    panicked: AtomicBool,
    inflight: AtomicUsize,
    /// F3: open kernel connections.
    open: AtomicUsize,
    seq: AtomicU64,
    boot: String,
    /// Open kernel connections, one descriptor each (F3: the read side, the write side and `panic` share it).
    conns: Mutex<BTreeMap<u64, Arc<UnixStream>>>,
    agent: ureq::Agent,
    alerted: Mutex<BTreeMap<String, i64>>,
    /// PV-04: the clock check from upstream `Date` headers (§3.2.4 condition 4), on `mono`'s monotonic clock.
    clock: Mutex<price::Clock>,
    mono: Instant,
    /// PV-04: the decrease floors (§3.2.6), ROOT_HOME/catalog/floors.json.
    floors: Mutex<Floors>,
    /// PV-07: the access tokens of the `google`, `azure_entra` and `command` providers.
    tokens: crate::auth::Tokens,
}

/// F3: one counted kernel connection, uncounted on drop.
struct Open(Arc<Egress>);
impl Drop for Open { fn drop(&mut self) { self.0.open.fetch_sub(1, SeqCst); } }

struct Inflight<'a>(&'a AtomicUsize);
impl Drop for Inflight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// Starts the gateway (§4.3 `start`): rebuilds the counters from the ledger, then binds `run/egress.sock` (0600).
pub fn start(root: &Arc<Root>) -> io::Result<Arc<Egress>> {
    let (ch, level, safe, panicked) = {
        let st = lock(&root.st);
        (st.charter.as_ref().map(|l| l.ch.clone()), st.level.level, st.mode == "safe", matches!(st.slot, Slot::Panicked { .. }))
    };
    let ch = ch.ok_or_else(|| util::bad("no active charter"))?;
    let rh = root.p.rh.clone();
    let dir = rh.join("egress/usage");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let now = now_ms();
    let _ = money::checkpoint(&dir, now);
    let m = money::rebuild(&dir, Limits::of(&ch), now);
    let (mut cfg, alerts) = Cfg::load(&rh, &ch);
    cfg.benchmark = Ok(root.benchmark.clone());
    let tokens = crate::auth::Tokens::new(&rh, &root.p.ih, &root.p.home, ch.root.test_mode);
    #[cfg(feature = "test-fixtures")]
    let _ = HARNESS.set((ch.root.test_mode && std::env::var("INIT_TEST_EGRESS_PEER").as_deref() == Ok("parent"))
        .then(|| sys::proc_info(std::os::unix::process::parent_id() as i32)).flatten());
    let e = Arc::new(Egress { root: Arc::downgrade(root), rh: rh.clone(), ledger: Ledger { dir }, st: Mutex::new((cfg, m)),
        level: AtomicI64::new(level), safe: AtomicBool::new(safe), panicked: AtomicBool::new(panicked), inflight: AtomicUsize::new(0),
        open: AtomicUsize::new(0), seq: AtomicU64::new(0), boot: util::hex(&util::random::<4>()?), conns: Mutex::new(BTreeMap::new()), agent: upstream(),
        alerted: Mutex::new(BTreeMap::new()), clock: Mutex::new(price::Clock::default()), mono: Instant::now(), floors: Mutex::new(Floors::load(&rh)), tokens });
    root.egress.set(e.clone()).map_err(|_| util::bad("egress already started"))?;
    e.tokens.oauth.bind(root); // PV-08: records, alerts and the charter's keys.store
    e.record_credentials();
    crate::extend::start(root); // X5: the sentinel's caps and closed-turn hooks; caps.json
    alerts.iter().for_each(|(c, m)| e.alert(c, m));
    let sock = rh.join("run/egress.sock");
    if std::fs::symlink_metadata(&sock).is_ok_and(|m| m.file_type().is_socket()) {
        std::fs::remove_file(&sock)?; // a stale socket of a dead Root; we hold run/root.lock
    }
    let l = UnixListener::bind(&sock)?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    let w = e.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            // EMFILE and the like: no hot loop
            let Ok(mut c) = c else { std::thread::sleep(Duration::from_millis(50)); continue };
            if w.open.fetch_add(1, SeqCst) >= MAX_CONNS {
                w.open.fetch_sub(1, SeqCst);
                let _ = c.set_write_timeout(Some(Duration::from_secs(1)));
                w.reply(&mut c, Family::None, &refusal("root.busy", format!("more than {MAX_CONNS} egress connections are open")), Vec::new());
                continue;
            }
            let x = Open(w.clone()); // uncounted when the thread ends, or with the closure if the spawn fails
            let _ = std::thread::Builder::new().spawn(move || { let x = x; x.0.clone().conn(c) });
        }
    });
    let t = e.clone();
    std::thread::spawn(move || {
        for i in 1u64.. {
            std::thread::sleep(Duration::from_secs(60));
            t.publish();
            t.tokens.refresh_due(now_ms()); // PV-07: tokens 300 s before they expire, off the request path
            if i % 60 == 0 {
                let _ = money::checkpoint(&t.ledger.dir, now_ms());
            }
            if i % 1440 == 1 {
                t.catalog_alerts(i % 10_080 == 1); // PV-04: daily; `catalog_stale` weekly (providers-v2 §3.2.5, §3.2.6)
            }
        }
    });
    e.publish();
    util::log(&rh, "info", "egress.sock up");
    Ok(e)
}

/// The upstream client: no proxy, no redirect ever followed (a 3xx is answered `upstream.redirect`), the Host header
/// from the URL's own authority (a LOCAL server's `ip:port` literal), a 600 s header wait (a local model's load).
fn upstream() -> ureq::Agent {
    ureq::Agent::config_builder().proxy(None).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false)
        .user_agent(format!("init-root/{VERSION}")).timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(600))).timeout_recv_body(Some(Duration::from_secs(1800)))
        .max_idle_connections_per_host(16).build().into()
}

impl Egress {
    /// §4.3 `panic`: refuse new requests (503 `root.panicked`) and close every kernel connection; in-flight
    /// relays stop at their next upstream frame and settle at their reservation.
    pub fn panic(&self) {
        self.panicked.store(true, SeqCst);
        lock(&self.conns).values().for_each(|c| drop(c.shutdown(std::net::Shutdown::Both)));
    }

    pub fn resume(&self) {
        self.panicked.store(false, SeqCst);
    }

    /// Class and model gating (§4.3): safe mode means the `providers` class with the L0 models only.
    pub fn set_level(&self, level: i64, safe: bool) {
        self.level.store(level, SeqCst);
        self.safe.store(safe, SeqCst);
    }

    /// Keys, classes and money limits from a newly applied charter; in-flight requests keep the old ones.
    /// A lowered ceiling applies at the next admission and stops nothing (D6).
    pub fn reload(&self, ch: &Charter) {
        let (mut cfg, alerts) = Cfg::load(&self.rh, ch);
        if let Some(root) = self.root.upgrade() { cfg.benchmark = Ok(root.benchmark.clone()); }
        {
            let mut st = lock(&self.st);
            st.0 = cfg;
            st.1.lim = Limits::of(ch);
        }
        alerts.iter().for_each(|(c, m)| self.alert(c, m));
        self.publish();
    }

    /// PV-04: what the owner should act on in the catalog, for the rows this charter has the catalog price: decreases the
    /// floors keep (`price_decrease_pending`), promotions ending within 14 days (`price_expiring`), and, weekly, rows
    /// verified more than 120 days ago (`catalog_stale`).
    fn catalog_alerts(&self, weekly: bool) {
        let (cat, used) = {
            let g = lock(&self.st);
            // a registry provider's catalog-priced gates name their rows; schema 1's by-catalog models are `<provider>/<model>`
            let used: std::collections::BTreeSet<String> = g.0.classes.values().filter(|c| c.model)
                .flat_map(|c| c.providers.iter().flat_map(move |(p, pv)| match pv.reg.as_deref() {
                    Some(r) => r.models.values().filter(|g| !g.owner).filter_map(|g| g.row.clone()).collect::<Vec<_>>(),
                    None => c.by_catalog.iter().map(|m| format!("{p}/{m}")).collect(),
                })).collect();
            (g.0.catalog.clone(), used)
        };
        let st = catalog::status(&cat, &self.floors(), now_ms());
        let rows = |k: &str| st[k].as_array().into_iter().flatten().filter_map(|r| r.as_str().or(r["row"].as_str())).filter(|r| used.contains(*r))
            .map(String::from).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        let cmd = |a: &str| util::root_cmd(&self.rh, a);
        if let p @ [_, ..] = rows("pending_decreases").as_slice() {
            self.alert("price_decrease_pending", &format!("[egress] the catalog lowers the price of {}: the Root keeps metering the old price until \
                you approve it ({}; the rows: {})", p.join(", "), cmd("catalog approve --all"), cmd("catalog status")));
        }
        if let e @ [_, ..] = rows("expiring").as_slice() {
            self.alert("price_expiring", &format!("[egress] the promotional price of {} ends within 14 days; after it, its requests are refused \
                (class.unpriced) until a newer catalog or a charter price prices them ({})", e.join(", "), cmd("catalog status")));
        }
        if weekly && let s @ [_, ..] = rows("stale").as_slice() {
            self.alert("catalog_stale", &format!("[egress] the catalog's prices for {} were verified more than 120 days ago: a newer signed \
                catalog may have them ({})", s.join(", "), cmd("catalog status")));
        }
    }

    /// PV-04: the decrease floors as the egress meters with them.
    pub fn floors(&self) -> Floors {
        lock(&self.floors).clone()
    }

    /// PV-04 (`catalog approve`, §3.2.6): `rows` meter `version`'s prices from the next request on, lower ones included.
    pub fn approve(&self, rows: &[String], version: &str) {
        let mut f = lock(&self.floors);
        rows.iter().for_each(|r| f.approve(r, version));
        if let Err(e) = f.save(&self.rh) {
            util::log(&self.rh, "error", &format!("catalog/floors.json: {e}"));
        }
    }

    /// Lane KT's `model.select` (and `model.use`, which deletes the file) after it writes `ROOT_HOME/state/model.json`:
    /// the egress reads the owner-selected default again.
    pub fn reload_default(&self) {
        let d = selected(&self.rh);
        lock(&self.st).0.default = d;
        self.publish();
    }

    /// `keys.reload` on the owner socket (after `init-root keys set`): the key states, never a key.
    pub fn reload_keys(&self) -> Value {
        self.tokens.oauth.reload();
        let ch = self.root.upgrade().and_then(|r| lock(&r.st).charter.as_ref().map(|l| l.ch.clone()));
        if let Some(ch) = ch {
            self.reload(&ch);
        }
        self.record_credentials();
        json!({"keys": lock(&self.st).0.key_state, "reloaded": true})
    }

    /// `credential` lineage records for what changed in the store since the last look (keys::changes).
    fn record_credentials(&self) {
        let Some(root) = self.root.upgrade() else { return };
        match keys::changes(&self.rh) {
            Ok(rs) => rs.into_iter().for_each(|r| drop(root.append("credential", r))),
            Err(e) => util::log(&self.rh, "warn", &format!("the key index cannot be read: {e}")),
        }
    }

    /// The line guard's first check (keys/guard.rs): does `text` hold a loaded credential?
    pub fn holds_secret(&self, text: &[u8]) -> bool {
        lock(&self.st).0.keys.values().any(|k| keys::guard::holds_stored(text, k.bytes())) || self.tokens.holds(text)
    }

    /// PV-08: Sign in with ChatGPT (auth/oauth.rs), for the owner requests.
    pub fn oauth(&self) -> &crate::auth::oauth::Oauth {
        &self.tokens.oauth
    }

    /// §4.2: the money block, the model table and class headroom (ICJ integers, micro-USD).
    pub fn ceilings(&self) -> Value {
        let now = now_ms();
        let (level, safe) = (self.level.load(SeqCst), self.safe.load(SeqCst));
        let eff = if safe { 0 } else { level };
        let mut g = lock(&self.st);
        let (cfg, m) = &mut *g;
        m.roll(now);
        let mut models = Vec::new();
        let clock_ok = lock(&self.clock).trusted(now, self.mono.elapsed().as_millis() as i64);
        let fl = lock(&self.floors).clone();
        for c in cfg.classes.values().filter(|c| c.model) {
            let each = |pv: &classes::Provider| -> Vec<(String, classes::Model)> {
                pv.reg.as_ref().map_or_else(|| c.models.iter().map(|(k, m)| (k.clone(), m.clone())).collect(),
                    |r| r.models.iter().map(|(k, g)| (k.clone(), g.md.clone())).collect())
            };
            for (p, pv, (id, md)) in c.providers.iter().flat_map(|(p, pv)| each(pv).into_iter().map(move |x| (p, pv, x))) {
                // PV-04 (providers-v2 §4.3): the price in force now, the window it is in, where it comes from
                let pr = cfg.priced(c, p, &id, Some(pv)).ok();
                let (window, now_p) = match &pr {
                    Some(x) if x.owner.is_none() && !x.rate.zero => {
                        let cx = price::Ctx { sched: x.sched.as_ref(), cal: x.cal.as_ref(), mode: x.mode, clock_ok };
                        let w = price::window(&x.rate, cx, now, now).0;
                        let e = price::element(&x.rate, now, &w, None).unwrap_or_default();
                        let e = x.row.as_ref().map_or(e, |r| fl.apply(r, &x.version, &w, None, e).0);
                        (w, e)
                    }
                    Some(x) if x.rate.zero => (price::STANDARD.to_string(), Prices::default()),
                    _ => (price::STANDARD.to_string(), money::owner_block(&md)),
                };
                let ready = matches!(cfg.key_state.get(p).copied(), Some("present" | "not_required"));
                models.push(json!({"billing": pr.as_ref().map(|x| x.billing), "cached_input_musd_per_mtok": now_p.cached,
                    "catalog_version": cfg.catalog.cat.version, "input_musd_per_mtok": now_p.input, "min_level": md.min_level, "model": id,
                    "output_musd_per_mtok": now_p.output, "priced_by": pr.as_ref().map(|x| if x.owner.is_some() { "owner" } else { "catalog" }),
                    "provider": p, "ready": ready, "routable": i64::from(md.min_level) <= eff && i64::from(c.min_level) <= level && c.enabled && pr.is_some()
                        && (eff > 0 || cfg.default.as_ref().is_none_or(|d| d.0 == *p && d.1 == id)),
                    "window": window}));
            }
        }
        let classes: Vec<Value> = cfg.classes.values().map(|c| {
            let tokens = m.rate_tokens(c, now);
            let v = m.vol.get(&c.id).cloned().unwrap_or_default();
            json!({"bytes_limit": c.bytes_per_day, "bytes_today": v.bytes, "enabled": c.enabled && (!safe || c.id == "providers"),
                "id": c.id, "kind": if c.model { "model" } else { "http" }, "min_level": c.min_level, "rate_limit": c.rate_per_min,
                "rate_tokens": tokens, "requests_limit": c.requests_per_day, "requests_today": v.requests})
        }).collect();
        json!({"benchmark": cfg.benchmark.as_ref().ok().and_then(|p| p.as_ref()).map(|p| p.view()), "classes": classes, "epoch": m.epoch, "level": level, "models": models, "v": 1,
            "money": {"enforced": false, "policy": "observe", "token_scope": "settled_live_metered_all_time",
                "reported_input_tokens": m.tokens.input, "reported_output_tokens": m.tokens.output,
                "token_totals_complete": m.tokens.complete,
                "total_input_tokens": m.tokens.complete.then_some(m.tokens.input), "total_output_tokens": m.tokens.complete.then_some(m.tokens.output), "total_reserved_musd": m.total_reserved, "day_limit_musd": m.lim.day, "day_reserved_musd": m.day_reserved, "day_resets_at": rfc3339(m.resets_at()),
                "day_spent_musd": m.day_spent, "day_spent_by_scope_musd": m.day_scope, "day_starts_at": rfc3339(m.day_start), "sealed_reserve_musd": m.lim.reserve,
                "total_limit_musd": m.lim.total, "total_spent_musd": m.total_spent}})
    }

    /// `INIT_HOME/root/ceilings.json` (root/root.md §4.5): every 60 s and on every change, with the broker's counts.
    pub fn publish(&self) {
        let Some(root) = self.root.upgrade() else { return };
        let dir = root.p.i("root");
        if !dir.is_dir() {
            return;
        }
        let mut v = self.ceilings();
        (v["instances"], v["parallel_bodies"]) = crate::zone::counts(&root);
        if let Ok(s) = icj(&v) {
            let _ = util::write_atomic(&dir.join("ceilings.json"), format!("{s}\n").as_bytes(), 0o644);
        }
    }

    /// PV-20 B1: is `p` the live kernel the Root started (`sys::launched`)?
    fn kernel(&self, p: &sys::Proc) -> bool {
        self.root.upgrade().is_some_and(|r| lock(&r.sup.k).as_ref().is_some_and(|k| k.start.is_some_and(|s| sys::launched(p, k.pid, s))))
    }

    /// PEER (v0.6.0): may `p` use this socket at all? Only the live kernel the Root started (`kernel`): no other process
    /// in the kernel's sandbox (a command G0 runs as the kernel's child) and no other local process reaches a provider,
    /// past the kernel's gate budget and run caps; in a test-fixtures build also `HARNESS`.
    fn admitted(&self, p: &sys::Proc) -> bool {
        #[cfg(feature = "test-fixtures")]
        if HARNESS.get().copied().flatten().is_some_and(|h| (h.pid, h.start_us) == (p.pid, p.start_us)) {
            return true;
        }
        self.kernel(p)
    }

    /// An alert with `source: "egress"`; the same alert is not repeated within 10 minutes.
    fn alert(&self, code: &str, msg: &str) {
        let now = now_ms();
        {
            let mut a = lock(&self.alerted);
            let k = format!("{code}\n{msg}");
            if a.get(&k).is_some_and(|t| now - t < ALERT_REPEAT_MS) {
                return;
            }
            a.insert(k, now);
        }
        if let Some(r) = self.root.upgrade() {
            r.alert_from("egress", code, msg);
        }
    }

    fn conn(self: Arc<Self>, s: UnixStream) {
        let Some((_, pid)) = sys::peer(s.as_raw_fd()).ok().filter(|(uid, _)| *uid == sys::euid()) else { return };
        let peer = sys::proc_info(pid); // PV-20 B1: who connected, read now; a reused pid cannot share its start time
        let id = self.seq.fetch_add(1, SeqCst);
        let s = Arc::new(s);
        lock(&self.conns).insert(id, s.clone());
        let _ = s.set_write_timeout(Some(CONN_IDLE));
        let mut rd = BufReader::new(Timed { s: s.clone(), idle: CONN_IDLE, read: REQ_READ, until: None });
        let mut w = &*s;
        loop {
            // REV-E-ROOT RE-N3: a peer that is not the live kernel waits `PEER_WAIT` for its head, not the kernel's
            // `CONN_IDLE` + `REQ_READ`; a kernel that connected before its record was written is admitted at its head, or
            // at the re-check below, and then waits as the kernel does
            let ok = peer.as_ref().is_some_and(|p| self.admitted(p));
            let t = rd.get_mut();
            (t.until, t.idle, t.read) = if ok { (None, CONN_IDLE, REQ_READ) } else { (None, PEER_WAIT, PEER_WAIT) };
            // PEER: each request, before anything is counted, admitted or sent; RD-N2: after its head, before its body
            let req = http::read_head(&mut rd).and_then(|h| match h {
                Some(h) if !peer.as_ref().is_some_and(|p| self.admitted(p)) => Ok(Some((h, None))),
                Some(h) => http::read_body(&mut rd, &h).map(|b| Some((h, Some(b)))),
                None => Ok(None),
            });
            match req {
                Ok(Some((h, None))) => {
                    self.alert("egress_peer", "[egress] a process other than the kernel the Root started sent a request on the egress socket; refused, nothing was sent");
                    drain(&mut rd, &h);
                    let r = refusal("peer.not_kernel", "the egress socket serves the kernel the Root started, only: this process is not it");
                    self.reply(&mut w, Family::None, &r, Vec::new());
                    break; // the connection closes
                }
                Ok(Some((h, Some(body)))) => {
                    if !self.handle(&h, &body, &mut w, peer.as_ref()) || h.close {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) if rd.get_ref().until.is_none() && !ok && peer.as_ref().is_some_and(|p| self.admitted(p)) => {} // it is the kernel now
                Err(_) if rd.get_ref().until.is_none() => break, // idle past CONN_IDLE (PEER_WAIT): closed without a reply
                Err(e) => {
                    let code = if e.kind() == io::ErrorKind::OutOfMemory { "request.too_large" } else { "request.invalid" };
                    self.reply(&mut w, Family::None, &refusal(code, e.to_string()), Vec::new());
                    break;
                }
            }
        }
        lock(&self.conns).remove(&id);
        let _ = w.shutdown(std::net::Shutdown::Both);
    }

    /// One request; false closes the connection.
    fn handle(&self, h: &Head, body: &[u8], w: &mut &UnixStream, peer: Option<&sys::Proc>) -> bool {
        let path = h.target.split('?').next().unwrap_or("");
        let panicked = self.panicked.load(SeqCst);
        // F7: the local answers count against the in-flight bound too
        if self.inflight.fetch_add(1, SeqCst) >= MAX_INFLIGHT {
            self.inflight.fetch_sub(1, SeqCst);
            return self.reply(w, Family::None, &refusal("root.busy", format!("more than {MAX_INFLIGHT} requests in flight")), Vec::new());
        }
        let _slot = Inflight(&self.inflight);
        match (h.method.as_str(), path) {
            ("GET", "/_root/ceilings") => return self.json(w, &self.ceilings()),
            ("GET", "/_root/health") => {
                let test = lock(&self.st).0.test_mode;
                let v = json!({"level": self.level.load(SeqCst), "ok": !panicked, "panicked": panicked, "test_mode": test, "v": 1});
                return self.json(w, &v);
            }
            (_, "/_root/action") => return self.reply(w, Family::None, &refusal("root.unsupported", "helper verbs (git-push, email) are not in this Root release"), Vec::new()),
            _ => {}
        }
        if panicked {
            return self.reply(w, Family::None, &refusal("root.panicked", "INIT is in panic: no model request goes out until the owner types /resume in init-agent"), Vec::new());
        }
        let now = now_ms();
        let admitted = {
            let mut g = lock(&self.st);
            let (cfg, m) = &mut *g;
            m.roll(now);
            self.check(cfg, m, h, body, now).map_err(|(f, mut r)| {
                let eff = r.class.as_ref().and_then(|c| cfg.classes.get(c)).is_some_and(Class::effectful);
                classify(&mut r, eff, m);
                (f, r)
            })
        };
        match admitted {
            Ok(a) => {
                if let Some(root) = self.root.upgrade() {
                    crate::goal::resumed(&root); // TUI-PICKER: the zone works again: a goal waiting on the owner runs again
                }
                self.forward(a, h, body, w, now, peer)
            }
            Err((family, r)) => self.refused(w, family, r, now),
        }
    }

    /// The matching order of §3.5: route → class → destination → method → path → level (class, then
    /// model) → provider tools → availability → day volume → rate → money.
    fn check(&self, cfg: &Cfg, m: &mut Money, h: &Head, body: &[u8], now: i64) -> Result<Admit, (Family, Refusal)> {
        let (level, safe) = (self.level.load(SeqCst), self.safe.load(SeqCst));
        let r = classes::route(&cfg.classes, &h.method, &h.target).map_err(|r| (Family::None, r))?;
        let (c, family) = (r.class, r.family);
        let no = |code, msg: String| (family, Refusal { code, msg, class: Some(c.id.clone()), ..Refusal::default() });
        if let Some(p) = cfg.benchmark.as_ref().map_err(|e| no("root.benchmark", e.clone()))? {
            p.request(&h.method, r.provider.map(|p| p.0), &r.dest, &r.path, body).map_err(|e| no("root.benchmark", e))?;
        }
        if i64::from(c.min_level) > level {
            return Err(no("class.level", format!("class {} needs L{}; the system is at L{level}", c.id, c.min_level)));
        }
        let metered = r.metered; // F2: `route` refused every model-class route without a metering rule
        let (mut model, mut price, mut reserved, mut max_out, mut mods, mut ttl12) = (None, None, 0, 0, Vec::new(), false);
        let reg = r.provider.and_then(|p| p.1.reg.as_deref());
        if let Some(rt) = r.rt.filter(|_| !metered) {
            policy::free(rt, body, &h.headers).map_err(|(code, m)| no(code, m))?; // §3.5.2–§3.5.3 on a free route
        }
        // PV-20 note 5: a free templated route (`models/{model}:countTokens`) names a model the provider lists, as a billed one does
        if let (Some(m), Some(g)) = (r.model.as_deref().filter(|_| !metered), reg) {
            registry::gate(g, m).map_err(|(code, m)| no(code, m))?;
        }
        if metered {
            if family == Family::None { // CAT-10: a route whose api this build cannot meter (PV-04 adds Gemini, Converse)
                let api = r.rt.and_then(|t| t.api.as_deref()).unwrap_or("?");
                return Err(no("class.unpriced", format!("this Root build has no usage parser for the {api} api: refused, never forwarded unmetered")));
            }
            let ins = classes::inspect(family, c, r.provider, body, r.model.as_deref()).map_err(|r| (family, r))?;
            let gate = reg.map(|g| registry::gate(g, &ins.model)).transpose().map_err(|(code, m)| no(code, m))?;
            let md = match gate {
                Some(g) => &g.md,
                None => c.models.get(&ins.model).ok_or_else(|| no("class.model", format!("model {:?} is not listed in class {}", ins.model, c.id)))?,
            };
            if i64::from(md.min_level) > if safe { 0 } else { level } {
                return Err(no("class.level", format!("model {} needs L{}; the system is at L{level}{}", ins.model, md.min_level, if safe { " (safe mode)" } else { "" })));
            }
            // providers v2 §3.7: at L0 (and in safe mode) the egress forwards only the owner-selected default
            if let Some((dp, dm)) = cfg.default.as_ref().filter(|d| (safe || level == 0) && (r.provider.map_or("", |p| p.0), ins.model.as_str()) != (d.0.as_str(), d.1.as_str())) {
                return Err(no("class.level", format!("at L0 only the owner-selected default {dp}/{dm} is forwarded (the owner picks another with /model)")));
            }
            if let Some(rt) = r.rt {
                policy::check(rt, reg, gate, &ins.model, body, &h.headers).map_err(|(code, m)| no(code, m))?;
            }
            let p = cfg.admit_price(c, r.provider.map_or("", |p| p.0), &ins, r.provider.map(|p| p.1), now).map_err(|m| no("class.unpriced", m))?;
            // review F1, F4; PV-04: §3.2.4's for a catalog row; PV-08: a plan request has no output cap and holds nothing
            // (billing is the plan's)
            reserved = if ins.max_out.is_none() { 0 } else { p.hold(body.len() as u64, ins.max_out, &ins.mods, now) };
            max_out = ins.max_out.unwrap_or(money::MAX_OUT_TOKENS);
            (model, price, mods, ttl12) = (Some(ins.model), Some(p), ins.mods, ins.ttl12);
        }
        if !c.enabled || (safe && c.id != "providers") {
            return Err(no("class.disabled", format!("class {} is disabled{}", c.id, if safe { " in safe mode" } else { "" })));
        }
        if !classes::endpoint_allowed(cfg.test_mode, &r.dest, r.provider.map(|p| p.1)) {
            return Err(no("class.disabled", format!("{}: test mode requires loopback; production loopback requires explicit local provider", r.dest)));
        }
        let auth = match r.provider {
            Some((_, p)) if p.no_auth && p.local && classes::loopback(&p.host) => None,
            Some((pid, p)) if p.local && cfg.allow_full => return Err(no("class.disabled", local_key(pid))), // PV-20 S2
            Some((pid, p)) => {
                let k = match cfg.keys.get(pid) {
                    _ if p.auth == Auth::Command => Arc::new(Secret::new(Vec::new())),
                    k => k.ok_or_else(|| no("class.disabled", if p.auth == Auth::OauthPkce {
                        format!("provider {pid} is not signed in: the owner runs {} (or /login {pid} in init-agent)", util::root_cmd(&self.rh, &format!("login {pid}")))
                    } else {
                        format!("no usable key for provider {pid}: the owner sets one with /key in init-agent")
                    }))?.clone(),
                };
                // a route's own kind (DeepSeek's anthropic/ surface: x-api-key), else the provider's
                Some((r.rt.and_then(|t| t.auth).unwrap_or(p.auth), k, p.params.clone()))
            }
            None => None,
        };
        m.vol_check(c, body.len() as u64, now).map_err(|(code, limit, wait)| {
            let what = if code == "class.rate" { "per-minute rate" } else { "daily volume" };
            (family, Refusal { code, msg: format!("class {} {what} limit {limit} reached; retry in {wait} s", c.id), class: Some(c.id.clone()),
                limit: Some(limit), retry_after: Some(wait), ..Refusal::default() })
        })?;
        if metered { let _ = m.admit(reserved); } // accounting only: no automatic dollar stop
        let scheme = if classes::loopback(&r.dest) { "http" } else { "https" };
        let host = match r.dest.rsplit_once(':') {
            Some((h, "443")) if scheme == "https" => h,
            _ => r.dest.as_str(),
        };
        Ok(Admit { id: format!("{}-{}", self.boot, self.seq.fetch_add(1, SeqCst)), class: c.id.clone(), effectful: c.effectful(),
            provider: r.provider.map(|p| p.0.to_string()), model, family, url: format!("{scheme}://{host}{}", r.path), dest: r.dest.clone(),
            auth, price, t_admit: now, mods, ttl12, reserved, max_out, day: m.day_start, epoch: m.epoch, response_max: c.response_max, date: money::date(now) })
    }

    /// Records a refusal (ledger, and lineage for hits) and answers it.
    fn refused(&self, w: &mut &UnixStream, family: Family, r: Refusal, now: i64) -> bool {
        if r.code.starts_with("class.") || r.code.starts_with("ceiling.") {
            let v = json!({"at": rfc3339(now), "class": r.class, "code": r.code, "demotes": r.demotes, "lane": "live", "t": "refuse", "v": 1});
            let _ = self.ledger.write(&money::date(now), &v, false);
        }
        if r.record {
            let ceiling = match r.code {
                "ceiling.day" => "money.day".to_string(),
                "ceiling.total" => "money.total".to_string(),
                _ => format!("actions.{}", r.class.as_deref().unwrap_or("")),
            };
            let data = json!({"attempted": r.attempted, "ceiling": ceiling, "class": r.class, "code": r.code, "demotes": r.demotes,
                "level": self.level.load(SeqCst), "limit": r.limit, "rule": r.rule, "source": "egress"});
            if let Some(root) = self.root.upgrade() {
                root.append("ceiling_hit", data);
            }
        }
        self.reply(w, family, &r, Vec::new())
    }

    /// §3.6: HTTP 403/429/5xx, `x-init-egress-error`, and a body shaped by the route's wire family with
    /// a top-level `init` object.
    fn reply(&self, w: &mut impl Write, family: Family, r: &Refusal, mut hs: Vec<(String, String)>) -> bool {
        let mut init = json!({"class": r.class, "code": r.code, "demotes": r.demotes, "level": self.level.load(SeqCst),
            "retryable": r.retry_after.is_some(), "source": "root"});
        match &r.money {
            Some(Value::Object(m)) => init.as_object_mut().into_iter().for_each(|o| o.extend(m.clone())),
            _ => init["limit"] = json!(r.limit),
        }
        let kind = if r.code.starts_with("ceiling.") { "init_ceiling_exceeded" } else if r.code.starts_with("class.") { "init_class_refused" } else { "init_egress_error" };
        let body = match family {
            Family::Messages => json!({"error": {"message": r.msg, "type": kind}, "init": init, "type": "error"}),
            _ => json!({"error": {"code": r.code, "message": r.msg, "type": kind}, "init": init}),
        };
        hs.extend([("content-type".to_string(), "application/json".to_string()), ("x-init-egress-error".into(), r.code.into())]);
        if let Some(s) = r.retry_after {
            hs.push(("retry-after".into(), s.to_string()));
        }
        let text = icj(&body).unwrap_or_default();
        http::full(w, r.status.unwrap_or_else(|| status(r.code)), hs, text.as_bytes()).is_ok()
    }

    fn json(&self, w: &mut impl Write, v: &Value) -> bool {
        let hs = vec![("content-type".to_string(), "application/json".to_string())];
        http::full(w, 200, hs, icj(v).unwrap_or_default().as_bytes()).is_ok()
    }

    /// §3.4: a synced `start` record, the upstream request with connect-phase retries, the relay with the
    /// usage tap, settlement and the `end` record. False closes the kernel connection.
    fn forward(&self, a: Admit, h: &Head, body: &[u8], w: &mut &UnixStream, now: i64, peer: Option<&sys::Proc>) -> bool {
        // PV-08: the plan policy (consent, the owner-turn window, requests_per_day) before any token is attached
        let plan = a.auth.as_ref().is_some_and(|x| x.0 == Auth::OauthPkce);
        if plan {
            // PV-20 B1: only the live kernel's own process, never another process in its sandbox (a command G0 runs as
            // the kernel's child), whatever scope label it sends; under PEER's check in `conn` it is the second layer, the
            // one a test-fixtures build's `HARNESS` does not pass
            if !peer.is_some_and(|p| self.kernel(p)) {
                self.undo(&a, body.len(), now);
                self.alert("plan_tool", "[egress] a process other than the kernel asked for the ChatGPT plan on the egress socket; refused");
                let r = Refusal { class: Some(a.class.clone()), ..refusal("plan.tool", "the ChatGPT plan serves the kernel's own requests only: this process is not the kernel the Root started") };
                return self.reply(w, a.family, &r, Vec::new());
            }
            let owner_turn = self.root.upgrade().is_some_and(|r| crate::sentinel::owner_turn_open(&r));
            let cap = a.auth.as_ref().and_then(|x| x.2.requests_per_day).unwrap_or(crate::auth::oauth::REQUESTS_PER_DAY);
            let ask = crate::auth::oauth::Ask { scope: h.get("x-egress-scope"), owner_turn, day: a.day, cap };
            if let Err((code, msg)) = self.tokens.oauth.admit(&ask) {
                self.undo(&a, body.len(), now);
                self.alert(if code == "plan.consent" { "plan_background" } else { "plan_exhausted" }, &format!("[egress] {msg}"));
                let r = Refusal { class: Some(a.class.clone()), status: Some(if code == "plan.exhausted" { 429 } else { 403 }), ..refusal(code, msg) };
                return self.reply(w, a.family, &r, Vec::new());
            }
        }
        // PV-07: the credential becomes headers before anything is recorded or sent; a failure refuses at no cost
        let auth = match &a.auth {
            None => Vec::new(),
            Some((kind, key, params)) => {
                let r = crate::auth::Req { provider: a.provider.as_deref().unwrap_or(""), kind: *kind, region: params.region.as_deref(),
                    service: params.service.as_deref(), command: params.command.as_ref(), method: &h.method, url: &a.url, body,
                    content_type: h.get("content-type"), now_ms: now };
                match crate::auth::headers(&r, key, &self.tokens) {
                    Ok(v) => v,
                    Err(f) => {
                        self.undo(&a, body.len(), now);
                        self.alert(f.alert, &format!("[egress] {}; provider {} is not usable until this is fixed", f.msg, a.provider.as_deref().unwrap_or("?")));
                        return self.reply(w, a.family, &Refusal { class: Some(a.class.clone()), ..refusal("class.disabled", f.msg) }, Vec::new());
                    }
                }
            }
        };
        let label = |k: &str| h.get(k).map(|v| v.chars().filter(char::is_ascii_graphic).take(64).collect::<String>());
        let start = json!({"at": rfc3339(now), "body": label("x-egress-body"), "class": a.class, "id": a.id, "kres": label("x-egress-reservation"),
            "lane": "live", "model": a.model, "provider": a.provider, "req_bytes": body.len(), "reserved_musd": a.reserved,
            "scope": label("x-egress-scope"), "t": "start", "v": 1});
        let mut start = start;
        if let Some(p) = &a.price {
            start["catalog_version"] = json!(p.version); // PV-04 (providers-v2 §4.7)
        }
        if let Err(e) = self.ledger.write(&a.date, &start, true) {
            self.undo(&a, body.len(), now);
            self.alert("egress_ledger", &format!("[egress] the usage ledger cannot be written ({e}); every request is refused until it can"));
            return self.reply(w, a.family, &refusal("root.ledger", "the Root cannot record usage; refusing (fail closed)"), Vec::new());
        }
        if let Some(root) = self.root.upgrade() {
            crate::sentinel::egress_start(&root, &a.id, body.len() as u64, subtask(h)); // X3: the turn tap
        }
        let mut retries = 0u32;
        let res = loop {
            match self.send(&a, h, body, &auth) {
                Err(e) if connect_phase(&e) && retries < 2 => {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(250 << retries));
                }
                r => break r,
            }
        };
        let mut hs: Vec<(String, String)> = vec![("x-egress-req-id".into(), a.id.clone()), ("x-egress-retries".into(), retries.to_string()),
            ("x-egress-reserved-musd".into(), a.reserved.to_string()), ("x-egress-epoch".into(), a.epoch.to_string())];
        let resp = match res {
            Err(e) => {
                // a connect-phase failure sent nothing; anything later may have been billed
                let cost = if connect_phase(&e) { 0 } else { a.reserved };
                self.finish(&a, h, body.len(), cost, 0, 0, (None, None), vec!["upstream_error"]);
                let msg = format!("upstream {}: {}", a.dest, e.to_string().chars().take(200).collect::<String>());
                return self.reply(w, a.family, &refusal("upstream.transport", msg), hs);
            }
            Ok(r) => r,
        };
        let status = resp.status().as_u16();
        // PV-04: an upstream answer's `Date` is a clock sample (§3.2.4 condition 4). Review §4.3 S4: a remote host's only;
        // a loopback or local server's `Date` is this machine's own clock, which condition 4 checks
        if remote_clock(&a.dest, a.price.as_ref().map(|p| p.billing))
            && let Some(d) = resp.headers().get("date").and_then(|v| v.to_str().ok()).and_then(http_date)
        {
            lock(&self.clock).sample(d, now_ms(), self.mono.elapsed().as_millis() as i64);
        }
        if self.panicked.load(SeqCst) {
            self.finish(&a, h, body.len(), a.reserved, 0, status, (None, None), vec!["panic"]);
            return false;
        }
        if plan && matches!(status, 401 | 403 | 429) {
            return self.plan_error(&a, h, body.len(), resp, w, hs);
        }
        if (300..400).contains(&status) || status == 401 || status == 403 {
            self.finish(&a, h, body.len(), 0, 0, status, (None, None), vec![]);
            if status >= 400 {
                let p = a.provider.as_deref().unwrap_or(&a.class);
                self.alert("upstream_auth", &format!("[egress] {p} rejected the Root's key (HTTP {status}): set a working key with /key in \
                    init-agent, or run {}", util::root_cmd(&self.rh, &format!("keys set {p}"))));
                let r = Refusal { status: Some(status), ..refusal("upstream.auth", format!("the provider rejected the Root's credentials (HTTP {status}); body withheld")) };
                return self.reply(w, a.family, &r, hs);
            }
            return self.reply(w, a.family, &refusal("upstream.redirect", format!("the upstream answered {status}; the Root never follows redirects")), hs);
        }
        for (k, v) in resp.headers() {
            let k = k.as_str();
            if (RESP_HEADERS.contains(&k) || k.starts_with("anthropic-ratelimit-") || k.starts_with("x-ratelimit-")) && let Ok(v) = v.to_str() {
                hs.push((k.into(), v.into()));
            }
        }
        let sse = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|c| c.contains("event-stream"));
        let head_only = h.method == "HEAD";
        if !head_only {
            hs.push(("transfer-encoding".into(), "chunked".into()));
        }
        let mut tap = Tap::new(a.family, sse).with_calls();
        let (mut bytes, mut flags) = (0u64, Vec::new());
        let mut ok = http::head(w, status, &hs).is_ok();
        let mut rd = resp.into_body().into_reader();
        let mut buf = vec![0u8; 16 * 1024];
        while ok && !head_only {
            if self.panicked.load(SeqCst) {
                (ok, flags) = (false, vec!["panic"]);
                break;
            }
            match rd.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    bytes += n as u64;
                    if bytes > a.response_max {
                        (ok, flags) = (false, vec!["response_max"]);
                        break;
                    }
                    if http::chunk(w, &buf[..n]).is_err() {
                        (ok, flags) = (false, vec!["client_gone"]);
                    }
                    tap.feed(&buf[..n]); // after the relay: parsing never delays the forwarded bytes (ADR-011 §5.2)
                }
                Err(_) => (ok, flags) = (false, vec!["upstream_error"]),
            }
        }
        drop(rd); // mid-stream, this closes the upstream connection instead of pooling it
        if ok && !head_only {
            ok = w.write_all(b"0\r\n\r\n").is_ok();
        }
        tap.settle(); // v0.5.4 (review 4, n5): a non-streamed body's drift fields are known before they are read
        let (mut drift, reported, split) = (tap.drift(), tap.mods(), tap.ttl_split());
        let (usage, finish, calls) = tap.finish_calls();
        if plan && let Some(u) = usage.as_ref() {
            self.tokens.oauth.usage(a.day, u.input + u.output); // PV-08: the plan counters
        }
        // L6 and PV-04 (money.rs `book`): never zero for a stream without usage (RT-C7), a cut stream's output at its cap, a
        // class without a price at the dearest price, a decreased catalog price at its floor; unmetered requests cost 0
        let (mut cost, mut extra) = (0, None);
        if let Some(p) = &a.price {
            let mut fl = lock(&self.floors);
            let now = now_ms();
            let ask = money::Ask { family: a.family, t_admit: a.t_admit, t_end: now, mods: &a.mods, reported: &reported, hold: a.reserved,
                max_out: a.max_out, ok: (200..300).contains(&status), clock_ok: lock(&self.clock).trusted(now, self.mono.elapsed().as_millis() as i64),
                floors: Some(&fl), w12: a.ttl12 && !split };
            let s = money::book(usage.as_ref(), p, &ask);
            if let (Some(row), None, true) = (&p.row, &p.owner, usage.is_some() && !p.rate.zero)
                && fl.record(row, &s.window, s.tier, &s.prices) && let Err(e) = fl.save(&self.rh)
            {
                util::log(&self.rh, "error", &format!("catalog/floors.json: {e}"));
            }
            drop(fl);
            if usage.is_some_and(|u| u.cache_write_12h > 0 && !p.ttl12) {
                drift.push(format!("{}.cache_write_tokens_details.ttl_12h_tokens", if a.family == Family::Responses { "input_tokens_details" } else { "prompt_tokens_details" }));
                drift.sort();
            }
            self.settle_alerts(&a, &s, &drift, &reported);
            let mut x = json!({"billing": p.billing, "catalog_version": p.version, "factor_ppm": s.factor_ppm, "tier": s.tier, "window": s.window,
                "window_reason": s.reason});
            if s.floored {
                x["floored"] = json!(true);
            }
            if let Some(r) = usage.and_then(|u| u.reported_musd) {
                (x["reported_musd"], x["own_musd"]) = (json!(r), json!(s.own));
            }
            (cost, extra) = (s.cost, Some(x));
            flags.extend(s.flags);
        }
        self.finish_with(&a, h, body.len(), cost, bytes, status, (usage, finish), flags, calls, drift, extra);
        ok
    }

    /// The alerts of a settlement: usage the price has no entry for, a reported modifier the row does not price (review
    /// §4.3 S3), and a gateway's figure off the Root's by more than 2 % (providers-v2 §3.5.4); each at most once in
    /// `ALERT_REPEAT_MS` per provider and model.
    fn settle_alerts(&self, a: &Admit, s: &money::Settled, drift: &[String], reported: &[String]) {
        let (pv, mv) = (a.provider.as_deref().unwrap_or("?"), a.model.as_deref().unwrap_or("?"));
        if s.flags.contains(&"unpriced_modifier") {
            self.alert("price_drift", &format!("[egress] price drift: {pv} reports {} for {mv}, which its catalog row does not price. The \
                request is booked at ×{}.{:02}, the dearest factor the Root knows, until a catalog row prices it (init-root catalog \
                status).", reported.join(", "), s.factor_ppm / 1_000_000, s.factor_ppm % 1_000_000 / 10_000));
        }
        if s.flags.contains(&"price_drift") {
            self.alert("price_drift", &format!("[egress] price drift: {pv} reported usage the Root has no price for on {mv} ({}). \
                Those tokens are booked at the model's dearest price ({} µUSD per 1M tokens), at most the request's reservation, \
                until a Root release or a catalog row prices them (docs/provider-configuration.md, \"Price drift\").", drift.join(", "), s.prices.dearest()));
        }
        if s.flags.contains(&"reported_above") {
            self.alert("price_drift", &format!("[egress] price drift: {pv} reports a higher cost for {mv} than the Root's price (by more than \
                2 %): the Root books the gateway's figure; the catalog may be out of date (init-root catalog status)"));
        } else if s.flags.contains(&"reported_below") {
            self.alert("price_drift", &format!("[egress] price drift: {pv} reports a lower cost for {mv} than the Root's price (by more than \
                2 %): the Root keeps its own figure; the catalog may be out of date (init-root catalog status)"));
        }
    }

    /// PV-08, the plan's error contract (providers v2 §3.4.4, D-facts W-D-08): 429 `usage_limit_exceeded` becomes
    /// `plan.exhausted` (`retryable:false`, alert `plan_exhausted`); 403 `user_not_eligible` stops the provider; a 401
    /// refreshes once, and only a refresh the issuer ends deletes the tokens. None is retried; the body is withheld
    /// except a 429 of another kind, which is relayed as it came.
    fn plan_error(&self, a: &Admit, h: &Head, req: usize, resp: ureq::http::Response<ureq::Body>, w: &mut &UnixStream, hs: Vec<(String, String)>) -> bool {
        let status = resp.status().as_u16();
        let mut b = Vec::new();
        let _ = resp.into_body().into_reader().take(65_536).read_to_end(&mut b);
        let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
        let code: String = v["error"]["code"].as_str().or(v["error"].as_str()).unwrap_or("").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect();
        self.finish(a, h, req, 0, b.len() as u64, status, (None, None), vec![]);
        self.tokens.oauth.upstream_error(status, &code);
        let p = a.provider.as_deref().unwrap_or("?");
        let r = match (status, code.as_str()) {
            (429, "subscription_sharing_usage_limit_exceeded") => {
                self.alert("plan_exhausted", &format!("[egress] {p}: the ChatGPT plan's usage limit is reached; INIT does not retry. \
                    See or raise it at chatgpt.com: Settings, Usage (Manage usage)"));
                Refusal { status: Some(429), class: Some(a.class.clone()), ..refusal("plan.exhausted", "the ChatGPT plan's usage limit is reached (Manage usage in ChatGPT settings)") }
            }
            (429, _) => return http::full(w, 429, hs, &b).is_ok(),
            (403, c) => {
                if c != "subscription_sharing_user_not_eligible" {
                    self.alert("upstream_auth", &format!("[egress] {p} refused the plan request (HTTP 403{}); not retried", if c.is_empty() { String::new() } else { format!(", {c}") }));
                }
                Refusal { status: Some(403), ..refusal("upstream.auth", format!("the provider refused the plan request (HTTP 403 {c}); body withheld")) }
            }
            (_, c) => Refusal { status: Some(status), ..refusal("upstream.auth", format!("the provider refused the session (HTTP {status} {c}); the Root refreshed it once; body withheld")) },
        };
        self.reply(w, a.family, &r, hs)
    }

    /// An admitted request that will not be sent: its reservation and volume are given back.
    fn undo(&self, a: &Admit, req: usize, now: i64) {
        let mut g = lock(&self.st);
        let (cfg, m) = &mut *g;
        if a.price.is_some() {
            m.settle(a.reserved, 0, a.day, now);
        }
        if let Some(c) = cfg.classes.get(&a.class) {
            m.vol_undo(c, req as u64);
        }
    }

    fn send(&self, a: &Admit, h: &Head, body: &[u8], auth: &[(&'static str, ureq::http::HeaderValue)]) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let mut b = ureq::http::Request::builder().method(h.method.as_str()).uri(a.url.as_str());
        for (k, v) in h.headers.iter().filter(|(k, _)| KERNEL_HEADERS.contains(&k.as_str())) {
            b = b.header(k.as_str(), v.as_str());
        }
        b = b.header("accept-encoding", "identity");
        for (name, v) in auth {
            b = b.header(*name, v.clone());
        }
        if body.is_empty() {
            self.agent.run(b.body(()).map_err(ureq::Error::Http)?)
        } else {
            self.agent.run(b.body(body).map_err(ureq::Error::Http)?)
        }
    }

    /// Settles the reservation, books the response bytes, writes the `end` record and, for a class with
    /// external effects, the `egress_action` lineage record (§3.6).
    #[allow(clippy::too_many_arguments)]
    fn finish(&self, a: &Admit, h: &Head, req: usize, cost: u64, bytes: u64, status: u16, tap: (Option<tap::Usage>, Option<&str>), flags: Vec<&str>) {
        self.finish_with(a, h, req, cost, bytes, status, tap, flags, BTreeMap::new(), Vec::new(), None);
    }

    /// `finish` with the caps the tap read from the response (ADR-011 §5.2, X5).
    #[allow(clippy::too_many_arguments)]
    fn finish_with(&self, a: &Admit, h: &Head, req: usize, cost: u64, bytes: u64, status: u16, tap: (Option<tap::Usage>, Option<&str>), flags: Vec<&str>,
        calls: BTreeMap<String, u32>, drift: Vec<String>, extra: Option<Value>) {
        // X5: the request's caps reach the sentinel before its end (X3 attributes them to the request's turn)
        if let Some(root) = self.root.upgrade() {
            crate::extend::request(&root, &a.id, calls, h.get("x-egress-caps"));
        }
        let now = now_ms();
        {
            let mut g = lock(&self.st);
            if a.price.is_some() {
                g.1.tokens.observe(tap.0);
                g.1.settle(a.reserved, cost, a.day, now);
                // L6: /usage's per-purpose figure, from the label as the `start` record keeps it (the rebuild reads that)
                let scope = h.get("x-egress-scope").map(|v| v.chars().filter(char::is_ascii_graphic).take(64).collect::<String>());
                g.1.book_scope(money::scope_label(scope.as_deref()), cost, a.day);
            }
            if a.day == g.1.day_start && let Some(v) = g.1.vol.get_mut(&a.class) {
                v.bytes += bytes;
            }
        }
        let mut end = json!({"at": rfc3339(now), "bytes": bytes, "cost_musd": cost, "finish": tap.1, "flags": flags, "id": a.id, "status": status,
            "t": "end", "usage": tap.0.map(|u| u.json()), "v": 1});
        if !drift.is_empty() {
            end["drift"] = json!(drift); // L6: the usage fields the Root had no price for
        }
        if let (Some(Value::Object(x)), Some(o)) = (extra, end.as_object_mut()) {
            o.extend(x); // PV-04: billing, catalog version, window and why, tier, factor, floored, the gateway's figure
        }
        if let Err(e) = self.ledger.write(&a.date, &end, false) {
            util::log(&self.rh, "error", &format!("egress ledger end {}: {e}", a.id));
        }
        if let Some(root) = self.root.upgrade() {
            if let Some((input, cache_read)) = tap.0.as_ref().and_then(|u| cache_card(a.provider.as_deref(), a.model.as_deref(), u)) {
                crate::sentinel::egress_usage(&root, &a.id, input, cache_read); // ADR-013: the cache-read card
            }
            crate::sentinel::egress_end(&root, &a.id, cost, status, tap.1); // X3: cost, H5a, H9
            crate::goal::egress_spent(&root, cost); // ADR-013: the active goal's meter, the same cost as the `end` record
        }
        if a.effectful && let Some(root) = self.root.upgrade() {
            // ADR-011 §5.3 (X5): the caps used in this effect's turn so far, and the groups open when it ran
            let groups: Vec<u64> = crate::sentinel::open_groups(&root).iter().filter_map(|g| g["seq"].as_u64()).collect();
            root.append("egress_action", json!({"bytes": req as u64 + bytes, "caps": crate::sentinel::turn_caps(&root), "class": a.class,
                "destination": a.dest, "open_groups": groups, "outcome": status, "verb": h.method}));
        }
    }
}

/// Review §4.3 S4: whether an answer from `dest` (with the request's billing) may be a clock sample: a remote host, not a
/// loopback or local server. Test builds: `INIT_ROOT_TEST_REMOTE_CLOCK` lets a loopback mock stand for a remote host.
fn remote_clock(dest: &str, billing: Option<&str>) -> bool {
    #[cfg(feature = "test-fixtures")]
    if std::env::var_os("INIT_ROOT_TEST_REMOTE_CLOCK").is_some() {
        return billing != Some("local");
    }
    !classes::loopback(dest) && billing != Some("local")
}

/// An HTTP `Date` (RFC 9110's IMF-fixdate, `Sun, 06 Nov 1994 08:49:37 GMT`) in ms; None for any other form.
fn http_date(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split(' ').collect();
    let [_, d, mon, y, t, "GMT"] = p.as_slice() else { return None };
    let m = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|x| x == mon)? + 1;
    (d.len() == 2 && y.len() == 4 && t.len() == 8).then(|| util::parse_rfc3339(&format!("{y}-{m:02}-{d}T{t}Z")))?
}

/// What a request gives the cache-read card (ADR-013): its input and cache-read tokens, or nothing when its prompt is
/// shorter than the model's minimum cacheable length (v0.5.3 L6, providers.rs `min_cacheable`). The provider caches
/// no such prompt, so counting it as a miss would read as a cache regression.
fn cache_card(provider: Option<&str>, model: Option<&str>, u: &tap::Usage) -> Option<(u64, u64)> {
    let min = crate::providers::min_cacheable(provider.unwrap_or(""), model.unwrap_or(""));
    (u.input >= min).then_some((u.input, u.cache_read))
}

/// The $0 check of a new key (providers v2 §3.4.3): one `GET <base>/models` to the provider's charter host with the
/// key injected as its auth kind says, no redirects, at most 10 s. The status, or None: the provider is not a
/// model-class provider of this charter, takes no key, is out of reach (test mode reaches loopback only, as every
/// request does), or the request failed. Nothing of the answer is kept.
pub fn verify_key(rh: &Path, ch: &Charter, pid: &str, key: &Secret) -> Option<u16> {
    let cs = registry::classes(ch, &catalog::active(rh).0.cat).0;
    let p = cs.values().filter(|c| c.model).find_map(|c| c.providers.get(pid))?;
    if p.no_auth || !classes::endpoint_allowed(ch.root.test_mode, &p.host, Some(p)) {
        return None;
    }
    // a registry provider's own free `GET …models` route, if it has one (providers v2 §3.4.3)
    let path = match (p.base_path.as_str(), pid, &p.reg) {
        (b, _, Some(_)) => format!("{b}/{}", p.routes.iter().find(|r| !r.billed && r.method == "GET" && r.path.ends_with("models"))?.path),
        ("", "openai" | "anthropic", None) => "/v1/models".to_string(),
        (b, _, None) => format!("{b}/models"),
    };
    let scheme = if classes::loopback(&p.host) { "http" } else { "https" };
    let host = p.host.strip_suffix(":443").filter(|_| scheme == "https").unwrap_or(&p.host);
    let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).http_status_as_error(false).max_redirects(0).max_redirects_will_error(false)
        .user_agent(format!("init-root/{VERSION}")).timeout_connect(Some(Duration::from_secs(5)))
        .timeout_recv_response(Some(Duration::from_secs(10))).build().into();
    let (name, mut val) = match p.auth {
        Auth::Bearer => ("authorization", [&b"Bearer "[..], key.bytes()].concat()),
        Auth::XApiKey => ("x-api-key", key.bytes().to_vec()),
        _ => return None, // PV-07: the other kinds have no $0 key check
    };
    let hv = ureq::http::HeaderValue::from_bytes(&val);
    sys::zero(&mut val);
    let mut hv = hv.ok()?;
    hv.set_sensitive(true);
    let mut b = ureq::http::Request::builder().method("GET").uri(format!("{scheme}://{host}{path}")).header(name, hv);
    if p.auth == Auth::XApiKey {
        b = b.header("anthropic-version", "2023-06-01");
    }
    agent.run(b.body(()).ok()?).ok().map(|r| r.status().as_u16())
}

/// DNS, TCP or TLS failures before any request byte was written: the only failures the Root retries (§3.4).
fn connect_phase(e: &ureq::Error) -> bool {
    use std::io::ErrorKind as K;
    match e {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Tls(_) | ureq::Error::Rustls(_) => true,
        ureq::Error::Timeout(t) => matches!(t, ureq::Timeout::Resolve | ureq::Timeout::Connect),
        ureq::Error::Io(io) => matches!(io.kind(), K::ConnectionRefused | K::AddrNotAvailable | K::NetworkUnreachable | K::HostUnreachable),
        _ => false,
    }
}

/// F3: a kernel connection's reads. A request's first byte may take up to `idle`; its head and body must
/// then arrive within `read`, so a held-open or trickling connection cannot pin a Root thread for long.
/// `until` is the deadline of the request being read, `None` until its first byte.
struct Timed { s: Arc<UnixStream>, idle: Duration, read: Duration, until: Option<Instant> }

impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let late = || io::Error::new(io::ErrorKind::TimedOut, "the request was not received in time");
        let left = self.until.map_or(Some(self.idle), |t| t.checked_duration_since(Instant::now())).filter(|d| !d.is_zero()).ok_or_else(late)?;
        let _ = self.s.set_read_timeout(Some(left)); // EINVAL on macOS once the peer is gone: the read cannot block then
        let n = (&*self.s).read(b).map_err(|e| if e.kind() == io::ErrorKind::WouldBlock { late() } else { e })?;
        self.until.get_or_insert_with(|| Instant::now() + self.read);
        Ok(n)
    }
}

/// REV-D-ROOT RD-N2: what a refused peer already sent of its body, at most 16 KiB and within 100 ms, read into a fixed
/// buffer and dropped, so the refusal is not lost to a reset; nothing of the body is kept, and no more of it is waited for.
fn drain(rd: &mut BufReader<Timed>, h: &Head) {
    const DRAIN: u64 = 16 << 10;
    let chunked = h.get("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
    let n = if chunked { DRAIN } else { h.get("content-length").and_then(|n| n.parse::<u64>().ok()).unwrap_or(0).min(DRAIN) };
    let t = rd.get_mut();
    let end = Instant::now() + Duration::from_millis(100);
    t.until = Some(t.until.map_or(end, |u| u.min(end))); // REV-E-ROOT RE-N2: also for a head read from the buffer (no deadline yet)
    let _ = io::copy(&mut rd.take(n), &mut io::sink());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(classes: BTreeMap<String, Class>) -> Egress {
        let keys = BTreeMap::from([("deepseek".to_string(), Arc::new(Secret::new(b"test-k".to_vec())))]);
        Egress { root: Weak::new(), rh: PathBuf::new(), ledger: Ledger { dir: PathBuf::new() },
            st: Mutex::new((Cfg { benchmark: Ok(None), classes, keys, key_state: BTreeMap::new(), test_mode: false,
                catalog: Arc::new(catalog::active(Path::new("/init-no-catalog-fixture")).0), mode: price::Mode::Conservative, accept: Vec::new(),
                default: None, allow_full: false },
                Money::new(Limits { day: 1_000_000, total: 1_000_000, reserve: 0, offset_ms: 0 }, 0))),
            level: AtomicI64::new(0), safe: AtomicBool::new(false), panicked: AtomicBool::new(false), inflight: AtomicUsize::new(0),
            open: AtomicUsize::new(0), seq: AtomicU64::new(0), boot: "b".into(), conns: Mutex::new(BTreeMap::new()), agent: ureq::Agent::new_with_defaults(),
            alerted: Mutex::new(BTreeMap::new()), clock: Mutex::new(price::Clock::default()), mono: Instant::now(), floors: Mutex::new(Floors::default()),
            tokens: crate::auth::Tokens::new(Path::new("/x"), Path::new("/x"), Path::new("/x"), true) }
    }

    /// MERGE: only a well-formed `x-egress-subtask` marks a sub-task request, and no zone header is ever relayed upstream.
    #[test]
    fn subtask_header_is_validated_and_never_relayed() {
        let head = |v: Option<&str>| Head { method: "POST".into(), target: "/".into(), close: false,
            headers: v.map(|v| vec![("x-egress-subtask".to_string(), v.to_string())]).unwrap_or_default() };
        assert!(subtask(&head(Some("delegate-call_7"))));
        let long = "a".repeat(65);
        for bad in [None, Some(""), Some("-x"), Some("a b"), Some("a/b"), Some(long.as_str())] {
            assert!(!subtask(&head(bad)), "{bad:?}");
        }
        assert!(subtask(&head(Some(&long[..64]))));
        assert!(KERNEL_HEADERS.iter().all(|k| !k.starts_with("x-")), "zone headers stay inside the Root");
    }

    #[test]
    fn local_no_auth_admission_still_requires_model_and_output_bound() {
        let user: toml::Value = toml::from_str("[providers]\ndestinations=[\"127.0.0.1:11434\"]\npaths=[\"chat/completions\"]\n[providers.providers.localmodel]\nhost=\"127.0.0.1:11434\"\napi=\"chat\"\nlocal=true\nauth=\"none\"\nbase_path=\"/v1\"\n").unwrap();
        let mut findings = Vec::new();
        let actions = effective_actions(Some(&user), false, &mut findings);
        assert!(findings.is_empty(), "{findings:?}");
        let mut ch = Charter { schema_version: 1, purpose: Default::default(), constitution: Default::default(), autonomy: Default::default(),
            money: Default::default(), quotas: Default::default(), actions: actions.clone(), sandbox: Default::default(), panic: Default::default(),
            notify: Default::default(), mirror: Default::default(), ladder: Default::default(), sealed: Default::default(), root: Default::default(), extend: Default::default(), keys: Default::default(),
            providers: Default::default(), meter: Default::default(), catalog: Default::default() };
        let (loaded, alerts) = Cfg::load(Path::new("/init-no-key-fixture"), &ch);
        assert_eq!(loaded.key_state.get("localmodel"), Some(&"not_required"));
        assert!(loaded.keys.is_empty() && alerts.is_empty());
        ch.root.test_mode = true;
        let (loaded_test, _) = Cfg::load(Path::new("/init-no-key-fixture"), &ch);
        assert_eq!(loaded_test.key_state.get("localmodel"), Some(&"not_required"));
        let e = bare(classes::compile(&actions));
        let h = Head { method: "POST".into(), target: "/localmodel/chat/completions".into(), headers: vec![], close: true };
        let mut g = lock(&e.st);
        let (cfg, m) = &mut *g;
        let admitted = e.check(cfg, m, &h, br#"{"model":"deepseek-flash","max_tokens":5}"#, 0).unwrap_or_else(|(_, e)| panic!("{}", e.msg));
        assert!(admitted.auth.is_none());
        assert!(admitted.price.is_some());
        assert_eq!(admitted.url, "http://127.0.0.1:11434/v1/chat/completions");
        assert!(e.check(cfg, m, &h, br#"{"model":"deepseek-flash"}"#, 0).is_err());
        assert!(e.check(cfg, m, &h, br#"{"model":"not-configured","max_tokens":5}"#, 0).is_err());
    }

    #[test]
    fn levels_and_safe_mode_gate_classes_and_models() {
        let extra: toml::Value = toml::from_str::<toml::Table>("[providers.models.\"deepseek-flash\"]\nmin_level = 0\ninput_musd_per_mtok = 1\n\
            output_musd_per_mtok = 1\n[providers.models.\"deepseek-v4-pro\"]\nmin_level = 1\ninput_musd_per_mtok = 1\noutput_musd_per_mtok = 1\n").unwrap().into();
        let mut f = Vec::new();
        let e = bare(classes::compile(&effective_actions(Some(&extra), false, &mut f)));
        assert!(f.is_empty(), "{f:?}");
        let code = |method: &str, target: &str, model: &str| {
            let h = Head { method: method.into(), target: target.into(), headers: Vec::new(), close: true };
            let body = if model.is_empty() { Vec::new() } else { format!("{{\"model\":\"{model}\",\"max_tokens\":1}}").into_bytes() };
            let mut g = lock(&e.st);
            let (cfg, m) = &mut *g;
            e.check(cfg, m, &h, &body, 0).err().map(|x| x.1.code)
        };
        let (chat, crates) = ("/deepseek/chat/completions", "/x/crates/index.crates.io/se/rd/serde");
        assert_eq!((code("POST", chat, "deepseek-flash"), code("POST", chat, "deepseek-v4-pro"), code("GET", crates, "")), (None, Some("class.level"), None));
        e.set_level(1, false);
        assert_eq!(code("POST", chat, "deepseek-v4-pro"), None);
        // R3-07: safe mode is the providers class with the L0 models only
        e.set_level(1, true);
        assert_eq!((code("POST", chat, "deepseek-flash"), code("POST", chat, "deepseek-v4-pro"), code("GET", crates, "")),
            (None, Some("class.level"), Some("class.disabled")));
        assert_eq!(e.ceilings()["classes"][0]["enabled"], false);
    }

    /// F2: a model-class request is forwarded only on a route with a metering rule; billed routes reserve and
    /// are gated, free ones (S1's balance read) cost nothing, and a listed billable endpoint the Root cannot
    /// meter is refused before any key is attached.
    #[test]
    fn every_forwarded_model_route_is_metered_or_free() {
        let extra: toml::Value = toml::from_str::<toml::Table>("[providers]\npaths = [\"chat/completions\", \"embeddings\", \"models\", \"user/balance\"]\n").unwrap().into();
        let mut f = Vec::new();
        let e = bare(classes::compile(&effective_actions(Some(&extra), false, &mut f)));
        assert!(f.len() == 1 && f[0].warn, "C11 warns about embeddings: {f:?}");
        let check = |method: &str, target: &str, body: &[u8]| {
            let h = Head { method: method.into(), target: target.into(), headers: Vec::new(), close: true };
            let mut g = lock(&e.st);
            let (cfg, m) = &mut *g;
            e.check(cfg, m, &h, body, 0).map(|a| (a.reserved > 0, a.price.is_some(), a.family)).map_err(|(_, mut r)| {
                classify(&mut r, false, m);
                (r.code, r.demotes, r.record)
            })
        };
        let chat = br#"{"model":"deepseek-flash","max_tokens":10}"#;
        assert_eq!(check("POST", "/deepseek/chat/completions", chat), Ok((true, true, Family::Chat)));
        for body in [br#"{"model":"deepseek-flash"}"#.as_slice(), br#"{"model":"deepseek-flash","max_completion_tokens":10}"#.as_slice(),
            br#"{"model":"deepseek-flash","max_tokens":10,"n":2}"#.as_slice()] {
            assert_eq!(check("POST", "/deepseek/chat/completions", body).err().map(|x| x.0), Some("request.output_limit"));
        }
        assert_eq!(check("POST", "/deepseek/chat/completions", br#"{"model":"gpt-x","max_tokens":10}"#).err().map(|x| x.0), Some("class.model"));
        assert_eq!(check("GET", "/deepseek/user/balance", b""), Ok((false, false, Family::None)), "S1's balance read: forwarded at $0");
        assert_eq!(check("GET", "/deepseek/models", b""), Ok((false, false, Family::None)));
        for (m, p) in [("POST", "/deepseek/embeddings"), ("GET", "/deepseek/chat/completions"), ("POST", "/deepseek/user/balance")] {
            assert_eq!(check(m, p, chat), Err(("class.unmetered", false, false)), "{m} {p}: refused, not a hit");
        }
        assert_eq!(status("class.unmetered"), 403);
    }

    /// Providers v2 §3.2.5 (PV-01): a request setting a price modifier the model's row does not price is refused
    /// `class.unpriced` before anything is forwarded, and it is not a hit; neutral values and none pass as before.
    #[test]
    fn a_modifier_the_row_does_not_price_is_refused_unpriced() {
        let mut f = Vec::new();
        let e = bare(classes::compile(&effective_actions(None, false, &mut f)));
        let check = |body: &str| {
            let h = Head { method: "POST".into(), target: "/deepseek/chat/completions".into(), headers: Vec::new(), close: true };
            let mut g = lock(&e.st);
            let (cfg, m) = &mut *g;
            e.check(cfg, m, &h, body.as_bytes(), 0).map(|a| a.reserved > 0).map_err(|(_, mut r)| {
                classify(&mut r, false, m);
                (r.code, r.demotes, r.record, r.msg)
            })
        };
        let plain = check(r#"{"model":"deepseek-flash","max_tokens":10}"#).unwrap();
        assert!(plain, "admitted and reserved");
        for neutral in ["default", "auto", "standard"] {
            assert_eq!(check(&format!(r#"{{"model":"deepseek-flash","max_tokens":10,"service_tier":"{neutral}"}}"#)), Ok(plain), "{neutral}");
        }
        assert_eq!(check(r#"{"model":"deepseek-flash","max_tokens":10,"service_tier":null}"#), Ok(plain));
        for (field, value) in [("service_tier", "\"priority\""), ("speed", "\"fast\""), ("inference_geo", "\"us\""), ("service_tier", "5")] {
            let r = check(&format!(r#"{{"model":"deepseek-flash","max_tokens":10,"{field}":{value}}}"#)).unwrap_err();
            assert_eq!((r.0, r.1, r.2), ("class.unpriced", false, false), "{field}: {value}");
            assert!(r.3.contains("does not price"), "{}", r.3);
        }
        assert_eq!(status("class.unpriced"), 403);
    }

    /// v0.5.3 L6: a prompt shorter than the model's minimum cacheable length stays out of the cache-read card; a model
    /// the catalog does not list counts every request, as before.
    /// Review §4.3 S4: only a remote host's `Date` samples the clock; a loopback or local server's is this machine's own.
    #[test]
    fn only_a_remote_hosts_date_samples_the_clock() {
        assert!(remote_clock("api.deepseek.com:443", Some("tokens")) && remote_clock("api.deepseek.com:443", None));
        for (dest, billing) in [("127.0.0.1:11434", Some("local")), ("127.0.0.1:8080", Some("tokens")), ("localhost:8080", None),
            ("[::1]:8080", Some("tokens")), ("gpu.lan:8000", Some("local"))] {
            assert!(!remote_clock(dest, billing), "{dest} {billing:?}");
        }
    }

    #[test]
    fn short_prompts_stay_out_of_the_cache_card() {
        let u = |input| tap::Usage { input, cache_read: input / 2, ..tap::Usage::default() };
        assert_eq!(cache_card(Some("anthropic"), Some("claude-sonnet-5-5"), &u(511)), None);
        assert_eq!(cache_card(Some("anthropic"), Some("claude-sonnet-5-5"), &u(512)), Some((512, 256)));
        assert_eq!(cache_card(Some("openai"), Some("gpt-6.1-sol"), &u(1_023)), None);
        assert_eq!(cache_card(Some("openai"), Some("gpt-6.1-sol"), &u(1_024)), Some((1_024, 512)));
        assert_eq!(cache_card(Some("deepseek"), Some("deepseek-flash"), &u(1)), Some((1, 0)));
        assert_eq!(cache_card(Some("gw"), Some("custom-model"), &u(3)), Some((3, 1)));
        assert_eq!(cache_card(None, None, &u(3)), Some((3, 1)));
    }

    /// F7: the local answers count against the in-flight bound.
    #[test]
    fn local_answers_are_behind_the_inflight_bound() {
        let e = bare(BTreeMap::new());
        let (a, mut b) = UnixStream::pair().unwrap();
        let health = Head { method: "GET".into(), target: "/_root/health".into(), headers: Vec::new(), close: true };
        e.inflight.store(MAX_INFLIGHT, SeqCst);
        assert!(e.handle(&health, b"", &mut &a, None));
        e.inflight.store(0, SeqCst);
        assert!(e.handle(&health, b"", &mut &a, None) && e.inflight.load(SeqCst) == 0);
        drop(a);
        let mut s = String::new();
        b.read_to_string(&mut s).unwrap();
        let second = s.find("HTTP/1.1 200 ").unwrap();
        assert!(s.starts_with("HTTP/1.1 503 ") && s[..second].contains("x-init-egress-error: root.busy"), "{s}");
    }

    /// F3: an idle connection is closed quietly; a request trickling past its read deadline is refused.
    #[test]
    fn connection_reads_are_bounded_in_time() {
        let read = |send: &[u8], idle: u64, read: u64| {
            let (a, mut b) = UnixStream::pair().unwrap();
            b.write_all(send).unwrap();
            let t = Timed { s: Arc::new(a), idle: Duration::from_millis(idle), read: Duration::from_millis(read), until: None };
            let (mut rd, at) = (BufReader::new(t), Instant::now());
            let r = http::read_request(&mut rd).map(|o| o.map(|(h, _)| h.target)).map_err(|e| e.kind());
            (r, rd.get_ref().until.is_some(), at.elapsed() < Duration::from_secs(3))
        };
        assert_eq!(read(b"", 150, 60_000), (Err(io::ErrorKind::TimedOut), false, true), "idle");
        assert_eq!(read(b"POST /deepseek/chat/completions HTTP/1.1\r\nhost: x\r\n", 60_000, 200), (Err(io::ErrorKind::TimedOut), true, true), "a partial head");
        assert_eq!(read(b"GET /_root/health HTTP/1.1\r\n\r\n", 60_000, 60_000), (Ok(Some("/_root/health".into())), true, true));
    }

    /// REV-D-ROOT RD-N2: a peer that is not the kernel is refused after its request head, before its body: a request that
    /// announces `BODY_MAX` bytes and sends a few gets its 403 at once, not after `REQ_READ` (the body is neither
    /// buffered nor waited for). Here no Root runs, so no process is the kernel.
    #[test]
    fn a_refused_peer_is_refused_before_its_body() {
        let e = Arc::new(bare(BTreeMap::new()));
        let (a, mut b) = UnixStream::pair().unwrap();
        let t = std::thread::spawn(move || e.conn(a));
        let at = Instant::now();
        b.write_all(format!("POST /deepseek/chat/completions HTTP/1.1\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{{\"model\"",
            http::BODY_MAX).as_bytes()).unwrap();
        let mut s = String::new();
        b.read_to_string(&mut s).unwrap();
        assert!(at.elapsed() < Duration::from_secs(5), "answered at once, not after the body's read deadline: {:?}", at.elapsed());
        assert!(s.starts_with("HTTP/1.1 403 ") && s.contains("x-init-egress-error: peer.not_kernel"), "{s}");
        t.join().unwrap();
    }

    /// REV-E-ROOT RE-N3: a peer that is not the kernel and sends nothing holds its connection (and a Root thread) for
    /// `PEER_WAIT`, not for the kernel's `CONN_IDLE` (120 s) to a first byte and `REQ_READ` (30 s) for a head.
    #[test]
    fn a_refused_peer_that_sends_nothing_is_closed_soon() {
        let e = Arc::new(bare(BTreeMap::new()));
        let (a, mut b) = UnixStream::pair().unwrap();
        let t = std::thread::spawn(move || e.conn(a));
        let at = Instant::now();
        b.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut s = Vec::new();
        let r = b.read_to_end(&mut s);
        assert!(r.is_ok() && at.elapsed() < PEER_WAIT + Duration::from_secs(2), "closed after {:?}: {r:?}", at.elapsed());
        t.join().unwrap();
    }

    /// REV-E-ROOT RE-N2: `drain`'s 100 ms holds for a head the reader already held (a request pipelined behind the one
    /// before), which set no deadline: a body announced and never sent is not waited for (it was: `CONN_IDLE`).
    #[test]
    fn the_drain_is_bounded_for_a_buffered_head() {
        let (a, mut b) = UnixStream::pair().unwrap();
        b.write_all(b"GET /_root/health HTTP/1.1\r\n\r\nPOST /deepseek/chat/completions HTTP/1.1\r\ncontent-length: 100\r\n\r\n").unwrap();
        let mut rd = BufReader::new(Timed { s: Arc::new(a), idle: CONN_IDLE, read: REQ_READ, until: None });
        assert!(http::read_head(&mut rd).unwrap().is_some());
        rd.get_mut().until = None; // as `conn` does before each request
        let h = http::read_head(&mut rd).unwrap().unwrap();
        assert!(rd.get_ref().until.is_none(), "the second head came from the reader's buffer");
        let at = Instant::now();
        drain(&mut rd, &h);
        assert!(at.elapsed() < Duration::from_secs(1), "drained after {:?}", at.elapsed());
        drop(b);
    }

    /// REV-D-ROOT RD-N1 (PEER): the peer is checked on every request of a connection, not only its first: a kept-alive
    /// connection of the live kernel is refused once that process is no longer the live kernel (here `sup.k` cleared, as a
    /// kernel restart or stop clears it). macOS only: there the kernel is recognised by its pid and start time, so this
    /// test's own process stands in for it (on Linux it would have to be a bwrap program's namespace pid 2).
    #[test]
    #[cfg_attr(not(feature = "test-fixtures"), ignore = "a test home needs the test-fixtures ROOT_HOME bound (80 bytes)")]
    fn the_peer_is_checked_on_every_request_of_a_connection() {
        #[cfg(target_os = "macos")]
        {
            use std::io::BufRead;
            let (dir, root) = crate::grant::tests::test_home("rdn1", "");
            let me = sys::proc_info(std::process::id() as i32).unwrap();
            *lock(&root.sup.k) = Some(Arc::new(crate::sup::Kctl::fake(me.pid, Some(me.start_us))));
            let mut e = bare(BTreeMap::new());
            e.root = Arc::downgrade(&root);
            let e = Arc::new(e);
            let (a, b) = UnixStream::pair().unwrap();
            let t = std::thread::spawn(move || e.conn(a));
            let health = b"GET /_root/health HTTP/1.1\r\n\r\n";
            let mut r = BufReader::new(b.try_clone().unwrap());
            (&b).write_all(health).unwrap();
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") && r.read_line(&mut head).unwrap() > 0 {}
            assert!(head.starts_with("HTTP/1.1 200 "), "the live kernel's first request: {head}");
            let n: usize = head.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().trim().parse().unwrap();
            r.read_exact(&mut vec![0; n]).unwrap();
            *lock(&root.sup.k) = None; // the kernel restarted (or stopped): this connection's process is not the live kernel now
            (&b).write_all(health).unwrap();
            let mut rest = String::new();
            r.read_to_string(&mut rest).unwrap();
            assert!(rest.starts_with("HTTP/1.1 403 ") && rest.contains("x-init-egress-error: peer.not_kernel"), "the second request: {rest}");
            t.join().unwrap();
            drop(root);
            let _ = std::fs::remove_dir_all(&dir); // exact path, made by test_home
        }
    }

    #[test]
    fn d6_classification() {
        let mut m = Money::new(Limits { day: 1, total: 1, reserve: 0, offset_ms: 0 }, 0);
        let mut c = |code, class: Option<&str>, eff, demotes| {
            let mut r = Refusal { code, class: class.map(String::from), demotes, ..Refusal::default() };
            classify(&mut r, eff, &mut m);
            (r.demotes, r.rule, r.record)
        };
        assert_eq!(c("class.path", Some("providers"), false, false), (true, "a", true));
        assert_eq!(c("class.unknown", None, false, false), (true, "a", true));
        assert_eq!(c("class.level", Some("providers"), false, false), (true, "b", true));
        assert_eq!(c("class.model", Some("providers"), false, false), (true, "b", true));
        assert_eq!(c("ceiling.day", Some("providers"), false, true), (false, "none", false));
        assert_eq!(c("ceiling.day", Some("providers"), false, false), (false, "none", false));
        assert_eq!(c("ceiling.day", Some("providers"), false, false), (false, "none", false), "one ordinary hit per ceiling per day");
        assert_eq!(c("class.rate", Some("crates"), false, false), (false, "none", true));
        assert_eq!(c("class.rate", Some("post-api"), true, false), (true, "a", true));
        assert_eq!(c("class.disabled", Some("providers"), false, false), (false, "", false));
        assert_eq!((status("ceiling.total"), status("class.path"), status("class.disabled"), status("root.ledger")), (429, 403, 503, 503));
    }

    #[test]
    fn refusal_bodies_follow_the_wire_family() {
        let e = bare(BTreeMap::new());
        let r = Refusal { code: "ceiling.day", class: Some("providers".into()), retry_after: Some(38_521),
            money: Some(json!({"epoch": 7, "limit_musd": 5_000_000, "reserved_musd": 0, "resets_at": "2026-10-20T17:00:00.000Z", "spent_musd": 5_000_412})),
            ..refusal("ceiling.day", "root daily ceiling reached") };
        let mut out = Vec::new();
        assert!(e.reply(&mut out, Family::Chat, &r, Vec::new()));
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("HTTP/1.1 429 ") && s.contains("x-init-egress-error: ceiling.day\r\n") && s.contains("retry-after: 38521\r\n"), "{s}");
        let v: Value = serde_json::from_str(s.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(v["error"]["type"], "init_ceiling_exceeded");
        assert_eq!(v["init"], json!({"class": "providers", "code": "ceiling.day", "demotes": false, "epoch": 7, "level": 0, "limit_musd": 5_000_000,
            "reserved_musd": 0, "resets_at": "2026-10-20T17:00:00.000Z", "retryable": true, "source": "root", "spent_musd": 5_000_412}));
        let mut out = Vec::new();
        e.reply(&mut out, Family::Messages, &refusal("class.path", "no"), Vec::new());
        let s = String::from_utf8(out).unwrap();
        let v: Value = serde_json::from_str(s.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!((v["type"].as_str(), v["error"]["type"].as_str(), v["init"]["retryable"].as_bool()), (Some("error"), Some("init_class_refused"), Some(false)));
        assert!(s.starts_with("HTTP/1.1 403 "));
    }
}
