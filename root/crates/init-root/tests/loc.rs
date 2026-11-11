//! Providers v2 PV-16 (docs/providers-v2.md §3.5.5, §4.5): `init-root local add|remove` through the binary, on a test
//! home with no Root running, against lane DIA's Ollama fake (`init-mockllm --server ollama`, INIT_MOCKLLM_BIN): the
//! derived model created with the declared context, the `[providers.<id>]` block appended to charter.toml (nothing
//! else changed) and applied, `ROOT_HOME/local/<id>.json` (0600), the refusals, and `local remove` taking exactly that
//! block away again. Homes live under /private/tmp (short paths: Unix sockets).
//!
//! Run with `cargo test --offline -p init-root --features test-fixtures --test loc`.
#![cfg(feature = "test-fixtures")]

use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_init-root");

fn mock_bin() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("INIT_MOCKLLM_BIN")?);
    let help = Command::new(&p).arg("--help").output().ok()?;
    String::from_utf8_lossy(&help.stderr).contains("--server").then_some(p)
}

struct Mock(Child, String, #[allow(dead_code)] BufReader<ChildStderr>);
impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.0.kill(); // our own child, by its handle
        let _ = self.0.wait();
    }
}

struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0); // exact path, made by the test
        }
    }
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN).args(args).env_clear().env("HOME", dir).env("INIT_ROOT_HOME", dir.join("rh")).env("INIT_HOME", dir.join("ih"))
        .env("PATH", "/usr/bin:/bin").stdin(Stdio::null()).output().unwrap()
}

#[test]
fn local_add_and_remove_through_the_cli() {
    let Some(mock) = mock_bin() else {
        eprintln!("SKIP: INIT_MOCKLLM_BIN is not lane DIA's init-mockllm with --server");
        return;
    };
    let base = if Path::new("/private/tmp").is_dir() { PathBuf::from("/private/tmp") } else { std::env::temp_dir() };
    let home = Home(base.join(format!("egrloc-{}", std::process::id())));
    let dir = home.0.clone();
    fs::create_dir_all(&dir).unwrap();
    let ch = dir.join("charter.toml");
    fs::write(&ch, "schema_version = 1\n[purpose]\ntext = \"LOCAL test home.\"\n[autonomy]\nmax_level = 4\n[quotas]\ndisk_min_free_gib = 0\n\
        [root]\ntest_mode = true\n").unwrap();
    let o = run(&dir, &["install", "--charter", ch.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "install: {}", String::from_utf8_lossy(&o.stderr));
    let own = dir.join("rh/charter.toml");
    let before = fs::read_to_string(&own).unwrap();
    let mut c = Command::new(&mock).args(["--mode", "upstream", "--listen", "127.0.0.1:0", "--server", "ollama"]).stdout(Stdio::null())
        .stderr(Stdio::piped()).spawn().unwrap();
    let (mut line, mut err) = (String::new(), BufReader::new(c.stderr.take().unwrap()));
    err.read_line(&mut line).unwrap();
    let m = Mock(c, line.trim().rsplit(' ').next().unwrap().to_string(), err);
    let add = |extra: &[&str]| {
        let mut a = vec!["local", "add", "qwen", "--server", "ollama", "--endpoint", m.1.as_str(), "--model", "qwen3.6:35b-a3b", "--context", "65536"];
        a.extend_from_slice(extra);
        run(&dir, &a)
    };
    let o = add(&[]);
    assert_eq!(o.status.code(), Some(2), "no TTY and no --yes: nothing is created or written: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(fs::read_to_string(&own).unwrap(), before);
    let o = add(&["--yes"]);
    assert_eq!(o.status.code(), Some(0), "local add: {}", String::from_utf8_lossy(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((v["local"]["model"].as_str(), v["local"]["ctx_known"].as_bool(), v["local"]["tool_calling"].as_str()),
        (Some("init-qwen3.6-35b-a3b-ctx64k"), Some(true), Some("ok")), "{v}");
    let after = fs::read_to_string(&own).unwrap();
    assert!(after.starts_with(&before) && after[before.len()..].contains("[providers.qwen]"), "appended, nothing rewritten:\n{after}");
    let active = fs::read_to_string(dir.join("rh/state/charter.active.toml")).unwrap();
    assert!(active.contains("[providers.qwen]") && active.contains("endpoint = \"127.0.0.1:"), "applied");
    let rec = dir.join("rh/local/qwen.json");
    assert_eq!(fs::metadata(&rec).unwrap().permissions().mode() & 0o777, 0o600);
    let o = add(&["--yes"]);
    assert_eq!(o.status.code(), Some(2), "registered once: {}", String::from_utf8_lossy(&o.stderr));
    let o = run(&dir, &["local", "add", "x", "--server", "ollama", "--endpoint", "localhost:11434", "--model", "m", "--context", "65536", "--yes"]);
    assert_eq!(o.status.code(), Some(2), "no hostname: {}", String::from_utf8_lossy(&o.stderr));
    let o = run(&dir, &["local", "remove", "qwen", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "local remove: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(fs::read_to_string(&own).unwrap(), before, "exactly the block local add wrote is gone");
    assert!(!rec.exists() && !fs::read_to_string(dir.join("rh/state/charter.active.toml")).unwrap().contains("[providers.qwen]"));
    let o = run(&dir, &["local", "remove", "qwen", "--yes"]);
    assert_eq!(o.status.code(), Some(2));
}
