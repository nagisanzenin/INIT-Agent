//! KS-01, KS-03, KS-08 and the store's rules, against a scratch ROOT_HOME and an in-memory stand-in for the
//! platform store (no keychain is ever touched: keychain.rs has its own, ignored, disposable-user test).

use super::*;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::sync::{Arc, Mutex};

/// A platform store in memory, named `keychain`; `fail` makes every call fail (a locked keychain).
#[derive(Clone, Default)]
struct Mem(Arc<Mutex<BTreeMap<String, Vec<u8>>>>, Arc<Mutex<bool>>);

impl Backend for Mem {
    fn name(&self) -> &'static str {
        "keychain"
    }
    fn get(&self, item: &ItemId) -> io::Result<Option<Secret>> {
        if *self.1.lock().unwrap() { return Err(io::Error::other("locked")) }
        Ok(self.0.lock().unwrap().get(&item.account()).map(|v| Secret::new(v.clone())))
    }
    fn put(&self, item: &ItemId, s: &Secret) -> io::Result<()> {
        if *self.1.lock().unwrap() { return Err(io::Error::other("locked")) }
        self.0.lock().unwrap().insert(item.account(), s.bytes().to_vec());
        Ok(())
    }
    fn delete(&self, item: &ItemId) -> io::Result<bool> {
        Ok(self.0.lock().unwrap().remove(&item.account()).is_some())
    }
}

/// A fresh ROOT_HOME with `keys/providers` (0700), as install makes it.
fn home(tag: &str) -> PathBuf {
    let rh = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../target/test-homes/keys-{tag}-{}", std::process::id()));
    if rh.exists() {
        fs::remove_dir_all(&rh).unwrap(); // exact path, an earlier run of this test
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(rh.join("keys/providers")).unwrap();
    rh
}

/// A v0.5 key file: written by hand with a trailing newline, 0600.
fn legacy(rh: &Path, pid: &str, key: &str) {
    let p = rh.join("keys/providers").join(pid);
    fs::write(&p, format!("{key}\n")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
}

/// The refusal code of an `encode` that must fail (`Secret` has no `Debug`, so `unwrap_err` cannot be used).
fn code(r: Result<Secret, (&'static str, String)>) -> &'static str {
    match r {
        Ok(_) => panic!("encoded"),
        Err(e) => e.0,
    }
}

fn secret(s: &str) -> Secret {
    Secret::new(s.as_bytes().to_vec())
}

/// KS-01: today's key file is found under every `keys.store` value, the platform store present or not, with no
/// index; `keys check` lists it; a file with group bits is `insecure`, never read.
#[test]
fn ks01_a_v05_key_file_is_found_whatever_keys_store_says() {
    let rh = home("ks01");
    legacy(&rh, "deepseek", "sk-v05-0123456789abcdef");
    for pref in STORES {
        for plat in [None, Some(Box::new(Mem::default()) as Box<dyn Backend>)] {
            let s = Store::with(&rh, pref, false, plat);
            let (k, kind) = s.load(&ItemId::api("deepseek")).unwrap_or_else(|e| panic!("{pref}: {e}"));
            assert_eq!((k.bytes(), kind.as_str()), (&b"sk-v05-0123456789abcdef"[..], "api_key"), "{pref}: the trailing newline trimmed");
            let l = s.list().unwrap();
            assert_eq!(l.len(), 1);
            assert_eq!((l[0].0.account(), l[0].1.backend.as_str()), ("api/deepseek".into(), "file"));
        }
    }
    assert!(!rh.join("keys/store.json").exists(), "reading writes no index");
    assert_eq!(Store::open(&rh, "auto", false).state(&ItemId::api("openai")), "missing");
    fs::set_permissions(rh.join("keys/providers/deepseek"), fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(Store::open(&rh, "file", false).state(&ItemId::api("deepseek")), "insecure");
    fs::remove_dir_all(&rh).unwrap();
}

/// KS-03: file → keychain → file. The value is identical, the index follows, the source copy is deleted by its
/// exact path or item; `keys.store` decides only where new items go.
#[test]
fn ks03_move_file_to_keychain_and_back() {
    let rh = home("ks03");
    legacy(&rh, "deepseek", "sk-moved-0123456789");
    let mem = Mem::default();
    let s = Store::with(&rh, "file", false, Some(Box::new(mem.clone())));
    assert_eq!(s.move_to("keychain").unwrap(), vec!["api/deepseek".to_string()]);
    assert!(!rh.join("keys/providers/deepseek").exists(), "the file went");
    assert_eq!(mem.0.lock().unwrap().get("api/deepseek").map(Vec::as_slice), Some(&b"sk-moved-0123456789"[..]), "trimmed when stored");
    let ix = s.index().unwrap();
    assert_eq!((ix["api/deepseek"].backend.as_str(), ix["api/deepseek"].kind.as_str()), ("keychain", "api_key"));
    assert_eq!(s.load(&ItemId::api("deepseek")).unwrap().0.bytes(), b"sk-moved-0123456789");
    assert!(s.move_to("keychain").unwrap().is_empty(), "nothing left to move");
    assert_eq!(s.move_to("file").unwrap(), vec!["api/deepseek".to_string()]);
    assert!(mem.0.lock().unwrap().is_empty(), "the keychain item went");
    assert_eq!(fs::read(rh.join("keys/providers/deepseek")).unwrap(), b"sk-moved-0123456789");
    assert_eq!(fs::metadata(rh.join("keys/providers/deepseek")).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(rh.join("keys/store.json")).unwrap().permissions().mode() & 0o777, 0o600);
    let index = fs::read_to_string(rh.join("keys/store.json")).unwrap();
    assert!(index.contains("\"backend\":\"file\"") && !index.contains("sk-moved"), "{index}");
    // a locked keychain: its items read as `locked`, and nothing moves
    s.move_to("keychain").unwrap();
    *mem.1.lock().unwrap() = true;
    assert_eq!(s.state(&ItemId::api("deepseek")), "locked");
    assert!(s.move_to("file").is_err() && mem.0.lock().unwrap().contains_key("api/deepseek"));
    fs::remove_dir_all(&rh).unwrap();
}

/// Where `put` writes: `file` unless `keychain` (or `auto` once enabled) is chosen and its probe passes; a probe
/// failure falls back to `file` with the reason. A new value replaces the old copy in the other backend.
#[test]
fn put_follows_keys_store_and_the_probe() {
    let rh = home("put");
    legacy(&rh, "deepseek", "sk-old-0123456789");
    let mem = Mem::default();
    let s = Store::with(&rh, "keychain", false, Some(Box::new(mem.clone())));
    assert_eq!(s.put(&ItemId::api("deepseek"), "api_key", &secret("sk-new-0123456789")).unwrap(), "keychain");
    assert!(!rh.join("keys/providers/deepseek").exists(), "the v0.5 file was replaced, not kept beside it");
    assert_eq!(s.load(&ItemId::api("deepseek")).unwrap().0.bytes(), b"sk-new-0123456789");
    assert!(s.delete(&ItemId::api("deepseek")).unwrap() && mem.0.lock().unwrap().is_empty());
    assert_eq!(s.state(&ItemId::api("deepseek")), "missing");
    assert!(!s.delete(&ItemId::api("deepseek")).unwrap());
    let auto = Store::with(&rh, "auto", false, Some(Box::new(mem.clone())));
    assert_eq!(auto.target().0.name(), if AUTO_PLATFORM { "keychain" } else { "file" });
    let locked = Mem::default();
    *locked.1.lock().unwrap() = true;
    let s = Store::with(&rh, "keychain", false, Some(Box::new(locked)));
    let (b, why) = s.target();
    assert_eq!(b.name(), "file");
    assert!(why.unwrap().contains("probe failed"));
    assert_eq!(s.put(&ItemId::api("openai"), "api_key", &secret("sk-fallback-0123456789")).unwrap(), "file");
    fs::remove_dir_all(&rh).unwrap();
}

/// KS-08: test mode stores and reads `file` only, whatever `keys.store` says, and only `test-` values; an index row
/// that names the keychain reads as `locked` instead of opening it.
#[test]
fn ks08_test_mode_is_file_only_and_refuses_real_keys() {
    let rh = home("ks08");
    let mem = Mem::default();
    let s = Store::with(&rh, "keychain", true, None);
    assert_eq!(s.target().0.name(), "file");
    let with_plat = Store::with(&rh, "keychain", true, Some(Box::new(mem.clone())));
    assert_eq!(with_plat.target().0.name(), "file", "test mode never writes to a platform store, even one it has");
    assert!(s.put(&ItemId::api("deepseek"), "api_key", &secret("sk-real-0123456789")).is_err());
    assert_eq!(s.put(&ItemId::api("deepseek"), "api_key", &secret("test-0123456789")).unwrap(), "file");
    legacy(&rh, "openai", "sk-real-0123456789");
    assert_eq!(s.state(&ItemId::api("openai")), "refused");
    // the same home opened outside test mode with a keychain item, then in test mode again
    let prod = Store::with(&rh, "keychain", false, Some(Box::new(mem.clone())));
    prod.put(&ItemId::api("anthropic"), "api_key", &secret("sk-ant-0123456789")).unwrap();
    assert_eq!(s.state(&ItemId::api("anthropic")), "locked");
    assert_eq!(Store::open(&rh, "keychain", true).target().0.name(), "file", "open() gives test mode no platform store");
    fs::remove_dir_all(&rh).unwrap();
}

/// `keys set --kind` / `keys.set{kind, fields}`: each kind keeps exactly its fields; a service-account file keeps
/// three of its fields; malformed input and real-looking test-mode values are refused; the input strings are zeroed.
#[test]
fn encode_keeps_only_each_kinds_fields() {
    let mut f = json!({"key": "  test-k-0123456789\n"});
    assert_eq!(encode("api_key", &mut f, true).unwrap().bytes(), b"test-k-0123456789");
    assert_eq!(f["key"], Value::Null, "taken out of the request");
    let mut f = json!({"access_key_id": "AKIDEXAMPLE", "secret_access_key": "test-wJalr", "extra": "x"});
    assert_eq!(encode("aws", &mut f, true).unwrap().bytes(), br#"{"access_key_id":"AKIDEXAMPLE","secret_access_key":"test-wJalr"}"#);
    assert!(f.is_null(), "the fields were taken out of the request");
    let sa = json!({"type": "service_account", "project_id": "p", "private_key_id": "k1", "client_email": "sa@p.iam.gserviceaccount.com",
        "private_key": concat!("-----BEGIN", " PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----\n"), "token_uri": "https://oauth2.googleapis.com/token"});
    let mut f = json!({"json": sa.to_string()});
    let s = encode("google_sa", &mut f, false).unwrap();
    let v: Value = serde_json::from_slice(s.bytes()).unwrap();
    assert_eq!(v.as_object().unwrap().keys().collect::<Vec<_>>(), ["client_email", "private_key", "token_uri"]);
    assert!(!s.bytes().contains(&b'\n'), "stored as one line: newlines stay escaped");
    assert_eq!(code(encode("google_sa", &mut json!({"json": sa.to_string()}), true)), "keys.test_mode");
    let test_sa = json!({"client_email": "sa@t.invalid", "private_key": "k", "token_uri": "https://oauth2.googleapis.com/token"});
    assert!(encode("google_sa", &mut json!({"json": test_sa.to_string()}), true).is_ok());
    assert_eq!(code(encode("azure_client", &mut json!({"tenant": "t", "client_id": "c"}), false)), "keys.format");
    assert_eq!(code(encode("aws", &mut json!({"access_key_id": "a", "secret_access_key": 5}), false)), "keys.format");
    assert_eq!(code(encode("google_adc", &mut json!({"json": "{not json"}), false)), "keys.format");
    assert_eq!(code(encode("ssh", &mut json!({}), false)), "keys.format");
    assert_eq!(code(encode("api_key", &mut json!({"key": "a\u{7}b"}), false)), "keys.invalid");
    assert_eq!(check("aws", format!("{{\"access_key_id\":\"a\",\"secret_access_key\":\"{}\"}}", "x".repeat(JSON_MAX)).as_bytes(), false).unwrap_err().0, "keys.format");
}

/// KS-02r: the real default keychain through the `keychain` backend: probe, put, update, get, delete. Never on the
/// owner's account: only in a disposable macOS user (or VM) whose login keychain holds nothing, with the owner's go.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "real keychain: a disposable macOS user only (INIT_KS02_DISPOSABLE_USER=1)"]
fn ks02r_real_default_keychain_in_a_disposable_user() {
    assert_eq!(std::env::var("INIT_KS02_DISPOSABLE_USER").as_deref(), Ok("1"), "not a disposable user");
    let (k, id) = (Keychain, ItemId { kind: "probe", provider: "ks02r".into() });
    k.probe().unwrap();
    k.put(&id, &secret("test-one")).unwrap();
    k.put(&id, &secret("test-two")).unwrap();
    assert_eq!(k.get(&id).unwrap().unwrap().bytes(), b"test-two");
    assert!(k.delete(&id).unwrap() && !k.delete(&id).unwrap() && k.get(&id).unwrap().is_none());
}
