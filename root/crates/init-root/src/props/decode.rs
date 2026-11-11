//! bolero targets on the Root's JSONL decoders (docs/foundations.md §10: the lineage's verify, the control-link parser):
//! the lineage chain (root/root.md §3.10.4 rules 1–7, INV-6), the `idem` index read at open (§3.10.3, D7), kernel-reported
//! records (§3.10.5, §3.10.6: INV-7's premise) and the control-link and owner-socket frames (§4.1.1, §4.2, tui.md §9 Q1).
//! bolero's default engine under `cargo test` runs each target on random inputs; a failure prints the input and its
//! `BOLERO_RANDOM_SEED`, which replays it. Homes live under `root/target/test-homes/props/` and are removed by exact path.

use crate::install::{RH_DIRS, make_dirs};
use crate::lineage::kinds::{self, KERNEL, ROOT};
use crate::lineage::verify::{self, chain};
use crate::lineage::{Head, KernelCtx, Lineage, ensure_key, records};
use crate::link::{control_frame, lock, stamp};
use crate::props::iterations;
use crate::util::{hex, icj, now_ms, parse_rfc3339, rfc3339};
use ed25519_dalek::VerifyingKey;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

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
    fn u64(&mut self) -> u64 {
        (0..8).fold(0, |a, _| (a << 8) | u64::from(self.byte()))
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.byte()).collect()
    }
    fn pick<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())].clone()
    }
}

/// The strings no kernel record may hold (`kernel_append` denies the owner's home, ROOT_HOME and INIT_HOME).
const DENY: [&str; 3] = ["/Users/fz-owner", "/private/tmp/fz-rh", "/private/tmp/fz-ih"];
/// Addresses `kinds::private` refuses wherever they appear (§3.10.6).
const MAIL: [&str; 2] = ["a@b.co", "x.y+z@mail.example.org"];
/// Pieces of generated strings: escapes, non-ASCII, the denied paths, addresses and look-alikes that are not addresses.
const WORDS: [&str; 18] = ["", "a", "sha", "seq", "\"", "\\", "\n", "\u{0}", "é", "日本", "\u{7f}", "/Users/fz-owner/x", "/private/tmp/fz-ih",
    "a@b.co", "x.y+z@mail.example.org", "agent@init.local", "me@localhost", "@x.y"];

fn string(c: &mut Cur) -> String {
    if c.chance(64) {
        let n = c.below(12);
        return String::from_utf8_lossy(&c.bytes(n)).into_owned();
    }
    (0..=c.below(3)).map(|_| c.pick(&WORDS)).collect()
}

/// Any JSON value, floats included (they are not ICJ), nested at most `depth` deep.
fn value(c: &mut Cur, depth: u32) -> Value {
    match c.below(if depth == 0 { 5 } else { 8 }) {
        0 => Value::Null,
        1 => json!(c.chance(128)),
        2 => json!((c.u64() as i64) >> c.below(64)),
        3 => json!(string(c)),
        4 if c.chance(64) => json!(f64::from(c.byte()) + 0.5),
        4 => json!(c.u64()),
        5 | 6 => object(c, depth - 1),
        _ => Value::Array((0..c.below(4)).map(|_| value(c, depth - 1)).collect()),
    }
}

fn object(c: &mut Cur, depth: u32) -> Value {
    Value::Object((0..c.below(5)).map(|_| (string(c), value(c, depth))).collect())
}

/// Containers count one level each (`kinds::depth`'s definition, written out again here).
fn depth(v: &Value) -> usize {
    match v {
        Value::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
        Value::Object(o) => 1 + o.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// Every string of `v`, keys included.
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(o) => o.iter().for_each(|(k, x)| {
            out.push(k.clone());
            strings(x, out)
        }),
        _ => {}
    }
}

/// A ROOT_HOME under the crate's test homes, removed by its exact path when dropped.
struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Home {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-homes/props");
        fs::create_dir_all(&base).unwrap();
        let dir = fs::canonicalize(&base).unwrap().join(format!("{tag}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap(); // exact path, from an earlier run of this test
        }
        make_dirs(&dir.join("rh"), &RH_DIRS).unwrap();
        Home(dir)
    }
    fn rh(&self) -> PathBuf {
        self.0.join("rh")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0); // exact path, created by `new`
    }
}

/// A Root's lineage over a fresh key, empty, and its public key: what `seal` signs with.
fn sealer(h: &Home) -> (Lineage, VerifyingKey) {
    let vk = ensure_key(&h.rh()).unwrap();
    (Lineage::open(&h.rh(), None).unwrap(), vk)
}

/// `at` stays within four-digit years, which `rfc3339` writes and rule 6 reads back (9999-12-31T23:59:59.999Z).
const AT_MAX: i64 = 253_402_300_799_999;

/// A chain sealed by the Root's own `seal` (§3.10.1): genesis with the key, then `n` records of random kinds, writers,
/// data and clock steps (the clock may step back; `seal` keeps `at` from decreasing). The text and every head.
fn sealed(l: &mut Lineage, vk: &VerifyingKey, c: &mut Cur, n: usize) -> (String, Vec<Head>) {
    l.head = None;
    let (mut now, mut text, mut heads) = ((c.u64() % AT_MAX as u64) as i64, String::new(), Vec::new());
    for i in 0..=n {
        let (kind, data) = match i {
            0 => ("genesis".to_string(), json!({"install_id": "00", "pubkey": hex(&vk.to_bytes()), "root_version": "0.6.0"})),
            _ if c.chance(128) => (c.pick(&ROOT).to_string(), object(c, 3)),
            _ => (string(c).replace("key_rotate", "x"), object(c, 3)),
        };
        let by = if c.chance(64) { "kernel:0123456789ab" } else { "root" };
        now = (now + c.below(1 << 16) as i64 - (1 << 15)).clamp(0, AT_MAX);
        // `seal` refuses data that is not ICJ or over 16 KiB (a float, here); the record then carries `{}`
        let (_, line, head) = l.seal(now, by, &kind, data).or_else(|_| l.seal(now, by, &kind, json!({}))).unwrap();
        text += &line;
        l.head = Some(head.clone());
        heads.push(head);
    }
    (text, heads)
}

/// One edit of a chain, as bytes: a flipped byte, a cut (often at a line end), a dropped, swapped or repeated line,
/// inserted bytes, or a space after a `,` or `:` (the same JSON, not the canonical line).
fn edit(c: &mut Cur, text: &str) -> Vec<u8> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (n, mut b) = (lines.len(), text.as_bytes().to_vec());
    match c.below(10) {
        0..=2 => {
            let p = c.below(b.len());
            b[p] ^= c.byte().max(1);
        }
        3 if c.chance(128) => b.truncate(lines[..c.below(n + 1)].concat().len()),
        3 => b.truncate(c.below(b.len() + 1)),
        4 => {
            let j = c.below(n);
            b = lines.iter().enumerate().filter(|(i, _)| *i != j).map(|(_, l)| *l).collect::<String>().into_bytes();
        }
        5 => {
            let mut v = lines.clone();
            v.swap(c.below(n), c.below(n));
            b = v.concat().into_bytes();
        }
        6 => {
            let j = c.below(n);
            let mut v = lines.clone();
            v.insert(j + 1, lines[j]);
            b = v.concat().into_bytes();
        }
        7 | 8 => {
            let (p, k) = (c.below(b.len() + 1), c.below(8) + 1);
            let junk = c.bytes(k);
            b.splice(p..p, junk);
        }
        _ => {
            let at: Vec<usize> = (0..b.len()).filter(|i| b[*i] == b',' || b[*i] == b':').collect();
            let p = at[c.below(at.len())] + 1;
            b.insert(p, b' ');
        }
    }
    b
}

/// The first line of `edited` that is not `text`'s (the complete lines of their common prefix).
fn first_diff(text: &str, edited: &str) -> u64 {
    let common = text.bytes().zip(edited.bytes()).take_while(|(x, y)| x == y).count();
    text.as_bytes()[..common].iter().filter(|b| **b == b'\n').count() as u64
}

/// A record line without its signature value: `seq` is the last key before `sig` and `v` the only one after it (ICJ).
fn unsigned(l: &str) -> Option<(&str, &str)> {
    Some((&l[..l.rfind("\"sig\":\"")?], &l[l.rfind("\",\"v\":")?..]))
}

/// Rules 1–6 never panic, whatever the text, the expected key, the signed tail and the asked-for `seq`s. When a text
/// verifies, it is whole lines only, the head is its last line, and `hashes` holds exactly the asked-for `seq`s it has.
#[test]
fn the_chain_verifier_never_panics_on_arbitrary_text() {
    let h = Home::new("any");
    let (mut l, vk) = sealer(&h);
    let (base, _) = sealed(&mut l, &vk, &mut Cur(b"fixed"), 5);
    let oks = AtomicUsize::new(0);
    bolero::check!().with_generator(bytes()).with_iterations(iterations(1000)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let (form, key, from) = (c.below(4), c.chance(128).then_some(&vk), if c.chance(128) { u64::MAX } else { c.below(8) as u64 });
        let want: HashSet<u64> = (0..c.below(4)).map(|_| c.below(9) as u64).collect();
        let k = c.below(64);
        let junk = String::from_utf8_lossy(&c.bytes(k)).into_owned();
        let text = match form {
            0 => junk,
            1 => base.clone() + &junk,
            2 => base.replacen(&base[..base.find('\n').unwrap() + 1], &(junk + "\n"), 1),
            _ => base.split_inclusive('\n').take(k % 7).collect(),
        };
        if let Ok(ch) = chain(&text, key, from, &want) {
            let n = text.split_inclusive('\n').count() as u64;
            assert!(text.is_empty() || text.ends_with('\n'), "{text:?}");
            assert_eq!(ch.head.map(|h| h.seq), n.checked_sub(1));
            assert_eq!(ch.hashes.keys().copied().collect::<HashSet<_>>(), want.iter().copied().filter(|s| *s < n).collect());
            oks.fetch_add(1, Relaxed);
        }
    });
    reached(&[("a text that verifies", &oks)]);
}

/// INV-6 over chains the Root itself sealed. (a) Every such chain verifies, with the head `seal` made. (b) Any edit of
/// its bytes made without the key verifies only when the result is the chain cut at a record boundary, and then names
/// that record as head; otherwise rule 1–6 fails at exactly the first line that changed. (c) The offline check
/// (`audit verify --file`) catches that cut only with `--head` (the documented limit, foundations.md INV-6). (d) With
/// signatures checked only from `sig_from` on (the tail check at open), the hash chain still catches every edit except
/// one inside the `sig` of a record before `sig_from`, at the same line. (e) `head.json` (rule 7) is accepted only when it names the last
/// record or the one before it. Non-UTF-8 files never reach rule 1 (`Lineage::open`: "not UTF-8"); the lossy text does.
#[test]
fn every_chain_the_root_seals_verifies_and_no_edit_without_the_key_does() {
    let h = Home::new("seal");
    let (l, vk) = sealer(&h);
    let (l, file, pk) = (Mutex::new(l), h.0.join("cut.jsonl"), hex(&vk.to_bytes()));
    let (cuts, refused, heads_ok) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(200)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let n = c.below(5);
        let (text, heads) = sealed(&mut lock(&l), &vk, &mut c, n);
        let all: HashSet<u64> = (0..=n as u64).collect();
        let ch = chain(&text, Some(&vk), 0, &all).unwrap_or_else(|e| panic!("the Root's own chain fails {e:?}:\n{text}"));
        assert_eq!(ch.head.as_ref(), heads.last());
        assert!(heads.iter().all(|h| ch.hashes.get(&h.seq) == Some(&h.hash)));
        let edited = String::from_utf8_lossy(&edit(&mut c, &text)).into_owned();
        let got = verify::verify(&edited, Some(&vk));
        let k = edited.matches('\n').count();
        if text.starts_with(edited.as_str()) && (edited.is_empty() || edited.ends_with('\n')) {
            assert_eq!(got, Ok(k.checked_sub(1).map(|i| heads[i].clone())), "a cut at a record boundary is a shorter chain");
            fs::write(&file, &edited).unwrap();
            let last = &heads[n].hash;
            match verify::file_verify(&file, &pk, Some(last.as_str())) {
                Ok(_) => assert_eq!(edited, text),
                Err((1, m)) => assert!(k == 0 || m.contains("Records are missing at the end"), "{m}"),
                Err(e) => panic!("{e:?}"),
            }
            assert_eq!(verify::file_verify(&file, &pk, None).is_ok(), k > 0);
            cuts.fetch_add(usize::from(edited != text), Relaxed);
        } else {
            assert_eq!(got.map_err(|e| e.0), Err(first_diff(&text, &edited)), "edited:\n{edited}");
            refused.fetch_add(1, Relaxed);
        }
        let from = c.below(n + 3) as u64;
        let partial = chain(&edited, Some(&vk), from, &HashSet::new());
        if let Err((s, _)) = partial {
            assert_eq!(s, first_diff(&text, &edited), "sig_from {from}, edited:\n{edited}");
        }
        if let Ok(ch) = partial {
            let (a, b): (Vec<&str>, Vec<&str>) = (text.split_inclusive('\n').collect(), edited.split_inclusive('\n').collect());
            assert!((b.len() <= a.len() && edited.ends_with('\n')) || edited.is_empty(), "edited:\n{edited}");
            for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                let unchecked = i >= 1 && (i as u64) < from;
                assert!(x == y || (unchecked && unsigned(x).is_some() && unsigned(x) == unsigned(y)), "line {i} passed with sig_from {from}:\n{y}");
            }
            assert_eq!(ch.head, b.len().checked_sub(1).map(|i| heads[i].clone()));
        }
        // rule 7 (v0.6.0: a `seq` of u64::MAX, where `check_head` once computed `s + 1` and overflowed, is reached too)
        let last = &heads[n];
        let hj = match c.below(5) {
            4 => json!({"hash": last.prev, "seq": u64::MAX}),
            0 => json!({"hash": last.hash, "seq": last.seq}),
            1 => json!({"hash": last.prev, "seq": last.seq.checked_sub(1)}),
            2 => value(&mut c, 2),
            _ => json!({"hash": heads[c.below(n + 1)].hash, "seq": c.u64() % (n as u64 + 3)}),
        };
        let (seq, hash) = (hj["seq"].as_u64(), hj["hash"].as_str());
        if let Ok(stale) = verify::check_head(Some(&hj), Some(last)) {
            let behind = (seq.is_some_and(|s| s.checked_add(1) == Some(last.seq)) && hash == Some(last.prev.as_str())) || (seq.is_none() && last.seq == 0);
            assert!(if stale { behind } else { seq == Some(last.seq) && hash == Some(last.hash.as_str()) }, "{hj}");
            heads_ok.fetch_add(1, Relaxed);
        }
    });
    reached(&[("a cut at a record boundary", &cuts), ("a refused edit", &refused), ("an accepted head.json", &heads_ok)]);
}

/// D7 at open: whatever `idem.jsonl` holds (the Root's entries, torn lines, junk, bytes that are not UTF-8), the open
/// succeeds, and the index keeps a key exactly when an entry for it names a record of the chain with that record's hash
/// and is under 7 days old, the last such entry winning (so a key whose record never landed never answers `dup`); the
/// rewritten file holds just those entries. Probed through `append_kernel`, whose `dup` answer comes before any check that writes. `records` reads
/// the chain back as the Root sealed it.
#[test]
fn the_idem_index_keeps_only_keys_of_records_in_the_chain() {
    let h = Home::new("idem");
    let t = now_ms();
    let (mut l, vk) = sealer(&h);
    let mut recs = vec![l.append_at(t, "root", "genesis", json!({"install_id": "00", "pubkey": hex(&vk.to_bytes()), "root_version": "0.6.0"})).unwrap()];
    recs.extend((1..6).map(|i| l.append_at(t, "root", "stop", json!({"n": i})).unwrap()));
    drop(l);
    assert_eq!(records(&h.rh()).unwrap(), recs);
    let hashes: Vec<String> = recs.iter().map(|r| r["hash"].as_str().unwrap().to_string()).collect();
    let z64 = "z".repeat(64);
    let keys = ["k1", "k2", "k3", "idem-4", z64.as_str()];
    let idem = h.rh().join("lineage/idem.jsonl");
    let (dups, fresh) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(60)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let (t, mut file) = (now_ms(), Vec::new());
        for _ in 0..c.below(9) {
            let (key, seq) = (c.pick(&keys), c.below(8));
            let hash = if c.chance(160) { hashes.get(seq).cloned().unwrap_or_default() } else { hashes[c.below(6)].clone() };
            let age = c.pick(&[7_200_000, 86_400_000, 518_400_000, 691_200_000, 2_592_000_000]);
            let mut e = json!({"at": rfc3339(t - age), "hash": hash, "idem": key, "seq": seq, "v": 1});
            if c.chance(24) {
                e["at"] = json!(string(&mut c));
            }
            let line = icj(&e).unwrap() + "\n";
            match c.below(8) {
                0 => file.extend_from_slice(&line.as_bytes()[..c.below(line.len())]), // torn: runs into the next line
                1 => file.extend(c.bytes(6).into_iter().chain(*b"\n")),
                _ => file.extend_from_slice(line.as_bytes()),
            }
        }
        let utf8 = std::str::from_utf8(&file).is_ok();
        fs::write(&idem, &file).unwrap();
        let mut l = Lineage::open(&h.rh(), None).unwrap_or_else(|e| panic!("open fails on idem {:?}: {e}", String::from_utf8_lossy(&file)));
        if now_ms().abs_diff(t) > 3_600_000 {
            return; // the fake clock moved (testfix's own test): the ages no longer mean what they were drawn as
        }
        // the spec over the lines as written: the last entry per key that names a chain record with its hash, < 7 days old
        let mut live: HashMap<String, (u64, String)> = HashMap::new();
        for e in String::from_utf8_lossy(&file).lines().filter(|_| utf8).filter_map(|s| serde_json::from_str::<Value>(s).ok()) {
            let at = e["at"].as_str().and_then(parse_rfc3339).unwrap_or(i64::MIN);
            if let (Some(k), Some(s), Some(h)) = (e["idem"].as_str(), e["seq"].as_u64(), e["hash"].as_str())
                && at >= t - 604_800_000
                && hashes.get(s as usize).map(String::as_str) == Some(h)
            {
                live.insert(k.to_string(), (s, h.to_string()));
            }
        }
        let none = |_: &str| None;
        let k = KernelCtx { build: "not-a-build", deny: &[], relayed: &none };
        for key in keys {
            let r = l.append_kernel(&k, "x_probe", json!({}), key);
            match live.get(key) {
                Some((s, h)) => assert_eq!(r, Ok((json!({"dup": true, "hash": h, "seq": s}), None)), "{key}"),
                None => assert_eq!(r.map_err(|e| e.0), Err("root.internal"), "{key} answered dup without a live entry"),
            }
            [&fresh, &dups][usize::from(live.contains_key(key))].fetch_add(1, Relaxed);
        }
        let after = fs::read(&idem).unwrap();
        if utf8 {
            let kept: HashSet<String> = String::from_utf8(after).unwrap().lines().map(|s| {
                let e: Value = serde_json::from_str(s).unwrap();
                assert_eq!(live.get(e["idem"].as_str().unwrap()), Some(&(e["seq"].as_u64().unwrap(), e["hash"].as_str().unwrap().to_string())), "{s}");
                e["idem"].as_str().unwrap().to_string()
            }).collect();
            assert_eq!(kept, live.into_keys().collect());
        } else {
            assert_eq!(after, file, "a file that is not UTF-8 is left as it is (and indexes nothing)");
        }
    });
    reached(&[("a key the index keeps", &dups), ("a key it does not", &fresh)]);
}

/// A kernel's record data: usually an object with the kind's required fields, then one change that a check exists for.
fn kernel_data(c: &mut Cur, kind: &str) -> Value {
    let mut o = Map::new();
    for f in KERNEL.iter().find(|(n, _)| *n == kind).map_or(&[][..], |(_, r)| *r) {
        let v = match *f {
            "lkg" | "on" | "audit_required" if c.chance(224) => json!(c.chance(128)),
            "components" if c.chance(224) => json!([]),
            "signal" => json!(c.pick(&["accept", "bless", "reject", "skip"])),
            "qid" => json!(c.pick(&["q1", "q2", "q3", "q4", "q5"])),
            _ => value(c, 1),
        };
        o.insert(f.to_string(), v);
    }
    for _ in 0..c.below(3) {
        o.insert(string(c), value(c, 2));
    }
    let mut data = Value::Object(o);
    match c.below(10) {
        0 => data = value(c, 2),
        1 => {
            if let Some(o) = data.as_object_mut() {
                let key = o.keys().next().cloned().unwrap_or_default();
                o.remove(&key);
            }
        }
        2 => {
            let mut deep = json!(1);
            for _ in 0..6 + c.below(4) {
                deep = if c.chance(128) { json!([deep]) } else { json!({"d": deep}) };
            }
            data["deep"] = deep;
        }
        3 => data["big"] = json!("x".repeat(16 * 1024 - 64 + c.below(128))),
        4 => data["f"] = json!([1.5]),
        5 => data[c.pick(&["a", "x.y+z@mail.example.org"])] = json!(format!("at {} or {}", c.pick(&DENY), c.pick(&MAIL))),
        _ => {}
    }
    data
}

/// INV-7's premise and §3.10.5–§3.10.6: whatever kind and data a kernel sends, `check_kernel` never panics, and what it
/// accepts is an object, ICJ, at most 16 KiB, at most 8 deep, with the kind's required fields (typed where the Root reads
/// them), no denied path and no address; its kind is a kernel kind or `x_*`, never a Root kind; an `owner` record names
/// a line the Root relayed that is its signal. Conversely, such data with no `@` and no denied path is accepted.
#[test]
fn kernel_records_are_never_root_evidence_nor_carry_what_the_checks_refuse() {
    let deny: Vec<String> = DENY.iter().map(|s| s.to_string()).collect();
    let relayed = |q: &str| ["/accept now", "bless", "reject: no", "hello"].get(q.strip_prefix('q')?.parse::<usize>().ok()?.checked_sub(1)?).map(|s| s.to_string());
    let x_kind = |s: &str| s.strip_prefix("x_").is_some_and(|r| (1..=40).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
    let (accepted, refused) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(2000)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let k = KernelCtx { build: "0123456789ab", deny: &deny, relayed: &relayed };
        let kind = match c.below(8) {
            0..=3 => KERNEL[c.below(KERNEL.len())].0.to_string(),
            4 => c.pick(&ROOT).to_string(),
            5 => "x_".to_string() + &["a", "probe_1", "UP", "", "é"].get(c.below(7)).map_or_else(|| "y".repeat(40 + c.below(2)), |s| s.to_string()),
            _ => string(&mut c),
        };
        let data = kernel_data(&mut c, &kind);
        let req = KERNEL.iter().find(|(n, _)| *n == kind).map(|(_, r)| *r);
        let mut all = Vec::new();
        strings(&data, &mut all);
        let private = all.iter().any(|s| DENY.iter().any(|d| s.contains(d)) || MAIL.iter().any(|m| s.contains(m)));
        let icj_len = icj(&data).map(|s| s.len());
        let bools: &[&str] = match kind.as_str() { "promotion" => &["lkg", "audit_required"], "body_safe" => &["on"], _ => &[] };
        let typed = bools.iter().all(|f| data.get(f).is_none_or(Value::is_boolean)) && (kind != "promotion" || data.get("components").is_none_or(Value::is_array));
        match kinds::check_kernel(&kind, &data, &k) {
            Ok(()) => {
                assert!(!ROOT.contains(&kind.as_str()) && (req.is_some() || x_kind(&kind)), "{kind:?} accepted");
                assert!(data.is_object() && icj_len.as_ref().is_ok_and(|n| *n <= 16 * 1024) && depth(&data) <= 8, "{kind}: {data}");
                assert!(req.unwrap_or(&[]).iter().all(|f| data.get(f).is_some()) && !private, "{kind}: {data}");
                assert!(typed, "{kind}: {data}");
                if kind == "owner" {
                    let line = data["qid"].as_str().and_then(relayed).unwrap_or_default();
                    assert_eq!(line.split_whitespace().next().map(|w| w.trim_start_matches('/')), data["signal"].as_str(), "{data}");
                    assert!(["accept", "bless", "reject"].contains(&data["signal"].as_str().unwrap_or("")));
                }
                accepted.fetch_add(1, Relaxed);
            }
            Err(m) => {
                let clean = !all.iter().any(|s| s.contains('@') || DENY.iter().any(|d| s.contains(d)));
                let ok = data.is_object() && icj_len.is_ok_and(|n| n <= 16 * 1024) && depth(&data) <= 8 && typed && clean && kind != "owner"
                    && req.is_some_and(|r| r.iter().all(|f| data.get(f).is_some()));
                assert!(!ok, "{kind}: {data} refused: {m}");
                refused.fetch_add(1, Relaxed);
            }
        }
    });
    reached(&[("an accepted record", &accepted), ("a refused record", &refused)]);
}

/// The premise INV-7 rests on (foundations.md §5): Root evidence is what only the Root writes. No Root kind is a kernel
/// kind or an `x_*` kind, and `check_kernel` refuses every Root kind whatever its data, as an unknown kind.
#[test]
fn a_kernel_can_never_write_a_root_kind() {
    let names: HashSet<&str> = KERNEL.iter().map(|(n, _)| *n).collect();
    assert_eq!(names.len(), KERNEL.len(), "kernel kinds are listed once");
    let fields: Map<String, Value> = KERNEL.iter().flat_map(|(_, r)| r.iter()).map(|f| (f.to_string(), json!(true))).collect();
    let any = |_: &str| Some("accept".to_string());
    let k = KernelCtx { build: "0123456789ab", deny: &[], relayed: &any };
    for kind in ROOT {
        assert!(!names.contains(kind) && !kind.starts_with("x_"), "{kind} is a Root kind and a kernel kind");
        for data in [json!({}), Value::Object(fields.clone())] {
            assert_eq!(kinds::check_kernel(kind, &data, &k), Err(format!("unknown lineage kind {kind:?}")));
        }
    }
}

/// The largest frame either socket reads (sup.rs `read_loop`, link.rs `FRAME_MAX`), without its newline.
const FRAME_MAX: u64 = 1 << 20;

/// sup.rs `read_loop`'s decode, its exact expressions (they are inline there, with no function to call, so this copy is
/// what the target runs; a change there is made here too): at most 1 MiB and the newline, then JSON with `v == 1`. A
/// longer or unterminated line ends the link, and so do three bad frames in a row. (The 10,000 frames a minute cap is
/// left out: no stream here comes near it.)
fn ctl_read(stream: &[u8]) -> Vec<Value> {
    let (mut rd, mut bad, mut out) = (BufReader::new(stream), 0, Vec::new());
    loop {
        let mut buf = Vec::new();
        match (&mut rd).take((1 << 20) + 1).read_until(b'\n', &mut buf) {
            Ok(n) if n > 0 && buf.ends_with(b"\n") => {}
            _ => break,
        }
        let Some(v) = serde_json::from_slice::<Value>(&buf).ok().filter(|v| v["v"] == 1) else {
            bad += 1;
            if bad >= 3 { break } else { continue }
        };
        bad = 0;
        out.push(v);
    }
    out
}

/// link.rs `conn`'s decode, likewise copied: at most 1 MiB and the newline, as UTF-8 (`read_line`), then JSON. A
/// malformed frame is answered and skipped; a longer, unterminated or non-UTF-8 line ends the connection.
fn owner_read(stream: &[u8]) -> Vec<Value> {
    let (mut rd, mut out) = (BufReader::new(stream), Vec::new());
    loop {
        let mut buf = String::new();
        if !matches!((&mut rd).take(FRAME_MAX + 1).read_line(&mut buf), Ok(n) if n > 0) || !buf.ends_with('\n') {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(&buf) else { continue };
        out.push(v);
    }
    out
}

/// One frame of a stream, as written (ICJ and its newline, as `Kctl::line` and the CLI write them), or broken: a wrong
/// `v`, junk, bytes that are not UTF-8, or whitespace up to the bound.
fn frame(c: &mut Cur) -> Vec<u8> {
    let args = Some(value(c, 3)).filter(|a| icj(a).is_ok()).unwrap_or(json!({}));
    let mut f = match c.below(4) {
        0 => json!({"args": args, "cmd": string(c), "id": string(c), "v": 1}),
        1 => json!({"data": args, "ev": c.pick(&["hb", "owner.out", "x"]), "v": 1}),
        2 => json!({"id": string(c), "ok": c.chance(128), "result": args, "v": 1}),
        _ => json!({"t": c.pick(&["line", "interrupt", "retract", "attach", "x"]), "then": string(c), "seq": value(c, 0), "text": string(c)}),
    };
    match c.below(10) {
        0 => f["v"] = c.pick(&[json!(0), json!(2), json!("1"), json!(1.0), json!(true), Value::Null]),
        1 => {
            let n = c.below(16);
            return c.bytes(n).into_iter().filter(|b| *b != b'\n').chain(*b"\n").collect();
        }
        2 => return [b"\xff\xfe{\"v\":1}".as_slice(), b"\n"].concat(),
        _ => {}
    }
    let mut b = serde_json::to_vec(&f).unwrap(); // ICJ unless a float made it a broken frame
    if c.chance(4) {
        // whitespace up to the bound and just past it: exactly 1 MiB with its newline is read, a byte more is not (one each
        // in two: with four lengths, one past, 400 cases missed it about once in 250 runs)
        let len = FRAME_MAX as usize + c.below(2);
        b.splice(1..1, std::iter::repeat_n(b' ', len.saturating_sub(b.len())));
    }
    b.push(b'\n');
    b
}

/// The control link and the owner socket decode exactly the frames the spec admits, in order, and stop where it says:
/// a frame longer than 1 MiB with its newline, an unterminated last frame, three bad control-link frames in a row, or
/// (owner socket) a line that is not UTF-8. Every frame the Root encodes within the bound is read back unchanged. Of
/// what the owner socket reads, `control_frame` forwards to a kernel only `interrupt`, `interrupt{then:"continue"}` or
/// `retract{seq}`, nothing else from the client; and `stamp` gives every frame a client sees the `src` and `rseq` the
/// Root chose, whatever the kernel set, keeping the rest (tui.md §9 Q1).
#[test]
fn frames_decode_within_the_bound_and_carry_only_what_the_root_sets() {
    let (long_in, long_out) = (AtomicUsize::new(0), AtomicUsize::new(0));
    bolero::check!().with_generator(bytes()).with_iterations(iterations(400)).for_each(|input: &Vec<u8>| {
        let mut c = Cur(input);
        let frames: Vec<Vec<u8>> = (0..c.below(8)).map(|_| frame(&mut c)).collect();
        let mut stream = frames.concat();
        if c.chance(32) {
            stream.extend(c.bytes(4).into_iter().filter(|b| *b != b'\n')); // an unterminated last frame
        }
        let fits = |f: &[u8]| f.len() as u64 <= FRAME_MAX + 1;
        for f in frames.iter().filter(|f| f.len() as u64 > FRAME_MAX - 2) {
            [&long_out, &long_in][usize::from(fits(f))].fetch_add(1, Relaxed);
        }
        let (mut want, mut bad) = (Vec::new(), 0);
        for f in frames.iter().take_while(|f| fits(f)) {
            match serde_json::from_slice::<Value>(f).ok().filter(|v| v.get("v").and_then(Value::as_i64) == Some(1)) {
                Some(v) => {
                    want.push(v);
                    bad = 0;
                }
                None if bad == 2 => break,
                None => bad += 1,
            }
        }
        assert_eq!(ctl_read(&stream), want);
        let want: Vec<Value> = frames.iter().take_while(|f| fits(f) && std::str::from_utf8(f).is_ok()).filter_map(|f| serde_json::from_slice(f).ok()).collect();
        let got = owner_read(&stream);
        assert_eq!(got, want);
        for v in got {
            match control_frame(&v) {
                None => assert!(v["t"] != "interrupt" && (v["t"] != "retract" || !v["seq"].is_u64()), "{v}"),
                Some(f) if v["t"] == "interrupt" && v["then"] == "continue" => assert_eq!(f, json!({"t": "interrupt", "then": "continue"})),
                Some(f) if v["t"] == "interrupt" => assert_eq!(f, json!({"t": "interrupt"})),
                Some(f) => assert_eq!((v["t"].as_str(), f), (Some("retract"), json!({"seq": v["seq"].as_u64().unwrap(), "t": "retract"}))),
            }
            let mut forged = v.clone();
            if let Some(o) = forged.as_object_mut().filter(|_| c.chance(128)) {
                o.insert("src".into(), json!("root"));
                o.insert("rseq".into(), json!(c.u64()));
            }
            let (src, rseq) = (c.pick(&["kernel", "root"]), c.u64());
            match stamp(&forged, src, rseq) {
                None => assert!(!forged.is_object() || icj(&forged).is_err(), "{forged}"),
                Some(line) => {
                    let mut back: Value = serde_json::from_str(&line).unwrap();
                    assert!(line.ends_with('\n') && icj(&back).unwrap() + "\n" == line);
                    assert_eq!((back["src"].take(), back["rseq"].take()), (json!(src), json!(rseq)));
                    let (b, f) = (back.as_object().unwrap(), forged.as_object().unwrap());
                    assert!(b.iter().all(|(k, x)| matches!(k.as_str(), "src" | "rseq") || f.get(k) == Some(x)) && f.keys().all(|k| b.contains_key(k)));
                }
            }
        }
    });
    reached(&[("a 1 MiB frame within the bound", &long_in), ("a frame a byte past it", &long_out)]);
}
