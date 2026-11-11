//! The parts of `$INIT_HOME/kernel/config.toml` supervise reads: `[supervise]` (supervise.md §4.9,
//! kernel/config.md §4.8), `[supervise.disk]`, `[supervise.fleet]`, `[supervise.test_env]` (test
//! mode only), `[sandbox]` paths, `[model]`, and `proxy.test_mode`.
//!
//! The full schema and its cross-section validation belong to kernel/config.md's loader. This
//! reader checks only what supervise uses: types, ranges, the `_mib` test-mode rule and the
//! removed `notify_cmd`. Unknown sections are left to that loader; unknown `[supervise]` keys
//! are errors. Any error → the kernel exits 78 before `ready` (§3.9 step 4).

use crate::spawnspec::SandboxPaths;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `[supervise]` with defaults (§4.9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuperviseCfg {
    pub ready_timeout_s: u64,
    pub settle_s: u64,
    pub probe_window_s: u64,
    pub probation_s: u64,
    pub heartbeat_stale_s: u64,
    pub pause_timeout_s: u64,
    pub rollback_max_defer_s: u64,
    pub exit_grace_s: u64,
    pub backoff_initial_ms: u64,
    pub backoff_max_ms: u64,
    pub backoff_reset_after_s: u64,
    pub crash_window_s: u64,
    pub crash_limit: u32,
    pub safe_crash_limit: u32,
    pub max_provisional_depth: u32,
    pub build_timeout_cold_s: u64,
    pub build_timeout_warm_s: u64,
    pub kupgrade_build_timeout_s: u64,
    pub deps_cache_keys: u32,
    /// `build_jobs` (v0.6.0 L5-9): `CARGO_BUILD_JOBS` of the slot's builds; 0 (the default) is the machine's
    /// available parallelism, at most 16. v0.5.x fixed it at 2, so a cold dependency build used two cores.
    pub build_jobs: u32,
    /// `deps_prewarm` (v0.6.0 L5-3, default true): with T2 on and no cache entry for the running body's
    /// dependencies, build it in the background (two jobs, never while a gate runs) after the kernel starts.
    pub deps_prewarm: bool,
    pub max_concurrent_probes: u32,
    pub config_error_exits: u32,
    pub replay_frames: u64,
    pub replay_bytes: u64,
    /// Absolute path of the real git binary (§3.11.2).
    pub git: PathBuf,
    pub root_request_timeout_ms: u64,
    pub ledger_refresh_s: u64,
    /// `[supervise.disk]`, in bytes (from `_gib`, or `_mib` in test mode).
    pub min_free_build_bytes: u64,
    pub min_free_run_bytes: u64,
    /// `[supervise.fleet]`.
    pub member_crash_limit: u32,
    pub member_idle_stop_s: u64,
    pub member_keep_days: u64,
    pub default_share_musd_day: u64,
    /// `[supervise.test_env]` (kernel/config.md §4.8): `INIT_TEST_*` variables for bodies, accepted
    /// only with `proxy.test_mode = true`. Empty: the body's environment is exactly as without it.
    pub test_env: BTreeMap<String, String>,
}

/// `[supervise.test_env]` bounds: the entries, and spawnspec's own limits on a test variable.
pub const TEST_ENV_MAX: usize = 16;
pub const TEST_ENV_KEY_MAX: usize = 64;
pub const TEST_ENV_VALUE_MAX: usize = 256;

/// `^INIT_TEST_[A-Z0-9_]+$`: never `PATH`, `HOME`, `INIT_HOME`, a key variable or plain `INIT_TEST`.
pub fn test_env_key_ok(k: &str) -> bool {
    k.len() <= TEST_ENV_KEY_MAX
        && k.strip_prefix("INIT_TEST_").is_some_and(|rest| {
            !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
}

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

impl Default for SuperviseCfg {
    fn default() -> Self {
        SuperviseCfg {
            ready_timeout_s: 90,
            settle_s: 3,
            probe_window_s: 15,
            probation_s: 120,
            heartbeat_stale_s: 30,
            pause_timeout_s: 1800,
            rollback_max_defer_s: 3600,
            exit_grace_s: 10,
            backoff_initial_ms: 1000,
            backoff_max_ms: 60_000,
            backoff_reset_after_s: 300,
            crash_window_s: 600,
            crash_limit: 4,
            safe_crash_limit: 2,
            max_provisional_depth: 3,
            // REL-G0: a cold `init-body` build at SANDBOX_CARGO_JOBS took 500-877 s on an idle-ish M2
            // and over 900 s under load (owner install j-000006). 3600 / 1800 is what every real-install
            // run used. MERGE-T2CACHE: the first promote of a dependency set still pays the stub build
            // (cold bound); later ones and G3's inner gate start from cache/deps (warm bound).
            build_timeout_cold_s: 3600,
            build_timeout_warm_s: 1800,
            kupgrade_build_timeout_s: 1800,
            deps_cache_keys: 3,
            build_jobs: 0,
            deps_prewarm: true,
            max_concurrent_probes: 6,
            config_error_exits: 2,
            replay_frames: 2000,
            replay_bytes: 262_144,
            git: default_git(),
            root_request_timeout_ms: 2000,
            ledger_refresh_s: 60,
            min_free_build_bytes: 5 * GIB,
            min_free_run_bytes: GIB,
            member_crash_limit: 3,
            member_idle_stop_s: 3600,
            member_keep_days: 7,
            default_share_musd_day: 500_000,
            test_env: BTreeMap::new(),
        }
    }
}

impl SuperviseCfg {
    pub fn ready_timeout(&self) -> Duration {
        Duration::from_secs(self.ready_timeout_s)
    }
    pub fn settle(&self) -> Duration {
        Duration::from_secs(self.settle_s)
    }
    pub fn probation(&self) -> Duration {
        Duration::from_secs(self.probation_s)
    }
    pub fn heartbeat_stale(&self) -> Duration {
        Duration::from_secs(self.heartbeat_stale_s)
    }
    pub fn pause_timeout(&self) -> Duration {
        Duration::from_secs(self.pause_timeout_s)
    }
    pub fn exit_grace(&self) -> Duration {
        Duration::from_secs(self.exit_grace_s)
    }
    pub fn crash_window(&self) -> Duration {
        Duration::from_secs(self.crash_window_s)
    }
    pub fn backoff_reset_after(&self) -> Duration {
        Duration::from_secs(self.backoff_reset_after_s)
    }
    pub fn rollback_max_defer(&self) -> Duration {
        Duration::from_secs(self.rollback_max_defer_s)
    }
    /// Backoff before the n-th consecutive crash's respawn (n ≥ 1): `min(max, initial × 2^(n−1))`.
    pub fn backoff(&self, n: u32) -> Duration {
        let shift = n.saturating_sub(1).min(32);
        let ms = self.backoff_initial_ms.saturating_mul(1u64 << shift).min(self.backoff_max_ms);
        Duration::from_millis(ms)
    }
}

/// The platform default git (§3.11.2): the real binary, not the `xcrun` shim.
pub fn default_git() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Developer/CommandLineTools/usr/bin/git")
    } else {
        PathBuf::from("/usr/bin/git")
    }
}

/// `[model]` (copied into `boot.json.model` and the proxy label).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCfg {
    pub descriptor: Option<init_proto::files::ModelDescriptor>,
    pub provider: String,
    pub id: String,
    pub effort: Option<String>,
    pub context_window: u64,
    pub max_output: u64,
}

impl Default for ModelCfg {
    fn default() -> Self {
        ModelCfg { descriptor: None, provider: "deepseek".into(), id: "deepseek-flash".into(), effort: None, context_window: 0, max_output: 0 }
    }
}

/// Providers v2 §3.7, §4.3: the owner-selected default model the Root publishes, `INIT_HOME/root/model.json`
/// (`{"effort","model","provider","selected_at","v":1}`). It overrides `[model]`; the Root checked it is priced and
/// ready before writing it, and nothing in the zone can write the file.
pub const MODEL_JSON: &str = "root/model.json";

/// The selected model of a `model.json` (`None` for a file that is not v1 or breaks the grammar).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selected {
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
}

impl Selected {
    pub fn parse(bytes: &[u8]) -> Option<Selected> {
        let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str);
        let provider = s("provider")?;
        let model = s("model")?;
        let pb = provider.as_bytes();
        let provider_ok = !pb.is_empty() && pb.len() <= 32 && pb[0].is_ascii_lowercase()
            && pb.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'));
        let model_ok = !model.is_empty() && model.len() <= 128
            && model.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'@' | b':' | b'/'));
        let effort = match s("effort") {
            None => None,
            Some(e) if matches!(e, "low" | "medium" | "high" | "xhigh" | "max") => Some(e.to_string()),
            Some(_) => return None,
        };
        (v.get("v").and_then(serde_json::Value::as_u64) == Some(1) && provider_ok && model_ok)
            .then(|| Selected { provider: provider.into(), model: model.into(), effort })
    }

    /// `[model]` with this selection: the descriptor, the limits and the effort stay only for the configured model itself.
    /// v0.6.0 (INT-B): another model's selection without an effort runs with none, which is that model's catalog default
    /// in the body (`model.select` writes the default; no effort means the row has none), not `[model]`'s line.
    pub fn apply(&self, configured: &ModelCfg) -> ModelCfg {
        let same = configured.provider == self.provider && configured.id == self.model;
        ModelCfg {
            descriptor: if same { configured.descriptor.clone() } else { None },
            provider: self.provider.clone(),
            id: self.model.clone(),
            effort: self.effort.clone().or_else(|| if same { configured.effort.clone() } else { None }),
            context_window: if same { configured.context_window } else { 0 },
            max_output: if same { configured.max_output } else { 0 },
        }
    }
}

/// The bytes of `INIT_HOME/root/model.json` (at most 4 KiB), when there is one.
pub fn read_model_json(home: &Path) -> Option<Vec<u8>> {
    let p = home.join(MODEL_JSON);
    let m = std::fs::symlink_metadata(&p).ok()?;
    (m.file_type().is_file() && m.len() <= 4096).then(|| std::fs::read(&p).ok()).flatten()
}

/// What supervise reads from `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KernelCfg {
    pub supervise: SuperviseCfg,
    pub sandbox: SandboxPaths,
    pub model: ModelCfg,
    /// `proxy.test_mode`: a test home (allows `_mib` thresholds; passes `INIT_TEST*` to bodies).
    pub test_mode: bool,
}

/// One configuration error, with its TOML key path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CfgError {
    pub key: String,
    pub message: String,
}

impl std::fmt::Display for CfgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.key, self.message)
    }
}

/// Load `path`. A missing file gives the defaults (a fresh test home); a present but invalid
/// file gives every error at once.
pub fn load(path: &Path) -> Result<KernelCfg, Vec<CfgError>> {
    match std::fs::read_to_string(path) {
        Ok(s) => parse(&s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(defaults()),
        Err(e) => Err(vec![CfgError { key: "config.toml".into(), message: e.to_string() }]),
    }
}

/// v0.6.0: the Root's `hello` `model` block (root/root.md §4.1.3), sent only when it ignores a `[model] effort` line the
/// selected model does not take, replaces that line: its effort, or none (null), as with no line. Absent: as written.
pub fn apply_root_model(cfg: &mut KernelCfg, m: Option<&init_proto::root_link::RootModel>) {
    if let Some(m) = m {
        cfg.model.effort = m.effort.clone();
    }
}

/// Defaults with `[sandbox]` resolved from the environment the Root gave the kernel.
pub fn defaults() -> KernelCfg {
    KernelCfg {
        sandbox: SandboxPaths {
            toolchain: PathBuf::new(),
            devdir: PathBuf::from(if cfg!(target_os = "linux") { "/usr" } else { "/Library/Developer/CommandLineTools" }),
            home_real: crate::sys::passwd_home().unwrap_or_default(),
            sdkroot: if cfg!(target_os = "macos") { std::env::var_os("SDKROOT").map(PathBuf::from) } else { None },
        },
        ..KernelCfg::default()
    }
}

/// Parse config text.
pub fn parse(text: &str) -> Result<KernelCfg, Vec<CfgError>> {
    let table: toml::Table = toml::from_str(text).map_err(|e| vec![CfgError { key: "config.toml".into(), message: e.to_string().replace('\n', " ") }])?;
    let mut errs = Vec::new();
    let mut cfg = defaults();
    let err = |errs: &mut Vec<CfgError>, key: &str, m: &str| errs.push(CfgError { key: key.into(), message: m.into() });

    cfg.test_mode = match table.get("proxy").and_then(|p| p.get("test_mode")) {
        None => false,
        Some(toml::Value::Boolean(b)) => *b,
        Some(_) => {
            err(&mut errs, "proxy.test_mode", "must be a boolean");
            false
        }
    };

    if let Some(m) = table.get("model") {
        let Some(m) = m.as_table() else {
            err(&mut errs, "model", "must be a table");
            return Err(errs);
        };
        if let Some(v) = m.get("provider") {
            match v.as_str() {
                Some(s) => cfg.model.provider = s.into(),
                None => err(&mut errs, "model.provider", "must be a string"),
            }
        }
        if let Some(v) = m.get("id") {
            match v.as_str() {
                Some(s) => cfg.model.id = s.into(),
                None => err(&mut errs, "model.id", "must be a string"),
            }
        }
        if let Some(v) = m.get("descriptor") {
            match v.clone().try_into::<init_proto::files::ModelDescriptor>() {
                Ok(d) => match d.validate() {
                    Ok(()) => {
                        cfg.model.context_window = u64::from(d.context_window);
                        cfg.model.max_output = u64::from(d.max_output);
                        cfg.model.descriptor = Some(d);
                    }
                    Err(message) => err(&mut errs, "model.descriptor", message),
                },
                Err(_) => err(&mut errs, "model.descriptor", "invalid typed descriptor"),
            }
        }
        if let Some(v) = m.get("effort") {
            match v.as_str() {
                Some(s) => cfg.model.effort = Some(s.into()),
                None => err(&mut errs, "model.effort", "must be a string"),
            }
        }
    }

    if let Some(sb) = table.get("sandbox").and_then(|v| v.as_table()) {
        for (k, slot) in [("toolchain", 0), ("developer_dir", 1), ("sdkroot", 2)] {
            if let Some(v) = sb.get(k) {
                match v.as_str() {
                    Some(s) if s.starts_with('/') => match slot {
                        0 => cfg.sandbox.toolchain = s.into(),
                        1 => cfg.sandbox.devdir = s.into(),
                        _ => cfg.sandbox.sdkroot = Some(s.into()),
                    },
                    _ => err(&mut errs, &format!("sandbox.{k}"), "must be an absolute path"),
                }
            }
        }
    }

    if let Some(sv) = table.get("supervise") {
        let Some(sv) = sv.as_table() else {
            err(&mut errs, "supervise", "must be a table");
            return Err(errs);
        };
        parse_supervise(sv, cfg.test_mode, &mut cfg.supervise, &mut errs);
    }
    if errs.is_empty() { Ok(cfg) } else { Err(errs) }
}

fn parse_supervise(t: &toml::Table, test_mode: bool, c: &mut SuperviseCfg, errs: &mut Vec<CfgError>) {
    let mut int = |key: &str, v: &toml::Value, min: u64, max: u64| -> Option<u64> {
        match v.as_integer() {
            Some(i) if i >= 0 && (i as u64) >= min && (i as u64) <= max => Some(i as u64),
            Some(_) => {
                errs.push(CfgError { key: format!("supervise.{key}"), message: format!("must be an integer in {min}..={max}") });
                None
            }
            None => {
                errs.push(CfgError { key: format!("supervise.{key}"), message: "must be an integer".into() });
                None
            }
        }
    };
    let mut disk_gib: (Option<u64>, Option<u64>) = (None, None);
    let mut disk_mib: (Option<u64>, Option<u64>) = (None, None);
    let mut later: Vec<CfgError> = Vec::new();
    for (k, v) in t {
        macro_rules! set {
            ($field:ident, $min:expr, $max:expr) => {
                if let Some(x) = int(k, v, $min, $max) {
                    c.$field = x as _;
                }
            };
        }
        match k.as_str() {
            "ready_timeout_s" => set!(ready_timeout_s, 1, 86_400),
            "settle_s" => set!(settle_s, 0, 3600),
            "probe_window_s" => set!(probe_window_s, 0, 3600),
            "probation_s" => set!(probation_s, 0, 86_400),
            "heartbeat_stale_s" => set!(heartbeat_stale_s, 1, 86_400),
            "pause_timeout_s" => set!(pause_timeout_s, 1, 86_400),
            "rollback_max_defer_s" => set!(rollback_max_defer_s, 0, 86_400),
            "exit_grace_s" => set!(exit_grace_s, 1, 3600),
            "backoff_initial_ms" => set!(backoff_initial_ms, 1, 3_600_000),
            "backoff_max_ms" => set!(backoff_max_ms, 1, 86_400_000),
            "backoff_reset_after_s" => set!(backoff_reset_after_s, 1, 86_400),
            "crash_window_s" => set!(crash_window_s, 1, 86_400),
            "crash_limit" => set!(crash_limit, 1, 1000),
            "safe_crash_limit" => set!(safe_crash_limit, 1, 1000),
            "max_provisional_depth" => set!(max_provisional_depth, 1, 100),
            "build_timeout_cold_s" => set!(build_timeout_cold_s, 1, 86_400),
            "build_timeout_warm_s" => set!(build_timeout_warm_s, 1, 86_400),
            "kupgrade_build_timeout_s" => set!(kupgrade_build_timeout_s, 1, 86_400),
            "deps_cache_keys" => set!(deps_cache_keys, 1, 100),
            "build_jobs" => set!(build_jobs, 0, 256),
            "deps_prewarm" => match v.as_bool() {
                Some(b) => c.deps_prewarm = b,
                None => later.push(CfgError { key: "supervise.deps_prewarm".into(), message: "must be true or false".into() }),
            },
            "max_concurrent_probes" => set!(max_concurrent_probes, 1, 64),
            "config_error_exits" => set!(config_error_exits, 1, 100),
            "replay_frames" => set!(replay_frames, 0, 1_000_000),
            "replay_bytes" => set!(replay_bytes, 0, 1 << 30),
            "root_request_timeout_ms" => set!(root_request_timeout_ms, 1, 600_000),
            "ledger_refresh_s" => set!(ledger_refresh_s, 1, 86_400),
            "git" => match v.as_str() {
                Some(s) if s.starts_with('/') => c.git = s.into(),
                _ => later.push(CfgError { key: "supervise.git".into(), message: "must be an absolute path".into() }),
            },
            "notify_cmd" => later.push(CfgError { key: "supervise.notify_cmd".into(), message: "removed: alerts go through the Root (root/root.md X4)".into() }),
            "disk" => {
                let Some(d) = v.as_table() else {
                    later.push(CfgError { key: "supervise.disk".into(), message: "must be a table".into() });
                    continue;
                };
                for (dk, dv) in d {
                    let key = format!("disk.{dk}");
                    match dk.as_str() {
                        "min_free_build_gib" => disk_gib.0 = int(&key, dv, 0, 100_000),
                        "min_free_run_gib" => disk_gib.1 = int(&key, dv, 0, 100_000),
                        "min_free_build_mib" | "min_free_run_mib" if !test_mode => {
                            later.push(CfgError { key: format!("supervise.{key}"), message: "`_mib` thresholds are allowed only with proxy.test_mode = true (kernel/config.md §3.1)".into() })
                        }
                        "min_free_build_mib" => disk_mib.0 = int(&key, dv, 0, 100_000_000),
                        "min_free_run_mib" => disk_mib.1 = int(&key, dv, 0, 100_000_000),
                        _ => later.push(CfgError { key: format!("supervise.{key}"), message: "unknown key".into() }),
                    }
                }
            }
            "test_env" => {
                let key = |k: &str| format!("supervise.test_env.{k}");
                let Some(e) = v.as_table() else {
                    later.push(CfgError { key: "supervise.test_env".into(), message: "must be a table".into() });
                    continue;
                };
                if !test_mode {
                    later.push(CfgError { key: "supervise.test_env".into(), message: "allowed only with proxy.test_mode = true (kernel/config.md §4.8)".into() });
                    continue;
                }
                if e.len() > TEST_ENV_MAX {
                    later.push(CfgError { key: "supervise.test_env".into(), message: format!("at most {TEST_ENV_MAX} entries") });
                    continue;
                }
                for (ek, ev) in e {
                    match ev.as_str() {
                        _ if !test_env_key_ok(ek) => later.push(CfgError { key: key(ek), message: format!("the name must match ^INIT_TEST_[A-Z0-9_]+$ and be at most {TEST_ENV_KEY_MAX} bytes") }),
                        Some(s) if s.len() <= TEST_ENV_VALUE_MAX && !s.contains('\0') => {
                            c.test_env.insert(ek.clone(), s.to_string());
                        }
                        _ => later.push(CfgError { key: key(ek), message: format!("must be a string of at most {TEST_ENV_VALUE_MAX} bytes") }),
                    }
                }
            }
            "fleet" => {
                let Some(f) = v.as_table() else {
                    later.push(CfgError { key: "supervise.fleet".into(), message: "must be a table".into() });
                    continue;
                };
                for (fk, fv) in f {
                    let key = format!("fleet.{fk}");
                    match fk.as_str() {
                        "member_crash_limit" => {
                            if let Some(x) = int(&key, fv, 1, 1000) {
                                c.member_crash_limit = x as u32;
                            }
                        }
                        "member_idle_stop_s" => {
                            if let Some(x) = int(&key, fv, 1, 86_400 * 30) {
                                c.member_idle_stop_s = x;
                            }
                        }
                        "member_keep_days" => {
                            if let Some(x) = int(&key, fv, 0, 3650) {
                                c.member_keep_days = x;
                            }
                        }
                        "default_share_musd_day" => {
                            if let Some(x) = int(&key, fv, 0, u32::MAX as u64) {
                                c.default_share_musd_day = x;
                            }
                        }
                        _ => later.push(CfgError { key: format!("supervise.{key}"), message: "unknown key".into() }),
                    }
                }
            }
            _ => later.push(CfgError { key: format!("supervise.{k}"), message: "unknown key".into() }),
        }
    }
    if let Some(g) = disk_gib.0 {
        c.min_free_build_bytes = g * GIB;
    }
    if let Some(g) = disk_gib.1 {
        c.min_free_run_bytes = g * GIB;
    }
    if let Some(m) = disk_mib.0 {
        c.min_free_build_bytes = m * MIB;
    }
    if let Some(m) = disk_mib.1 {
        c.min_free_run_bytes = m * MIB;
    }
    errs.extend(later);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Providers v2 §4.3: `model.json`'s grammar, and what a selection keeps of `[model]`.
    #[test]
    fn model_json_selection() {
        let ok = br#"{"effort":"high","model":"claude-sonnet-5-5","provider":"anthropic","selected_at":"2026-11-03T00:00:00Z","v":1}"#;
        let s = Selected::parse(ok).unwrap();
        assert_eq!((s.provider.as_str(), s.model.as_str(), s.effort.as_deref()), ("anthropic", "claude-sonnet-5-5", Some("high")));
        for bad in [
            &br#"{"model":"m","provider":"p","v":2}"#[..],
            br#"{"model":"m","provider":"P","v":1}"#,
            br#"{"model":"a b","provider":"p","v":1}"#,
            br#"{"model":"m","provider":"p","effort":"turbo","v":1}"#,
            br#"{"provider":"p","v":1}"#,
            b"not json",
        ] {
            assert!(Selected::parse(bad).is_none(), "{}", String::from_utf8_lossy(bad));
        }
        assert!(Selected::parse(br#"{"model":"openrouter/anthropic/claude:x","provider":"openrouter","v":1}"#).is_some(), "gateway ids");
        let configured = ModelCfg { descriptor: None, provider: "anthropic".into(), id: "claude-sonnet-5-5".into(), effort: Some("max".into()), context_window: 200_000, max_output: 64_000 };
        // The configured model itself keeps its limits; another model has none from `[model]`.
        assert_eq!(s.apply(&configured), ModelCfg { effort: Some("high".into()), ..configured.clone() });
        // v0.6.0 (INT-B): nor its effort. A selection without one (a row with no effort values) ran `[model]`'s "max",
        // a level of another model; it runs none, so the body takes the selected model's catalog default
        let other = Selected { provider: "deepseek".into(), model: "deepseek-flash".into(), effort: None };
        assert_eq!(other.apply(&configured), ModelCfg { descriptor: None, provider: "deepseek".into(), id: "deepseek-flash".into(), effort: None, context_window: 0, max_output: 0 });
        let chosen = Selected { effort: Some("low".into()), ..other };
        assert_eq!(chosen.apply(&configured).effort.as_deref(), Some("low"));
        // the configured model selected without an effort keeps its line (which the Root's hello has already checked)
        let same = Selected { effort: None, ..s };
        assert_eq!(same.apply(&configured), configured);
    }

    #[test]
    fn platform_sandbox_defaults_keep_absolute_developer_dir() {
        let paths = defaults().sandbox;
        #[cfg(target_os = "linux")]
        { assert_eq!(paths.devdir, PathBuf::from("/usr")); assert!(paths.sdkroot.is_none()); }
        #[cfg(target_os = "macos")]
        assert_eq!(paths.devdir, PathBuf::from("/Library/Developer/CommandLineTools"));
        assert!(paths.devdir.is_absolute());
        assert!(parse("[sandbox]\ndeveloper_dir = \"\"\n").unwrap_err().iter()
            .any(|error| error.key == "sandbox.developer_dir"));
        assert_eq!(parse("[sandbox]\ndeveloper_dir = \"/usr\"\n").unwrap().sandbox.devdir, PathBuf::from("/usr"));
    }

    #[test]
    fn explicit_model_descriptor_round_trips_and_rejects_invalid_limits() {
        let text = r#"[model]
provider = "local"
id = "org/custom"
[model.descriptor]
api = "chat_completions"
context_window = 131072
max_output = 32768
default_max_tokens = 8192
request_max_tokens = 4096
"#;
        let model = parse(text).unwrap().model;
        assert_eq!(model.context_window, 131072);
        assert_eq!(model.max_output, 32768);
        assert_eq!(model.descriptor.unwrap().request_max_tokens, 4096);
        assert!(parse(&text.replace("request_max_tokens = 4096", "request_max_tokens = 0")).is_err());
        assert!(parse(&format!("{text}images = true\n")).is_err());
    }

    #[test]
    fn the_roots_model_block_replaces_the_effort_line() {
        use init_proto::root_link::RootModel;
        let text = "[model]\nprovider = \"deepseek\"\nid = \"deepseek-flash\"\neffort = \"medium\"\n";
        let mut c = parse(text).unwrap();
        apply_root_model(&mut c, None);
        assert_eq!(c, parse(text).unwrap(), "no block: the config as written");
        apply_root_model(&mut c, Some(&RootModel { effort: Some("high".into()) }));
        assert_eq!(c.model.effort.as_deref(), Some("high"));
        apply_root_model(&mut c, Some(&RootModel { effort: None }));
        assert_eq!(c.model.effort, None, "null: no effort, as with no line");
        assert_eq!((c.model.provider.as_str(), c.model.id.as_str()), ("deepseek", "deepseek-flash"), "only the effort");
        let mut v = serde_json::json!({"model": {"effort": null},
            "boot": {"cause": null, "kstate": null, "level": 0, "mode": "normal", "panic": null, "reason": "cold",
                "tuple": {"audited": null, "current": null, "lkg": null, "settled": null, "twin": null},
                "tuple_body": {"binary": "", "ext": {"components": [], "set": null}, "sha": ""},
                "tuple_kernel": {"built_from": "", "init_kernel": "", "initctl": "", "source": "maintainer", "version": "0.6.0"}},
            "charter_sha256": "", "ladder": {"cap": 0, "evolution_share_max_permille": null, "level": 0},
            "limits": {"hb_interval_s": 5, "max_instances": 12, "parallel_bodies": 1}, "paths": {"egress_sock": "/r/run/egress.sock"},
            "root": {"proto": 1, "version": "0.6.0"}});
        let block = |v: &serde_json::Value| serde_json::from_value::<init_proto::root_link::BootBlock>(v.clone()).unwrap().model;
        assert_eq!(block(&v), Some(RootModel { effort: None }), "the Root's null: a block with no effort");
        v["model"]["effort"] = "high".into();
        assert_eq!(block(&v), Some(RootModel { effort: Some("high".into()) }));
        v.as_object_mut().unwrap().remove("model");
        assert_eq!(block(&v), None, "an older Root, or a line the model takes: no block");
    }

    #[test]
    fn defaults_and_backoff() {
        let c = SuperviseCfg::default();
        let seq: Vec<u64> = (1..=9).map(|n| c.backoff(n).as_secs()).collect();
        assert_eq!(seq, [1, 2, 4, 8, 16, 32, 60, 60, 60], "SV-2");
        assert_eq!(c.backoff(200).as_secs(), 60);
    }

    #[test]
    fn parse_supervise_and_test_mode_rule() {
        let ok = parse("[proxy]\ntest_mode = true\n[supervise]\nready_timeout_s = 2\nbackoff_initial_ms = 50\n[supervise.disk]\nmin_free_run_mib = 16\n[model]\nprovider = \"mock\"\nid = \"m\"\n[gate]\nx = 1\n").unwrap();
        assert_eq!(ok.supervise.ready_timeout_s, 2);
        assert_eq!(ok.supervise.min_free_run_bytes, 16 * MIB);
        assert_eq!(ok.model.id, "m");
        assert!(ok.test_mode);
        let e = parse("[supervise.disk]\nmin_free_run_mib = 16\n").unwrap_err();
        assert!(e[0].message.contains("test_mode"), "C-10");
        let e = parse("[supervise]\nnotify_cmd = []\nbogus = 1\nready_timeout_s = \"x\"\n").unwrap_err();
        assert_eq!(e.len(), 3);
        assert!(parse("not toml = = =").is_err());
    }

    const TM: &str = "[proxy]\ntest_mode = true\n";

    /// `[supervise.test_env]` (providers-v2 PV-19): accepted in test mode, and absent means empty.
    #[test]
    fn test_env_is_read_in_test_mode() {
        let c = parse(&format!("{TM}[supervise.test_env]\nINIT_TEST_API = \"messages\"\nINIT_TEST_FORCE_EPOCH = \"3\"\n")).unwrap();
        let want: Vec<(&str, &str)> = vec![("INIT_TEST_API", "messages"), ("INIT_TEST_FORCE_EPOCH", "3")];
        assert_eq!(c.supervise.test_env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>(), want);
        assert!(parse(TM).unwrap().supervise.test_env.is_empty());
        assert!(parse("").unwrap().supervise.test_env.is_empty());
        assert!(parse(&format!("{TM}[supervise.test_env]\n")).unwrap().supervise.test_env.is_empty());
    }

    fn test_env_err(text: &str) -> CfgError {
        let mut e = parse(text).unwrap_err();
        assert_eq!(e.len(), 1, "{e:?}");
        e.remove(0)
    }

    /// Outside test mode the table is a validation error (exit 78), whatever it holds: no config
    /// of a normal install can put a variable into a body's environment.
    #[test]
    fn test_env_needs_test_mode() {
        for text in [
            "[supervise.test_env]\nINIT_TEST_API = \"messages\"\n",
            "[proxy]\ntest_mode = false\n[supervise.test_env]\nINIT_TEST_API = \"messages\"\n",
            "[supervise.test_env]\n",
        ] {
            let e = test_env_err(text);
            assert_eq!(e.key, "supervise.test_env", "{text}");
            assert!(e.message.contains("proxy.test_mode = true"), "{e}");
        }
    }

    /// Only `INIT_TEST_<NAME>` names: never `PATH`, `HOME`, `INIT_HOME`, a key variable, plain
    /// `INIT_TEST`, a lower-case or over-long name.
    #[test]
    fn test_env_names_are_init_test_only() {
        let long = format!("INIT_TEST_{}", "A".repeat(TEST_ENV_KEY_MAX - 9));
        assert_eq!(long.len(), TEST_ENV_KEY_MAX + 1);
        for bad in ["PATH", "HOME", "INIT_HOME", "INIT_TEST", "INIT_TEST_", "DEEPSEEK_API_KEY", "INIT_TEST_api", "INIT_TESTX", "INIT_ROOT_HOME", "INIT_TEST_A-B", long.as_str()] {
            let e = test_env_err(&format!("{TM}[supervise.test_env]\n\"{bad}\" = \"x\"\n"));
            assert_eq!(e.key, format!("supervise.test_env.{bad}"));
            assert!(e.message.contains("INIT_TEST_[A-Z0-9_]+"), "{e}");
            assert!(!test_env_key_ok(bad), "{bad}");
        }
        let fits = format!("INIT_TEST_{}", "A".repeat(TEST_ENV_KEY_MAX - 10));
        assert!(test_env_key_ok(&fits) && test_env_key_ok("INIT_TEST_API") && test_env_key_ok("INIT_TEST_X_9"));
    }

    /// Values are strings of at most 256 bytes.
    #[test]
    fn test_env_values_are_bounded_strings() {
        let at = "v".repeat(TEST_ENV_VALUE_MAX);
        let c = parse(&format!("{TM}[supervise.test_env]\nINIT_TEST_A = \"{at}\"\n")).unwrap();
        assert_eq!(c.supervise.test_env["INIT_TEST_A"].len(), TEST_ENV_VALUE_MAX);
        for bad in [format!("\"{at}v\""), "3".to_string(), "true".to_string(), "[\"a\"]".to_string(), "\"a\\u0000b\"".to_string()] {
            let e = test_env_err(&format!("{TM}[supervise.test_env]\nINIT_TEST_A = {bad}\n"));
            assert_eq!(e.key, "supervise.test_env.INIT_TEST_A", "{bad}");
            assert!(e.message.contains("string of at most 256"), "{e}");
        }
        assert_eq!(test_env_err(&format!("{TM}[supervise]\ntest_env = 1\n")).message, "must be a table");
    }

    /// At most 16 entries.
    #[test]
    fn test_env_has_at_most_16_entries() {
        let table = |n: usize| (0..n).map(|i| format!("INIT_TEST_V{i} = \"x\"\n")).collect::<String>();
        let c = parse(&format!("{TM}[supervise.test_env]\n{}", table(TEST_ENV_MAX))).unwrap();
        assert_eq!(c.supervise.test_env.len(), TEST_ENV_MAX);
        let e = test_env_err(&format!("{TM}[supervise.test_env]\n{}", table(TEST_ENV_MAX + 1)));
        assert_eq!((e.key.as_str(), e.message.as_str()), ("supervise.test_env", "at most 16 entries"));
    }
}
