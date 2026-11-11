//! Providers v2 PV-17 (docs/providers-v2.md §3.7, §4.4): the owner's model requests over owner.sock and their lines.
//!
//! - `models.list{}`: every model the charter routes, and the catalog's other rows of those providers, with the
//!   current window's price, whether a key is there, and the reason a row cannot be selected.
//! - `model.select{provider, model, effort?}`: the owner's default. The Root writes `ROOT_HOME/state/model.json`,
//!   publishes `INIT_HOME/root/model.json` (zone read-only) and appends `model_select`; the kernel watches the file and
//!   restarts the body on the new model at its next idle point (kernel/supervise.md, PV-09). `model.use` (v0.5, which
//!   edits `[model]` in kernel/config.toml) clears the selection, so the newest choice is always the one that runs.
//! - Lines (`init-root attach`): `/model`, `/model <provider>/<model> [effort]`, `/providers`; `/login <provider>`,
//!   `/login <provider> background off` and `/logout <provider>` call lane AUTH's sign-in (`auth::oauth`), whose
//!   background consent (`on`) needs the typed phrase of the TUI or the CLI. (`/key …` never gets here: the line
//!   guard, link.rs `held_back`, refuses it first.)

use crate::link::{Refusal, Root, lock};
use crate::util::{icj, now_ms, rfc3339, write_atomic};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

/// `ROOT_HOME`-relative: the owner's selection (0600); its published copy is `INIT_HOME/root/model.json` (0644).
pub const STATE: &str = "state/model.json";
pub const VIEW: &str = "root/model.json";

/// The selection in force: `model.json` when there is one, else `[model]` (the v0.5 `providers.list` `selected`).
fn default_of(p: &crate::install::Paths, listed: &Value) -> Value {
    std::fs::read(p.r(STATE))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .map(|v| json!({"effort": v["effort"], "model": v["model"], "provider": v["provider"]}))
        .unwrap_or_else(|| listed["selected"].clone())
}

/// The window in force now and its prices, from a published `price` (µUSD per million tokens).
fn price_now(a: &crate::catalog::Active, price: &Value, now: i64) -> Value {
    let windows = &price["windows"];
    let w = match price["schedule"].as_str().and_then(|s| a.cat.schedules.get(s)) {
        Some(s) => crate::catalog::price::weekly(s, now).to_string(),
        None => windows.as_object().and_then(|o| o.keys().next().cloned()).unwrap_or_else(|| "standard".into()),
    };
    let p = &windows[&w];
    json!({"cached_musd": p["cached_input"], "input_musd": p["input"], "output_musd": p["output"], "window": w})
}

/// `models.list`'s rows (the charter's models first, in its order, then the catalog's other rows of its providers).
fn rows(root: &Root) -> Result<(Value, Vec<Value>), Refusal> {
    let listed = crate::providers::list(&root.p).map_err(|m| ("root.mode", m))?;
    let a = root.catalog.get();
    let (level, owner, accept) = {
        let st = lock(&root.st);
        let ch = st.charter.as_ref().map(|l| &l.ch);
        (st.level.level, ch.map(|c| crate::egress::owner_prices(c, &a.cat)).unwrap_or_default(),
            ch.map(|c| c.catalog.accept_unverified.clone()).unwrap_or_default())
    };
    // the view the Root publishes (link.rs): the charter's owner prices and the rows it accepts unverified
    let view = crate::catalog::view(&a, &owner, &accept);
    let now = now_ms();
    let cat = |key: &str| view["models"].as_array().and_then(|ms| ms.iter().find(|m| m["key"] == key)).cloned();
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for m in listed["models"].as_array().into_iter().flatten() {
        let (pid, mid) = (m["provider"].as_str().unwrap_or(""), m["model"].as_str().unwrap_or(""));
        let key = format!("{pid}/{mid}");
        seen.insert(key.clone());
        let c = cat(&key);
        let ks = m["key"].as_str().unwrap_or("missing");
        let ready = matches!(ks, "present" | "not_required");
        let min_level = m["min_level"].as_u64().unwrap_or(0);
        let billing = c.as_ref().and_then(|c| c["billing"].as_str()).unwrap_or("tokens").to_string();
        let price = match (c.as_ref().map(|c| &c["price"]), owner.get(&(pid.to_string(), mid.to_string()))) {
            (Some(p), _) if p.is_object() => price_now(&a, p, now),
            (_, Some(o)) => json!({"cached_musd": o.cached, "input_musd": o.input, "output_musd": o.output, "window": "standard"}),
            _ => Value::Null,
        };
        let why = if c.as_ref().is_some_and(|c| c["enabled"] == false) {
            Some(format!("disabled: {}", c.as_ref().and_then(|c| c["why_not"].as_str()).unwrap_or("unverified")))
        } else if price.is_null() && billing == "tokens" {
            Some("unpriced".into())
        } else if min_level > 0 {
            Some(format!("level {min_level}"))
        } else if !ready {
            Some(format!("no key ({ks})"))
        } else {
            None
        };
        out.push(row(pid, mid, c.as_ref(), price, &billing, min_level, ready, why, m));
    }
    // The catalog's other rows of the providers the charter routes: shown, not selectable (the charter lists models).
    let pids: std::collections::BTreeSet<String> = listed["providers"].as_array().into_iter().flatten().filter_map(|p| p["id"].as_str().map(String::from)).collect();
    for c in view["models"].as_array().into_iter().flatten() {
        let key = c["key"].as_str().unwrap_or("");
        if seen.contains(key) || !pids.contains(c["provider"].as_str().unwrap_or("")) {
            continue;
        }
        let price = if c["price"].is_object() { price_now(&a, &c["price"], now) } else { Value::Null };
        let (pid, mid) = (c["provider"].as_str().unwrap_or(""), c["model"].as_str().unwrap_or(""));
        let billing = c["billing"].as_str().unwrap_or("tokens").to_string();
        out.push(row(pid, mid, Some(c), price, &billing, 0, false, Some("not in the charter".into()), &Value::Null));
    }
    let default = default_of(&root.p, &listed);
    Ok((json!({"catalog_version": a.cat.version, "default": default, "level": level}), out))
}

#[allow(clippy::too_many_arguments)]
fn row(pid: &str, mid: &str, c: Option<&Value>, price: Value, billing: &str, min_level: u64, ready: bool, why: Option<String>, listed: &Value) -> Value {
    let f = |k: &str| c.map_or(Value::Null, |c| c[k].clone());
    // lane U's one reader of a row's effort levels and default (`catalog::effort_levels`)
    let (effort, default_effort): (Vec<Value>, Value) = match c.filter(|c| c["effort"].is_object()) {
        Some(c) => {
            let (levels, d) = crate::catalog::effort_levels(c);
            (levels.into_iter().map(Value::from).collect(), d.map_or(Value::Null, Value::from))
        }
        None => (listed["effort"].as_array().cloned().unwrap_or_default(), c.map_or_else(|| listed["default_effort"].clone(), |c| c["default_effort"].clone())),
    };
    let changes: Vec<Value> = c.and_then(|c| c["price"]["changes"].as_array()).into_iter().flatten().map(|x| x["effective"].clone()).collect();
    let mut r = json!({"billing": billing, "context": f("context"), "display": f("display"), "effort": effort,
        "default_effort": default_effort,
        "max_out": f("max_out"), "min_level": min_level, "model": mid, "price": price, "provider": pid, "ready": ready,
        "selectable": why.is_none(), "status": f("status"), "tier": f("tier"),
        "wire_verified": c.map_or(json!("none"), |c| c["wire_verified"].clone())});
    if let Some(w) = why {
        r["why_not"] = json!(w);
    }
    if !changes.is_empty() {
        r["changes"] = json!(changes);
    }
    if let Some(v) = c.map(|c| &c["price"]["valid_until"]).filter(|v| v.is_string()) {
        r["valid_until"] = v.clone();
    }
    r
}

/// `models.list{}` (§4.4).
pub fn list_req(root: &Root) -> Result<Value, Refusal> {
    let (mut head, rows) = rows(root)?;
    head["models"] = json!(rows);
    Ok(head)
}

/// `model.select{provider, model, effort?}` (§3.7, §4.4).
pub fn select_req(root: &Root, a: &Value) -> Result<Value, Refusal> {
    let (pv, mv) = (a["provider"].as_str().unwrap_or(""), a["model"].as_str().unwrap_or(""));
    let effort = match &a["effort"] {
        Value::Null => None,
        Value::String(e) => Some(e.clone()),
        _ => return Err(("root.args", "effort must be a string: low, medium, high, xhigh or max".into())),
    };
    let (_, rows) = rows(root)?;
    let Some(r) = rows.iter().find(|r| r["provider"] == pv && r["model"] == mv) else {
        return Err(("model.unknown", format!("{pv}/{mv} is not a model the charter routes")));
    };
    if let Some(why) = r["why_not"].as_str() {
        let code = if why.starts_with("level") {
            "model.level"
        } else if why.starts_with("no key") {
            "model.not_ready"
        } else if why == "not in the charter" {
            "model.unknown"
        } else {
            "model.unpriced"
        };
        return Err((code, format!("{pv}/{mv} cannot be the default: {why}")));
    }
    let offered: Vec<&str> = r["effort"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let effort = match effort {
        Some(e) if !offered.is_empty() && !offered.contains(&e.as_str()) => {
            return Err(("root.args", format!("{pv}/{mv} takes the effort {}", offered.join(", "))));
        }
        Some(e) if offered.is_empty() => {
            return Err(("root.args", format!("{pv}/{mv} has no reasoning effort to choose ({e} given)")));
        }
        Some(e) => Some(e),
        None => r["default_effort"].as_str().map(String::from),
    };
    let sel = json!({"effort": effort, "model": mv, "provider": pv, "selected_at": rfc3339(now_ms()), "v": 1});
    let text = format!("{}\n", icj(&sel).map_err(|e| ("root.io", e.to_string()))?);
    let io = |e: std::io::Error| ("root.io", e.to_string());
    write_atomic(&root.p.r(STATE), text.as_bytes(), 0o600).map_err(io)?;
    if root.p.i("root").is_dir() {
        write_atomic(&root.p.i(VIEW), text.as_bytes(), 0o644).map_err(io)?;
    }
    root.append("model_select", json!({"effort": effort, "model": mv, "provider": pv}));
    let at = effort.as_deref().map(|e| format!(" (effort {e})")).unwrap_or_default();
    root.notice("info", &format!("[root] model: {pv}/{mv}{at}; the agent switches to it at its next idle point"));
    if let Some(e) = root.egress.get() {
        e.reload_default(); // lane EGR: at L0 and in safe mode the egress forwards only this default
    }
    Ok(json!({"applies": "next_idle", "default": {"effort": effort, "model": mv, "provider": pv}}))
}

/// `model.use` (kernel/config.toml's `[model]`) is now the owner's choice: no selection may override it. A running
/// egress reads the (absent) default again.
pub fn clear(p: &crate::install::Paths, egress: Option<&crate::egress::Egress>) {
    for f in [p.r(STATE), p.i(VIEW)] {
        let _ = remove_exact(&f);
    }
    if let Some(e) = egress {
        e.reload_default();
    }
}

fn remove_exact(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

fn usd(musd: &Value) -> String {
    musd.as_u64().map_or_else(|| "?".into(), |m| format!("${}", crate::providers::usd(m)))
}

/// `/model`'s text: one line per row, the default marked, the reason a row cannot be chosen.
fn list_text(head: &Value, rows: &[Value]) -> String {
    let d = &head["default"];
    let mut s = format!("[root] models (catalog {}; default {}/{}{}):", head["catalog_version"].as_str().unwrap_or("?"),
        d["provider"].as_str().unwrap_or("?"), d["model"].as_str().unwrap_or("?"),
        d["effort"].as_str().map(|e| format!(" at {e}")).unwrap_or_default());
    for r in rows {
        let mark = if r["provider"] == d["provider"] && r["model"] == d["model"] { "*" } else if r["selectable"] == true { " " } else { "-" };
        let p = &r["price"];
        let price = if p.is_null() { r["billing"].as_str().unwrap_or("").to_string() } else { format!("{} in / {} out per MTok", usd(&p["input_musd"]), usd(&p["output_musd"])) };
        let why = r["why_not"].as_str().map(|w| format!("; {w}")).unwrap_or_default();
        let lt = if r["wire_verified"] != "live" { "; not live-tested" } else { "" };
        s += &format!("\n {mark} {}/{} ({price}{lt}{why})", r["provider"].as_str().unwrap_or(""), r["model"].as_str().unwrap_or(""));
    }
    s + "\n/model <provider>/<model> [effort] chooses one."
}

/// The owner lines this module answers (`link.rs` `line`, after the line guard). True when it took the line.
pub fn line(root: &Arc<Root>, t: &str) -> bool {
    let (head, rest) = t.split_once(' ').map_or((t, ""), |(h, r)| (h, r.trim()));
    match head {
        "/model" if rest.is_empty() => match rows(root) {
            Ok((h, rows)) => root.notice("info", &list_text(&h, &rows)),
            Err((_, m)) => root.notice("warn", &format!("[root] {m}")),
        },
        "/model" => {
            let mut w = rest.split_whitespace();
            let (pm, effort) = (w.next().unwrap_or(""), w.next());
            match (pm.split_once('/'), w.next()) {
                (Some((p, m)), None) => {
                    if let Err((_, msg)) = select_req(root, &json!({"effort": effort, "model": m, "provider": p})) {
                        root.notice("warn", &format!("[root] {msg}"));
                    }
                }
                _ => root.notice("warn", "[root] /model <provider>/<model> [effort]"),
            }
        }
        "/providers" if rest.is_empty() => match crate::providers::list(&root.p) {
            Ok(l) => {
                let mut s = String::from("[root] providers:");
                for p in l["providers"].as_array().into_iter().flatten() {
                    s += &format!("\n  {} ({}, key {}, {})", p["id"].as_str().unwrap_or(""), p["api"].as_str().unwrap_or(""),
                        p["key"].as_str().unwrap_or(""), p["tested"].as_str().unwrap_or(""));
                }
                root.notice("info", &s);
            }
            Err(m) => root.notice("warn", &format!("[root] {m}")),
        },
        "/login" | "/logout" => {
            use crate::auth::oauth;
            let w: Vec<&str> = rest.split_whitespace().collect();
            let pid = w.first().copied().unwrap_or("");
            let r = match (head, &w[..]) {
                ("/login", [_]) => oauth::login_start(root, &json!({"provider": pid})).map(|v| format!("[root] sign in at {} (valid {} s); the Root says when \
                    it completes", v["url"].as_str().unwrap_or(""), v["expires_in_s"])),
                ("/login", [_, "background", "off"]) => oauth::consent(root, &json!({"background": false, "provider": pid})).map(|_| "[root] background use of \
                    the plan is off".to_string()),
                ("/login", [p, "background", "on"]) => Err(("root.confirm", format!("background use needs your typed consent: /login {p} \
                    background on in the TUI, or {}", root.p.cmd(&format!("login {p} --background on"))), Value::Null)),
                ("/logout", [_]) => oauth::logout(root, &json!({"provider": pid})).map(|v| if v["revoked"] == true { "[root] signed out".to_string() } else {
                    "[root] signed out here; OpenAI did not confirm the revocation: disconnect INIT Agent in ChatGPT, Settings, Connected apps".to_string() }),
                _ => Err(("root.args", format!("{head} <provider>{}", if head == "/login" { " [background off]" } else { "" }), Value::Null)),
            };
            match r {
                Ok(m) => root.notice("info", &m),
                Err((_, m, _)) => root.notice("warn", &format!("[root] {m}")),
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// The kernel proxy's view fixtures are this Root's own view of its built-in catalog: one with no charter prices
    /// (every row catalog-priced, as under charter schema 2) and one with the charter template's owner prices. When
    /// the built-in catalog changes, regenerate them with `UPDATE_GOLDEN=1` (the kernel's PV-09 tests read them).
    #[test]
    fn the_kernel_view_fixtures_are_this_root_s_view() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../kernel/crates/kernel-proxy/tests/fixtures/view");
        let a = crate::catalog::Active { cat: crate::catalog::embedded(), source: "embedded" };
        let src = crate::charter::template().replace("REPLACE ME: what INIT is for, in your words.", "the view fixtures");
        let cx = crate::charter::Ctx { root_home: Path::new("/init-kt-no-root-home"), init_home: Path::new("/init-kt-no-init-home"), home: Path::new("/init-kt-no-home") };
        let ch = crate::charter::parse(&src, &cx).map_err(|e| e.iter().map(|f| f.msg.clone()).collect::<Vec<_>>()).unwrap().0;
        let template = crate::egress::owner_prices(&ch, &a.cat);
        assert!(!template.is_empty(), "the template prices its models");
        for (name, owner) in [("catalog-embedded.json", Default::default()), ("catalog-template.json", template)] {
            let text = format!("{}\n", crate::util::icj(&crate::catalog::view(&a, &owner, &[])).unwrap());
            let path = dir.join(name);
            if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, &text).unwrap();
            }
            let have = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(have == text, "{} is not this Root's view: regenerate it with UPDATE_GOLDEN=1", path.display());
        }
    }
}
