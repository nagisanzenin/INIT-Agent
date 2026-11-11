//! PV-06 (providers v2 §3.4.2, §3.4.3): the Root's credential store. A [`Backend`] holds items; the index
//! `keys/store.json` (0600) says which backend holds each item and its kind, never a secret. Two backends are built:
//! `file`, today's 0600 files (R-F4), and on macOS `keychain` (keychain.rs: Security.framework in process, so an
//! item's ACL trusts init-root alone). Not built: `secret-service` (Linux keeps `file`: the Secret Service has no
//! per-application ACL, so it would guard no better than a 0600 file, and its CLI cannot be tested off Linux) and
//! `wincred` (Windows ships after v0.6, docs/platforms.md §3.5.2).
//! An item the index does not list is read where v0.5 kept it (`keys/providers/<id>`) whatever `keys.store` says,
//! so an upgrade keeps every key without re-entry (KS-01). Test mode uses `file` only (KS-08).

pub mod guard;
#[cfg(test)]
mod tests;

use crate::sys;
use crate::util::{self, bad, icj, now_ms, rfc3339, write_atomic};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// `auto` picks the platform store only when this is true. Off in v0.6.0: the keychain path has not run against a
/// real keychain (KS-02r needs the owner's go), and an ad-hoc-signed Root is a new code identity at every upgrade, which
/// the item ACL makes the owner approve (docs/root/egress.md §3.2). `keys.store = "keychain"` opts in.
const AUTO_PLATFORM: bool = false;
/// `keys.store` values (charter rule C19), the default first.
pub const STORES: [&str; 3] = ["auto", "keychain", "file"];
/// The stored size limit of a structured credential (a service-account key, reduced, is about 1.9 KB).
const JSON_MAX: usize = 4096;

/// A credential in memory: no `Debug`, `Display` or `Serialize`; zeroed on drop.
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(b: Vec<u8>) -> Secret {
        Secret(b)
    }
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        sys::zero(&mut self.0);
    }
}

/// One item; its account string is `<kind>/<provider>`, e.g. `api/deepseek`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemId {
    pub kind: &'static str,
    pub provider: String,
}

impl ItemId {
    pub fn api(provider: &str) -> ItemId {
        ItemId { kind: "api", provider: provider.into() }
    }
    pub fn account(&self) -> String {
        format!("{}/{}", self.kind, self.provider)
    }
    fn parse(account: &str) -> Option<ItemId> {
        let (k, p) = account.split_once('/')?;
        let kind = ["api", "oauth"].into_iter().find(|x| *x == k)?;
        crate::providers::provider_id_ok(p).then(|| ItemId { kind, provider: p.into() })
    }
}

pub trait Backend: Send + Sync {
    fn name(&self) -> &'static str;
    fn get(&self, item: &ItemId) -> io::Result<Option<Secret>>;
    fn put(&self, item: &ItemId, s: &Secret) -> io::Result<()>;
    fn delete(&self, item: &ItemId) -> io::Result<bool>;
    /// Put, get and delete of a canary item.
    fn probe(&self) -> io::Result<()> {
        let id = ItemId { kind: "probe", provider: "canary".into() };
        let c = Secret::new(util::hex(&util::random::<16>()?).into_bytes());
        self.put(&id, &c)?;
        let got = self.get(&id);
        self.delete(&id)?;
        match got? {
            Some(g) if g.bytes() == c.bytes() => Ok(()),
            _ => Err(bad("the canary did not read back")),
        }
    }
}

/// `file`: `ROOT_HOME/keys/providers/<id>` and `keys/oauth/<id>.json`, 0600 in 0700 (R-F4, unchanged).
pub struct File(PathBuf);

impl File {
    fn path(&self, item: &ItemId) -> io::Result<PathBuf> {
        match item.kind {
            "api" => Ok(self.0.join("keys/providers").join(&item.provider)),
            "oauth" => Ok(self.0.join("keys/oauth").join(format!("{}.json", item.provider))),
            _ => Err(bad("the file store keeps no such item")),
        }
    }
}

impl Backend for File {
    fn name(&self) -> &'static str {
        "file"
    }
    fn get(&self, item: &ItemId) -> io::Result<Option<Secret>> {
        match util::read_secret(&self.path(item)?) {
            Ok(b) => Ok(Some(Secret(b))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn put(&self, item: &ItemId, s: &Secret) -> io::Result<()> {
        write_atomic(&self.path(item)?, s.bytes(), 0o600)
    }
    fn delete(&self, item: &ItemId) -> io::Result<bool> {
        match std::fs::remove_file(self.path(item)?) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn probe(&self) -> io::Result<()> {
        Ok(())
    }
}

/// `keychain` (macOS): the default keychain through sys/keychain.rs, service `dev.init.root`, account `<kind>/<provider>`.
#[cfg(target_os = "macos")]
struct Keychain;

#[cfg(target_os = "macos")]
impl Backend for Keychain {
    fn name(&self) -> &'static str {
        "keychain"
    }
    fn get(&self, item: &ItemId) -> io::Result<Option<Secret>> {
        Ok(sys::keychain::find(&item.account())?.map(Secret))
    }
    fn put(&self, item: &ItemId, s: &Secret) -> io::Result<()> {
        sys::keychain::put(&item.account(), s.bytes())
    }
    fn delete(&self, item: &ItemId) -> io::Result<bool> {
        sys::keychain::delete(&item.account())
    }
}

/// An index row (`keys/store.json`).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub backend: String,
    pub kind: String,
    pub set_at: Option<String>,
}

pub struct Store {
    rh: PathBuf,
    pref: String,
    test_mode: bool,
    file: File,
    platform: Option<Box<dyn Backend>>,
    /// Whether new items go to the platform store, and why not when it was chosen (alert `keystore_fallback`).
    target: OnceLock<(bool, Option<String>)>,
}

impl Store {
    /// The store for `keys.store = pref`. Opening touches no backend; only the first write probes the platform store.
    pub fn open(rh: &Path, pref: &str, test_mode: bool) -> Store {
        #[cfg(target_os = "macos")]
        let platform: Option<Box<dyn Backend>> = (!test_mode).then(|| Box::new(Keychain) as Box<dyn Backend>);
        #[cfg(not(target_os = "macos"))]
        let platform = None;
        Store::with(rh, pref, test_mode, platform)
    }

    fn with(rh: &Path, pref: &str, test_mode: bool, platform: Option<Box<dyn Backend>>) -> Store {
        Store { rh: rh.into(), pref: pref.into(), test_mode, file: File(rh.into()), platform, target: OnceLock::new() }
    }

    fn backend(&self, name: &str) -> Option<&dyn Backend> {
        match name {
            "file" => Some(&self.file),
            n => self.platform.as_deref().filter(|b| b.name() == n),
        }
    }

    /// Where a new item goes, and the reason when the chosen platform store is not used.
    pub fn target(&self) -> (&dyn Backend, Option<String>) {
        let want = !self.test_mode && (self.pref == "keychain" || (self.pref == "auto" && AUTO_PLATFORM));
        let (plat, why) = self.target.get_or_init(|| match (&self.platform, want) {
            (_, false) => (false, None),
            (None, true) => (false, Some("this platform has no keychain backend in this release".into())),
            (Some(b), true) => match b.probe() {
                Ok(()) => (true, None),
                Err(e) => (false, Some(format!("the {} probe failed ({e})", b.name()))),
            },
        });
        match self.platform.as_deref() {
            Some(b) if *plat => (b, None),
            _ => (&self.file, why.clone()),
        }
    }

    fn index(&self) -> io::Result<BTreeMap<String, Entry>> {
        read_index(&self.rh.join("keys/store.json")).map(Option::unwrap_or_default)
    }

    fn save(&self, ix: &BTreeMap<String, Entry>) -> io::Result<()> {
        write_index(&self.rh.join("keys/store.json"), ix)
    }

    /// Every item: the index, then the v0.5 files it does not list (`file`, `api_key`).
    pub fn list(&self) -> io::Result<Vec<(ItemId, Entry)>> {
        let ix = self.index()?;
        let mut out: Vec<(ItemId, Entry)> = ix.iter().filter_map(|(a, e)| Some((ItemId::parse(a)?, e.clone()))).collect();
        for f in std::fs::read_dir(self.rh.join("keys/providers")).into_iter().flatten().flatten() {
            let id = ItemId::api(&f.file_name().to_string_lossy());
            if crate::providers::provider_id_ok(&id.provider) && !ix.contains_key(&id.account()) {
                out.push((id, Entry { backend: "file".into(), kind: "api_key".into(), set_at: None }));
            }
        }
        Ok(out)
    }

    /// The item and its kind, checked: `missing`, `insecure` (a bad file or value), `refused` (test mode, not a
    /// `test-` key) or `locked` (a backend that did not answer, or one this Root cannot use).
    pub fn load(&self, id: &ItemId) -> Result<(Secret, String), &'static str> {
        let ix = self.index().map_err(|_| "insecure")?;
        let (b, kind) = match ix.get(&id.account()) {
            Some(e) => (self.backend(&e.backend).ok_or("locked")?, e.kind.clone()),
            None => (&self.file as &dyn Backend, "api_key".to_string()),
        };
        let mut s = match b.get(id) {
            Ok(Some(s)) => s,
            Ok(None) => return Err("missing"),
            Err(_) => return Err(if b.name() == "file" { "insecure" } else { "locked" }),
        };
        if kind == "api_key" {
            while s.0.last().is_some_and(|c| *c == b'\n' || *c == b'\r') {
                s.0.pop();
            }
        }
        match check(&kind, s.bytes(), self.test_mode) {
            Ok(()) => Ok((s, kind)),
            Err(("keys.test_mode", _)) => Err("refused"),
            Err(_) => Err("insecure"),
        }
    }

    /// The state `keys check` and `providers.list` show; never the value.
    pub fn state(&self, id: &ItemId) -> &'static str {
        self.load(id).map_or_else(|e| e, |_| "present")
    }

    /// Stores `s` as `kind` where [`Store::target`] says; a copy another backend held is deleted by its exact item.
    pub fn put(&self, id: &ItemId, kind: &str, s: &Secret) -> io::Result<&'static str> {
        check(kind, s.bytes(), self.test_mode).map_err(|(_, m)| bad(m))?;
        let mut ix = self.index()?;
        let (b, _) = self.target();
        b.put(id, s)?;
        let old = ix.insert(id.account(), Entry { backend: b.name().into(), kind: kind.into(), set_at: Some(rfc3339(now_ms())) });
        self.save(&ix)?;
        let was = old.map_or_else(|| "file".to_string(), |e| e.backend);
        if was != b.name() && let Some(o) = self.backend(&was) {
            o.delete(id)?;
        }
        Ok(b.name())
    }

    /// Deletes the item from the backend the index names and from the v0.5 file. True when anything was deleted.
    pub fn delete(&self, id: &ItemId) -> io::Result<bool> {
        let mut ix = self.index()?;
        let mut gone = match ix.remove(&id.account()).and_then(|e| self.backend(&e.backend).filter(|b| b.name() != "file")) {
            Some(b) => b.delete(id)?,
            None => false,
        };
        gone |= self.file.delete(id)?;
        self.save(&ix)?;
        Ok(gone)
    }

    /// `keys move --to keychain|file`: each item is written to `to`, read back equal, indexed, then deleted from its
    /// old backend by its exact item. Returns the accounts moved.
    pub fn move_to(&self, to: &str) -> io::Result<Vec<String>> {
        let dst = self.backend(to).ok_or_else(|| bad(format!("the {to} store is not available here")))?;
        dst.probe()?;
        let mut moved = Vec::new();
        for (id, e) in self.list()? {
            if e.backend == to {
                continue;
            }
            let src = self.backend(&e.backend).ok_or_else(|| bad(format!("{}: the {} store is not available here", id.account(), e.backend)))?;
            let (s, _) = self.load(&id).map_err(|st| bad(format!("{}: {st} in the {} store", id.account(), e.backend)))?;
            dst.put(&id, &s)?;
            if dst.get(&id)?.is_none_or(|g| g.bytes() != s.bytes()) {
                return Err(bad(format!("{}: the {to} copy did not read back", id.account())));
            }
            let mut ix = self.index()?;
            ix.insert(id.account(), Entry { backend: to.into(), ..e });
            self.save(&ix)?;
            src.delete(&id)?;
            moved.push(id.account());
        }
        Ok(moved)
    }
}

/// The `credential{provider, kind, action, backend}` records (providers v2 §4.7) the store implies since the last call:
/// `set` (a new or re-set item), `moved` (another backend) and `delete`. The daemon appends them at start and at each
/// `keys.reload`, so a CLI change reaches the lineage through its one writer. The first call after an upgrade only
/// remembers what is there (`state/keys-recorded.json`): an existing key was not just set. No secret, no account.
pub fn changes(rh: &Path) -> io::Result<Vec<Value>> {
    let now: BTreeMap<String, Entry> = Store::with(rh, "file", false, None).list()?.into_iter().map(|(i, e)| (i.account(), e)).collect();
    let path = rh.join("state/keys-recorded.json");
    let Some(seen) = read_index(&path)? else {
        write_index(&path, &now)?;
        return Ok(Vec::new());
    };
    let rec = |a: &str, e: &Entry, action: &str| {
        let provider = a.split_once('/').map_or(a, |x| x.1);
        json!({"action": action, "backend": e.backend, "kind": e.kind, "provider": provider})
    };
    let mut out: Vec<Value> = now.iter().filter_map(|(a, e)| match seen.get(a) {
        Some(o) if o.backend != e.backend => Some(rec(a, e, "moved")),
        Some(o) if o.set_at == e.set_at => None,
        _ => Some(rec(a, e, "set")),
    }).collect();
    out.extend(seen.iter().filter(|(a, _)| !now.contains_key(*a)).map(|(a, o)| rec(a, o, "delete")));
    // PV-08: a sign-in's tokens rotate at every refresh; auth/oauth.rs records login, logout and refresh_failed itself
    out.retain(|r| !r["kind"].as_str().is_some_and(|k| k == "oauth_pkce") || r["action"] == "moved");
    if !out.is_empty() {
        write_index(&path, &now)?;
    }
    Ok(out)
}

/// An index file (`keys/store.json`, `state/keys-recorded.json`); None when there is none.
fn read_index(path: &Path) -> io::Result<Option<BTreeMap<String, Entry>>> {
    let b = match util::read_secret(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    let v: Value = serde_json::from_slice(&b).map_err(|e| bad(format!("{}: {e}", path.display())))?;
    let row = |e: &Value| Some(Entry { backend: e["backend"].as_str()?.into(), kind: e["kind"].as_str()?.into(), set_at: e["set_at"].as_str().map(Into::into) });
    Ok(Some(v["items"].as_object().into_iter().flatten().filter_map(|(a, e)| Some((a.clone(), row(e)?))).collect()))
}

fn write_index(path: &Path, ix: &BTreeMap<String, Entry>) -> io::Result<()> {
    let items: Map<String, Value> = ix.iter().map(|(a, e)| (a.clone(), json!({"backend": e.backend, "kind": e.kind, "set_at": e.set_at}))).collect();
    write_atomic(path, icj(&json!({"items": items, "v": 1}))?.as_bytes(), 0o600)
}

/// The fields each credential kind stores (providers v2 §3.4.1, §4.4), required then optional, and the secret ones a
/// test-mode Root accepts only as `test-…` values.
fn fields(kind: &str) -> Option<(&'static [&'static str], &'static [&'static str], &'static [&'static str])> {
    Some(match kind {
        "aws" => (&["access_key_id", "secret_access_key"], &["session_token"], &["secret_access_key", "session_token"]),
        "azure_client" => (&["tenant", "client_id", "client_secret"], &[], &["client_secret"]),
        "google_sa" => (&["client_email", "private_key", "token_uri"], &[], &[]),
        "google_adc" => (&["client_id", "client_secret", "refresh_token"], &[], &["client_secret", "refresh_token"]),
        _ => return None,
    })
}

/// A stored value is valid for its kind: an `api_key` is 1–512 bytes of UTF-8 without control characters (R-F4); any
/// other kind is a JSON object of its fields, at most 4 KiB. Test mode takes only `test-…` secrets, and a
/// service account only with a `.invalid` address (RFC 2606), so a test Root never holds a real credential.
pub fn check(kind: &str, b: &[u8], test_mode: bool) -> Result<(), (&'static str, String)> {
    let text = |b: &[u8]| std::str::from_utf8(b).is_ok_and(|s| !s.chars().any(char::is_control));
    let real = ("keys.test_mode", "this Root is in test mode: it accepts only keys that start with \"test-\"".to_string());
    if kind == "api_key" {
        if !(1..=512).contains(&b.len()) || !text(b) {
            return Err(("keys.invalid", "a key is 1–512 bytes of UTF-8 without control characters".into()));
        }
        return if test_mode && !b.starts_with(b"test-") { Err(real) } else { Ok(()) };
    }
    if kind == "oauth_pkce" {
        // PV-08: the tokens of a sign-in (auth/oauth.rs); a test-mode Root signs in only at a loopback stand-in issuer
        return if crate::auth::oauth::item_ok(b) { Ok(()) } else { Err(("keys.format", "an oauth_pkce item is the Root's own token record".into())) };
    }
    let (need, opt, secret) = fields(kind).ok_or_else(|| ("keys.format", format!("unknown credential kind {kind:?}")))?;
    let v: Value = serde_json::from_slice(b).map_err(|_| ("keys.format", format!("a {kind} credential is a JSON object")))?;
    let o = v.as_object().filter(|o| b.len() <= JSON_MAX && text(b) && o.keys().all(|k| need.contains(&k.as_str()) || opt.contains(&k.as_str())));
    let o = o.filter(|o| need.iter().all(|f| o.get(*f).and_then(Value::as_str).is_some_and(|s| !s.is_empty())) && o.values().all(Value::is_string));
    let o = o.ok_or_else(|| ("keys.format", format!("a {kind} credential has the fields {}", [need, opt].concat().join(", "))))?;
    let fake = |f: &&str| o.get(*f).and_then(Value::as_str).is_none_or(|s| s.starts_with("test-"));
    if test_mode && !(secret.iter().all(fake) && (kind != "google_sa" || o["client_email"].as_str().is_some_and(|e| e.ends_with(".invalid")))) {
        return Err(real);
    }
    Ok(())
}

/// The stored form of a credential from the owner's fields: the key itself for `api_key` (`{"key"}`), else compact
/// JSON of the kind's fields only. A service-account or ADC file comes as `{"json": "<file text>"}`, and only its
/// listed fields are kept. Every string taken from `f` is zeroed.
pub fn encode(kind: &str, f: &mut Value, test_mode: bool) -> Result<Secret, (&'static str, String)> {
    fn take(v: &mut Value, k: &str) -> Option<Vec<u8>> {
        match v.get_mut(k).map(Value::take) {
            Some(Value::String(s)) => Some(s.into_bytes()),
            _ => None,
        }
    }
    let r = (|| {
        if kind == "api_key" {
            let mut k = take(f, "key").ok_or(("root.args", "keys.set needs fields.key".to_string()))?;
            let t = k.trim_ascii().to_vec();
            sys::zero(&mut k);
            return Ok(Secret(t));
        }
        let (need, opt, _) = fields(kind).ok_or_else(|| ("keys.format", format!("unknown credential kind {kind:?}")))?;
        let mut src = match take(f, "json") {
            Some(mut j) => {
                let v = serde_json::from_slice(&j).map_err(|_| ("keys.format", "the credential file is not JSON".to_string()));
                sys::zero(&mut j);
                v?
            }
            None => f.take(),
        };
        let mut o = Map::new();
        for k in need.iter().chain(opt) {
            if let Some(mut b) = take(&mut src, k) {
                o.insert((*k).into(), Value::String(String::from_utf8(std::mem::take(&mut b)).map_err(|_| ("keys.format", format!("{k} is not UTF-8")))?));
            }
        }
        zero_strings(&mut src);
        let mut v = Value::Object(o);
        let s = icj(&v).map(|s| Secret(s.into_bytes())).map_err(|e| ("keys.format", e.to_string()));
        zero_strings(&mut v);
        s
    })();
    zero_strings(f);
    let s = r?;
    check(kind, s.bytes(), test_mode)?;
    Ok(s)
}

/// Zeroes every string in `v` (the fields of a request that carried a credential).
pub fn zero_strings(v: &mut Value) {
    match v {
        Value::String(s) => {
            let mut b = std::mem::take(s).into_bytes();
            sys::zero(&mut b);
        }
        Value::Array(a) => a.iter_mut().for_each(zero_strings),
        Value::Object(o) => o.values_mut().for_each(zero_strings),
        _ => {}
    }
}
