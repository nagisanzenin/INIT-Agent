# Real `cargo clippy` output, toolchain 1.97.1 (review REV-D K-1, lane KSFIX, 10 Nov 2026)

Recorded, not written by hand. G0's own flags (`kernel-gate/src/g0/mod.rs`, step `clippy`) on four one-file crates
of a scratch workspace (edition 2021, no dependencies):

```
RUSTC_WRAPPER= cargo +1.97.1 clippy --offline [--workspace | -p <crate>] --all-targets \
    --message-format json-diagnostic-short -- -D warnings
```

`<crate>.jsonl` is stdout and `<crate>.stderr` stderr, unchanged but for one substitution: the scratch workspace's
absolute path (plain and percent-encoded) is replaced by `/x`. Toolchain: cargo 1.97.1 (c980f4866 2026-06-30),
clippy 0.1.97 (8bab26f4f6 2026-07-14).

| file | source | what it shows |
|---|---|---|
| `k1a` | bin: `fn main() { let a = 1; let b = 2; }` (`--workspace -j1`) | the first `unused_variables` carries "`-D unused-variables` implied by `-D warnings`", the second carries no level note (rustc's `note_once`) |
| `k1b` | lib: `//! k1b` `#![warn(missing_docs)]` `pub fn f() {}` `pub fn g() {}` | a source `warn` raised by `-D warnings` is said as "implied by `-D warnings`" (not "the lint level is defined here"); again only the first per unit (lib, lib test) |
| `k1c` | lib: `#![deny(unused_variables)]`, two unused variables | a source deny: "the lint level is defined here" on the first only |
| `k1d` | lib: `#![deny(unused)]`, two unused imports, two unused variables | a group deny: the span note once per attribute, "`#[deny(x)]` implied by `#[deny(unused)]`" once per lint |
| `k1e` | lib with `[lints.rust] warnings = "deny"` in its manifest, two unused variables | the candidate's own deny of `warnings`: rustc says "`-D unused-variables` implied by `-D warnings`", the same note as for G0's own flag (and `cargo check` fails on it, exit 101) |

The lib and lib-test units of one crate report the same `package_id` and `target` object. A member inheriting
`[workspace.lints.rust] warnings = { level = "deny", priority = -1 }` (`[lints] workspace = true`) gets the same note
(seen, not kept: the scratch output `out-jds-k1f.jsonl`).
