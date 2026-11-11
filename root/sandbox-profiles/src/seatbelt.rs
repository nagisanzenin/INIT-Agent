//! macOS: the SBPL texts compiled into `init-root` and the Root's composition of them
//! (root/root.md §3.3.1):
//!
//! ```text
//! profile(id) = PRELUDE + SECTION(id) + ROOT_ALLOWS + ZONE_TAIL      (the tail is deny-only and always last)
//! profile(live body, full access) = PRELUDE + SECTION(body) + ROOT_ALLOWS + ZONE_TAIL_FULL     (ADR-012)
//! profile(kind sealed) = PRELUDE + SEALED_TAIL                       (root/root.md §3.3.6)
//! ```
//!
//! The texts under `profiles/` are verbatim copies of the docs' code blocks; `tests/doc_drift.rs`
//! fails if they drift. Values only ever travel as `-D<NAME>=<value>`; nothing is spliced into text.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::ProfileId;
use crate::access::Grant;
use crate::params::ArgsError;

/// Absolute launcher path, never resolved through `PATH` (kernel/sandbox.md §3.7).
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// kernel/sandbox.md §3.3.1 sections 1–4, identical for every profile.
pub const PRELUDE: &str = include_str!("../profiles/prelude.sb");
/// kernel/sandbox.md §3.3.1 sections 5–8.
pub const BODY_SECTION: &str = include_str!("../profiles/body.sb");
/// kernel/sandbox.md §3.4 (also `check`).
pub const BUILD_SECTION: &str = include_str!("../profiles/build.sb");
/// kernel/sandbox.md §3.5.
pub const GIT_READ_SECTION: &str = include_str!("../profiles/git-read.sb");
/// root/root.md §3.3.3.
pub const KERNEL_SECTION: &str = include_str!("../profiles/kernel.sb");
/// root/root.md §3.3.1 ROOT_ALLOWS, with `<i>` standing for the `extra_read` index, and the ADR-009 grant lines.
pub const ROOT_ALLOWS_TEMPLATE: &str = include_str!("../profiles/root-allows.template");
/// root/root.md §3.3.2, Z1–Z7 (Z2 per D9; Z2 and Z3 per ADR-009), with `<i>` standing for the deny-list index.
pub const ZONE_TAIL: &str = include_str!("../profiles/zone-tail.sb");
/// root/root.md §3.3.2a (ADR-012): the full-access tail, appended last instead of [`ZONE_TAIL`] for a full grant:
/// Z1, Z2, Z3a (with the full lists), Z4, Z5 and Z7; no Z3, Z3b or Z6.
pub const ZONE_TAIL_FULL: &str = include_str!("../profiles/zone-tail-full.sb");
/// root/root.md §3.3.6, the sealed text: instance kind `sealed` is PRELUDE + this, with no SECTION and
/// no ROOT_ALLOWS (root/sealed-eval.md §3.2, D5). `init-root`'s `sealed::run` renders it.
pub const SEALED_TAIL: &str = include_str!("../profiles/sealed-tail.sb");

/// root/root.md §3.3.1: at most 8 charter `sandbox.extra_read` entries.
pub const MAX_EXTRA_READ: usize = 8;
/// Tail Z2 (ADR-009): at most this many read deny entries (the built-in list and the charter's ≤ 32, each
/// possibly twice: the literal path and its resolution).
pub const MAX_DENY: usize = 128;
/// Tail Z8 (v0.6.0): at most this many folders above the protected paths (`Z_ANC_<i>`); far above any real layout
/// (about 20), and refused rather than cut short.
pub const MAX_ANC: usize = 1024;

/// SECTION(id). `check` is the `build` text with different parameters.
pub fn section(id: ProfileId) -> &'static str {
    match id {
        ProfileId::Kernel => KERNEL_SECTION,
        ProfileId::Body => BODY_SECTION,
        ProfileId::Build | ProfileId::Check => BUILD_SECTION,
        ProfileId::GitRead => GIT_READ_SECTION,
    }
}

/// A template as groups: a run of `;` comment lines and the rule lines that follow it.
fn groups(t: &str) -> Vec<(Vec<&str>, Vec<&str>)> {
    let mut out: Vec<(Vec<&str>, Vec<&str>)> = Vec::new();
    for l in t.lines() {
        let comment = l.trim_start().starts_with(';');
        match out.last_mut() {
            Some((c, rules)) if comment && rules.is_empty() => c.push(l),
            Some((_, rules)) if !comment => rules.push(l),
            _ => out.push(if comment { (vec![l], vec![]) } else { (vec![], vec![l]) }),
        }
    }
    out
}

/// How many entries each `<i>` list of a template has: `extra_read` (`Z_EXTRA_READ_<i>`), the read deny list
/// (`Z_DENY_<i>`), the write deny list (`Z_WDENY_<i>`) and (v0.6.0) the folders above the protected paths
/// (`Z_ANC_<i>`, [`ZoneLayout::ancestors`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub extra_read: usize,
    pub deny: usize,
    pub wdeny: usize,
    pub anc: usize,
}

/// Render a template group by group: a group whose rules hold `<i>` is repeated once per entry of its list
/// ([`Counts`]), with its comment only when the list is non-empty; a group naming `Z_FULL` only with a full grant
/// (ADR-012); a group naming `Z_HOME` only with a read grant; with `write_cond`, a group naming `Z_WRITE` only with
/// a write grant. Every other group is copied.
fn expand(t: &str, n: Counts, grant: &Grant, write_cond: bool) -> String {
    let uses = |rules: &[&str], p: &str| rules.iter().any(|l| l.split(';').next().unwrap_or("").contains(p));
    let mut out = String::new();
    for (comments, rules) in groups(t) {
        let n = if uses(&rules, "(param \"Z_EXTRA_READ_<i>\")") {
            n.extra_read
        } else if uses(&rules, "(param \"Z_DENY_<i>\")") {
            n.deny
        } else if uses(&rules, "(param \"Z_WDENY_<i>\")") {
            n.wdeny
        } else if uses(&rules, "(param \"Z_ANC_<i>\")") {
            n.anc
        } else if uses(&rules, "(param \"Z_FULL\")") {
            usize::from(grant.full)
        } else if uses(&rules, "(param \"Z_HOME\")") {
            usize::from(grant.read_home)
        } else if write_cond && uses(&rules, "(param \"Z_WRITE\")") {
            usize::from(grant.write.is_some())
        } else {
            1
        };
        if n == 0 {
            continue;
        }
        for l in comments {
            out.push_str(l);
            out.push('\n');
        }
        let indexed = rules.iter().any(|l| l.contains("<i>"));
        for i in 0..(if indexed { n } else { 1 }) {
            for l in &rules {
                out.push_str(&l.replace("<i>", &i.to_string()));
                out.push('\n');
            }
        }
    }
    out
}

/// ROOT_ALLOWS: the instance mark and the zone mark, then two lines per `extra_read` entry (only when the
/// list is non-empty, D9), then the ADR-009 grant lines the instance has (a body's only), then the ADR-012 full
/// group (the live body's, with a full grant).
pub fn root_allows(extra_read: usize, grant: &Grant) -> Result<String, ArgsError> {
    if extra_read > MAX_EXTRA_READ {
        return Err(ArgsError::new("V3", None, "more than 8 extra_read entries"));
    }
    Ok(expand(ROOT_ALLOWS_TEMPLATE, Counts { extra_read, ..Counts::default() }, grant, true))
}

/// The bounds of the tails' `<i>` lists: read and write deny entries, and the folders above the protected paths.
fn tail_bounds(deny: usize, wdeny: usize, anc: usize) -> Result<(), ArgsError> {
    if deny > MAX_DENY || wdeny > MAX_DENY {
        return Err(ArgsError::new("V3", None, "more than 128 read or write deny entries"));
    }
    if anc > MAX_ANC {
        return Err(ArgsError::new("V3", None, "more than 1024 folders above the protected paths"));
    }
    Ok(())
}

/// The zone tail with one Z2 line per read deny entry, one Z3a line per write deny entry (ADR-009) and two Z8 lines per
/// folder above a protected path (v0.6.0).
pub fn zone_tail(deny: usize, wdeny: usize, anc: usize) -> Result<String, ArgsError> {
    tail_bounds(deny, wdeny, anc)?;
    Ok(expand(ZONE_TAIL, Counts { deny, wdeny, anc, ..Counts::default() }, &Grant::default(), false))
}

/// ADR-012: the full-access tail with one Z2 line per full read deny entry, one Z3a line per full write deny entry and
/// two Z8 lines per folder above a protected path (v0.6.0).
pub fn zone_tail_full(deny: usize, wdeny: usize, anc: usize) -> Result<String, ArgsError> {
    tail_bounds(deny, wdeny, anc)?;
    Ok(expand(ZONE_TAIL_FULL, Counts { deny, wdeny, anc, ..Counts::default() }, &Grant::default(), false))
}

/// The tail for `grant`: the full tail for a full grant (ADR-012), else the zone tail. A full grant carries no other grant.
fn tail_for(n: Counts, grant: &Grant) -> Result<String, ArgsError> {
    if grant.full {
        if grant.read_home || grant.write.is_some() {
            return Err(ArgsError::new("V5", None, "a full grant carries no home read or write grant"));
        }
        return zone_tail_full(n.deny, n.wdeny, n.anc);
    }
    zone_tail(n.deny, n.wdeny, n.anc)
}

/// The full text of profile `id`: PRELUDE + SECTION(id) + ROOT_ALLOWS + the tail (the full tail for a full grant).
/// Only `body` takes a grant.
pub fn render(id: ProfileId, n: Counts, grant: &Grant) -> Result<String, ArgsError> {
    if id != ProfileId::Body && *grant != Grant::default() {
        return Err(ArgsError::new("V5", None, format!("profile {:?} takes no ADR-009 grant", id.wire())));
    }
    Ok([PRELUDE, section(id), &root_allows(n.extra_read, grant)?, &tail_for(n, grant)?].concat())
}

/// The full text of instance kind `sealed` (root/root.md §3.3.1): PRELUDE + SEALED_TAIL.
pub fn render_sealed() -> String {
    [PRELUDE, SEALED_TAIL].concat()
}

/// ROOT_ALLOWS + ZONE_TAIL over an arbitrary inner text (root/root.md RR-1: the tail over
/// `(version 1)(allow default)`, the worst possible inner profile).
pub fn render_over(inner: &str, n: Counts, grant: &Grant) -> Result<String, ArgsError> {
    Ok([inner, &root_allows(n.extra_read, grant)?, &tail_for(n, grant)?].concat())
}

/// Every `(param "NAME")` a text references, ignoring `;` comments.
pub fn referenced_params(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let code = line.split(';').next().unwrap_or("");
        let mut rest = code;
        while let Some(at) = rest.find("(param \"") {
            rest = &rest[at + 8..];
            if let Some(end) = rest.find('"') {
                out.insert(rest[..end].to_owned());
                rest = &rest[end..];
            }
        }
    }
    out
}

/// The Root's own paths, chosen at install, plus the charter's `extra_read`. All canonical.
#[derive(Clone, Debug, Default)]
pub struct ZoneLayout {
    pub root_home: PathBuf,
    pub init_home: PathBuf,
    /// The Root's service file (`~/Library/LaunchAgents/dev.init.root.plist`), tail Z2; its directory is
    /// write-denied too.
    pub root_svc: PathBuf,
    pub extra_read: Vec<PathBuf>,
    /// The owner's home, canonical (`Z_HOME` of a read grant; ADR-009).
    pub home: PathBuf,
    /// The read deny list (`Z_DENY_<i>`, tail Z2; [`crate::access::read_deny`], or for a full grant
    /// [`crate::access::full_read_deny`]).
    pub read_deny: Vec<PathBuf>,
    /// The write deny list (`Z_WDENY_<i>`, tail Z3a; [`crate::access::write_deny`], or for a full grant
    /// [`crate::access::full_write_deny`]).
    pub write_deny: Vec<PathBuf>,
}

impl ZoneLayout {
    /// The lengths of this layout's `<i>` lists.
    pub fn counts(&self) -> Counts {
        Counts { extra_read: self.extra_read.len(), deny: self.read_deny.len(), wdeny: self.write_deny.len(), anc: self.ancestors().len() }
    }

    /// v0.6.0 (the `Z_ANC` dedup; REL-055 round 3): every folder above a protected path, up to `/`, once each, outer
    /// to inner: the tails' Z8 pins each with one literal (`Z_ANC_<i>`) instead of one `path-ancestors` line per path,
    /// which compiled to about 330 filters over 21 folders. The protected paths are ROOT_HOME, the service file,
    /// INIT_HOME, `lineage/kernel.git`, `run/mark` and every read and write deny entry: the same set for both tails.
    pub fn ancestors(&self) -> Vec<PathBuf> {
        let i = &self.init_home;
        let fixed = [self.root_home.clone(), self.root_svc.clone(), i.clone(), i.join("lineage/kernel.git"), self.marks_dir()];
        let mut out: Vec<PathBuf> = Vec::new();
        for p in fixed.iter().chain(&self.read_deny).chain(&self.write_deny) {
            for a in p.ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()) {
                if !out.iter().any(|o| o == a) {
                    out.push(a.to_path_buf());
                }
            }
        }
        out.sort_by(|a, b| a.components().count().cmp(&b.components().count()).then_with(|| a.cmp(b)));
        out
    }
    pub fn marks_dir(&self) -> PathBuf {
        self.init_home.join("run/mark")
    }
    pub fn mark_path(&self, instance: &str) -> PathBuf {
        self.marks_dir().join(instance)
    }
    /// The sibling decoy every instance is denied (sweep condition c, root/root.md §3.5.4).
    pub fn decoy(&self) -> PathBuf {
        self.marks_dir().join("decoy")
    }
    pub fn zone_mark(&self) -> PathBuf {
        self.init_home.join("run/zone-mark")
    }
    /// `ROOT_HOME/run/canary`, denied to every instance by Z1.
    pub fn canary(&self) -> PathBuf {
        self.root_home.join("run/canary")
    }
    pub fn egress_sock(&self) -> PathBuf {
        self.root_home.join("run/egress.sock")
    }
    pub fn owner_sock(&self) -> PathBuf {
        self.root_home.join("run/owner.sock")
    }
    /// The G0 build slot's `OUT` (kernel/sandbox.md §3.4): the only place outside `RUN` and `PROBE`
    /// where the `kernel` profile binds and connects Unix sockets (root/root.md §3.3.3 section 6a).
    pub fn slot_out(&self) -> PathBuf {
        self.init_home.join("cache/build/slot/out")
    }

    /// The tail's and ROOT_ALLOWS' parameters (root/root.md §3.3.2 table) for an instance whose
    /// mark is `mark` and whose ADR-009 grant is `grant`. A full grant (ADR-012) has `Z_FULL` = `/` and no
    /// `Z_WRITE` or `Z_EGRESS_SOCK`, which only the zone tail's Z3 and Z6 use.
    pub fn zone_params(&self, mark: &Path, grant: &Grant) -> BTreeMap<String, String> {
        let i = &self.init_home;
        let mut m = BTreeMap::new();
        let mut put = |k: &str, v: &Path| {
            m.insert(k.to_owned(), path_str(v));
        };
        put("Z_ROOT_HOME", &self.root_home);
        put("Z_ROOT_SVC", &self.root_svc);
        put("Z_ROOT_SVC_DIR", self.root_svc.parent().unwrap_or(&self.root_svc));
        if grant.full {
            put("Z_FULL", Path::new("/"));
        } else {
            put("Z_WRITE", grant.write.as_deref().unwrap_or(i));
            put("Z_EGRESS_SOCK", &self.egress_sock());
        }
        if grant.read_home {
            put("Z_HOME", &self.home);
        }
        for (n, p) in self.read_deny.iter().enumerate() {
            put(&format!("Z_DENY_{n}"), p);
        }
        for (n, p) in self.write_deny.iter().enumerate() {
            put(&format!("Z_WDENY_{n}"), p);
        }
        for (n, p) in self.ancestors().iter().enumerate() {
            put(&format!("Z_ANC_{n}"), p);
        }
        put("Z_INIT_HOME", i);
        put("Z_RUN", &i.join("run"));
        put("Z_KERNEL", &i.join("kernel"));
        put("Z_PUB", &i.join("root"));
        put("Z_KGIT", &i.join("lineage/kernel.git"));
        put("Z_MARKS", &self.marks_dir());
        put("Z_MARK", mark);
        put("Z_ZONE_MARK", &self.zone_mark());
        for (n, p) in self.extra_read.iter().enumerate() {
            put(&format!("Z_EXTRA_READ_{n}"), p);
        }
        m
    }

    /// The `kernel` profile's parameters, which the Root sets itself (root/root.md §3.3.3).
    pub fn kernel_profile_params(&self, toolchain: &Path, devdir: &Path, home_real: &Path) -> BTreeMap<String, String> {
        let i = &self.init_home;
        [
            ("INIT_HOME", i.clone()),
            ("RUN", i.join("run")),
            ("PROBE", i.join("probe")),
            ("MARKS", self.marks_dir()),
            ("EGRESS_SOCK", self.egress_sock()),
            ("SLOT_OUT", self.slot_out()),
            ("TOOLCHAIN", toolchain.to_path_buf()),
            ("DEVDIR", devdir.to_path_buf()),
            ("HOME_REAL", home_real.to_path_buf()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), path_str(&v)))
        .collect()
    }
}

/// A composed profile: its text and the complete parameter map, ready for `sandbox-exec`.
#[derive(Clone, Debug)]
pub struct Rendered {
    pub text: String,
    pub params: BTreeMap<String, String>,
}

impl Rendered {
    /// `["/usr/bin/sandbox-exec", "-p", text, "-DNAME=value"…]`. The caller appends `"--"`, the
    /// program and its arguments (root/root.md §3.3.1).
    pub fn sandbox_exec_argv(&self) -> Vec<OsString> {
        let mut v: Vec<OsString> = vec![SANDBOX_EXEC.into(), "-p".into(), self.text.clone().into()];
        v.extend(self.params.iter().map(|(k, val)| OsString::from(format!("-D{k}={val}"))));
        v
    }
}

/// Compose profile `id` for one instance. `given` are the kernel-supplied (already validated,
/// [`crate::params::validate_spawn_params`]) or Root-chosen parameters; this adds `MARK = Z_MARK`
/// and every `Z_*` (with the instance's ADR-009 `grant`, a body's only), then checks that the text's
/// parameters and the map agree exactly.
pub fn compose(id: ProfileId, given: &BTreeMap<String, String>, layout: &ZoneLayout, mark: &Path, grant: &Grant) -> Result<Rendered, ArgsError> {
    let text = render(id, layout.counts(), grant)?;
    finish(text, given, layout, mark, grant)
}

/// As [`compose`], over an arbitrary inner text (RR-1).
pub fn compose_over(inner: &str, given: &BTreeMap<String, String>, layout: &ZoneLayout, mark: &Path, grant: &Grant) -> Result<Rendered, ArgsError> {
    let text = render_over(inner, layout.counts(), grant)?;
    finish(text, given, layout, mark, grant)
}

fn finish(text: String, given: &BTreeMap<String, String>, layout: &ZoneLayout, mark: &Path, grant: &Grant) -> Result<Rendered, ArgsError> {
    let mut params = given.clone();
    let referenced = referenced_params(&text);
    let mut root_set = layout.zone_params(mark, grant);
    if referenced.contains("MARK") {
        root_set.insert("MARK".into(), path_str(mark));
    }
    for (k, v) in root_set {
        if params.insert(k.clone(), v).is_some() {
            return Err(ArgsError::new("V1", Some(&k), "set by the Root, not by the caller"));
        }
    }
    if let Some(missing) = referenced.iter().find(|n| !params.contains_key(*n)) {
        return Err(ArgsError::new("V1", Some(missing), "used by the profile and missing"));
    }
    if let Some(extra) = params.keys().find(|n| !referenced.contains(*n)) {
        return Err(ArgsError::new("V1", Some(extra), "not used by the profile"));
    }
    Ok(Rendered { text, params })
}

/// A new instance id: 12 hex digits from 6 bytes of `/dev/urandom` (root/root.md §3.5.1).
pub fn new_instance_id() -> io::Result<String> {
    let mut b = [0u8; 6];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Create an instance mark (or the decoy, the zone mark, the canary): empty, mode 0400,
/// `O_CREAT|O_EXCL|O_NOFOLLOW` (root/root.md §3.5.1).
pub fn create_mark(path: &Path) -> io::Result<()> {
    OpenOptions::new().write(true).create_new(true).mode(0o400).custom_flags(libc::O_NOFOLLOW).open(path).map(drop)
}

pub(crate) fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::kernel_params;

    #[test]
    fn composition_order_and_tail_last() {
        for id in ProfileId::ALL {
            let t = render(id, Counts { deny: 3, wdeny: 2, anc: 4, ..Counts::default() }, &Grant::default()).unwrap();
            assert!(t.starts_with("(version 1)\n"));
            assert!(t.ends_with(&zone_tail(3, 2, 4).unwrap()), "{id:?}: the zone tail must come last");
            let p = t.find(section(id)).unwrap();
            let r = t.find("; ---- R. init-root instance allows").unwrap();
            let z = t.find("; ==== Z. init-root zone tail").unwrap();
            assert!(PRELUDE.len() <= p && p < r && r < z);
        }
    }

    #[test]
    fn tail_is_deny_only() {
        let full = zone_tail_full(5, 4, 3).unwrap();
        for line in ZONE_TAIL.lines().chain(zone_tail(5, 4, 3).unwrap().lines()).chain(ZONE_TAIL_FULL.lines()).chain(full.lines()) {
            let code = line.split(';').next().unwrap().trim_start();
            assert!(!code.starts_with("(allow"), "allow in the tail: {line}");
            assert!(!code.contains("define"), "define in the tail: {line}");
        }
    }

    #[test]
    fn no_text_redefines_anything() {
        for t in [PRELUDE, BODY_SECTION, BUILD_SECTION, GIT_READ_SECTION, KERNEL_SECTION, ROOT_ALLOWS_TEMPLATE, ZONE_TAIL, ZONE_TAIL_FULL] {
            assert!(!t.contains("(define"), "SBPL is Scheme: a define could switch the tail off");
        }
    }

    /// kernel/sandbox.md §3.4 section 6: `build`/`check` may use Unix sockets under OUT and nothing
    /// else; no IP rule anywhere in the text.
    #[test]
    fn build_network_is_unix_under_out_only() {
        let net: Vec<&str> = BUILD_SECTION.lines().filter(|l| !l.starts_with(';') && (l.contains("network") || l.contains("system-socket"))).collect();
        assert_eq!(
            net,
            [
                "(allow system-socket (socket-domain AF_UNIX))",
                "(allow network-bind (local unix-socket (subpath (param \"OUT\"))))",
                "(allow network-outbound (remote unix-socket (subpath (param \"OUT\"))))",
            ]
        );
        for t in [BUILD_SECTION, KERNEL_SECTION] {
            assert!(!t.contains(" ip ") && !t.contains("(remote ip") && !t.contains("(local ip"), "no IP rule");
            assert!(!t.contains("network*"), "no blanket network rule");
        }
        // root/root.md §3.3.3 section 6a: the kernel's only new socket area is the slot's OUT.
        let k: Vec<&str> = KERNEL_SECTION.lines().filter(|l| l.contains("SLOT_OUT")).collect();
        assert_eq!(k.len(), 2);
        assert!(k.iter().all(|l| l.contains("unix-socket (subpath (param \"SLOT_OUT\"))")));
        let layout = layout();
        assert_eq!(layout.kernel_profile_params(Path::new("/t"), Path::new("/d"), Path::new("/h"))["SLOT_OUT"], "/h/.init/cache/build/slot/out");
    }

    fn layout() -> ZoneLayout {
        ZoneLayout {
            root_home: "/h/.init-root".into(),
            init_home: "/h/.init".into(),
            root_svc: "/h/Library/LaunchAgents/dev.init.root.plist".into(),
            extra_read: vec![],
            home: "/h".into(),
            read_deny: vec!["/h/.ssh".into(), "/h/.aws".into()],
            write_deny: vec!["/h/.zshrc".into()],
        }
    }

    #[test]
    fn root_allows_extra_read_lines() {
        let none = Grant::default();
        assert_eq!(root_allows(0, &none).unwrap().lines().count(), 2);
        let r = root_allows(2, &none).unwrap();
        assert!(r.contains("(param \"Z_EXTRA_READ_0\")") && r.contains("(param \"Z_EXTRA_READ_1\")"));
        assert!(!r.contains("<i>"));
        assert_eq!(r.lines().count(), 2 + 1 + 4);
        assert!(root_allows(9, &none).is_err());
    }

    /// ADR-009: the read line only with a read grant, the write lines only with a write grant; the
    /// template itself holds every line.
    #[test]
    fn root_allows_grant_lines() {
        let read = Grant { read_home: true, ..Grant::default() };
        let r = root_allows(0, &read).unwrap();
        assert_eq!(r.lines().count(), 2 + 2);
        assert!(r.contains("(subpath (param \"Z_HOME\"))") && !r.contains("Z_WRITE"));
        let both = Grant { read_home: true, write: Some("/h/p".into()), full: false };
        let r = root_allows(1, &both).unwrap();
        assert_eq!(r.lines().count(), 2 + 3 + 2 + 3);
        assert!(r.ends_with("(allow file-read-metadata (path-ancestors (param \"Z_WRITE\")))\n"));
        let one = Counts { extra_read: 1, ..Counts::default() };
        let every = Grant { full: true, ..both.clone() }; // expand() itself only selects groups
        assert_eq!(expand(ROOT_ALLOWS_TEMPLATE, one, &every, true).replace("_0\"", "_<i>\""), ROOT_ALLOWS_TEMPLATE);
        assert!(!r.contains("Z_FULL") && !r.contains("network*"), "no full group without a full grant");
        for l in r.lines().filter(|l| l.contains("Z_HOME") || l.contains("Z_WRITE")).filter(|l| !l.starts_with(';')) {
            assert!(l.contains("(require-not (subpath (param \"Z_INIT_HOME\")))") || l.contains("path-ancestors"), "{l}");
        }
    }

    /// ADR-009 tail Z2 and Z3a: one deny line per entry, the comment only when there is one; Z3 always names Z_WRITE;
    /// Z3b's git rule is fixed text. v0.6.0 (the Z_ANC dedup): the folders above the protected paths are pinned by two Z8
    /// lines per `Z_ANC` entry, and no tail line pins a path's ancestors any other way.
    #[test]
    fn tail_deny_lines() {
        let rules = |t: &str| t.lines().filter(|l| !l.starts_with(';')).count();
        let t0 = zone_tail(0, 0, 0).unwrap();
        assert!(!t0.contains("Z_DENY") && !t0.contains("read deny entry") && !t0.contains("Z_WDENY") && !t0.contains("Z3a") && !t0.contains("Z_ANC"));
        assert!(t0.contains("(subpath (param \"Z_WRITE\"))") && t0.contains("(regex #\"/\\.git/hooks(/|$)\")"));
        let t2 = zone_tail(2, 3, 4).unwrap();
        assert_eq!(rules(&t2), rules(&t0) + 2 + 3 + 2 * 4, "one rule per deny entry, two per folder above a protected path");
        assert!(t2.contains("(param \"Z_DENY_1\")") && t2.contains("(param \"Z_WDENY_2\")") && t2.contains("(param \"Z_ANC_3\")") && !t2.contains("<i>"));
        assert!(!t2.contains("path-ancestors"), "no per-path ancestor line is left in the tail");
        let pins: Vec<&str> = t2.lines().filter(|l| !l.starts_with(';') && l.contains("Z_ANC")).collect();
        assert_eq!(pins.len(), 2 * 4, "{pins:?}");
        assert!(pins.iter().all(|l| pinned(l)), "{pins:?}");
        for i in 0..4 {
            assert!(t2.contains(&format!("(deny file-write-unlink file-clone (literal (param \"Z_ANC_{i}\")))")), "{i}");
            assert!(t2.contains(&format!("(deny file-write-create (require-all (vnode-type SYMLINK) (literal (param \"Z_ANC_{i}\"))))")), "{i}");
        }
        let one = Counts { deny: 1, wdeny: 1, anc: 1, ..Counts::default() };
        assert_eq!(expand(ZONE_TAIL, one, &Grant::default(), false).replace("_0\"", "_<i>\""), ZONE_TAIL);
        assert!(zone_tail(MAX_DENY + 1, 0, 0).is_err() && zone_tail(0, MAX_DENY + 1, 0).is_err() && zone_tail(0, 0, MAX_ANC + 1).is_err());
    }

    /// v0.6.0 (the Z_ANC dedup): the Root's `Z_ANC_<i>` are the folders above every protected path (ROOT_HOME, the service
    /// file, INIT_HOME, lineage/kernel.git, run/mark, each deny entry), up to `/`, each once and outer to inner; the count
    /// is the text's, and a composed profile pins no folder twice.
    #[test]
    fn ancestors_are_pinned_once_each() {
        let l = layout();
        let a = l.ancestors();
        assert_eq!(a.iter().collect::<BTreeSet<_>>().len(), a.len(), "no folder twice: {a:?}");
        assert!(a.windows(2).all(|w| w[0].components().count() <= w[1].components().count()), "outer to inner: {a:?}");
        let fixed = [l.root_home.clone(), l.root_svc.clone(), l.init_home.clone(), l.init_home.join("lineage/kernel.git"), l.marks_dir()];
        for p in fixed.iter().chain(&l.read_deny).chain(&l.write_deny) {
            for up in p.ancestors().skip(1) {
                assert!(a.iter().any(|x| x == up), "{} (above {}) is not pinned", up.display(), p.display());
            }
        }
        let want: Vec<PathBuf> = ["/", "/h", "/h/.init", "/h/Library", "/h/.init/lineage", "/h/.init/run", "/h/Library/LaunchAgents"].iter().map(PathBuf::from).collect();
        assert_eq!(a, want);
        assert_eq!(l.counts().anc, a.len());
        let mark = Path::new("/h/.init/run/mark/abc");
        let body: BTreeMap<String, String> = kernel_params(ProfileId::Body).into_iter().map(|n| (n.to_owned(), "/h/.init/x".to_owned())).collect();
        for g in [Grant::default(), Grant { full: true, ..Grant::default() }] {
            let r = compose(ProfileId::Body, &body, &l, mark, &g).unwrap();
            let vals: Vec<&String> = (0..a.len()).map(|i| &r.params[&format!("Z_ANC_{i}")]).collect();
            assert_eq!(vals.iter().collect::<BTreeSet<_>>().len(), a.len(), "each Z_ANC value once");
            assert!(!r.params.contains_key(&format!("Z_ANC_{}", a.len())));
            let lines: Vec<&str> = r.text.lines().filter(|l| l.contains("Z_ANC")).filter(|l| !l.starts_with(';')).collect();
            assert_eq!(lines.len(), 2 * a.len());
            assert_eq!(lines.iter().collect::<BTreeSet<_>>().len(), lines.len(), "no duplicate ancestor line");
        }
    }

    #[test]
    fn only_body_takes_a_grant() {
        let g = Grant { read_home: true, ..Grant::default() };
        let full = Grant { full: true, ..Grant::default() };
        assert!(render(ProfileId::Body, Counts::default(), &g).is_ok());
        assert!(render(ProfileId::Body, Counts::default(), &full).is_ok());
        for id in [ProfileId::Kernel, ProfileId::Build, ProfileId::Check, ProfileId::GitRead] {
            assert_eq!(render(id, Counts::default(), &g).unwrap_err().rule, "V5");
            assert_eq!(render(id, Counts::default(), &full).unwrap_err().rule, "V5", "{id:?}: full access is a body's only");
        }
        for mixed in [Grant { read_home: true, ..full.clone() }, Grant { write: Some("/h/p".into()), ..full }] {
            assert_eq!(render(ProfileId::Body, Counts::default(), &mixed).unwrap_err().rule, "V5", "a full grant carries nothing else");
        }
    }

    /// The Root's parameters follow the grant: Z_HOME only with a read grant, Z_WRITE always (INIT_HOME
    /// without a write grant), one Z_DENY_<i> per entry; compose's exact-set check holds for each shape.
    #[test]
    fn grant_params_match_the_text() {
        let l = layout();
        let mark = Path::new("/h/.init/run/mark/abc");
        let body: BTreeMap<String, String> = kernel_params(ProfileId::Body).into_iter().map(|n| (n.to_owned(), "/h/.init/x".to_owned())).collect();
        for g in [Grant::default(), Grant { read_home: true, ..Grant::default() }, Grant { read_home: true, write: Some("/h/p".into()), full: false }] {
            let r = compose(ProfileId::Body, &body, &l, mark, &g).unwrap();
            assert_eq!(r.params.contains_key("Z_HOME"), g.read_home);
            assert_eq!(r.params["Z_WRITE"], g.write.as_ref().map_or("/h/.init".into(), |w| w.display().to_string()));
            assert_eq!((r.params["Z_DENY_0"].as_str(), r.params["Z_DENY_1"].as_str()), ("/h/.ssh", "/h/.aws"));
            assert_eq!(r.params["Z_ROOT_SVC_DIR"], "/h/Library/LaunchAgents");
            assert_eq!(r.params["Z_WDENY_0"], "/h/.zshrc");
        }
    }

    /// The kernel-supplied lists in `params` are exactly what the texts use, minus MARK and Z_*.
    #[test]
    fn param_lists_match_texts() {
        for id in ProfileId::ALL {
            let used: BTreeSet<String> = referenced_params(&render(id, Counts::default(), &Grant::default()).unwrap()).into_iter().filter(|n| n != "MARK" && !n.starts_with("Z_")).collect();
            let listed: BTreeSet<String> = kernel_params(id).into_iter().map(str::to_owned).collect();
            assert_eq!(used, listed, "{id:?}");
        }
    }

    /// ADR-012: the full tail keeps Z1 (with ROOT_HOME's sockets), Z2, Z3a, Z4, Z5 and Z7, has no Z3, Z3b or Z6,
    /// one line per entry; the full group is contiguous, the live body's alone, and never covers INIT_HOME.
    #[test]
    fn full_tail_and_group() {
        let t0 = zone_tail_full(0, 0, 0).unwrap();
        for z in ["; Z1.", "; Z2.", "; Z4.", "; Z5.", "; Z7."] {
            assert!(t0.contains(z), "{z}");
        }
        for gone in ["Z_WRITE", "Z_EGRESS_SOCK", "Z_HOME", ".git/hooks", "; Z3.", "; Z3b.", "; Z6.", "Z_DENY", "Z_WDENY", "Z_ANC"] {
            assert!(!t0.contains(gone), "{gone} in the full tail");
        }
        assert!(t0.contains("(deny network-outbound (remote unix-socket (subpath (param \"Z_ROOT_HOME\"))))"));
        let t = zone_tail_full(2, 3, 4).unwrap();
        let rules = |t: &str| t.lines().filter(|l| !l.starts_with(';')).count();
        assert_eq!(rules(&t), rules(&t0) + 2 + 3 + 2 * 4, "one rule per deny entry, two per folder above a protected path");
        assert!(t.contains("(param \"Z_DENY_1\")") && t.contains("(param \"Z_WDENY_2\")") && t.contains("(param \"Z_ANC_3\")") && !t.contains("<i>"));
        let one = Counts { deny: 1, wdeny: 1, anc: 1, ..Counts::default() };
        assert_eq!(expand(ZONE_TAIL_FULL, one, &Grant::default(), false).replace("_0\"", "_<i>\""), ZONE_TAIL_FULL);
        // the zone tail's Z1, Z2 (first lines), Z4, Z5 and Z7 rules are the full tail's, verbatim
        for rule in ZONE_TAIL.lines().filter(|l| !l.starts_with(';')) {
            let shared = ["Z_ROOT_HOME", "Z_ROOT_SVC", "Z_DENY_", "Z_WDENY_", "Z_ANC_", "Z_KERNEL", "Z_PUB", "Z_MARKS", "Z_KGIT", "Z_ZONE_MARK", "xpc-service", "same-sandbox", "(deny file-write* (literal (param \"Z_INIT_HOME\"))"];
            if shared.iter().any(|k| rule.contains(k)) && !rule.contains("Z_EGRESS_SOCK") && !rule.contains("require-not (require-any") {
                assert!(ZONE_TAIL_FULL.contains(rule), "missing from the full tail: {rule}");
            }
        }
        let full = Grant { full: true, ..Grant::default() };
        let r = root_allows(0, &full).unwrap();
        assert_eq!(r.lines().count(), 2 + 2 + 9);
        assert!(r.contains("(allow network*)") && r.contains("(global-name \"com.apple.trustd\")"));
        assert!(!r.contains("launchservicesd") && !r.contains("appleevents"), "no LaunchServices or AppleEvents: no `open` escape");
        let file = r.lines().find(|l| l.contains("Z_FULL")).unwrap();
        assert!(file.contains("(require-not (subpath (param \"Z_INIT_HOME\")))"), "{file}");
        let group = r.split_once("; ADR-012").unwrap().1;
        assert_eq!(group.lines().filter(|l| l.starts_with(';')).count(), 1, "the group's rules are contiguous: {group}");
        let b = render(ProfileId::Body, Counts { deny: 2, wdeny: 3, anc: 4, ..Counts::default() }, &full).unwrap();
        assert!(b.ends_with(&zone_tail_full(2, 3, 4).unwrap()), "the full tail comes last");
        assert!(!b.contains("; ==== Z. init-root zone tail (deny-only"), "never both tails");
    }

    /// v0.5.5: a pin line is one of the two forms, and nothing wider: no folder above a protected path is unlinked (moved,
    /// removed, swapped or replaced) or (v0.5.6) cloned, nor made a symlink. v0.6.0: each names one `Z_ANC` literal.
    fn pinned(l: &str) -> bool {
        let unlink = l.starts_with("(deny file-write-unlink file-clone (literal (param \"Z_ANC_") && l.ends_with("\")))");
        let symlink = l.starts_with("(deny file-write-create (require-all (vnode-type SYMLINK) (literal (param \"Z_ANC_") && l.ends_with("\"))))");
        unlink || symlink
    }

    /// v0.5.5 (REL-054 §7.5): Z8 pins the folders above every protected path of the full tail (v0.5.6: against clones
    /// too); v0.6.0: two lines per `Z_ANC` folder, and nothing wider.
    #[test]
    fn full_tail_pins_the_ancestors() {
        let t = zone_tail_full(2, 3, 4).unwrap();
        let pins: Vec<&str> = t.lines().filter(|l| !l.starts_with(';') && (l.contains("path-ancestors") || l.contains("Z_ANC"))).collect();
        assert_eq!(pins.len(), 2 * 4, "{pins:?}");
        assert!(pins.iter().all(|l| pinned(l)), "{pins:?}");
    }

    /// ADR-012: a full grant's parameters are exactly what its text uses: Z_FULL = "/", no Z_WRITE, no Z_EGRESS_SOCK,
    /// no Z_HOME; the deny lists as given.
    #[test]
    fn full_grant_params_match_the_text() {
        let l = layout();
        let mark = Path::new("/h/.init/run/mark/abc");
        let body: BTreeMap<String, String> = kernel_params(ProfileId::Body).into_iter().map(|n| (n.to_owned(), "/h/.init/x".to_owned())).collect();
        let r = compose(ProfileId::Body, &body, &l, mark, &Grant { full: true, ..Grant::default() }).unwrap();
        assert_eq!(r.params["Z_FULL"], "/");
        for gone in ["Z_WRITE", "Z_EGRESS_SOCK", "Z_HOME"] {
            assert!(!r.params.contains_key(gone), "{gone}");
        }
        assert_eq!((r.params["Z_DENY_1"].as_str(), r.params["Z_WDENY_0"].as_str(), r.params["Z_ROOT_SVC_DIR"].as_str()), ("/h/.aws", "/h/.zshrc", "/h/Library/LaunchAgents"));
        assert_eq!(referenced_params(&r.text), r.params.keys().cloned().collect::<BTreeSet<_>>());
    }

    #[test]
    fn compose_refuses_root_names_and_gaps() {
        let layout = ZoneLayout { root_home: "/r".into(), init_home: "/i".into(), root_svc: "/s".into(), extra_read: vec![], ..ZoneLayout::default() };
        let mark = Path::new("/i/run/mark/abc");
        let full: BTreeMap<String, String> = kernel_params(ProfileId::Build).into_iter().map(|n| (n.to_owned(), "/i/x".to_owned())).collect();
        let r = compose(ProfileId::Build, &full, &layout, mark, &Grant::default()).unwrap();
        assert_eq!(r.params["MARK"], "/i/run/mark/abc");
        assert_eq!(r.params["Z_MARK"], "/i/run/mark/abc");
        let mut with_z = full.clone();
        with_z.insert("Z_ROOT_HOME".into(), "/x".into());
        assert!(compose(ProfileId::Build, &with_z, &layout, mark, &Grant::default()).is_err());
        let mut short = full.clone();
        short.remove("SRC");
        assert!(compose(ProfileId::Build, &short, &layout, mark, &Grant::default()).is_err());
        let mut extra = full;
        extra.insert("BODY".into(), "/i/body".into());
        assert!(compose(ProfileId::Build, &extra, &layout, mark, &Grant::default()).is_err());
        let argv = r.sandbox_exec_argv();
        assert_eq!(argv[0], SANDBOX_EXEC);
        assert_eq!(argv[1], "-p");
        assert!(argv[3..].iter().all(|a| a.to_string_lossy().starts_with("-D")));
    }
}
