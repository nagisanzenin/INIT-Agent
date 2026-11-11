//! Providers v2 §3.2.6 (PV-04): price decreases need the owner. For each catalog row the Root keeps the price it last
//! metered each element with (window, tier, class), and meters a lower catalog price at that floor until the owner
//! approves the row's decreases for the catalog version in force (`catalog approve`, or at `catalog update`). Increases
//! apply at once. A charter (owner) price is an approval by construction and has no floor. `ROOT_HOME/catalog/floors.json`.

use super::price::{self, Prices};
use super::Catalog;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

const CLASSES: [&str; 7] = ["input", "cached", "w5", "w30", "w60", "w720", "output"];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Floors {
    /// row key → `"<window>/<tier threshold or base>/<class>"` → µUSD per 1M tokens last metered.
    #[serde(default)]
    rows: BTreeMap<String, BTreeMap<String, u64>>,
    /// row key → the catalog version whose decreases the owner approved for it (Q1: scheduled ones included).
    #[serde(default)]
    approved: BTreeMap<String, String>,
}

fn get(p: &Prices, c: &str) -> u64 {
    [p.input, p.cached, p.w5, p.w30, p.w60, p.w720, p.output][CLASSES.iter().position(|x| *x == c).unwrap_or(0)]
}

fn put(p: &mut Prices, c: &str, v: u64) {
    let f = match c { "input" => &mut p.input, "cached" => &mut p.cached, "w5" => &mut p.w5, "w30" => &mut p.w30, "w60" => &mut p.w60,
        "w720" => &mut p.w720, _ => &mut p.output };
    *f = v;
}

fn key(window: &str, tier: Option<u64>, c: &str) -> String {
    format!("{window}/{}/{c}", tier.map_or("base".into(), |t| t.to_string()))
}

impl Floors {
    pub fn load(rh: &Path) -> Floors {
        std::fs::read(rh.join("catalog/floors.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, rh: &Path) -> std::io::Result<()> {
        std::fs::DirBuilder::new().recursive(true).create(rh.join("catalog"))?;
        crate::util::write_atomic(&rh.join("catalog/floors.json"), format!("{}\n", crate::util::icj(&serde_json::to_value(self)?)?).as_bytes(), 0o600)
    }

    fn approved(&self, row: &str, version: &str) -> bool {
        self.approved.get(row).is_some_and(|v| v == version)
    }

    /// The prices a catalog row is metered with: each class at least its floor, unless the owner approved the row's
    /// decreases for `version`; and whether a floor held one.
    pub fn apply(&self, row: &str, version: &str, window: &str, tier: Option<u64>, mut p: Prices) -> (Prices, bool) {
        let (Some(f), false) = (self.rows.get(row), self.approved(row, version)) else { return (p, false) };
        let mut held = false;
        for c in CLASSES {
            if let Some(&v) = f.get(&key(window, tier, c)).filter(|v| **v > get(&p, c)) {
                put(&mut p, c, v);
                held = true;
            }
        }
        (p, held)
    }

    /// After a request was metered with `p`: the new floors. True when one changed (the caller saves the file).
    pub fn record(&mut self, row: &str, window: &str, tier: Option<u64>, p: &Prices) -> bool {
        let f = self.rows.entry(row.to_string()).or_default();
        let mut changed = false;
        for c in CLASSES {
            changed |= f.insert(key(window, tier, c), get(p, c)) != Some(get(p, c));
        }
        changed
    }

    pub fn approve(&mut self, row: &str, version: &str) {
        self.approved.insert(row.to_string(), version.to_string());
    }

    /// Decreases waiting for the owner at `now`: (row, element, floor, catalog price), for rows not approved for the
    /// catalog in force.
    pub fn pending(&self, cat: &Catalog, now: i64) -> Vec<(String, String, u64, u64)> {
        let mut out = Vec::new();
        for (row, f) in self.rows.iter().filter(|(r, _)| !self.approved(r, &cat.version)) {
            let Some(rate) = cat.models.get(row).and_then(|m| m.rate.as_ref()).filter(|r| !r.zero) else { continue };
            for (k, &floor) in f {
                let mut it = k.splitn(3, '/');
                let (Some(w), Some(t), Some(c)) = (it.next(), it.next(), it.next()) else { continue };
                if let Some(p) = price::element(rate, now, w, t.parse().ok()).filter(|p| get(p, c) < floor) {
                    out.push((row.clone(), k.clone(), floor, get(&p, c)));
                }
            }
        }
        out
    }
}

/// The rows a catalog update lowers a price of (the diff's `decrease` entries): what `--approve-decreases` approves.
pub fn lowered(diff: &serde_json::Value) -> Vec<String> {
    let mut rows: Vec<String> = diff["repriced"].as_array().into_iter().flatten().filter(|r| r["decrease"] == true)
        .filter_map(|r| r["row"].as_str().map(String::from)).collect();
    rows.dedup();
    rows
}
