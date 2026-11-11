//! bolero targets on the Root's checks of kernel-supplied `spawn` parameters (root/root.md §3.3.4 V1–V5, kernel/sandbox.md
//! §3.12) and on the composition that adds the Root's own `Z_*` parameters and `MARK` (root/root.md §3.3.1, §3.3.2). The
//! property that matters: no kernel-supplied map sets or overrides a `Z_*` parameter or `MARK`, and every value the Root
//! accepts satisfies V1–V3. bolero's default engine runs each target on random inputs under `cargo test`; a failure
//! prints the input and its `BOLERO_RANDOM_SEED`, which replays it. Each tree lives under root/target/test-homes/e2fz/
//! and is removed by its exact path.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use init_sandbox_profiles::ProfileId;
use init_sandbox_profiles::params::*;

/// `INIT_PROPS_SCALE` times `n` (init-root's src/props/mod.rs): the long run scales every target.
fn iterations(n: usize) -> usize {
    let scale = std::env::var("INIT_PROPS_SCALE").ok().and_then(|s| s.parse::<usize>().ok()).filter(|s| *s >= 1).unwrap_or(1);
    n.saturating_mul(scale.min(10_000))
}

/// A target's input: 256 bytes to 4 KiB (bolero's own byte slices stop at 64 bytes, too few for these choices).
fn bytes() -> impl bolero::ValueGenerator<Output = Vec<u8>> {
    bolero::produce::<Vec<u8>>().with().len(256usize..=4096)
}

/// Each counted case was reached, so a change to a generator cannot quietly stop a target reaching it (skipped when
/// `BOLERO_RANDOM_ITERATIONS` sets the count by hand).
fn reached(cases: &[(&str, &AtomicUsize)]) {
    if std::env::var_os("BOLERO_RANDOM_ITERATIONS").is_none() {
        for (what, n) in cases {
            assert!(n.load(Relaxed) > 0, "the target never reached {what}");
        }
    }
}

/// The input bytes, read as a stream of choices; past the end every choice is 0.
struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn byte(&mut self) -> u8 {
        let s: &'a [u8] = self.0;
        let Some((b, rest)) = s.split_first() else { return 0 };
        self.0 = rest;
        *b
    }
    /// A number below `n` (0 when `n` is 0).
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        (0..3).fold(0, |a, _| (a << 8) | usize::from(self.byte())) % n
    }
    /// True `in256` times in 256; false once the input is used up.
    fn chance(&mut self, in256: u8) -> bool {
        u16::from(self.byte()) + u16::from(in256) > 255
    }
    fn pick<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())].clone()
    }
    fn junk(&mut self) -> String {
        let n = self.below(24);
        String::from_utf8_lossy(&(0..n).map(|_| self.byte()).collect::<Vec<u8>>()).into_owned()
    }
}

/// The Root's own names (seatbelt.rs `zone_params` with every list and grant, and `MARK`) and look-alikes of them.
const ROOT_NAMES: [&str; 22] = ["Z_ROOT_HOME", "Z_ROOT_SVC", "Z_ROOT_SVC_DIR", "Z_FULL", "Z_WRITE", "Z_EGRESS_SOCK", "Z_HOME", "Z_DENY_0",
    "Z_WDENY_0", "Z_INIT_HOME", "Z_RUN", "Z_KERNEL", "Z_PUB", "Z_KGIT", "Z_MARKS", "Z_MARK", "Z_ZONE_MARK", "Z_EXTRA_READ_0", "MARK", "Z_",
    "Z_DENY_99", "Z_X"];

/// A tree with an INIT_HOME (`i`), its probe and fleet roots, the V3 roots, a string-prefix sibling of `i` (`ix`), a
/// file, symlinks (out of the tree, into it, dangling, a loop) and paths outside every root.
struct Tree {
    top: PathBuf,
    ctx: ValidationCtx,
    paths: Vec<String>,
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.top); // exact path, created by `tree`
    }
}

fn tree(tag: &str) -> Tree {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/test-homes/e2fz");
    fs::create_dir_all(&base).unwrap();
    let top = fs::canonicalize(base).unwrap().join(format!("{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&top); // exact path, from an earlier run of this test
    let dirs = ["i/body", "i/work", "i/state/kernel", "i/kernel", "i/bin", "i/lineage", "i/vault", "i/cache/build/slot/src",
        "i/cache/build/slot/out", "i/root", "i/run/fleet/b1", "i/probe/p1/body", "i/probe/p1/work", "i/probe/p1/state/kernel",
        "i/probe/p1/kernel", "i/probe/p1/bin", "i/probe/p1/run", "i/probe/p2/body", "i/probe/p2/work", "i/probe/p2/state/kernel",
        "i/probe/p2/bin", "i/probe/p2/run", "i/fleet/b1/body", "i/fleet/b1/work", "i/fleet/b1/state/kernel", "i/fleet/b1/kernel",
        "i/fleet/b1/bin", "tc", "dev", "home", "extra", "real", "ix/body"];
    for d in dirs {
        fs::create_dir_all(top.join(d)).unwrap();
    }
    fs::write(top.join("i/work/f"), b"").unwrap();
    let link = |to: &str, at: &str| std::os::unix::fs::symlink(top.join(to), top.join(at)).unwrap();
    link("i/kernel", "i/probe/p2/kernel");
    link("real", "i/work/linked");
    link("nope", "i/probe/p2/dangling");
    link("i/work/loop", "i/work/loop");
    let ctx = ValidationCtx { init_home: top.join("i"), toolchain: top.join("tc"), devdir: top.join("dev"), home_real: top.join("home"),
        extra_read: vec![top.join("extra")] };
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    let mut paths: Vec<String> = dirs.iter().flat_map(|d| Path::new(d).ancestors().map(|a| s(top.join(a))).collect::<Vec<_>>()).collect();
    paths.extend(["i/work/f", "i/probe/p2/kernel", "i/work/linked", "i/probe/p2/dangling", "i/work/loop", "i/work/nope", "i/nope/deeper",
        "i/work/f/x", "i/probe/p2/new"].map(|p| s(top.join(p))));
    paths.extend(["/", "/private/etc", "/etc", "/usr/bin", "/private/tmp"].map(String::from));
    paths.sort();
    paths.dedup();
    Tree { top, ctx, paths }
}

/// A value: a path of the tree, often with one change V2 or V3 is there to catch, or arbitrary text.
fn value(c: &mut Cur, t: &Tree) -> String {
    let mut v = c.pick(&t.paths);
    match c.below(14) {
        0..=3 => {}
        4 => v.push('/'),
        5 => v = v.replacen('/', "//", 1 + c.below(3)),
        6 => v += "/.",
        7 => v += c.pick(&["/..", "/../real", "/../../i", "/./body"]),
        8 => v = v.trim_start_matches('/').to_string(),
        9 => v.insert(c.below(v.len() + 1), '\0'),
        10 => {
            let to = 1020 + c.below(12);
            while v.len() < to {
                v += "/a";
            }
            v.truncate(to);
        }
        11 => v += "/x",
        12 => v = c.junk(),
        _ => v = v.replace("/i/", "/ix/"),
    }
    v
}

/// The components of an absolute path as `Path::components` normalizes them (repeated `/` and `.` dropped, `..` kept).
fn comps(s: &str) -> Vec<&str> {
    s.split('/').filter(|c| !c.is_empty() && *c != ".").collect()
}

/// "Under" as root.md §3.3.4 uses it: component-wise, equality included.
fn under(p: &str, root: &Path) -> bool {
    let r = root.to_str().unwrap();
    let (a, b) = (comps(p), comps(r));
    p.starts_with('/') && a.len() >= b.len() && a[..b.len()] == b[..]
}

/// A directory that is its own real path: it exists, and `canonicalize` (which resolves `.`, `..` and every link) gives it
/// back unchanged, byte for byte (a `Path` compares by components, so `//a//b` would equal `/a/b`): the spelling is the path.
fn real_dir(p: &str) -> bool {
    !p.contains('\0') && fs::canonicalize(p).is_ok_and(|c| c.as_os_str() == p && c.is_dir())
}

/// V1, as root.md §3.3.4 states it.
fn v1(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=32).contains(&b.len())
        && b[0].is_ascii_uppercase()
        && b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
        && !name.starts_with("Z_")
        && name != "MARK"
}

/// V2, as root.md §3.3.4 states it: absolute, ≤ 1024 bytes, no NUL, no `.`, `..` or empty component; an existing path is
/// its own `canonicalize` (a `LINK_*` symlink: only its parent must be), and a missing path's parent is.
fn v2(name: &str, value: &str) -> bool {
    let shape = value.len() <= 1024
        && !value.contains('\0')
        && value.starts_with('/')
        && (value == "/" || value[1..].split('/').all(|c| !c.is_empty() && c != "." && c != ".."));
    let canon = |q: &Path| fs::canonicalize(q).is_ok_and(|c| c == q);
    let p = Path::new(value);
    shape
        && match fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_symlink() && name.starts_with("LINK_") => p.parent().is_some_and(canon),
            Ok(_) => canon(p),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => p.parent().is_some_and(canon),
            Err(_) => false,
        }
}

/// V3, as root.md §3.3.4 states it.
fn v3(value: &str, ctx: &ValidationCtx) -> bool {
    (value.starts_with('/') && comps(value) == comps(ctx.home_real.to_str().unwrap()))
        || [&ctx.init_home, &ctx.toolchain, &ctx.devdir].into_iter().chain(&ctx.extra_read).any(|r| under(value, r))
}

/// V5's table (root/root.md §3.3.4).
fn v5(kind: &str, profile: ProfileId) -> bool {
    matches!(
        (kind, profile),
        ("body" | "probe", ProfileId::Body) | ("build", ProfileId::Build) | ("check", ProfileId::Check) | ("git_read", ProfileId::GitRead)
    )
}

fn name(c: &mut Cur) -> String {
    let all: Vec<&str> = ProfileId::ALL.iter().flat_map(|p| kernel_params(*p)).collect();
    let mut n = match c.below(4) {
        0 => c.pick(&all).to_string(),
        1 => c.pick(&ROOT_NAMES).to_string(),
        2 => c.pick(&["MARKS", "MARK_", "ZZ_A", "z_mark", "Z__", "A", "_A", "1A", "A-B", "Ａ", "Z\u{0}_", "LINK_", "INIT_ROOT_FD"]).to_string(),
        _ => c.junk(),
    };
    match c.below(6) {
        0 if !n.is_empty() && n.is_ascii() => {
            let i = c.below(n.len());
            n.replace_range(i..=i, &n[i..=i].to_ascii_lowercase());
        }
        1 => n = format!("Z_{n}"),
        2 => {
            let to = 30 + c.below(5);
            while n.len() < to {
                n.push(c.pick(&['A', '9', '_']));
            }
        }
        _ => {}
    }
    n
}

/// V1: `check_name` accepts exactly the pattern, minus every `Z_*` name and `MARK`, and never panics.
#[test]
fn v1_accepts_the_pattern_and_never_a_root_name() {
    let (ok, root) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(3000)).for_each(|input: &Vec<u8>| {
        let n = name(&mut Cur(input));
        match check_name(&n) {
            Ok(()) => {
                assert!(v1(&n), "{n:?} accepted");
                ok.fetch_add(1, Relaxed);
            }
            Err(e) => assert!(!v1(&n) && e.rule == "V1" && e.param.as_deref() == Some(n.as_str()), "{n:?}: {e}"),
        }
        if (n.starts_with("Z_") || n == "MARK") && v1(&n.replacen("Z_", "A_", 1).replace("MARK", "MARX")) {
            root.fetch_add(1, Relaxed); // a Root name of the right shape: only the Z_/MARK rule refuses it
        }
    });
    reached(&[("an accepted name", &ok), ("a well-formed Root name", &root)]);
}

/// V2: `check_value` accepts exactly the values V2 describes (canonical absolute paths, the `LINK_*` symlink form
/// included), whatever the tree holds there, and never panics.
#[test]
fn v2_accepts_exactly_canonical_absolute_values() {
    let t = tree("v2");
    let (missing, link, real) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(2000)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let n = c.pick(&["BODY", "KERNEL", "LINK_KERNEL", "LINK_BIN", "LINK_"]);
        let v = value(&mut c, &t);
        match check_value(n, &v) {
            Ok(()) => {
                assert!(v2(n, &v), "{n}={v:?} accepted");
                let m = fs::symlink_metadata(&v);
                [&missing, &link, &real][m.map_or(0, |m| if m.file_type().is_symlink() { 1 } else { 2 })].fetch_add(1, Relaxed);
            }
            Err(e) => assert!(!v2(n, &v) && e.rule == "V2", "{n}={v:?}: {e}"),
        }
    });
    reached(&[("an accepted missing path", &missing), ("an accepted LINK_* symlink", &link), ("an accepted existing path", &real)]);
}

/// V3: `check_root` accepts exactly the values under INIT_HOME, TOOLCHAIN, DEVDIR or an `extra_read` entry, or equal to
/// the owner's home, component by component (`ix` is not under `i`). After V2, which makes a value its own canonical
/// path, that is where the value really is: a `LINK_*` symlink's target is left to Seatbelt, which checks resolved paths.
#[test]
fn v3_accepts_exactly_values_under_a_root() {
    let t = tree("v3");
    let (ok, out) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(3000)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let v = value(&mut c, &t);
        match check_root("BODY", &v, &t.ctx) {
            Ok(()) => assert!(v3(&v, &t.ctx), "{v:?} accepted"),
            Err(e) => assert!(!v3(&v, &t.ctx) && e.rule == "V3", "{v:?}: {e}"),
        }
        [&out, &ok][usize::from(v3(&v, &t.ctx))].fetch_add(1, Relaxed);
        if check_value("BODY", &v).is_ok() && check_root("BODY", &v, &t.ctx).is_ok() && fs::symlink_metadata(&v).is_ok() {
            assert!(v3(fs::canonicalize(&v).unwrap().to_str().unwrap(), &t.ctx), "{v:?} resolves outside every root");
        }
    });
    reached(&[("a value under a root", &ok), ("a value outside", &out)]);
}

/// V4: `check_spawn_misc` accepts exactly what V4 states: an absolute `program`, a `cwd` that is INIT_HOME or a directory
/// under it by its real path (v0.6.0: it is its own `canonicalize`, so no `.`, `..`, empty component or link, and it
/// exists; before v0.6.0 it was checked as written, so `INIT_HOME/..` and a link under INIT_HOME passed, lane E2a's
/// finding), at most 128 `env` entries of at most 32 KiB without `INIT_ROOT_*` keys, at most 256 `args` of at most 32
/// KiB, no NUL.
#[test]
fn v4_accepts_exactly_the_bounded_program_cwd_env_and_args() {
    let t = tree("v4");
    let (ok, refused) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(2000)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let program = c.pick(&["/bin/true", "true", "", "/bin/tr\0ue", "/x/y z"]).to_string();
        let cwd = value(&mut c, &t);
        let item = |c: &mut Cur| if c.chance(16) { "v".repeat(MAX_ITEM_BYTES - 2 + c.below(4)) } else { c.junk() };
        let n = if c.chance(32) { MAX_ENV - 1 + c.below(3) } else { c.below(4) };
        let env: BTreeMap<String, String> = (0..n).map(|i| {
            let k = if c.chance(16) { c.pick(&["INIT_ROOT_FD", "INIT_ROOTX", "XINIT_ROOT_", "K\0"]).to_string() } else { format!("K{i}") };
            (k, item(&mut c))
        }).collect();
        let n = if c.chance(32) { MAX_ARGS - 1 + c.below(3) } else { c.below(4) };
        let args: Vec<String> = (0..n).map(|_| item(&mut c)).collect();
        let want = program.starts_with('/')
            && !program.contains('\0')
            && under(&cwd, &t.ctx.init_home)
            && real_dir(&cwd)
            && env.len() <= 128
            && env.iter().all(|(k, v)| !k.starts_with("INIT_ROOT_") && k.len() + 1 + v.len() <= 32 * 1024 && !k.contains('\0') && !v.contains('\0'))
            && args.len() <= 256
            && args.iter().all(|a| a.len() <= 32 * 1024 && !a.contains('\0'));
        match check_spawn_misc(&program, &cwd, &env, &args, &t.ctx) {
            Ok(()) => assert!(want, "{program:?} {cwd:?} {:?} accepted", env.keys().collect::<Vec<_>>()),
            Err(e) => assert!(!want && e.rule == "V4", "{program:?} {cwd:?}: {e}"),
        }
        [&refused, &ok][usize::from(want)].fetch_add(1, Relaxed);
    });
    reached(&[("an accepted spawn", &ok), ("a refused one", &refused)]);
}

/// V5: `check_kind` accepts exactly the table's pairs; the profile `kernel` and the kind `sealed` never.
#[test]
fn v5_accepts_exactly_the_table() {
    bolero::check!().with_generator(bytes()).with_iterations(iterations(1000)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let kind = if c.chance(32) { c.junk() } else { c.pick(&["body", "probe", "build", "check", "git_read", "git-read", "sealed", "kernel", "", "BODY", "body "]).to_string() };
        let profile = c.pick(&ProfileId::ALL);
        assert_eq!(check_kind(&kind, profile).is_ok(), v5(&kind, profile), "{kind:?} {profile:?}");
    });
}

/// A map `validate_spawn_params` accepts as it stands (tests/params.rs's maps), with its kind and profile.
fn valid(c: &mut Cur, t: &Tree) -> (&'static str, ProfileId, BTreeMap<String, String>) {
    let (i, x) = (&t.ctx.init_home, &t.ctx);
    let mut v: Vec<(&str, PathBuf)> = vec![("TOOLCHAIN", x.toolchain.clone()), ("DEVDIR", x.devdir.clone()), ("HOME_REAL", x.home_real.clone())];
    let (kind, profile) = match c.below(4) {
        0 => {
            let (r, run) = match c.below(3) {
                0 => (i.clone(), i.join("run")),
                1 => (i.join("probe/p1"), i.join("probe/p1/run")),
                _ => (i.join("fleet/b1"), i.join("run/fleet/b1")),
            };
            v.extend([("INIT_HOME", r.clone()), ("BODY", r.join("body")), ("WORK", r.join("work")), ("STATE", r.join("state")),
                ("STATE_KERNEL", r.join("state/kernel")), ("KERNEL", r.join("kernel")), ("BIN", r.join("bin")), ("LINEAGE", i.join("lineage")),
                ("RUN", run.clone()), ("KERNEL_SOCK", run.join("kernel.sock")), ("PROXY_SOCK", run.join("proxy.sock")), ("VAULT", i.join("vault")),
                ("CACHE", i.join("cache")), ("PUB", i.join("root")), ("LINK_KERNEL", r.join("kernel")), ("LINK_LINEAGE", i.join("lineage")),
                ("LINK_BIN", r.join("bin"))]);
            (if r.ends_with("p1") { "probe" } else { "body" }, ProfileId::Body)
        }
        1 | 2 => {
            v.extend([("INIT_HOME", i.clone()), ("SRC", i.join("cache/build/slot/src")), ("OUT", i.join("cache/build/slot/out")),
                ("KERNEL", i.join("kernel")), ("VAULT", i.join("vault"))]);
            if c.chance(128) { ("build", ProfileId::Build) } else { ("check", ProfileId::Check) }
        }
        _ => {
            let p1 = i.join("probe/p1");
            v.extend([("INIT_HOME", i.clone()), ("BODY", p1.join("body")), ("WORK", p1.join("work")), ("VAULT", i.join("vault")),
                ("CACHE", i.join("cache"))]);
            ("git_read", ProfileId::GitRead)
        }
    };
    (kind, profile, v.into_iter().map(|(k, p)| (k.to_string(), p.to_string_lossy().into_owned())).collect())
}

/// V1–V5 and the class rules together: a kernel map that names a `Z_*` parameter or `MARK` is refused, whatever else it
/// holds; an accepted map has exactly the profile's names, every value passes V2 and V3, its kind and profile pass V5,
/// and the class rule's fixed values hold. The unchanged maps are accepted.
#[test]
fn validated_maps_hold_no_root_name_and_only_v1_to_v3_values() {
    let t = tree("all");
    let (ok, root) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(1000)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let (mut kind, mut profile, mut m) = valid(&mut c, &t);
        let changes = c.below(4);
        if changes == 0 {
            validate_spawn_params(kind, profile, &m, &t.ctx).unwrap_or_else(|e| panic!("{kind} {profile:?}: {e}"));
        }
        for _ in 0..changes {
            match c.below(7) {
                0 => {
                    let v = c.pick(&t.paths);
                    m.insert(c.pick(&ROOT_NAMES).to_string(), v);
                }
                1 | 2 => {
                    let k = c.pick(&m.keys().cloned().collect::<Vec<_>>());
                    m.insert(k, value(&mut c, &t));
                }
                3 => {
                    let k = c.pick(&m.keys().cloned().collect::<Vec<_>>());
                    m.remove(&k);
                }
                4 => {
                    let v = c.pick(&t.paths);
                    m.insert(name(&mut c), v);
                }
                5 => (kind, profile) = (c.pick(&["body", "probe", "build", "check", "git_read", "sealed", "kernel"]), c.pick(&ProfileId::ALL)),
                _ => m.extend((0..33).map(|n| (format!("X{n}"), t.ctx.init_home.join("work").to_string_lossy().into_owned()))),
            }
        }
        let r = validate_spawn_params(kind, profile, &m, &t.ctx);
        if m.keys().any(|k| k.starts_with("Z_") || k == "MARK") {
            assert!(r.is_err(), "a Root name passed: {m:?}");
            root.fetch_add(1, Relaxed);
        }
        if r.is_ok() {
            ok.fetch_add(1, Relaxed);
            let mut want = kernel_params(profile);
            want.sort_unstable();
            assert!(v5(kind, profile) && m.keys().map(String::as_str).eq(want.iter().copied()), "{kind} {profile:?} {m:?}");
            assert!(m.iter().all(|(k, v)| v1(k) && v2(k, v) && v3(v, &t.ctx)), "{m:?}");
            let is = |k: &str, p: &Path| Path::new(&m[k]) == p;
            assert!(is("TOOLCHAIN", &t.ctx.toolchain) && is("DEVDIR", &t.ctx.devdir) && is("HOME_REAL", &t.ctx.home_real), "{m:?}");
            if profile != ProfileId::Body {
                assert!(is("INIT_HOME", &t.ctx.init_home), "{m:?}");
            }
        }
    });
    reached(&[("an accepted map", &ok), ("a map naming a Root name", &root)]);
}

/// root/root.md §3.3.1–§3.3.2 at the composition itself, whatever map reaches it (validated or not): a map naming any
/// `Z_*` parameter or `MARK` is refused; a composed profile carries every `Z_*` and `MARK` with the Root's value (none of
/// them can fill a slot the Root left open), every other parameter as given, exactly the parameters its text uses; and the
/// text is the one rendered without any value, so no value is ever spliced into it.
#[cfg(target_os = "macos")]
#[test]
fn composition_keeps_every_root_parameter_the_roots() {
    use init_sandbox_profiles::access::Grant;
    use init_sandbox_profiles::seatbelt::{ZoneLayout, compose, referenced_params, render};
    let (ok, root) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(400)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let p = |s: String| PathBuf::from(s);
        let mut list = |pre: &str| (0..c.below(4)).map(|i| p(format!("/fz/{pre}{i}"))).collect::<Vec<_>>();
        let (extra_read, read_deny, write_deny) = (list("x"), list("d"), list("w"));
        let layout = ZoneLayout { root_home: p("/fz/rh".into()), init_home: p("/fz/ih".into()), root_svc: p("/fz/svc/dev.init.root.plist".into()),
            extra_read, home: p("/fz/home".into()), read_deny, write_deny };
        let id = c.pick(&ProfileId::ALL);
        let grant = if id == ProfileId::Body || c.chance(16) {
            Grant { read_home: c.chance(128), write: c.chance(128).then(|| p("/fz/ws".into())), full: c.chance(64) }
        } else {
            Grant::default()
        };
        let mark = p("/fz/ih/run/mark/0a1b2c3d4e5f".into());
        let mut given: BTreeMap<String, String> = if id == ProfileId::Kernel {
            layout.kernel_profile_params(Path::new("/fz/tc"), Path::new("/fz/dev"), Path::new("/fz/home"))
        } else {
            kernel_params(id).into_iter().map(|k| (k.to_string(), format!("/fz/v/{k}"))).collect()
        };
        for _ in 0..c.below(3) {
            match c.below(4) {
                0 | 1 => {
                    let v = c.junk();
                    given.insert(c.pick(&ROOT_NAMES).to_string(), v);
                }
                2 => {
                    given.insert(c.pick(&["SRC", "X", "LINK_X", "MARKS"]).to_string(), "/fz/x".into());
                }
                _ => {
                    let k = c.pick(&given.keys().cloned().collect::<Vec<_>>());
                    given.remove(&k);
                }
            }
        }
        let r = compose(id, &given, &layout, &mark, &grant);
        if given.keys().any(|k| k.starts_with("Z_") || k == "MARK") {
            assert!(r.is_err(), "a Root name passed: {given:?}");
            root.fetch_add(1, Relaxed);
        }
        let Ok(r) = r else { return };
        ok.fetch_add(1, Relaxed);
        let mut ours = layout.zone_params(&mark, &grant);
        ours.insert("MARK".into(), mark.to_string_lossy().into_owned());
        for (k, v) in &r.params {
            if k.starts_with("Z_") || k == "MARK" {
                assert_eq!(ours.get(k), Some(v), "{k}");
            } else {
                assert_eq!(given.get(k), Some(v), "{k}");
            }
        }
        assert!(layout.zone_params(&mark, &grant).iter().all(|(k, v)| r.params.get(k) == Some(v)));
        assert!(r.params.keys().eq(referenced_params(&r.text).iter()));
        assert_eq!(r.text, render(id, layout.counts(), &grant).unwrap());
        let argv = r.sandbox_exec_argv();
        assert_eq!(argv.len(), 3 + r.params.len());
    });
    reached(&[("a composed profile", &ok), ("a map naming a Root name", &root)]);
}

/// V4 (v0.6.0): every `cwd` shape the kernel sends passes (the live body's and the check body's `INIT_HOME/work`, the
/// build slot's `cache/build/slot/src`, the kernel source `work/kernel`, a probe's `probe/<id>/work`, a fleet member's
/// work); `..` out of INIT_HOME, a link under it (to a real directory outside, or dangling), a file and a missing
/// directory do not.
#[test]
fn v4_takes_the_kernels_cwds_and_no_link_or_dotdot() {
    let t = tree("v4c");
    fs::create_dir_all(t.top.join("i/work/kernel")).unwrap();
    let (env, args) = (BTreeMap::new(), Vec::new());
    let ok = |rel: &str| check_spawn_misc("/bin/true", &t.top.join(rel).to_string_lossy(), &env, &args, &t.ctx);
    for rel in ["i", "i/work", "i/work/kernel", "i/cache/build/slot/src", "i/probe/p1/work", "i/fleet/b1/work"] {
        assert!(ok(rel).is_ok(), "{rel}: {:?}", ok(rel));
    }
    for rel in ["i/../real", "i/work/../../real", "i/work/linked", "i/probe/p2/dangling", "i/work/f", "i/work/missing", "i/work/./kernel",
        "i/work//kernel", "real", "ix/body"] {
        assert_eq!(ok(rel).map_err(|e| e.rule), Err("V4"), "{rel}");
    }
    assert_eq!(check_spawn_misc("/bin/true", &format!("{}/", t.top.join("i/work").display()), &env, &args, &t.ctx).map_err(|e| e.rule), Err("V4"));
}
