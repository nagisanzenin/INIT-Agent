//! Tool tests (tools.md §8 items 1–7). Every file lives in a temp home under
//! `seed/target/test-homes/wp11/`; every process signalled is one these tests spawned.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::bash::{CaptureSpec, Captured, Lifeline, RunSpec, group_alive, run_group};
use super::ext::OutcomeKind;
use super::testutil::FakeHost;
use super::testutil::{Bench, best_of_3, perf_bounds, pid_alive, text};
use super::*;
use crate::model::ContentBlock;

fn write(b: &Bench, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = b.work().join(name);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(&p, bytes).unwrap();
    p
}

fn first_line(r: &Ran) -> String {
    text(r).lines().next().unwrap_or("").to_string()
}

// ---------------------------------------------------------------------------------------------
// 7. Registry
// ---------------------------------------------------------------------------------------------

#[test]
fn registry_bytes_are_the_doc_block() {
    assert_eq!(REGISTRY_JSON.len(), 6_582);
    // specs() re-serialized with sorted keys gives the same bytes.
    let v: Vec<Value> = specs().iter().map(|s| s.to_value()).collect();
    let bytes = crate::log::icj::to_vec(&Value::Array(v)).unwrap();
    assert_eq!(std::str::from_utf8(&bytes).unwrap(), REGISTRY_JSON);
    let names: Vec<String> = specs().into_iter().map(|s| s.name).collect();
    assert_eq!(names, NAMES);
    // WP12's head golden (inside the crate) holds the same five objects.
    let wp12: Value = serde_json::from_str(include_str!("../context/testdata/tools.json")).unwrap();
    assert_eq!(
        crate::log::icj::to_vec(&wp12).unwrap(),
        REGISTRY_JSON.as_bytes()
    );
    // The doc golden: tools.md §4.1's block, minified with sorted keys. The docs live in the
    // repository, not in the body: a body checkout (the gate's G0 runs this test on one) has no
    // `../docs`, and then only the in-crate golden above applies.
    let doc_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/body/tools.md");
    let Ok(doc) = std::fs::read_to_string(&doc_path) else {
        eprintln!(
            "NOTE: {} not found; doc golden skipped (body checkout)",
            doc_path.display()
        );
        return;
    };
    let i = doc.find("### 4.1 The registry").unwrap();
    let blk = &doc[i..];
    let s = blk.find("```json\n").unwrap() + 8;
    let e = s + blk[s..].find("\n```").unwrap();
    let parsed: Value = serde_json::from_str(&blk[s..e]).unwrap();
    assert_eq!(
        crate::log::icj::to_vec(&parsed).unwrap(),
        REGISTRY_JSON.as_bytes()
    );
    assert_eq!(wp12, parsed);
}

// ---------------------------------------------------------------------------------------------
// Validation (loop.md §3.6, tools.md §4.6)
// ---------------------------------------------------------------------------------------------

#[test]
fn validation_errors_teach() {
    let b = Bench::new("validate");
    let r = b.run("grep", json!({"pattern": "x"}));
    assert_eq!(
        text(&r),
        "error: unknown_tool: no tool named \"grep\". Available tools: ask_owner, bash, delegate, edit, ext, read, write."
    );
    let mut c = b.call("edit", json!({}));
    c.raw_arguments = Some("{\"path\": \"a".into());
    let r = b.run_call(&c);
    assert!(r.result.is_error);
    assert!(
        text(&r)
            .starts_with("error: invalid_json: the arguments for \"edit\" are not valid JSON ("),
        "{}",
        text(&r)
    );
    assert!(text(&r).ends_with("Re-issue the call with valid JSON."));
    let r = b.run("read", json!({"file_path": "x"}));
    assert_eq!(
        text(&r),
        "error: invalid_input: unknown field \"file_path\"\nhint: did you mean \"path\"?"
    );
    let r = b.run(
        "edit",
        json!({"path": "x", "edits": [{"old_string": "a", "new_text": "b"}]}),
    );
    assert_eq!(
        text(&r),
        "error: invalid_input: edits[0]: unknown field \"old_string\"\nhint: did you mean \"old_text\"?"
    );
    let r = b.run(
        "edit",
        json!({"path": "x", "edits": [{"old_text": 1, "new_text": "b"}]}),
    );
    assert_eq!(
        first_line(&r),
        "error: invalid_input: edits[0].old_text: expected a string, found a number"
    );
    let r = b.run("read", json!({}));
    assert_eq!(
        first_line(&r),
        "error: invalid_input: path: missing required field"
    );
    let r = b.run("read", json!({"path": ""}));
    assert_eq!(
        first_line(&r),
        "error: invalid_input: path: must not be empty"
    );
}

#[test]
fn path_resolution_is_lexical() {
    let cwd = std::path::Path::new("/w/work");
    let cx = PathCx {
        cwd,
        home: Some(std::path::Path::new("/h")),
        init_home: Some(std::path::Path::new("/i")),
    };
    let r = |p: &str| resolve(p, &cx).unwrap().display().to_string();
    assert_eq!(r("a/./b//c"), "/w/work/a/b/c");
    assert_eq!(r("../x"), "/w/x");
    assert_eq!(r("~/f"), "/h/f");
    assert_eq!(r("~"), "/h");
    assert_eq!(
        r("$INIT_HOME/state/ext/catalog.json"),
        "/i/state/ext/catalog.json"
    );
    assert_eq!(r("/a/b/../../.."), "/");
    assert_eq!(r("$HOME/x"), "/w/work/$HOME/x");
}

// ---------------------------------------------------------------------------------------------
// 1. read
// ---------------------------------------------------------------------------------------------

#[test]
fn read_pages_through_a_long_file() {
    let b = Bench::new("read-page");
    let body: String = (1..=5000).map(|i| format!("l{i}\n")).collect();
    write(&b, "f.txt", body.as_bytes());
    let r = b.run("read", json!({"path": "f.txt"}));
    let t = text(&r);
    assert!(!r.result.is_error);
    assert!(t.starts_with("     1\tl1\n     2\tl2\n"));
    assert!(t.contains("  2000\tl2000\n"));
    assert!(!t.contains("l2001"));
    assert!(t.ends_with("\n[Showing lines 1-2000 of 5000. Use offset=2001 to continue.]"));
    assert_eq!(r.summary, "2000 lines");
    write(&b, "one.txt", b"x\n");
    assert_eq!(b.run("read", json!({"path": "one.txt"})).summary, "1 line");
    let t = text(&b.run("read", json!({"path": "f.txt", "offset": 2001})));
    assert!(t.starts_with("  2001\tl2001\n"));
    assert!(t.ends_with("[Showing lines 2001-4000 of 5000. Use offset=4001 to continue.]"));
    let t = text(&b.run(
        "read",
        json!({"path": "f.txt", "offset": 4001, "limit": 5000}),
    ));
    assert!(t.starts_with("  4001\tl4001\n"));
    assert!(t.ends_with("  5000\tl5000\n"));
    assert!(!t.contains("Showing"));
    let t = text(&b.run("read", json!({"path": "f.txt", "offset": 10, "limit": 2})));
    assert_eq!(
        t,
        "    10\tl10\n    11\tl11\n\n[Showing lines 10-11 of 5000. Use offset=12 to continue.]"
    );
}

#[test]
fn read_byte_cap_long_lines_crlf_utf8_empty_offset() {
    let b = Bench::new("read-edge");
    let line = "x".repeat(100);
    let body: String = (0..1000).map(|_| format!("{line}\n")).collect();
    write(&b, "wide.txt", body.as_bytes());
    let t = text(&b.run("read", json!({"path": "wide.txt"})));
    let shown = t.lines().filter(|l| l.contains('\t')).count();
    assert!(shown < 1000 && shown > 400, "{shown}");
    let (lines, _) = t.split_once("\n\n[Showing").unwrap();
    assert!(lines.len() < 51_200, "{} bytes, {shown} lines", lines.len());
    assert_eq!(shown, 474);
    assert!(t.ends_with(&format!(
        "[Showing lines 1-{shown} of 1000. Use offset={} to continue.]",
        shown + 1
    )));
    // A 10,000-byte line is cut at 2,000 bytes with a hint.
    let long = format!("{}\nshort\n", "é".repeat(5_000));
    write(&b, "long.txt", long.as_bytes());
    let t = text(&b.run("read", json!({"path": "long.txt"})));
    let first = t.lines().next().unwrap();
    assert!(first.contains("… [line truncated: 10,000 bytes; see it with bash: sed -n '1p' long.txt | cut -c 2001-4000]"));
    assert_eq!(
        first
            .split('\t')
            .nth(1)
            .unwrap()
            .split('…')
            .next()
            .unwrap()
            .len(),
        2_000
    );
    assert!(t.contains("     2\tshort\n"));
    // CRLF.
    write(&b, "crlf.txt", b"a\r\nb\r\n");
    assert_eq!(
        text(&b.run("read", json!({"path": "crlf.txt"}))),
        "     1\ta\n     2\tb\n"
    );
    // Invalid UTF-8.
    write(&b, "bad.txt", b"ok\n\xff\xfe x\n");
    let t = text(&b.run("read", json!({"path": "bad.txt"})));
    assert!(t.contains("     2\t\u{FFFD}\u{FFFD} x\n"));
    assert!(t.ends_with("[file is not valid UTF-8; invalid bytes shown as U+FFFD]\n"));
    // Empty file; offset past the end; last line without newline.
    write(&b, "empty.txt", b"");
    assert_eq!(
        text(&b.run("read", json!({"path": "empty.txt"}))),
        "[empty file]"
    );
    write(&b, "three.txt", b"1\n2\n3");
    let r = b.run("read", json!({"path": "three.txt", "offset": 500}));
    assert_eq!(
        text(&r),
        "error: invalid_input: offset 500 is past the end of the file (3 lines)"
    );
    assert_eq!(
        text(&b.run("read", json!({"path": "three.txt", "offset": 3}))),
        "     3\t3\n"
    );
    let t = text(&b.run("read", json!({"path": "three.txt", "limit": 1})));
    assert!(t.ends_with("[Showing lines 1-1 of 3. Use offset=2 to continue.]"));
}

#[test]
fn read_errors_directory_missing_binary() {
    let b = Bench::new("read-err");
    std::fs::create_dir_all(b.work().join("src/demo")).unwrap();
    write(&b, "src/loop.rs", b"x");
    write(&b, "src/lock.rs", b"x");
    let r = b.run("read", json!({"path": "src/demo"}));
    assert_eq!(
        text(&r),
        "error: is_directory: src/demo is a directory\nhint: use bash: ls -la src/demo"
    );
    let r = b.run("read", json!({"path": "src/lop.rs"}));
    assert_eq!(
        text(&r),
        "error: not_found: src/lop.rs does not exist\nhint: parent exists; similar: src/loop.rs, src/lock.rs"
    );
    let r = b.run("read", json!({"path": "nope/x.rs"}));
    assert!(text(&r).contains("hint: the parent directory nope does not exist either"));
    write(&b, "bin", b"abc\0def");
    let r = b.run("read", json!({"path": "bin"}));
    assert_eq!(
        text(&r),
        "error: binary_file: bin is binary (contains NUL bytes)\nhint: inspect with bash: file bin; xxd bin | head -50"
    );
}

#[test]
fn read_images() {
    let mut b = Bench::new("read-img");
    let png = [
        &[0x89u8, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A][..],
        b"rest\0",
    ]
    .concat();
    write(&b, "a.png", &png);
    write(&b, "a.jpg", &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]);
    write(&b, "a.gif", b"GIF89a\0\0");
    write(&b, "a.webp", b"RIFF\0\0\0\0WEBPVP8 ");
    for (f, mt) in [
        ("a.png", "image/png"),
        ("a.jpg", "image/jpeg"),
        ("a.gif", "image/gif"),
        ("a.webp", "image/webp"),
    ] {
        let r = b.run("read", json!({"path": f}));
        assert!(!r.result.is_error, "{f}");
        assert_eq!(r.result.content.len(), 2);
        assert!(
            matches!(&r.result.content[1], ContentBlock::Image { media_type, .. } if media_type == mt)
        );
    }
    let r = b.run("read", json!({"path": "a.png"}));
    assert_eq!(text(&r), "[image: image/png, 13 bytes]");
    let ContentBlock::Image { data_b64, .. } = &r.result.content[1] else {
        panic!()
    };
    assert_eq!(crate::r#loop::hooks::base64_decode(data_b64).unwrap(), png);
    let mut big = png.clone();
    big.resize(3_750_001, 0);
    write(&b, "big.png", &big);
    let r = b.run("read", json!({"path": "big.png"}));
    assert!(first_line(&r).starts_with("error: too_large: image is 3,750,001 bytes"));
    assert!(text(&r).contains("hint: downscale with bash, e.g. sips -Z 1568"));
    b.images = false;
    let r = b.run("read", json!({"path": "a.png"}));
    assert!(!r.result.is_error);
    assert_eq!(
        text(&r),
        "[image file: image/png, 13 bytes; the current model (mock-frontier-1) has no image input]"
    );
}

// ---------------------------------------------------------------------------------------------
// 2. write
// ---------------------------------------------------------------------------------------------

#[test]
fn write_creates_replaces_and_keeps_links_and_modes() {
    let b = Bench::new("write");
    let r = b.run(
        "write",
        json!({"path": "a/b/c.txt", "content": "one\ntwo\n"}),
    );
    assert_eq!(text(&r), "Wrote 8 bytes (2 lines) to a/b/c.txt (new file).");
    assert_eq!(
        std::fs::read_to_string(b.work().join("a/b/c.txt")).unwrap(),
        "one\ntwo\n"
    );
    let p = write(&b, "run.sh", b"#!/bin/sh\n");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let r = b.run(
        "write",
        json!({"path": "run.sh", "content": "#!/bin/sh\necho hi"}),
    );
    assert_eq!(
        text(&r),
        "Wrote 17 bytes (2 lines) to run.sh (replaced 10 bytes)."
    );
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o755
    );
    // Through a symlink: the link stays a link.
    write(&b, "real.txt", b"old");
    std::os::unix::fs::symlink("real.txt", b.work().join("link.txt")).unwrap();
    b.run("write", json!({"path": "link.txt", "content": "new"}));
    assert!(
        std::fs::symlink_metadata(b.work().join("link.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(b.work().join("real.txt")).unwrap(),
        "new"
    );
    // A dangling link is written through too.
    std::os::unix::fs::symlink("made.txt", b.work().join("dangling")).unwrap();
    b.run("write", json!({"path": "dangling", "content": "m"}));
    assert_eq!(
        std::fs::read_to_string(b.work().join("made.txt")).unwrap(),
        "m"
    );
    std::fs::create_dir_all(b.work().join("d")).unwrap();
    let r = b.run("write", json!({"path": "d", "content": "x"}));
    assert_eq!(first_line(&r), "error: is_directory: d is a directory");
    let big = "x".repeat((4 << 20) + 1);
    let r = b.run("write", json!({"path": "big", "content": big}));
    assert_eq!(
        first_line(&r),
        "error: too_large: content is 4,194,305 bytes; write takes at most 4 MiB"
    );
}

#[test]
fn write_never_leaves_a_temp_file() {
    let b = Bench::new("write-tmp");
    write(&b, "keep.txt", b"original");
    super::write::FAIL_RENAME.with(|c| c.set(true));
    let r = b.run("write", json!({"path": "keep.txt", "content": "new"}));
    assert!(r.result.is_error);
    assert_eq!(
        std::fs::read_to_string(b.work().join("keep.txt")).unwrap(),
        "original"
    );
    let names: Vec<String> = std::fs::read_dir(b.work())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["keep.txt"]);
    // A read-only directory: permission_denied, nothing left behind.
    let ro = b.work().join("ro");
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = b.run("write", json!({"path": "ro/x.txt", "content": "x"}));
    assert!(first_line(&r).starts_with("error: permission_denied: ro/x.txt: permission denied"));
    assert!(text(&r).contains("hint: writable roots are body/"));
    assert_eq!(std::fs::read_dir(&ro).unwrap().count(), 0);
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn concurrent_readers_never_see_a_partial_file() {
    let b = Bench::new("write-race");
    let a = "A".repeat(200_000);
    let z = "Z".repeat(150_000);
    write(&b, "f", a.as_bytes());
    let stop = AtomicBool::new(false);
    let path = b.work().join("f");
    std::thread::scope(|s| {
        let h = s.spawn(|| {
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                let got = std::fs::read(&path).unwrap();
                assert!(
                    got == a.as_bytes() || got == z.as_bytes(),
                    "partial read of {} bytes",
                    got.len()
                );
                n += 1;
            }
            n
        });
        for i in 0..1000 {
            let c = if i % 2 == 0 { &z } else { &a };
            assert!(
                !b.run("write", json!({"path": "f", "content": c}))
                    .result
                    .is_error
            );
        }
        stop.store(true, Ordering::Relaxed);
        assert!(h.join().unwrap() > 0);
    });
}

// ---------------------------------------------------------------------------------------------
// 3. edit
// ---------------------------------------------------------------------------------------------

fn edit(b: &Bench, path: &str, edits: &[(&str, &str)]) -> Ran {
    let e: Vec<Value> = edits
        .iter()
        .map(|(o, n)| json!({"old_text": o, "new_text": n}))
        .collect();
    b.run("edit", json!({"path": path, "edits": e}))
}

fn read_back(b: &Bench, p: &str) -> String {
    std::fs::read_to_string(b.work().join(p)).unwrap()
}

#[test]
fn edit_tier1_unique_and_ambiguous() {
    let b = Bench::new("edit-t1");
    write(&b, "f", b"alpha\nbeta\ngamma\n");
    let r = edit(&b, "f", &[("beta", "BETA")]);
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(read_back(&b, "f"), "alpha\nBETA\ngamma\n");
    assert_eq!(r.summary, "1 replacement");
    assert!(text(&r).starts_with(
        "Edited f: 1 replacement.\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n alpha\n-beta\n+BETA\n gamma"
    ));
    write(&b, "g", b"aaa\n");
    let r = edit(&b, "g", &[("aa", "b")]);
    assert_eq!(
        text(&r),
        "error: ambiguous_match: edits[0].old_text matches 2 places in g\nhint: found 2 matches (lines 1, 1); add surrounding lines to old_text so it matches one place."
    );
    write(&b, "h", b"x = 1\ny = 2\nx = 1\n");
    let r = edit(&b, "h", &[("x = 1", "x = 3")]);
    assert!(text(&r).contains("found 2 matches (lines 1, 3)"));
}

#[test]
fn edit_tier2_trailing_space_and_curly_quotes() {
    let b = Bench::new("edit-t2");
    write(
        &b,
        "f",
        "say(\u{201C}hi\u{201D})   \nnext\u{00A0}line\nend\n".as_bytes(),
    );
    let r = edit(&b, "f", &[("say(\"hi\")\nnext line\n", "say(\"bye\")\n")]);
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(read_back(&b, "f"), "say(\"bye\")\nend\n");
    assert!(text(&r).starts_with(
        "Edited f: 1 replacement; edits[0] matched ignoring trailing whitespace and punctuation variants."
    ));
}

#[test]
fn edit_tier3_indentation() {
    let b = Bench::new("edit-t3");
    let src = "def f():\n    if x:\n        return 1\n    return 2\n";
    write(&b, "a.py", src.as_bytes());
    // The model's indent is short by 4 spaces: re-indented.
    let r = edit(
        &b,
        "a.py",
        &[(
            "if x:\n    return 1\n",
            "if x:\n    return 10\nelse:\n    pass\n",
        )],
    );
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(
        read_back(&b, "a.py"),
        "def f():\n    if x:\n        return 10\n    else:\n        pass\n    return 2\n"
    );
    assert!(text(&r).contains("edits[0] matched ignoring indentation (re-indented by 4 spaces)"));
    // Long by a tab: stripped.
    write(&b, "b.go", b"func f() {\n\treturn 1\n}\n");
    let r = edit(&b, "b.go", &[("\t\treturn 1\n", "\t\treturn 2\n")]);
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(read_back(&b, "b.go"), "func f() {\n\treturn 2\n}\n");
    assert!(text(&r).contains("(indentation reduced by 1 tab)"));
    // Inconsistent deltas: no match.
    write(&b, "c.py", b"a:\n    b\n        c\n");
    let r = edit(&b, "c.py", &[("a:\n  b\n    c\n", "z")]);
    assert!(
        first_line(&r).starts_with("error: no_match:"),
        "{}",
        text(&r)
    );
    // The no_match hint points at the first line.
    assert!(text(&r).contains(
        "hint: the first line of old_text appears (ignoring indentation) at line 1; the lines after it differ."
    ));
    let r = edit(&b, "c.py", &[("zzz", "y")]);
    assert!(text(&r).ends_with("hint: no line of the file matches the first line of old_text; the file may have changed since you read it. Re-read it."));
}

#[test]
fn edit_crlf_bom_overlap_nochange_limits() {
    let b = Bench::new("edit-misc");
    write(&b, "w.txt", "\u{FEFF}one\r\ntwo\r\nthree\r\n".as_bytes());
    let r = edit(&b, "w.txt", &[("two\r\n", "2\r\nTWO\r\n")]);
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(
        read_back(&b, "w.txt"),
        "\u{FEFF}one\r\n2\r\nTWO\r\nthree\r\n"
    );
    write(&b, "o", b"a\nb\nc\nd\n");
    let r = edit(&b, "o", &[("c\n", "C\n"), ("b\nc", "x")]);
    assert_eq!(
        text(&r),
        "error: overlapping_edits: edits[0] and edits[1] overlap\nhint: edits[0] (lines 3-3) and edits[1] (lines 2-3) overlap; merge them into one edit."
    );
    let r = edit(&b, "o", &[("b", "x"), ("b", "y")]);
    assert!(first_line(&r).starts_with("error: overlapping_edits: edits[0] and edits[1] overlap"));
    let r = edit(&b, "o", &[("b", "b")]);
    assert_eq!(text(&r), "error: no_change: the edits leave o unchanged");
    let r = edit(&b, "o", &[("", "b")]);
    assert_eq!(text(&r), "error: invalid_input: edits[0].old_text is empty");
    // 64 edits are fine, 65 are not.
    let body: String = (0..65).map(|i| format!("line{i:03}\n")).collect();
    write(&b, "many", body.as_bytes());
    let olds: Vec<String> = (0..64).map(|i| format!("line{i:03}")).collect();
    let pairs: Vec<(&str, &str)> = olds.iter().map(|o| (o.as_str(), "X")).collect();
    let r = edit(&b, "many", &pairs);
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(r.summary, "64 replacements");
    let olds: Vec<String> = (0..65).map(|i| format!("q{i}")).collect();
    let pairs: Vec<(&str, &str)> = olds.iter().map(|o| (o.as_str(), "X")).collect();
    let r = edit(&b, "many", &pairs);
    assert_eq!(
        text(&r),
        "error: invalid_input: edits: at most 64 edits per call (got 65); split them over several calls"
    );
    std::fs::create_dir_all(b.work().join("dir")).unwrap();
    assert_eq!(
        first_line(&edit(&b, "dir", &[("a", "b")])),
        "error: is_directory: dir is a directory"
    );
    assert_eq!(
        first_line(&edit(&b, "missing", &[("a", "b")])),
        "error: not_found: missing does not exist"
    );
    write(&b, "bin", b"\xff\xfe");
    assert_eq!(
        first_line(&edit(&b, "bin", &[("a", "b")])),
        "error: binary_file: bin is not valid UTF-8; edit needs a UTF-8 text file"
    );
}

#[test]
fn edit_diff_golden_with_line_shifts() {
    let b = Bench::new("edit-diff");
    let body: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    write(&b, "src/f.rs", body.as_bytes());
    let r = edit(
        &b,
        "src/f.rs",
        &[
            ("line 5\n", "line 5a\nline 5b\nline 5c\n"),
            ("line 20\n", ""),
            ("line 7\n", "line seven\n"),
        ],
    );
    let want = "Edited src/f.rs: 3 replacements.
--- a/src/f.rs
+++ b/src/f.rs
@@ -3,7 +3,9 @@
 line 3
 line 4
-line 5
+line 5a
+line 5b
+line 5c
 line 6
-line 7
+line seven
 line 8
 line 9
@@ -18,5 +20,4 @@
 line 18
 line 19
-line 20
 line 21
 line 22";
    assert_eq!(text(&r), want);
}

#[test]
fn edit_diff_is_capped() {
    let b = Bench::new("edit-cap");
    let body: String = (1..=300).map(|i| format!("{i}\n")).collect();
    write(&b, "f", body.as_bytes());
    let newb: String = (1..=300).map(|i| format!("n{i}\n")).collect();
    let r = edit(&b, "f", &[(&body, &newb)]);
    let t = text(&r);
    assert!(
        t.ends_with("[diff truncated: 481 more lines; read the file to check the result]"),
        "{}",
        &t[t.len() - 200..]
    );
    assert_eq!(t.lines().count(), 1 + 2 + 120 + 1);
}

/// Edit, then the reverse edit, restores the original bytes (random files, unique substrings).
#[test]
fn edit_property_reverse_restores() {
    let b = Bench::new("edit-prop");
    let mut rng = crate::log::testutil::Rng(0x9e37_79b9_7f4a_7c15);
    let mut done = 0;
    for case in 0..300 {
        let n = 1 + rng.below(40) as usize;
        let mut s = String::new();
        for _ in 0..n {
            let words = 1 + rng.below(6);
            for _ in 0..words {
                s.push_str(
                    ["ab", "c", "  ", "\t", "é", "x1", "{", "}", "a"][rng.below(9) as usize],
                );
            }
            s.push('\n');
        }
        let bytes = s.as_bytes();
        let start = rng.below(s.len() as u64) as usize;
        let len = 1 + rng.below(20) as usize;
        let (mut st, mut en) = (start, (start + len).min(s.len()));
        while !s.is_char_boundary(st) {
            st -= 1;
        }
        while !s.is_char_boundary(en) {
            en += 1;
        }
        let old = &s[st..en];
        if old.is_empty() || s.matches(old).count() != 1 || s.find(old) != s.rfind(old) {
            continue;
        }
        // Overlapping occurrences count too: require exactly one start position.
        let starts = (0..s.len())
            .filter(|&i| s.is_char_boundary(i) && s[i..].starts_with(old))
            .count();
        if starts != 1 {
            continue;
        }
        let new = format!("<<{case}>>");
        let f = format!("p{case}");
        write(&b, &f, bytes);
        let r = edit(&b, &f, &[(old, &new)]);
        assert!(!r.result.is_error, "case {case}: {}", text(&r));
        let r = edit(&b, &f, &[(&new, old)]);
        assert!(!r.result.is_error, "case {case}: {}", text(&r));
        assert_eq!(read_back(&b, &f).as_bytes(), bytes, "case {case}");
        done += 1;
    }
    assert!(done > 100, "{done}");
}

// ---------------------------------------------------------------------------------------------
// 4. bash
// ---------------------------------------------------------------------------------------------

fn bash(b: &Bench, cmd: &str) -> Ran {
    b.run("bash", json!({"command": cmd}))
}

#[test]
fn bash_basics() {
    let b = Bench::new("bash-basic");
    let r = bash(&b, "echo hi");
    let t = text(&r);
    assert!(t.starts_with("hi\n[exit_code=0 wall_time="), "{t}");
    assert!(!r.result.is_error);
    assert_eq!(r.result.meta.exit_code, Some(0));
    assert!(r.summary.starts_with("exit 0, 1 line"), "{}", r.summary);
    assert!(!r.summary.contains("1 lines"), "{}", r.summary);
    assert!(bash(&b, "printf 'a\\nb\\n'").summary.starts_with("exit 0, 2 lines"));
    let r = bash(&b, "exit 3");
    assert!(r.result.is_error);
    assert_eq!(r.result.meta.exit_code, Some(3));
    assert!(text(&r).starts_with("[exit_code=3 wall_time="));
    let r = bash(&b, "echo out1; echo err1 >&2; echo out2");
    assert!(text(&r).starts_with("out1\nerr1\nout2\n"));
    let r = bash(&b, "yes | head -c 10");
    assert!(text(&r).starts_with("y\ny\ny\ny\ny\n[exit_code=0"));
    let r = bash(&b, "kill -9 $$");
    assert!(
        text(&r).starts_with("[exit_code=none signal=9 wall_time="),
        "{}",
        text(&r)
    );
    assert_eq!(r.result.meta.signal, Some(9));
    // cd does not persist; the cwd is the body's.
    bash(&b, "cd /tmp");
    let r = bash(&b, "pwd");
    assert!(text(&r).starts_with(&format!("{}\n", b.work().display())));
}

#[test]
fn bash_env() {
    let rc = super::testutil::homes_root().join(format!("bash-env-rc-{}", std::process::id()));
    std::fs::create_dir_all(&rc).unwrap();
    let rcfile = rc.join("rc.sh");
    std::fs::write(&rcfile, "echo SOURCED\n").unwrap();
    let b = Bench::with(
        "bash-env",
        None,
        &[
            ("CARGO_TARGET_DIR", Some("/already/set")),
            ("BASH_ENV", Some(rcfile.to_str().unwrap())),
            ("NO_COLOR", None),
        ],
    );
    let c = b.call("bash", json!({"command": "echo $INIT_CALL_ID $NO_COLOR $GIT_EDITOR $PAGER $CARGO_TARGET_DIR $INIT_MODEL"}));
    let r = b.run_call(&c);
    let t = text(&r);
    assert!(!t.contains("SOURCED"), "{t}");
    assert!(
        t.starts_with(&format!(
            "{} 1 true cat /already/set mock-frontier-1\n",
            c.id
        )),
        "{t}"
    );
    let r = bash(&b, "echo $INIT_SPILL_DIR $TERM $CARGO_TERM_COLOR");
    assert!(text(&r).starts_with(&format!("{} dumb never\n", b.spill.display())));
    let b2 = Bench::new("bash-env2");
    let r = bash(&b2, "echo $CARGO_TARGET_DIR");
    assert!(text(&r).starts_with(&format!("{}/work/target\n", b2.home.path.display())));
    let _ = std::fs::remove_dir_all(&rc);
}

#[test]
fn bash_head_tail_spill_ansi_cr() {
    let b = Bench::new("bash-spill");
    let r = bash(&b, "seq 1 200000");
    let t = text(&r);
    assert!(!r.result.is_error);
    assert!(t.starts_with("1\n2\n3\n"));
    assert!(t.contains("\n[... "));
    assert!(
        t.contains(" lines (") && t.contains("bytes) omitted; full output (1,288,895 bytes) in "),
        "{}",
        &t[3990..4300]
    );
    assert!(t.contains("199999\n200000\n[exit_code=0"));
    let spill = r.result.meta.spill_path.clone().unwrap();
    assert!(spill.ends_with(&format!("{}.txt", super::bash::sanitize(&r.result.call_id))));
    let full = std::fs::read(&spill).unwrap();
    let want: String = (1..=200_000).map(|i| format!("{i}\n")).collect();
    assert_eq!(full, want.as_bytes());
    assert!(t.len() < 31_000);
    // ANSI stripped inline, raw in the spill file.
    let r = bash(
        &b,
        "printf '\\033[31mred\\033[0m \\033]0;title\\007ok\\n'; seq 1 10000 | sed 's/^/\\x1b[1m/'",
    );
    let t = text(&r);
    assert!(t.starts_with("red ok\n1\n2\n"), "{:?}", &t[..40]);
    assert!(!t.contains('\u{1b}'));
    let raw = std::fs::read(r.result.meta.spill_path.unwrap()).unwrap();
    assert!(raw.windows(5).any(|w| w == b"\x1b[31m"));
    // \r progress bars collapse.
    let r = bash(&b, "printf '10%%\\r50%%\\r100%%\\ndone\\n'");
    assert!(text(&r).starts_with("100%\ndone\n"), "{}", text(&r));
    // Spill names collide → -2.
    let c = b.call("bash", json!({"command": "seq 1 20000"}));
    let r1 = b.run_call(&c);
    let r2 = b.run_call(&c);
    assert!(r2.result.meta.spill_path.unwrap().ends_with("-2.txt"));
    assert!(r1.result.meta.spill_path.is_some());
}

#[test]
fn bash_timeout_term_then_kill() {
    let b = Bench::new("bash-timeout");
    // The text below names the path (TERM only); the wall bounds show the timeout fired (not
    // early, and long before the 30 s sleep would end) with room for a loaded machine (audit
    // v0.5.2: the old 1.5 s ceiling measured the scheduler, not the timeout).
    let t0 = Instant::now();
    let r = b.run("bash", json!({"command": "sleep 30", "timeout": 1}));
    let wall = t0.elapsed();
    assert!(
        wall >= Duration::from_secs(1) && wall < Duration::from_secs(10),
        "{wall:?}"
    );
    assert!(r.result.is_error);
    assert!(
        text(&r).starts_with("[timeout after 1s: process group killed (TERM) wall_time="),
        "{}",
        text(&r)
    );
    assert_eq!(r.summary, "timeout");
    // trap '' TERM: KILL after the 2 s grace. The timeout runs from the spawn, so a shell that has
    // not set its trap by then dies on TERM alone (a slow start under load, REV-D S-10). The script
    // writes a marker after `trap`; a shell killed before its trap never writes it, so "TERM only
    // and no marker" is that slow start, and the case runs again with a longer timeout. TERM only
    // with the marker present (the trap was set and TERM still ended it) fails below.
    let marker = b.work().join("trapped");
    let mut ran = false;
    for secs in [1u64, 4, 10] {
        let _ = std::fs::remove_file(&marker);
        let t0 = Instant::now();
        let r = b.run(
            "bash",
            json!({
                "command": format!("trap '' TERM; : > '{}'; sleep 30", marker.display()),
                "timeout": secs
            }),
        );
        let wall = t0.elapsed();
        let t = text(&r);
        if !marker.exists()
            && t.starts_with(&format!(
                "[timeout after {secs}s: process group killed (TERM) wall_time="
            ))
        {
            eprintln!(
                "bash_timeout_term_then_kill: the shell had not set its trap {secs} s after spawn; again with a longer timeout"
            );
            continue;
        }
        // At least the timeout plus the 2 s TERM grace; the ceiling only shows the KILL ended it
        // (the sleep is 30 s; every ceiling is under it), the text below names the path.
        assert!(
            wall >= Duration::from_secs(secs + 2) && wall < Duration::from_secs(secs + 10),
            "{wall:?}"
        );
        assert!(
            t.contains(&format!(
                "[timeout after {secs}s: process group killed (TERM, then KILL after 2s) wall_time="
            )),
            "{t}"
        );
        ran = true;
        break;
    }
    assert!(ran, "the shell never set its trap within 10 s of spawn");
    // Fractional and out-of-range timeouts.
    let r = b.run("bash", json!({"command": "true", "timeout": 1.5}));
    assert_eq!(
        text(&r),
        "error: invalid_input: timeout must be an integer from 1 to 3600 (seconds)"
    );
    let r = b.run("bash", json!({"command": "true", "timeout": 0}));
    assert!(r.result.is_error);
    let r = b.run("bash", json!({"command": "true", "timeout": 120.0}));
    assert!(!r.result.is_error, "{}", text(&r));
}

#[test]
fn bash_background_jobs() {
    let b = Bench::new("bash-bg");
    // Not redirected: the group is killed after the 2 s drain grace, with the note.
    let pidfile = b.work().join("bg.pid");
    let t0 = Instant::now();
    let r = bash(
        &b,
        &format!(
            "sleep 300 & echo $! > '{}'; echo started",
            pidfile.display()
        ),
    );
    let wall = t0.elapsed();
    // At least the 2 s drain grace; BG_NOTE below names the path, and the ceiling only shows the
    // group was killed (the job sleeps 300 s), with room for a loaded machine.
    assert!(
        wall >= Duration::from_secs(2) && wall < Duration::from_secs(10),
        "{wall:?}"
    );
    let t = text(&r);
    assert!(t.starts_with("started\n"), "{t}");
    assert!(t.contains(super::bash::BG_NOTE));
    let pg = r.result.meta.wall_ms; // silence unused warnings in some configurations
    let _ = pg;
    // Redirected: returns at once; the job survives (killed here by the test, by its pgid).
    let t0 = Instant::now();
    let r = bash(&b, "sleep 300 > /dev/null 2>&1 & echo $$");
    // "At once" = without the 2 s drain grace (no note, and under the grace).
    assert!(!text(&r).contains(super::bash::BG_NOTE), "{}", text(&r));
    assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    let pgid: i32 = text(&r).lines().next().unwrap().trim().parse().unwrap();
    assert!(group_alive(pgid), "the redirected job should still run");
    assert!(kill_group(pgid, Signal::Kill));
    // The test's own SIGKILL; init reaps the orphan when it gets to it.
    assert!(group_gone_within(pgid, Duration::from_secs(10)));
}

/// The abort path, asserted on every try: the call ends long before its `sleep 100` could (< 10 s) and its text names
/// the abort. The trigger-to-return latency is printed; with `INIT_SEED_PERF_BOUNDS=1` it holds 200 ms on the fastest
/// of 3 tries (`best_of_3`).
#[test]
fn bash_abort_kills_the_group() {
    if perf_bounds() {
        best_of_3(Duration::from_millis(200), bash_abort_kills_the_group_try);
    } else {
        let took = bash_abort_kills_the_group_try();
        eprintln!(
            "bash_abort_kills_the_group: abort to return {} ms",
            took.as_millis()
        );
    }
}

/// One `bash_abort_kills_the_group` try: the behaviour asserted, the timed span returned.
fn bash_abort_kills_the_group_try() -> Duration {
    let b = Bench::new("bash-abort");
    let pidfile = b.work().join("pg");
    let abort = b.abort.clone();
    let pf = pidfile.clone();
    // Waits for the pid file to hold a whole number (it exists, empty, for an instant before `echo` writes it), then
    // aborts. The abort fires even when the wait fails, so the call never sits out its `sleep 100`; the failure is
    // asserted after the join.
    let h = std::thread::spawn(move || {
        let t0 = Instant::now();
        let pg = loop {
            let got = std::fs::read_to_string(&pf)
                .ok()
                .filter(|s| s.ends_with('\n'))
                .and_then(|s| s.trim().parse::<i32>().ok());
            if got.is_some() || t0.elapsed() > Duration::from_secs(30) {
                break got;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let t = Instant::now();
        abort.trigger();
        (pg, t)
    });
    let r = bash(
        &b,
        &format!("echo $$ > '{}'; sleep 100 & sleep 100", pidfile.display()),
    );
    let (pg, t) = h.join().unwrap();
    let took = t.elapsed();
    let pg = pg.expect("the script wrote no pid within 30 s");
    assert!(text(&r).contains("[aborted after "), "{}", text(&r));
    assert!(text(&r).ends_with("s: process group killed]"));
    assert_eq!(r.summary, "aborted");
    // The path, not the clock: ended by the abort, long before the sleep could.
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert!(group_gone_within(pg, Duration::from_secs(10)));
    assert!(b.abort.groups().is_empty());
    took
}

/// True once no process is left in the group, polled for up to `limit`: a killed group's grandchildren are reaped by
/// init, not by run_group, so they can linger for a few ms after it returns.
fn group_gone_within(pgid: i32, limit: Duration) -> bool {
    let t0 = Instant::now();
    while group_alive(pgid) {
        if t0.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

// ---------------------------------------------------------------------------------------------
// The lifeline (§3.5.7; v0.6.0, PANICHOLD): a call's group dies with the body, and only that group
// ---------------------------------------------------------------------------------------------

/// The event deadline of these tests: only a hang (or a missing lifeline) reaches it.
const LIFELINE_HANG: Duration = Duration::from_secs(30);

/// Polls `f` until it holds or [`LIFELINE_HANG`] passes; the last answer.
fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    loop {
        if f() {
            return true;
        }
        if t0.elapsed() > LIFELINE_HANG {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The pid a shell wrote to `p` (written to a temp name, then renamed), within [`LIFELINE_HANG`].
fn read_pid(p: &std::path::Path) -> Option<u32> {
    let mut got = None;
    eventually(|| {
        got = std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse().ok());
        got.is_some()
    });
    got
}

/// How long any process these tests start may live (REV-J J-S4, J2-N4): four times every deadline that proves a point
/// (30 s), so a broken lifeline still shows and a stall under load cannot end a stand-in early, and short enough that a test binary killed mid-test (G0 cancelled, or panicked with the
/// kernel) leaves nothing for long.
const LIFE_S: u64 = 120;

/// A call's child tree, the stand-in for G3's `init-kernel selfmap` → `cargo` → `rustc`: the leader
/// (pid file `L`, the group's id), a child shell (`C`) and its child (`G`, a `sleep` of [`LIFE_S`]), each pid written
/// once the process runs. Runs in its cwd.
const TREE: &str = "echo $$ > L.t && /bin/mv L.t L; /bin/sh -c 'echo $$ > C.t && /bin/mv C.t C; /bin/sleep 120 & echo $! > G.t && /bin/mv G.t G; wait'; :";

/// A call whose leader handles TERM (it writes `T` and goes on) for at most [`LIFE_S`] (240 × 0.5 s): the stand-in for a build that
/// outlives the body's TERM on a timeout (REV-J J-N4).
const TERM_PROOF: &str = "trap 'echo t > T.t; /bin/mv T.t T' TERM; echo $$ > L.t && /bin/mv L.t L; i=0; while [ $i -lt 240 ]; do /bin/sleep 0.5; i=$((i+1)); done";

/// A `/bin/sleep` of [`LIFE_S`] of this test's own, killed by its handle and reaped when dropped, so a failing assertion
/// leaves nothing behind.
struct Sleeper(std::process::Child);

impl std::ops::Deref for Sleeper {
    type Target = std::process::Child;
    fn deref(&self) -> &std::process::Child {
        &self.0
    }
}

impl std::ops::DerefMut for Sleeper {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.0
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn sleeper(own_group: bool) -> Sleeper {
    use std::os::unix::process::CommandExt;
    let mut c = std::process::Command::new("/bin/sleep");
    c.arg(LIFE_S.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if own_group {
        c.process_group(0);
    }
    Sleeper(c.spawn().expect("spawn /bin/sleep"))
}

fn separate(timeout: Duration) -> RunSpec<'static> {
    RunSpec {
        stdin: None,
        timeout,
        cancel: None,
        on_spawn: None,
        capture: CaptureSpec::Separate { max_each: 1024 },
    }
}

fn sh(c: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg(c);
    cmd
}

/// Not a test: the stand-in body of `lifeline_ends_the_call_tree_when_the_body_dies` (and of the Root's rsafe e2e), which
/// runs it as its child, in a group of its own, with `INIT_SEED_LIFELINE_DIR`. It starts a process in its own (the body's)
/// group (pid file `S`), then one call running [`TREE`] (or, with `INIT_SEED_LIFELINE_MODE=grace`, [`TERM_PROOF`] under a
/// 1 s timeout, so the body is in its TERM grace once `T` exists), and waits in it until it is killed, at most [`LIFE_S`].
/// Anywhere else it returns at once.
#[test]
#[ignore]
fn lifeline_body_stand_in() {
    let Some(dir) = std::env::var_os("INIT_SEED_LIFELINE_DIR").map(std::path::PathBuf::from) else {
        return;
    };
    let sib = sleeper(false);
    std::fs::write(dir.join("S.t"), format!("{}\n", sib.id())).unwrap();
    std::fs::rename(dir.join("S.t"), dir.join("S")).unwrap();
    let grace = std::env::var("INIT_SEED_LIFELINE_MODE").as_deref() == Ok("grace");
    let mut cmd = sh(if grace { TERM_PROOF } else { TREE });
    cmd.current_dir(&dir);
    let _ = run_group(cmd, separate(Duration::from_secs(if grace { 1 } else { LIFE_S })));
}

/// PANICHOLD: the body dies (SIGKILL, as the Root's panic delivers it) while a call's three-process tree runs in the
/// call's own group. The lifeline ends the whole tree, and nothing else: a process in the body's own group and an
/// unrelated group of this test both live on. Only the body process is killed here (not its group, as the Root also
/// does), so a watcher that reached the body's group would show. Without the lifeline the tree outlives the body
/// (the 2026-11-10 session: `init-kernel selfmap` and `cargo` after `/panic`), and this fails at the deadline.
#[test]
fn lifeline_ends_the_call_tree_when_the_body_dies() {
    use std::os::unix::process::CommandExt;
    let home = super::testutil::TempHome::new("lifeline");
    let dir = home.work();
    let mut body = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tools::tests::lifeline_body_stand_in", "--ignored", "--nocapture", "--test-threads=1"])
        .env("INIT_SEED_LIFELINE_DIR", &dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let mut other = sleeper(true);
    let [s, l, c, g] = ["S", "L", "C", "G"].map(|n| read_pid(&dir.join(n)));
    let ready = [s, l, c, g].iter().all(Option::is_some);
    let _ = body.kill(); // the body alone; its group (`body.id()`) stays ours until the reap below
    let gone = ready && eventually(|| ![l, c, g].iter().flatten().any(|p| pid_alive(*p)) && !group_alive(l.unwrap() as i32));
    let sib_alive = s.is_some_and(pid_alive);
    let other_alive = other.try_wait().ok().flatten().is_none();
    // Clean up whatever happened: the call's group (left alive by a missing lifeline), the body's group (its leader is
    // our unreaped child), the unrelated sleeper.
    if let Some(l) = l.filter(|_| !gone) {
        kill_group(l as i32, Signal::Kill);
    }
    kill_group(body.id() as i32, Signal::Kill);
    let _ = body.wait();
    let _ = other.kill();
    let _ = other.wait();
    assert!(ready, "the stand-in body's call never started its tree: S, L, C, G = {s:?} {l:?} {c:?} {g:?}");
    assert!(gone, "the call's tree outlived its body: L, C, G = {l:?} {c:?} {g:?}");
    assert!(sib_alive, "the watcher reached the body's own group");
    assert!(other_alive, "the watcher reached another group");
    assert!(eventually(|| !s.is_some_and(pid_alive)), "the test's own cleanup");
}

/// REV-J J-N4: the body is killed inside its TERM grace. Its call timed out (1 s) and got the body's TERM; the leader
/// handles TERM and goes on (a build that outlives TERM), and the body waits up to 2 s before its KILL. The body dies
/// first, as the Root's panic would kill it then. The watcher ignored the group's TERM, so it is still there to end the
/// group. Before the fix TERM ended the watcher with the rest, and the leader outlived the body; this then fails at the
/// deadline. (On a machine too slow to kill the body within those 2 s, the body's own KILL ends the group and the test
/// passes either way.)
#[test]
fn lifeline_outlives_the_bodys_term_on_a_timeout() {
    use std::os::unix::process::CommandExt;
    let home = super::testutil::TempHome::new("lifeline-grace");
    let dir = home.work();
    let mut body = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tools::tests::lifeline_body_stand_in", "--ignored", "--nocapture", "--test-threads=1"])
        .env("INIT_SEED_LIFELINE_DIR", &dir)
        .env("INIT_SEED_LIFELINE_MODE", "grace")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let (l, termed) = (read_pid(&dir.join("L")), eventually(|| dir.join("T").exists()));
    let _ = body.kill(); // inside the grace: the leader has its TERM and is still running
    let gone = l.is_some() && termed && eventually(|| !pid_alive(l.unwrap()) && !group_alive(l.unwrap() as i32));
    if let Some(l) = l.filter(|_| !gone) {
        kill_group(l as i32, Signal::Kill); // this test's own call group, left by a watcher that died of TERM
    }
    kill_group(body.id() as i32, Signal::Kill); // the stand-in's own sleeper; its leader is our unreaped child
    let _ = body.wait();
    assert!(l.is_some() && termed, "the call never reached the body's TERM grace: L = {l:?}, T = {termed}");
    assert!(gone, "a TERM-handling call outlived a body killed inside its TERM grace: L = {l:?}");
}

/// REV-J J-N1: a watcher that cannot start (here: its group is gone, so joining it fails) gives None, and the call would
/// run as before; the stderr line that says so comes at most once a minute.
#[test]
fn lifeline_that_cannot_start_is_said_once_a_minute() {
    use std::os::unix::process::CommandExt;
    let mut gone = std::process::Command::new("/usr/bin/true").process_group(0).spawn().unwrap();
    let pg = gone.id() as i32;
    let _ = gone.wait(); // reaped: no process has group id `pg` any more
    assert!(Lifeline::watch_pg(pg).is_none(), "a watcher joined a group that no longer exists");
    let last = std::sync::atomic::AtomicU64::new(0);
    use super::bash::lifeline_warn_due as due;
    assert!(due(&last, 1_000), "the first failure is said");
    assert!(!due(&last, 2_000) && !due(&last, 60_999), "not again within the minute");
    assert!(due(&last, 61_000), "and again after it");
}

/// A watcher can only ever signal its own group: dropped without a release (as when the body dies), it ends the group it
/// joined and no other one. It never joins this process's group, nor pgid 0 or 1.
#[test]
fn lifeline_signals_only_its_own_group() {
    assert!(Lifeline::watch_pg(0).is_none() && Lifeline::watch_pg(1).is_none() && Lifeline::watch_pg(-5).is_none());
    assert!(Lifeline::watch_pg(std::process::id() as i32).is_none());
    let (mut a, mut b) = (sleeper(true), sleeper(true));
    let l = Lifeline::watch(&a).expect("a watcher joins a's group");
    let w = l.pid();
    drop(l); // the write end closes: `read` meets EOF; the drop reaps the watcher
    let a_end = eventually(|| a.try_wait().ok().flatten().is_some());
    let b_alive = b.try_wait().ok().flatten().is_none();
    let _ = (a.kill(), b.kill());
    let a_status = a.wait().unwrap();
    let _ = b.wait();
    assert!(a_end, "the watcher did not end its group");
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&a_status), Some(9), "SIGKILL, from the watcher");
    assert!(b_alive, "the watcher reached another group");
    assert!(!pid_alive(w), "the watcher is reaped");
}

/// A call that ends in any of the body's own ways releases its watcher without a signal, and leaves no watcher behind:
/// a command that exited, a redirected background job (it keeps running, as before), a timeout, a cancel, an abort
/// that raced the spawn.
#[test]
fn lifeline_release_signals_nothing_and_leaves_no_watcher() {
    let gone = |o: &super::bash::GroupOutcome| o.lifeline.is_some_and(|w| !pid_alive(w));
    let o = run_group(sh("exit 3"), separate(LIFELINE_HANG)).unwrap();
    assert_eq!(o.status.and_then(|s| s.code()), Some(3));
    assert!(gone(&o), "exited: {:?}", o.lifeline);
    // the redirected job outlives its call in the call's group: the release did not kill it, it still beats after it
    let home = super::testutil::TempHome::new("lifeline-release");
    let beat = home.work().join("beat");
    let job = format!("(i=0; while [ $i -lt 400 ]; do echo x >> '{}'; /bin/sleep 0.05; i=$((i+1)); done) > /dev/null 2>&1 &", beat.display());
    let o = run_group(sh(&job), separate(LIFELINE_HANG)).unwrap();
    let released = gone(&o);
    let n0 = std::fs::metadata(&beat).map(|m| m.len()).unwrap_or(0);
    let beats = eventually(|| std::fs::metadata(&beat).is_ok_and(|m| m.len() >= n0 + 6));
    kill_group(o.pgid, Signal::Kill); // this test's own job, by the group it ran in
    assert!(released, "watcher released: {:?}", o.lifeline);
    assert!(beats, "the redirected job stopped at the release");
    assert!(group_gone_within(o.pgid, LIFELINE_HANG));
    // a timeout: TERM to the group ends the watcher with it
    let o = run_group(sh("/bin/sleep 120"), separate(Duration::from_secs(1))).unwrap();
    assert!(o.timed_out && gone(&o), "timeout: {o:?}");
    assert!(group_gone_within(o.pgid, LIFELINE_HANG));
    // a cancel, once the group exists
    let cancel = AtomicBool::new(false);
    let pgid = std::sync::atomic::AtomicI32::new(0);
    let on_spawn = |pg: i32| {
        pgid.store(pg, Ordering::SeqCst);
        true
    };
    let o = std::thread::scope(|s| {
        s.spawn(|| {
            eventually(|| pgid.load(Ordering::SeqCst) != 0);
            cancel.store(true, Ordering::SeqCst);
        });
        let mut spec = separate(Duration::from_secs(LIFE_S));
        spec.cancel = Some(&cancel);
        spec.on_spawn = Some(&on_spawn);
        run_group(sh("/bin/sleep 120"), spec).unwrap()
    });
    assert!(o.cancelled && gone(&o), "cancel: {o:?}");
    assert!(group_gone_within(o.pgid, LIFELINE_HANG));
    // an abort that raced the spawn (`on_spawn` false): the group is killed at once, the watcher with it
    let refuse = |_: i32| false;
    let mut spec = separate(Duration::from_secs(LIFE_S));
    spec.on_spawn = Some(&refuse);
    let o = run_group(sh("/bin/sleep 120"), spec).unwrap();
    assert!(gone(&o), "abort race: {o:?}");
    assert!(group_gone_within(o.pgid, LIFELINE_HANG));
}

/// 100 calls leave no watcher and no zombie (each watcher's pid is gone once its call returned), and the cost of one
/// lifeline (start and release) is printed. With `INIT_SEED_PERF_BOUNDS=1` it holds 50 ms per call on average.
#[test]
fn lifeline_100_calls_leave_no_watcher() {
    let mut watchers = Vec::new();
    for _ in 0..100 {
        let o = run_group(sh("exit 0"), separate(LIFELINE_HANG)).unwrap();
        assert_eq!(o.status.and_then(|s| s.code()), Some(0));
        watchers.push(o.lifeline.expect("every call has a watcher"));
    }
    let left: Vec<u32> = watchers.iter().copied().filter(|w| pid_alive(*w)).collect();
    assert!(left.is_empty(), "watchers left after 100 calls: {left:?}");
    // the cost, apart from the calls: 100 starts and releases on one live group
    let mut g = sleeper(true);
    let t0 = Instant::now();
    for _ in 0..100 {
        Lifeline::watch(&g).expect("a watcher").release();
    }
    let each = t0.elapsed() / 100;
    let alive = g.try_wait().ok().flatten().is_none();
    let _ = g.kill();
    let _ = g.wait();
    assert!(alive, "a release signalled the group");
    eprintln!("lifeline_100_calls_leave_no_watcher: one lifeline (start + release) costs {} µs", each.as_micros());
    if perf_bounds() {
        assert!(each < Duration::from_millis(50), "{each:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// 6. run_group
// ---------------------------------------------------------------------------------------------

/// Every try checks the whole behaviour, the cancel path included (it ends long before its `sleep 100` could, < 10 s).
/// The cancel-to-return latency is printed; with `INIT_SEED_PERF_BOUNDS=1` it holds 100 ms on the fastest of 3 tries
/// (`best_of_3`).
#[test]
fn run_group_separate_stdin_cancel() {
    if perf_bounds() {
        best_of_3(
            Duration::from_millis(100),
            run_group_separate_stdin_cancel_try,
        );
    } else {
        let took = run_group_separate_stdin_cancel_try();
        eprintln!(
            "run_group_separate_stdin_cancel: cancel to return {} ms",
            took.as_millis()
        );
    }
}

/// One `run_group_separate_stdin_cancel` try: the behaviour asserted, the timed span returned.
fn run_group_separate_stdin_cancel_try() -> Duration {
    let sh = |c: &str| {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.arg("-c").arg(c);
        cmd
    };
    // Separate: the last 1 MiB of each stream, exact totals for a 3 MiB writer.
    let o = run_group(
        sh("head -c 3145728 /dev/zero | tr '\\0' o; head -c 3145728 /dev/zero | tr '\\0' e >&2; printf END; printf ERR >&2"),
        RunSpec {
            stdin: None,
            timeout: Duration::from_secs(30),
            cancel: None,
            on_spawn: None,
            capture: CaptureSpec::Separate { max_each: 1_048_576 },
        },
    )
    .unwrap();
    let Captured::Separate {
        stdout,
        stderr,
        stdout_total,
        stderr_total,
    } = o.output
    else {
        panic!()
    };
    assert_eq!((stdout_total, stderr_total), (3_145_731, 3_145_731));
    assert_eq!((stdout.len(), stderr.len()), (1_048_576, 1_048_576));
    assert!(stdout.ends_with(b"oooEND") && stderr.ends_with(b"eeeERR"));
    // stdin reaches cat; a child that never reads stdin does not fail the call.
    let o = run_group(
        sh("cat"),
        RunSpec {
            stdin: Some(b"piped bytes"),
            timeout: Duration::from_secs(10),
            cancel: None,
            on_spawn: None,
            capture: CaptureSpec::Separate { max_each: 1024 },
        },
    )
    .unwrap();
    let Captured::Separate { stdout, .. } = o.output else {
        panic!()
    };
    assert_eq!(stdout, b"piped bytes");
    let big = vec![b'x'; 1 << 20];
    let o = run_group(
        sh("exit 0"),
        RunSpec {
            stdin: Some(&big),
            timeout: Duration::from_secs(10),
            cancel: None,
            on_spawn: None,
            capture: CaptureSpec::Separate { max_each: 1024 },
        },
    )
    .unwrap();
    assert_eq!(o.status.unwrap().code(), Some(0));
    // Cancel during sleep 100: cancelled (not timed out), the group empty.
    let cancel = AtomicBool::new(false);
    let pgid = std::sync::atomic::AtomicI32::new(0);
    let on_spawn = |pg: i32| {
        pgid.store(pg, Ordering::SeqCst);
        true
    };
    let t_cancel = std::sync::Mutex::new(None);
    let o = std::thread::scope(|s| {
        // Cancel once the group exists (on_spawn ran), not after a fixed 200 ms: on a loaded
        // machine the spawn can take longer, and pgid 0 would then test this process's group.
        s.spawn(|| {
            let t = Instant::now();
            while pgid.load(Ordering::SeqCst) == 0 && t.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(5));
            }
            *t_cancel.lock().unwrap() = Some(Instant::now());
            cancel.store(true, Ordering::SeqCst);
        });
        run_group(
            sh("sleep 100"),
            RunSpec {
                stdin: None,
                timeout: Duration::from_secs(60),
                cancel: Some(&cancel),
                on_spawn: Some(&on_spawn),
                capture: CaptureSpec::Separate { max_each: 1024 },
            },
        )
        .unwrap()
    });
    let took = t_cancel.lock().unwrap().unwrap().elapsed();
    assert!(o.cancelled && !o.timed_out);
    // The path, not the clock: ended by the cancel, long before the sleep could.
    assert!(took < Duration::from_secs(10), "{took:?}");
    // `sleep` is sh's child: the group is empty once init reaps it, a few ms after run_group returns (an inner-G0
    // flake on a loaded x86_64 runner, REL-051).
    assert!(group_gone_within(pgid.load(Ordering::SeqCst), Duration::from_secs(10)));
    // trap '' TERM under cancel: KILL after 2 s. Cancel only once the trap is set (the child touches a
    // marker after `trap`): a TERM that beats a slow shell start kills sh without the KILL (a G0 flake
    // under load, REL-G0).
    let home = super::testutil::TempHome::new("trap-cancel");
    let marker = home.path.join("trapped");
    let cancel = AtomicBool::new(false);
    let t_cancel = std::sync::Mutex::new(None);
    let o = std::thread::scope(|s| {
        s.spawn(|| {
            let t = Instant::now();
            while !marker.exists() && t.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(10));
            }
            *t_cancel.lock().unwrap() = Some(Instant::now());
            cancel.store(true, Ordering::SeqCst);
        });
        run_group(
            sh(&format!("trap '' TERM; : > '{}'; sleep 30", marker.display())),
            RunSpec {
                stdin: None,
                timeout: Duration::from_secs(60),
                cancel: Some(&cancel),
                on_spawn: None,
                capture: CaptureSpec::Separate { max_each: 1024 },
            },
        )
        .unwrap()
    });
    assert!(o.cancelled && o.killed);
    let w = t_cancel.lock().unwrap().unwrap().elapsed();
    // At least the 2 s TERM grace (o.killed names the KILL path); the ceiling only shows the KILL
    // ended it (the sleep is 30 s), with room for a loaded machine.
    assert!(
        w >= Duration::from_secs(2) && w < Duration::from_secs(10),
        "{w:?}"
    );
    // Merged without a spill dir: head + tail, no file.
    let o = run_group(
        sh("head -c 102400 /dev/zero | tr '\\0' 'a' | fold -w 99"),
        RunSpec {
            stdin: None,
            timeout: Duration::from_secs(10),
            cancel: None,
            on_spawn: None,
            capture: CaptureSpec::Merged {
                spill_dir: None,
                name: "x".into(),
            },
        },
    )
    .unwrap();
    let Captured::Merged {
        text,
        total,
        spill_path,
        ..
    } = o.output
    else {
        panic!()
    };
    assert!(spill_path.is_none());
    assert!(total > 100_000);
    assert!(
        text.contains("omitted; full output (") && text.contains(" bytes) not saved ...]"),
        "{}",
        &text[3900..4200]
    );
    assert!(text.len() < 31_000);
    took
}

// ---------------------------------------------------------------------------------------------
// 5. ext
// ---------------------------------------------------------------------------------------------

/// ADR-009 (WIRE-009): boot passes the workspace as the tools' cwd (`ProcFacts.cwd` →
/// `PathCx.cwd`). Relative read/write/edit paths, bash and the ext call's workspace all land in
/// it, not in `INIT_HOME/work`; `~` and `$INIT_HOME` still resolve as before.
#[test]
fn workspace_cwd_for_relative_paths_bash_and_ext() {
    let host = Arc::new(FakeHost::default());
    let mut b = Bench::with("workspace-cwd", Some(host.clone()), &[]);
    let ws = b.home.path.join("userhome/projects/app");
    std::fs::create_dir_all(&ws).unwrap();
    b.cwd = Some(ws.clone());

    let r = b.run("write", json!({"path": "src/hello.txt", "content": "hi\n"}));
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(
        std::fs::read_to_string(ws.join("src/hello.txt")).unwrap(),
        "hi\n"
    );
    assert!(!b.work().join("src").exists());
    let r = b.run(
        "edit",
        json!({"path": "src/hello.txt", "edits": [{"old_text": "hi", "new_text": "hello"}]}),
    );
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(
        std::fs::read_to_string(ws.join("src/hello.txt")).unwrap(),
        "hello\n"
    );
    let r = b.run("read", json!({"path": "src/hello.txt"}));
    assert!(text(&r).contains("hello"), "{}", text(&r));

    let r = bash(&b, "pwd; cat src/hello.txt; echo made > made.txt");
    assert!(
        text(&r).starts_with(&format!("{}\nhello\n", ws.display())),
        "{}",
        text(&r)
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("made.txt")).unwrap(),
        "made\n"
    );

    let r = b.run(
        "ext",
        json!({"name": "count-lines", "input": {"path": "x"}}),
    );
    assert!(!r.result.is_error, "{}", text(&r));
    assert_eq!(host.workspace.lock().unwrap().clone().unwrap(), ws);

    let r = b.run(
        "write",
        json!({"path": "$INIT_HOME/work/note.txt", "content": "n"}),
    );
    assert!(!r.result.is_error, "{}", text(&r));
    assert!(b.work().join("note.txt").is_file());
    let r = b.run("write", json!({"path": "~/home.txt", "content": "h"}));
    assert!(!r.result.is_error, "{}", text(&r));
    assert!(b.home.path.join("userhome/home.txt").is_file());
}

#[test]
fn ext_dispatch() {
    let host = Arc::new(FakeHost::default());
    let mut b = Bench::with("ext", Some(host.clone()), &[]);
    let r = b.run(
        "ext",
        json!({"name": "count-lines", "input": {"path": "x"}}),
    );
    assert!(!r.result.is_error);
    assert_eq!(text(&r), "count-lines got {\"path\":\"x\"}");
    assert_eq!(host.workspace.lock().unwrap().clone().unwrap(), b.work());
    *host.kind.lock().unwrap() = OutcomeKind::Unknown;
    let r = b.run("ext", json!({"name": "nope", "input": {}}));
    assert_eq!(
        text(&r),
        "error: ext_unknown: no extension named \"nope\". Loaded: count-lines (Count lines.)\nhint: schemas are in $INIT_HOME/state/ext/catalog.json"
    );
    for (k, code) in [
        (OutcomeKind::InvalidInput, "invalid_input"),
        (OutcomeKind::Timeout, "timeout"),
        (OutcomeKind::Aborted, "aborted"),
        (OutcomeKind::Failed, "ext_failed"),
        (OutcomeKind::Busy, "ext_busy"),
        (OutcomeKind::Host, "ext_host"),
        (OutcomeKind::Oom, "ext_trap"),
        (OutcomeKind::StackOverflow, "ext_trap"),
        (OutcomeKind::Panic, "ext_trap"),
        (OutcomeKind::Trap, "ext_trap"),
        (OutcomeKind::Exit, "ext_trap"),
    ] {
        *host.kind.lock().unwrap() = k;
        let r = b.run("ext", json!({"name": "pty", "input": {}}));
        assert!(r.result.is_error);
        assert!(
            text(&r).starts_with(&format!("error: {code}: ext pty 0.1.0: ")),
            "{k:?}: {}",
            text(&r)
        );
    }
    // Validation never reaches the host.
    let before = host.calls.load(Ordering::SeqCst);
    let r = b.run("ext", json!({"name": "pty", "input": "text"}));
    assert_eq!(
        text(&r),
        "error: invalid_input: input: expected an object, found a string"
    );
    let r = b.run(
        "ext",
        json!({"name": "pty", "input": {"s": "x".repeat(1 << 20)}}),
    );
    assert!(
        first_line(&r).starts_with("error: invalid_input: input: 1,048,"),
        "{}",
        first_line(&r)
    );
    let r = b.run("ext", json!({"name": "", "input": {}}));
    assert_eq!(text(&r), "error: invalid_input: name: must not be empty");
    assert_eq!(host.calls.load(Ordering::SeqCst), before);
    // Safe mode: ext_disabled.
    b.mode = Mode::Safe;
    let r = b.run("ext", json!({"name": "pty", "input": {}}));
    assert_eq!(
        text(&r),
        "error: ext_disabled: extensions are disabled in safe mode"
    );
    // The stub host until WP14.
    let s = Bench::with("ext-stub", Some(Arc::new(StubHost)), &[]);
    let r = s.run("ext", json!({"name": "x", "input": {}}));
    assert!(first_line(&r).starts_with("error: ext_unknown: no extension named \"x\""));
}

#[test]
fn long_results_are_capped_and_spilled() {
    let host = Arc::new(FakeHost::default());
    let b = Bench::with("ext-cap", Some(host.clone()), &[]);
    let r = b.run(
        "ext",
        json!({"name": "big", "input": {"pad": "y\n".repeat(40_000)}}),
    );
    let t = text(&r);
    assert!(t.len() <= 51_200 + 600, "{}", t.len()); // head + tail + the marker line
    assert!(t.contains("bytes) omitted; full output ("));
    let p = r.result.meta.spill_path.clone().unwrap();
    assert!(std::fs::metadata(p).unwrap().len() > 80_000);
}

#[test]
fn panic_hook_for_tests_exists() {
    // The loop's panic isolation test uses this path; make sure read panics on it.
    let b = Bench::new("panic");
    let c = b.call("read", json!({"path": "x/__init_test_panic__"}));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| b.run_call(&c)));
    assert!(res.is_err());
}

/// TUI-OBSERVE: `fail_detail` keeps the last 10 lines, drops the bash trailer and blank tail, cuts
/// long lines, and is None for a success or an empty output.
#[test]
fn fail_detail_is_the_output_tail() {
    let err = |t: &str| ToolResult { call_id: "c".into(), content: vec![ContentBlock::Text { text: t.into() }], is_error: true, meta: Default::default() };
    let body: String = (1..=14).map(|i| format!("l{i}\n")).collect();
    let d = fail_detail(&err(&format!("{body}\n[exit_code=1 wall_time=0.1s]"))).unwrap();
    assert_eq!(d.lines().count(), DETAIL_LINES);
    assert_eq!((d.lines().next(), d.lines().last()), (Some("l5"), Some("l14")));
    assert_eq!(fail_detail(&err("error: no_match: the anchor was not found")).as_deref(), Some("error: no_match: the anchor was not found"));
    assert_eq!(fail_detail(&err("[timeout after 5s: process group killed (TERM) wall_time=5.0s]")), None);
    let long = fail_detail(&err(&"é".repeat(500))).unwrap();
    assert_eq!(long.chars().count(), 201);
    assert!(long.ends_with('…'));
    let mut ok = err("fine");
    ok.is_error = false;
    assert_eq!(fail_detail(&ok), None);
    let wide: String = (0..10).map(|_| format!("{}\n", "x".repeat(400))).collect();
    assert!(fail_detail(&err(&wide)).unwrap().len() <= 2_000);
}

// ---------------------------------------------------------------------------------------------
// TUI-PICKER: ask_owner (tools/ask.rs; the loop sends the frame and ends the turn)
// ---------------------------------------------------------------------------------------------

#[test]
fn ask_owner_prepares_runs_and_teaches() {
    let b = Bench::new("ask");
    let c = b.call(
        "ask_owner",
        json!({"question": "Which database?", "options": [{"label": "SQLite"}, {"label": "Postgres", "recommended": true}]}),
    );
    let w = b.work();
    let pcx = PathCx { cwd: &w, home: None, init_home: None };
    let p = b.tools.prepare(0, &c, &pcx);
    let Prepared::Ready { job: Job::Ask(a), .. } = &p else { panic!("{p:?}") };
    assert_eq!(a.options[0].label, "Postgres", "the recommended option first");
    assert_eq!(b.tools.start_text(&p), "ask: Which database?");
    let r = b.run_call(&c);
    assert!(!r.result.is_error);
    assert_eq!(text(&r), ask::RESULT_TEXT);
    assert_eq!(r.summary, "asked the owner");
    let r = b.run("ask_owner", json!({"question": "q", "options": [{"label": "/undo confirm"}, {"label": "no"}]}));
    assert_eq!(
        text(&r),
        "error: invalid_input: options[0].label: must not start with '/'\nhint: a label must not look like a command: the owner's answer is sent as a message"
    );
}

/// v0.5.2 (R-TUI; user sessions v0.5.1: `/details` showed only `call: set -eu…` and never what a
/// command printed): a shell command that ran sends the last lines of its output as `detail`, whatever
/// its exit; another call that succeeded sends none; and the call's preview is its first 3 lines (at
/// most 400 characters), `…` when more follows.
#[test]
fn shell_output_tail_and_command_preview_go_to_the_owner() {
    let res = |t: &str, err: bool, code: Option<i32>| {
        let mut r = ToolResult { call_id: "c".into(), content: vec![ContentBlock::Text { text: t.into() }], is_error: err, meta: Default::default() };
        r.meta.exit_code = code;
        r
    };
    let body: String = (1..=12).map(|i| format!("out {i}\n")).collect();
    let d = fail_detail(&res(&format!("{body}[exit_code=0 wall_time=0.1s]"), false, Some(0))).expect("a command that ran says what it printed");
    assert_eq!((d.lines().count(), d.lines().next(), d.lines().last()), (DETAIL_LINES, Some("out 3"), Some("out 12")));
    assert_eq!(fail_detail(&res("hello\ntoday is Wednesday\n[exit_code=0 wall_time=0.0s]", false, Some(0))).as_deref(), Some("hello\ntoday is Wednesday"));
    assert_eq!(fail_detail(&res("[exit_code=0 wall_time=0.0s]", false, Some(0))), None, "printed nothing");
    assert_eq!(fail_detail(&res("fn main() {}\n", false, None)), None, "a read's file is not shown");
    // the preview
    assert_eq!(command_preview("ls -la"), "ls -la");
    assert_eq!(command_preview("set -eu\ncat > hello.py <<'EOF'\nprint('hello')\nEOF\npython3 hello.py\n"), "set -eu\ncat > hello.py <<'EOF'\nprint('hello')…");
    assert_eq!(command_preview("set -eu\npython3 hello.py\n"), "set -eu\npython3 hello.py", "two lines, nothing cut");
    let long = command_preview(&format!("echo {}\nnext", "x".repeat(600)));
    assert_eq!(long.chars().count(), PREVIEW_CHARS + 1);
    assert!(long.ends_with('…') && !long.contains('\n'));
}
