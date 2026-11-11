//! `init-root catalog status|check|diff|update|rollback` and owner.sock `catalog.status`, `catalog.apply`
//! (docs/root/catalog.md §4). An update is the owner's act: a signed file from a folder the owner names, checked here
//! and again by the Root that applies it. The Root never fetches a catalog, and nothing in the zone can start one.

use super::{Active, Catalog, active, embedded, load, newer, price::DAY, price_view};
use super::floors::{self, Floors};
use crate::install::Paths;
use crate::link::{Fail, Root, lock};
use crate::util::{icj, now_ms, write_atomic};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// The SSHSIG namespace of a catalog signature (release-signing.md §4.2): a release signature never passes as one.
pub const NAMESPACE: &str = "init-catalog";
/// Replaced catalogs kept in `ROOT_HOME/catalog/prev/`.
const KEEP: usize = 5;

type Refusal = (&'static str, String);

/// `catalog status`: the version in force, where it came from, and the rows the owner should look at: a promotion
/// ending within 14 days, an enabled row verified more than 120 days ago, a price decrease the floors keep (§3.2.6).
pub fn status(a: &Active, fl: &Floors, now: i64) -> Value {
    let today = now.div_euclid(DAY);
    let rows = |f: &dyn Fn(&super::Model) -> bool| a.cat.models.values().filter(|m| f(m)).map(|m| m.key.clone()).collect::<Vec<_>>();
    let expiring = rows(&|m| m.rate.as_ref().and_then(|r| r.valid_until).is_some_and(|d| (today..=today + 14).contains(&d)));
    let stale = rows(&|m| !m.unverified && m.verified.is_some_and(|d| d < today - 120));
    let pending: Vec<Value> = fl.pending(&a.cat, now).into_iter().map(|(row, at, floor, price)| json!({"at": at, "catalog_musd": price,
        "floor_musd": floor, "row": row})).collect();
    json!({"expiring": expiring, "models": a.cat.models.len(), "pending_decreases": pending, "sha256": a.cat.sha256, "source": a.source, "stale": stale,
        "unverified": rows(&|m| m.unverified), "verified_through": a.cat.verified_through, "version": a.cat.version,
        "warnings": a.cat.warnings.iter().map(ToString::to_string).collect::<Vec<_>>()})
}

/// Leaf key paths of a JSON value, arrays by index.
fn walk(v: &Value, pre: &str, out: &mut BTreeMap<String, Value>) {
    match v {
        Value::Object(o) => o.iter().for_each(|(k, x)| walk(x, &format!("{pre}.{k}"), out)),
        Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| walk(x, &format!("{pre}[{i}]"), out)),
        x => drop(out.insert(pre.to_string(), x.clone())),
    }
}

/// Rows added and removed, and every price that changed, with its % delta (`decrease` marks the ones a lower price).
pub fn diff(old: &Catalog, new: &Catalog) -> Value {
    let keys = |c: &Catalog| c.models.keys().cloned().collect::<std::collections::BTreeSet<_>>();
    let (a, b) = (keys(old), keys(new));
    let mut repriced = Vec::new();
    for k in a.intersection(&b) {
        let flat = |c: &Catalog| {
            let mut out = BTreeMap::new();
            walk(&c.models[k].rate.as_ref().map_or(Value::Null, |r| price_view(r, "catalog")), "price", &mut out);
            out
        };
        let (x, y) = (flat(old), flat(new));
        for f in x.keys().chain(y.keys()).collect::<std::collections::BTreeSet<_>>() {
            let (from, to) = (x.get(f).cloned().unwrap_or(Value::Null), y.get(f).cloned().unwrap_or(Value::Null));
            if from != to {
                let pct = from.as_u64().zip(to.as_u64()).filter(|(a, _)| *a > 0).map(|(a, b)| (b as f64 - a as f64) * 100.0 / a as f64);
                repriced.push(json!({"decrease": from.as_u64().zip(to.as_u64()).is_some_and(|(a, b)| b < a), "field": f, "from": from,
                    "pct": pct.map(|p| (p * 10.0).round() / 10.0), "row": k, "to": to}));
            }
        }
    }
    json!({"added": b.difference(&a).collect::<Vec<_>>(), "from": old.version, "removed": a.difference(&b).collect::<Vec<_>>(), "repriced": repriced, "to": new.version})
}

fn dir(p: &Path) -> std::io::Result<PathBuf> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p.join("prev"))?;
    Ok(p.to_path_buf())
}

/// `prev/<version>.toml` files, the newest version first.
fn prevs(d: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(d.join("prev")).into_iter().flatten().flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.strip_suffix(".toml")?.to_string(), e.path()))).filter(|(v, _)| super::version(v).is_some()).collect();
    v.sort_by_key(|x| std::cmp::Reverse(super::version(&x.0)));
    v
}

/// `catalog.apply{toml, sig, allow_downgrade?}` or `catalog.apply{rollback: true}`: the rules, the signature and the
/// version again (never trusting the CLI that sent it), then the files, the lineage record, the egress and the view.
pub fn apply_req(root: &Root, a: &Value) -> Result<Value, Refusal> {
    let cur = root.catalog.get();
    let ie = |e: std::io::Error| ("root.internal", e.to_string());
    let d = dir(&root.p.r("catalog")).map_err(ie)?;
    let rollback = a["rollback"] == true;
    let (bytes, used) = if rollback {
        match prevs(&d).into_iter().next() {
            Some((_, f)) => (Some(std::fs::read(&f).map_err(ie)?), Some(f)),
            None if d.join("active.toml").exists() => (None, None),
            None => return Err(("catalog.none", "no catalog to roll back to: the built-in one is in force".into())),
        }
    } else {
        let (t, sig) = (a["toml"].as_str().unwrap_or(""), a["sig"].as_str().unwrap_or(""));
        let c = load(t.as_bytes()).map_err(|es| ("catalog.invalid", es.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")))?;
        crate::release::verify_file(t.as_bytes(), sig, NAMESPACE, &format!("catalog-{}.toml", c.version)).map_err(|m| ("catalog.signature", m))?;
        let built = embedded().version;
        if newer(&built, &c.version) {
            return Err(("catalog.downgrade", format!("{} is older than the catalog built into this Root ({built}), which stays in force", c.version)));
        }
        if !newer(&c.version, &cur.cat.version) && a["allow_downgrade"] != true {
            return Err(("catalog.downgrade", format!("{} is not newer than the catalog in force ({}); --allow-downgrade applies it", c.version, cur.cat.version)));
        }
        (Some(t.as_bytes().to_vec()), None)
    };
    let act = d.join("active.toml");
    if !rollback && let Ok(old) = std::fs::read(&act) {
        let v = load(&old).map_or_else(|_| format!("invalid-{}", now_ms()), |c| c.version);
        write_atomic(&d.join("prev").join(format!("{v}.toml")), &old, 0o600).map_err(ie)?;
    }
    match &bytes {
        Some(b) => write_atomic(&act, b, 0o600).map_err(ie)?,
        None => std::fs::remove_file(&act).map_err(ie)?,
    }
    if let Some(f) = used {
        std::fs::remove_file(f).map_err(ie)?;
    }
    for (_, f) in prevs(&d).into_iter().skip(KEEP) {
        let _ = std::fs::remove_file(f);
    }
    let (now, why) = active(&root.p.rh);
    if let Some(w) = why {
        root.alert("catalog_invalid", &format!("[root] {w}"));
    }
    let df = diff(&cur.cat, &now.cat);
    let n = |k: &str| df[k].as_array().map_or(0, Vec::len);
    let rec = json!({"added": n("added"), "from": cur.cat.version, "removed": n("removed"), "repriced": n("repriced"), "sha256": now.cat.sha256,
        "source": if rollback { "rollback" } else { "update" }, "version": now.cat.version});
    root.append("catalog", rec.clone());
    if a["approve_decreases"] == true {
        approve(root, &floors::lowered(&df), &now.cat.version); // Q1: given once, at the update, with the diff in front of the owner
    }
    root.catalog.set(now);
    let ch = lock(&root.st).charter.as_ref().map(|l| l.ch.clone());
    if let (Some(e), Some(ch)) = (root.egress.get(), ch) {
        e.reload(&ch); // a request admitted before this keeps the price it was admitted with
    }
    root.publish();
    Ok(rec)
}

pub fn status_req(root: &Root) -> Result<Value, Refusal> {
    Ok(status(&root.catalog.get(), &floors_of(root), now_ms()))
}

/// The floors the egress meters with, else the file's.
fn floors_of(root: &Root) -> Floors {
    root.egress.get().map_or_else(|| Floors::load(&root.p.rh), |e| e.floors())
}

/// Approves `rows`' decreases for `version` (the egress's floors and the file), with a `catalog_approve` record.
fn approve(root: &Root, rows: &[String], version: &str) -> Value {
    if !rows.is_empty() {
        match root.egress.get() {
            Some(e) => e.approve(rows, version),
            None => {
                let mut f = Floors::load(&root.p.rh);
                rows.iter().for_each(|r| f.approve(r, version));
                if let Err(e) = f.save(&root.p.rh) {
                    crate::util::log(&root.p.rh, "error", &format!("catalog/floors.json: {e}"));
                }
            }
        }
        root.append("catalog_approve", json!({"n": rows.len(), "rows": rows.iter().take(64).collect::<Vec<_>>(), "version": version}));
    }
    json!({"approved": rows, "version": version})
}

/// `catalog.approve{rows}` or `{all: true}` (providers-v2 §3.2.6): the decreases the floors keep, for the catalog in
/// force; the next requests meter the catalog's lower prices.
pub fn approve_req(root: &Root, a: &Value) -> Result<Value, Refusal> {
    let cat = root.catalog.get();
    let pending: Vec<String> = floors_of(root).pending(&cat.cat, now_ms()).into_iter().map(|p| p.0).collect();
    let mut rows: Vec<String> = match a["rows"].as_array() {
        _ if a["all"] == true => pending,
        Some(r) => r.iter().filter_map(Value::as_str).map(String::from).collect(),
        None => return Err(("root.args", "catalog.approve takes rows: [\"<provider>/<model>\", …] or all: true".into())),
    };
    rows.sort();
    rows.dedup();
    if let Some(r) = rows.iter().find(|r| !cat.cat.models.contains_key(*r)) {
        return Err(("catalog.none", format!("{r} is not a row of the catalog in force ({})", cat.cat.version)));
    }
    Ok(approve(root, &rows, &cat.cat.version))
}

// ------------------------------------------------------------------------------------------------
// CLI
// ------------------------------------------------------------------------------------------------

fn fail(code: u8, m: &str) -> u8 {
    eprintln!("init-root: {m}");
    code
}

/// The newest `catalog-<version>.toml` in `d` that has its `.sig` beside it.
fn pick(d: &Path) -> Result<(String, Vec<u8>, String), String> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(d).map_err(|e| format!("{}: {e}", d.display()))?.flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.strip_prefix("catalog-")?.strip_suffix(".toml")?.to_string(), e.path())))
        .filter(|(v, p)| super::version(v).is_some() && p.with_extension("toml.sig").is_file()).collect();
    found.sort_by_key(|x| std::cmp::Reverse(super::version(&x.0)));
    let (v, p) = found.into_iter().next().ok_or_else(|| format!("{} holds no catalog-<version>.toml with its .sig", d.display()))?;
    let b = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let s = std::fs::read_to_string(p.with_extension("toml.sig")).map_err(|e| format!("{}.sig: {e}", p.display()))?;
    Ok((v, b, s))
}

/// The diff as the owner reads it.
fn diff_text(d: &Value) -> String {
    let mut o = format!("catalog {} → {}: {} added, {} removed, {} price change(s)\n", d["from"].as_str().unwrap_or(""), d["to"].as_str().unwrap_or(""),
        d["added"].as_array().map_or(0, Vec::len), d["removed"].as_array().map_or(0, Vec::len), d["repriced"].as_array().map_or(0, Vec::len));
    for (k, sign) in [("added", "+"), ("removed", "-")] {
        d[k].as_array().into_iter().flatten().for_each(|r| o += &format!("  {sign} {}\n", r.as_str().unwrap_or("")));
    }
    for r in d["repriced"].as_array().into_iter().flatten() {
        let pct = r["pct"].as_f64().map_or(String::new(), |p| format!(" ({p:+.1} %)"));
        o += &format!("  ~ {}{}: {} → {}{pct}{}\n", r["row"].as_str().unwrap_or(""), r["field"].as_str().unwrap_or("").trim_start_matches("price"), r["from"],
            r["to"], if r["decrease"] == true { "  decrease" } else { "" });
    }
    o
}

fn apply_own(p: &Paths, args: Value) -> Result<Value, (u8, String)> {
    own(p, "catalog.apply", args)
}

/// Through the running Root, else in this process under the Root lock (as `charter check --apply`).
fn own(p: &Paths, cmd: &str, args: Value) -> Result<Value, (u8, String)> {
    match crate::link::request(p, cmd, args.clone(), std::time::Duration::from_secs(60)) {
        Ok(v) => Ok(v),
        Err(Fail::Unreachable(_)) => match crate::cli::take_lock(p) {
            Ok(Some(_lock)) => Root::boot(p.clone()).map_err(|e| (2, e.to_string())).and_then(|r| {
                if cmd == "catalog.apply" { apply_req(&r, &args) } else { approve_req(&r, &args) }.map_err(|(c, m)| (code(c), m))
            }),
            _ => Err((1, "owner.sock is unreachable but a Root holds run/root.lock".into())),
        },
        Err(Fail::Refused(c, m)) => Err((code(&c), m)),
        Err(Fail::Protocol(m)) => Err((76, format!("protocol error: {m}"))),
    }
}

/// §4.5 exit codes: 1 a signature or validation failure, 2 refused.
fn code(c: &str) -> u8 {
    if matches!(c, "catalog.invalid" | "catalog.signature") { 1 } else { 2 }
}

fn confirm(yes: bool) -> Result<(), u8> {
    if yes {
        return Ok(());
    }
    if !crate::sys::isatty(0) {
        return Err(fail(2, "not a TTY: pass --yes to apply"));
    }
    eprint!("apply? [y/N] ");
    let mut ans = String::new();
    match std::io::stdin().read_line(&mut ans) {
        Ok(_) if matches!(ans.trim(), "y" | "Y" | "yes") => Ok(()),
        _ => Err(fail(1, "not applied")),
    }
}

pub fn cli(p: &Paths, mut a: Vec<String>) -> u8 {
    let mut flag = |n: &str| { let k = a.len(); a.retain(|x| x != n); a.len() != k };
    let (json_out, yes, down, rollback, all) = (flag("--json"), flag("--yes"), flag("--allow-downgrade"), flag("--rollback"), flag("--all"));
    let approve_all = flag("--approve-decreases");
    let from = a.iter().position(|x| x == "--from").and_then(|i| a.get(i + 1).cloned());
    let words: Vec<&str> = a.iter().map(String::as_str).filter(|w| !w.starts_with("--")).collect();
    let show = |v: &Value| if json_out { println!("{}", icj(v).unwrap_or_default()) } else { println!("{}", serde_json::to_string_pretty(v).unwrap_or_default()) };
    let file = |f: &str| std::fs::read(f).map_err(|e| format!("{f}: {e}")).map(|b| (load(&b), b));
    match words.as_slice() {
        ["catalog", "status"] => {
            let v = crate::link::request(p, "catalog.status", json!({}), std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| status(&active(&p.rh).0, &Floors::load(&p.rh), now_ms()));
            show(&v);
            0
        }
        ["catalog", "check", f] => match file(f) {
            Ok((Ok(c), _)) => {
                c.warnings.iter().for_each(|w| eprintln!("{w}"));
                println!("{f}: catalog {} is valid: {} providers, {} models", c.version, c.providers.len(), c.models.len());
                0
            }
            Ok((Err(es), _)) => {
                es.iter().for_each(|e| eprintln!("{e}"));
                fail(1, &format!("{f} is invalid ({} errors)", es.iter().filter(|e| !e.warn).count()))
            }
            Err(m) => fail(1, &m),
        },
        ["catalog", "diff", f] => match file(f) {
            Ok((Ok(c), _)) => {
                let d = diff(&active(&p.rh).0.cat, &c);
                if json_out { show(&d) } else { print!("{}", diff_text(&d)) }
                0
            }
            Ok((Err(es), _)) => fail(1, &es.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")),
            Err(m) => fail(1, &m),
        },
        ["catalog", "update", ..] if rollback => {
            eprintln!("roll back the catalog in force ({}) to the newest replaced one, or to the built-in one", active(&p.rh).0.cat.version);
            if let Err(c) = confirm(yes) {
                return c;
            }
            apply_own(p, json!({"rollback": true})).map_or_else(|(c, m)| fail(c, &m), |v| { show(&v); 0 })
        }
        ["catalog", "update", ..] => {
            let Some(d) = from else { return fail(64, "usage: init-root catalog update --from <dir> [--yes] [--allow-downgrade] | --rollback") };
            let (v, b, sig) = match pick(Path::new(&d)) { Ok(x) => x, Err(m) => return fail(1, &m) };
            let c = match load(&b) {
                Ok(c) if c.version == v => c,
                Ok(c) => return fail(1, &format!("catalog-{v}.toml holds version {}", c.version)),
                Err(es) => return fail(1, &es.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")),
            };
            match crate::release::verify_file(&b, &sig, NAMESPACE, &format!("catalog-{v}.toml")) {
                Ok(fp) => eprintln!("catalog-{v}.toml: signed by {fp}"),
                Err(m) => return fail(1, &m),
            }
            let d = diff(&active(&p.rh).0.cat, &c);
            eprint!("{}", diff_text(&d)); // stdout carries only the result
            if let Err(code) = confirm(yes) {
                return code;
            }
            // §3.2.6: a lower price lets the agent spend more under the same ceilings, so it is the owner's to approve
            let lowered = floors::lowered(&d);
            let approve = approve_all || (!lowered.is_empty() && !yes && crate::sys::isatty(0) && {
                eprint!("approve the {} row(s) whose price falls ({})? Otherwise the Root keeps metering them at their \
                    old price until `init-root catalog approve` [y/N] ", lowered.len(), lowered.join(", "));
                let mut ans = String::new();
                std::io::stdin().read_line(&mut ans).is_ok() && matches!(ans.trim(), "y" | "Y" | "yes")
            });
            let text = String::from_utf8_lossy(&b).into_owned();
            apply_own(p, json!({"allow_downgrade": down, "approve_decreases": approve, "sig": sig, "toml": text}))
                .map_or_else(|(c, m)| fail(c, &m), |v| { show(&v); 0 })
        }
        ["catalog", "approve", ..] => {
            let rows: Vec<&str> = words.iter().skip(2).copied().collect();
            if rows.is_empty() != all {
                return fail(64, "usage: init-root catalog approve <provider>/<model>… | --all");
            }
            let args = if all { json!({"all": true}) } else { json!({"rows": rows}) };
            own(p, "catalog.approve", args).map_or_else(|(c, m)| fail(c, &m), |v| { show(&v); 0 })
        }
        _ => fail(64, "usage: init-root catalog status [--json] | check <file> | diff <file> [--json] | update --from <dir> [--yes] \
            [--allow-downgrade] [--approve-decreases] | update --rollback [--yes] | approve <provider>/<model>… | --all"),
    }
}
