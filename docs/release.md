# Cutting a release

**The order of a release and its gates are in [release-protocol.md](release-protocol.md); this file is how each script works.**

*Owner: the maintainer (lane REL; the prebuilt bundle: lane UX-BUNDLE; signing: PLAN-052 L4). Scripts: `scripts/release.sh`, `scripts/bundle.sh`, `scripts/sign-release.sh`, `scripts/get.sh`, `scripts/install.sh`, `scripts/uninstall.sh`, `scripts/release-e2e.sh`, `scripts/init-agent`. The install path itself is root/root.md §4.3; signed releases are [release-signing.md](release-signing.md).*

A release is a directory of binaries and bundles built from one commit, plus a git tag. There are two ways to install it:
- **From source** (maintainers, and owners with Rust): `scripts/install.sh` builds the same directory on their Mac (or reuses a fresh one), and the install-mode kernel builds the body.
- **Prebuilt** (anyone on macOS 14+ arm64, no Rust): `scripts/bundle.sh` packs the release with a prebuilt body into one tar.gz (§2b), and `scripts/get.sh` installs it in about a minute (§5b).

## 1. Preconditions

1. `main` is clean: `git status --porcelain -- kernel root seed wit` prints nothing.
2. The version is the same in the four workspaces: `[workspace.package] version` in `kernel/Cargo.toml`, `root/Cargo.toml` and `tui/Cargo.toml`, and `[package] version` in `seed/Cargo.toml` (release-protocol.md §2 lists every other place the version is written); refresh the lock files (`cargo metadata --offline` in each workspace) and regenerate `seed/self.json`, which records the body version (G1 fails on drift; `scripts/bundle.sh` checks it). Regenerate it on the packaged seed tree, as G1 sees it, not in the repository: `scripts/bundle.sh --bless` does it (on a G1 mismatch it writes the regenerated file to `seed/self.json` and stops; commit it and run bundle.sh again). By hand: `scripts/slice1/seedpack.py --repo . --dst <dir> --kind repo --rev HEAD`, remove `<dir>/.git`, then `init-kernel selfmap --root <dir> --binary <release body> --components <ext dir> --out <file>` and copy the result to `seed/self.json` (seedpack rewrites `.cargo/config.toml`'s vendor path, so an in-repo `--write` differs by a few bytes; REL-050). The TUI's golden `brand_identity` shows the version too: `UPDATE_GOLDEN=1 cargo test --offline --bin init-tui brand_identity_line` in `tui/`. `release.sh` refuses a mismatch. The seed tag is `seed-v<version>`, always plain semver: a pre-release label such as `preview` names the bundle (`v0.2.0-preview`), never the seed tag, because the Root and the kernel pick seed tags by `seed-v<a>.<b>.<c>`.
3. CI is green as release-protocol.md §4 sets it: `ci/local.sh` once, then the body suite five more times under load, and the GitHub `fast-linux` job.
4. `CHANGELOG.md` has the version's entry.
5. Disk: release.sh checks 8,000 MB free for a cold build and 6,000 MB for a warm one (`NEED_MB` in scripts/release.sh; the three release target dirs grew by 2.35 GB, measured), and `--min-free` overrides it.
6. The toolchain is the pinned one, never rustup's default. From v0.6.0, `rust-toolchain.toml` in `root/`, `kernel/` and `tui/` names Rust 1.97.1 with clippy (the kernel's also `wasm32-wasip2`, for the seed extensions its tests build), so a plain `cargo` in those workspaces builds and lints with it. `seed/` has none: it is the agent's body, and G0 builds it with the install's recorded toolchain. `scripts/release.sh`, `scripts/bundle.sh` and `ci/local.sh` export `RUSTUP_TOOLCHAIN` from `root/rust-toolchain.toml` for everything they run, the seed and `seed/ext` included, unless the caller set it; release.sh still refuses a rustc that is not 1.97.x, and ci/local.sh checks that the three files agree. Release builds therefore use 1.97.1 even when rustup's `stable` moves (it moved to 1.99.1 on 3 Nov 2026, mid-release, and its new clippy lints fail `-D warnings` in code that had not changed). Moving the pin is one release-wide change: the three files, the 1.97 checks in release.sh and install.sh, get.sh's and install.sh's install commands, `install.rs`'s hints and `RUST_VERSION` in the GitHub workflows.

## 2. Build: `scripts/release.sh`

```sh
scripts/release.sh            # builds, runs the release-mode test guard, assembles target/dist/v<version>/
```

| Flag | Effect |
|---|---|
| `--skip-tests` | skip the test guard (install.sh uses this; a release cut never does) |
| `--allow-dirty` | build a tree with uncommitted changes; `MANIFEST.json` records `"dirty": true`. The binaries are the working tree's; the bundles are always HEAD's |
| `--from-head` | build HEAD, not the working tree: HEAD's `kernel/ root/ seed/ wit/ tui/` are exported to `target/release-src/` (with `vendor/` symlinked) and built into each workspace's default target dir, so other lanes' uncommitted edits in the shared checkout never reach a release. `MANIFEST.json` records `"dirty": false`. The export goes again by exact path. Untracked files never count as dirty (they build nothing unless a tracked file names them, which then is dirty) |
| `--out DIR` | another output directory |
| `--jobs N` | `CARGO_BUILD_JOBS` (ci/env.sh caps it at 2 while many lanes share the machine) |
| `--serial` | one cargo at a time instead of the workspaces in parallel (a shared, loaded machine) |
| `--lean` | remove each release target dir (exact path) once its outputs are staged and its tests ran; with `--serial` the kernel's goes right after its build. Saves about 2.4 GB at the price of a cold next build |
| `--min-free MB` | override the free-space check (8 GB cold, 6 GB warm) when the tree is partly built |

What it does:
1. Preflight: the pinned toolchain (§1 item 6: `RUSTUP_TOOLCHAIN` from `root/rust-toolchain.toml` unless set), rustc 1.97.x, `wasm32-wasip2`, `vendor/` present, the version check, the dirty check, disk.
2. Snapshots `root/crates/init-root/assets/{charter-template.toml,CONSTITUTION.md}`, the files `init-root` embeds, so install.sh writes a charter in exactly this binary's dialect.
3. Builds in parallel, `--release --offline --locked`, each workspace in its default target dir: `init-kernel`, `initctl` and `init-mockllm` (kernel/; the $0 mock the gate's G0 runs the seed's provider tests against, inside every T2 gate; it makes no network calls), `init-root` (root/), `init-body` (seed/). Then the template extension `count-lines` (seed/ext, `wasm32-wasip2`, dev profile: ext/authoring.md §3.4 says the dev profile is the only one used for extensions).
4. **Quality guard:** `cargo test --release --offline --locked` in `root/` and in `seed/`, as ci/local.sh runs them (no features). Both must be green.
5. Bundles, from HEAD, with a fixed identity and date, so that a rebuild from the same commit can give the same bytes (the release process does not check that it does):
   - `src/<version>.bundle`: the kernel source (`kernel/` and `wit/`; kernel-selfmap reads `../../../wit`), one ref `refs/heads/release` (root.md §3.8.1). It holds no `vendor/`.
   - `seed/seed-v<version>.bundle`: the seed repository, branch `seed`, tag `seed-v<version>`. This answers WP21b's open question of who produces the seed repository from the monorepo: `release.sh` does, with `scripts/slice1/seedpack.py --kind repo --rev HEAD`. The tree is `seed/` at HEAD plus its own `vendor/`, cut to the crates in `seed/Cargo.lock` and `seed/ext/Cargo.lock` (APFS clones). Crates that build only on Windows or Linux (`windows*`, `winapi*`, `linux-raw-sys`) are stubbed, as cargo-vendor-filterer does; FIX4 checked that none of them is in the host build graph, and a build that needed one would fail loudly.
6. Assembles `target/dist/v<version>/`:

| Path | What |
|---|---|
| `init-root`, `init-kernel`, `initctl`, `init-mockllm`, `init-body`, `init-tui` | the release binaries (APFS clones of the target dirs' files); `init-tui` when `tui/` exists |
| `src/<version>.bundle` | the kernel source |
| `seed/seed-v<version>.bundle` | the seed |
| `docs/` | `docs/kernel/*.md`, the kernel docs the agent reads, including the selfmap recipes (root.md §3.2.2) |
| `wit/init-ext/` | the extension WIT |
| `ext/count_lines.wasm` | the template extension, built |
| `assets/` | the charter template and the constitution (step 2) |
| `MANIFEST.json` | version, commit, dirty flag, rustc, host, the bundles' shas, build and test times, and the sha256 and size of every file |

`init-root install --release <dir>` copies `init-kernel`, `initctl`, `docs/`, `wit/` and `src/` into `INIT_HOME/kernel/` (root.md §4.3 step 5) and imports `src/<version>.bundle` into `lineage/kernel.git` (step 6). It ignores the release-profile `init-body`: the install-mode kernel builds the body from the seed bundle itself, in the dev profile (kernel/supervise.md §3.6.2), so the agent's body is always built from its own source. The one exception is a bundle's prebuilt body (§2b), which is that same build, made once by the maintainer. The install checks that it is hash-equal to the maintainer's build (its sha256 is the one `BODY.json` records), which proves the file is the one shipped, not that the owner's machine would build the same bytes.

## 2b. The prebuilt bundle: `scripts/bundle.sh`

```sh
scripts/bundle.sh                 # release.sh --from-head --skip-tests, the prebuilt body, checks, the tar.gz
scripts/bundle.sh -- --with-tests # the same with release.sh's test guard
```

It writes `target/dist/v<version>-<label>/` (label `preview` by default, `--label` changes it): `init-v<version>-<label>-macos-arm64.tar.gz`, its `.sha256` and `latest.json` (version, file, sha256, bytes, commit, body sha256). Then it removes the release directory and its scratch homes by exact path (`--keep-release` keeps the release directory), so only the bundle stays.

1. **The release directory** of §2, built from HEAD (`--from-head`); `--reuse-release` takes an existing one that names HEAD and is clean (from v0.6.0 it also stops when HEAD changes `README.md` or the shipped scripts since that build, because the bundle ships the build's copies).
2. **The prebuilt body.** It installs the release into scratch homes `target/ub/{r,h}` with `install.sh --reuse --yes --no-service --mock-upstream` (nothing outside `target/`; no model call), so the body is the one the install-mode kernel builds with the G0 build command from the seed tag, as on an owner's Mac. It checks that `bin/init-body`'s sha256 equals `lkg.json`'s and the genesis tuple's body blob, and that its commit is the seed tag's.
3. **G1.** `init-kernel selfmap` in gate mode on the seed tag's tree, with that body and the release's components, must reproduce the committed `self.json`; otherwise the agent's first gate would fail `gate.g1.self_json_drift`.
4. **The bundle.** The release directory, plus `body/init-body` and `body/BODY.json` (`sha256`, `commit`, `tag`, `profile: "dev"`, `rustc`), `scripts/{install.sh,init-agent,uninstall.sh,get.sh}` (v0.5.0 ships no `init-shim`), `VERSION` (for example `0.5.2-preview`), `README.md`, and `SHA256SUMS` over every other file. From v0.6.0 the scripts and `README.md` are exported from the release's commit (the one `MANIFEST.json` and `latest.json` name), as the release directory is; v0.5.6 copied them from the working tree when it packed, so its `README.md` was a later docs commit's (REL-056). release.sh likewise exports the kernel source, the seed and `docs/kernel/` from the commit it started from, never from a later HEAD. It is packed without macOS metadata.

Measured on 2026-10-23 for v0.2.0-preview: see build/status/UX-BUNDLE.md.

`install.sh` run from an unpacked bundle (it detects `SHA256SUMS` and `body/BODY.json` next to `scripts/`) verifies `SHA256SUMS`, needs no Rust, and passes `--prebuilt-body body/init-body --prebuilt-sha256 <BODY.json sha256> --prebuilt-commit <commit>` to `init-root install`. The Root checks the file's sha256, stages it in `INIT_HOME/kernel/prebuilt/` (Root-written, read-only to the zone), and the install-mode kernel installs it instead of building: the commit must be the seed tag's and the staged copy's sha256 the recorded one. After the install the Root checks that the genesis tuple's body blob is the prebuilt one, hash-equal to the maintainer's build, and removes the staging copy. install.sh's step line and `init-root install` print this check as "hash-equal to the maintainer's build" (install.rs `install_with`; scripts/install.sh step 4/7; until v0.5.2 they said "verified bit for bit"). The agent's later self-changes are built from its own source (`~/.init/body`, cloned from the seed bundle), as with a source install.

**Without Rust** the install records no toolchain (`--toolchain none`; install.json `toolchain: null`; the kernel config's `[sandbox] toolchain` is `INIT_HOME/kernel`, the same harmless readable directory the broker validates against when install.json has none, so the body spawns and a build finds no cargo and fails cleanly). Chat, tools and T0 self-evolution (skills, prompts, extension source) work; T1/T2 (rebuilding the body or the kernel) need Rust 1.97.1 with `wasm32-wasip2`. `init-root status` says so in its `self-evolution` line and its JSON `evolution` object, the Root publishes the same object in `INIT_HOME/root/status.json` for the agent, and install.sh prints the commands. INIT never installs Rust itself. The owner runs:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.97.1 --target wasm32-wasip2
launchctl bootout gui/$(id -u)/dev.init.root          # stop the Root itself (Linux: systemctl --user stop init-root.service)
~/.init-root/bin/init-root toolchain --set
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.init.root.plist   # Linux: systemctl --user start init-root.service
```

`init-root stop` (and `/root stop`) stops only the agent, so `toolchain --set` would be refused while the Root holds
its lock (v0.5.1 fix; the Root's own hint and install.sh print the same steps). A Root started by hand stops with
Ctrl-C in its terminal and starts again with `~/.init-root/bin/init-root start --foreground`. From v0.5.5 the Root's
hint (`init-root status`, `init-root toolchain`, status.json) names the toolchain's folder by its path, as install.sh
does: `toolchain --set <RUSTUP_HOME, else ~/.rustup>/toolchains/1.97.1-<host>`, with no `"$(…)"`, which fish before 3.4
cannot read. With rustup it installs that toolchain by its full name, `rustup toolchain install 1.97.1-<host> …`, and
records it once `rustup toolchain list` shows it: a bare `1.97.1` installs it for rustup's default host, which an x86_64
rustup on Apple silicon sets to x86_64-apple-darwin. It names every command by its path (`/usr/bin/curl`, `/bin/sh`, `~/.cargo/bin/rustup`, `/bin/launchctl`,
`/usr/bin/systemctl`), because the owner's PATH may start with `~/.local/bin`, which the agent can write.

`init-root toolchain --set [DIR]` (Root stopped) checks `rustc 1.97.x` and the Wasm target and records the toolchain in `install.json` and the kernel config's `[sandbox]` together, which the broker compares. Without `DIR` it takes the toolchain of `~/.cargo/bin/rustup which --toolchain 1.97.1-<host> rustc`, else that of `rustup which rustc` (the default), asked with `RUSTUP_AUTO_INSTALL=0`; up to v0.6.0 it took the default only, and refused a default of another version with 1.97.1 installed. A rustup on PATH with 1.97.x and the target at install time is recorded directly.

### Checking the bundle: `scripts/bundle-e2e.sh`

```sh
scripts/bundle-e2e.sh [TARBALL]          # $0: get.sh with Rust into a temp home, `init-agent`, one line, the mock's reply
scripts/bundle-e2e.sh --t2 [TARBALL]     # $0, 14-32 min measured: plus a no-op T2 promote through the shipped gate (G0-G3)
scripts/bundle-e2e.sh --pause [TARBALL]  # $0, about 30 s: Esc/Ctrl-C before the first token pauses, the resume is accepted
UBE_LIVE_KEYFILE=~/.config/init-agent/deepseek.key scripts/bundle-e2e.sh --live [TARBALL]   # COSTS MONEY (about $0.0005)
scripts/install-matrix.sh --bundle TARBALL [--published]   # $0, about 3 min: get.sh on a clean home and on every older public release (its message, the upgrade or the uninstall, a reinstall); --published: the live assets are the tested files
```

Each mode installs the bundle with its own `get.sh` into its own test dir under `target/test-homes/` (`ube`, `ub2`, `ubp`, `rels`), with no Rust on PATH, starts its own Root (`--no-service`), drives the installed `init-agent --raw`, and checks that the owner's `~/.init`, `~/.init-root`, `~/.local/bin`, `~/.local/share/init`, `~/Library/LaunchAgents` and shell rc files did not change. The test dir is removed unless `--keep`. The default TARBALL is the macOS bundle in `target/dist/v<version>-preview/`. For the Linux bundle, run the same script with the Linux tarball in a fresh container (build/status/REL-033.md has the exact `docker run`). The verdicts go to `build/status/bundle-{e2e,e2e-t2,pause,live}.json`. The `--t2` range is install plus `promote_wait`: 38 s + 788 s for v0.5.0 (bundle-e2e-t2.json, load not recorded) and 71 s + 1,831 s for v0.5.2 beside a CI run (bundle-e2e-t2-v0.5.2-macos.json). Every mode first plants INIT's pre-v0.4.1 launcher at `~/.local/bin/init` in the test home: the install must remove it and install no `init`, on both platforms since v0.5.0 (issue #1).

- **`--pause`** (loop.md §3.5.1, provider.md §3.8.1) runs on the strict DeepSeek mock, whose first turn stalls before any event. 2 s after `busy` the harness sends SIGINT to `init-agent --raw`. It expects `paused · type to continue, or say what to do instead`, no `aborted`, and idle within 1 s. Then "Please continue." must get the mock's second reply. The resume must be exactly one request: no 400 in the strict mock's log, the `[init:paused]` note in it (and not in the first request), and the paused turn sent as `[no visible output]` with `"reasoning_content": ""`.
- **`--live`** sends one turn, "Reply with the word ok.", to the bundle's charter provider (api.deepseek.com), with no mock. `UBE_LIVE_KEYFILE` names a file holding the key. The harness copies it into the test Root's key file and never prints it. A watchdog stops the turn at `UBE_LIVE_CAP_MUSD` of settled spend (default 10000 µUSD = $0.01) or at 4 provider requests, read from the test install's `INIT_HOME/root/ceilings.json`. The verdict records requests, tokens and µUSD after the Root meters the request (up to 75 s). Before the test dir is removed, the key must be in exactly one of its files. Run it only with the owner's go and a cap.

Both modes are T0-only installs (`--no-rust`): neither needs a toolchain, so they skip the Rust download.

### The release profile

The three workspaces set `[profile.release]` explicitly, to the defaults:

```toml
[profile.release]
opt-level = 3
lto = false
codegen-units = 16
strip = "debuginfo"   # the default, stated: symbols stay, so panic backtraces keep function names
```

Why the defaults (measured 2026-10-20 on `init-root`, back to back under the same load; `build/status/REL.md`): `lto = "thin"` alone made the binary 1% larger and the build 24% slower; `lto = "thin"` with `codegen-units = 1` made it 12% smaller and the build 1.4–2× slower, and the kernel and the body, which compile Cranelift and wasmtime, would pay that most. The binaries are built once per install, are not CPU-bound (the Root's hashing crates already run at opt-level 3), and their size is irrelevant next to the disk floor, so neither pays. `panic` stays `unwind`. `strip = "symbols"` is not used, because crash logs need symbol names. Stating `codegen-units` and `strip` explicitly changes cargo's artifact hashes, so the first build after the change is a full one. The seed's release profile affects only `release.sh`'s check build of `init-body`; the agent's own builds use the dev profile.

## 3. Check: `scripts/release-e2e.sh`

```sh
scripts/release-e2e.sh        # $0; about 5 minutes plus the build if target/dist is not fresh
```

It runs the owner's path end to end inside `target/test-homes/rel/`, with the mock model:
1. a loopback `init-mockllm` (two turns: `write hello.txt`, then `done`);
2. `install.sh --yes --no-service --disk-floor 5 --mock-upstream 127.0.0.1:<port>` with `HOME`, `INIT_ROOT_HOME`, `INIT_HOME` and `INIT_BIN_DIR` in the test dir;
3. a `test-` key written by the harness (install.sh never handles keys), then `init-root start`;
4. the installed `init-agent` command (no TUI, so `init-root attach`), one owner line, frames until the body is idle;
5. checks: the reply says `done`, `work/hello.txt` is `INIT`, 2 egress requests, 2 mock requests, no ceiling hit, `audit verify --full` exit 0;
6. `uninstall.sh` while the Root still runs (it stops the zone and refuses to move a running home), a `no` answer (nothing moved), then a typed `uninstall`: the homes and the `init-agent` command land in the test Trash. Before the install the harness puts a foreign file named `init` in the bin dir; install.sh and uninstall.sh must leave it byte for byte (issue #1).

The verdict goes to `build/status/rel-e2e.json`. Signals go only to the processes the script spawned. `init-root` always runs with the passwd `HOME`, because the broker compares the kernel's `HOME_REAL` (the passwd home) with the Root's `HOME`; with `--no-service` nothing is written there.

## 4. Tag

```sh
git tag -a v<version> -m "INIT v<version>"     # after steps 2 and 3 are green on the tagged commit
git push origin v<version>                       # the orchestrator or the owner pushes
```

## 4b. Publish: `scripts/publish-public.sh`

The public repository (`nagisanzenin/INIT-Agent`) carries this repository minus what `scripts/public-exclude.txt`
keeps private: internal plans and logs (the build plans, handoff notes, research notes, most reports, the lanes'
records under `build/`). It keeps the release records and verdicts in `build/status/` and the reports that README, the
docs and the INIT Labs site link to.

```sh
git clone https://github.com/nagisanzenin/INIT-Agent.git /tmp/init-public
scripts/publish-public.sh /tmp/init-public            # stages HEAD there; never commits or pushes
git -C /tmp/init-public diff --cached --stat           # review, then commit and tag with the noreply identity; push the tag,
                                                       # publish the release, then push main (release-protocol.md §6)
```

The script exports the commit with `git archive` (committed files only), syncs the clone's work tree to it, removes
any path the exclude list keeps private, stages the result and scans it: the DeepSeek key's first bytes (never
printed), GitHub tokens, private-key headers, `sk-`/`sk-ant-`/`AKIA` keys, this repository's git e-mail and its
origin's name. Any hit stops it. Then the GitHub release gets the assets of §2b (both tarballs, their `.sha256`, the
merged `latest.json`, `get.sh` and, from v0.6.0, `uninstall.sh`, both the tagged commit's) and the two that sign them (§4c), all in a draft whose asset names and sizes are
checked, then published. With immutable releases (from v0.5.3, release-signing.md §7.1) nothing can be added to or
replaced in it after that.

## 4c. Sign: `scripts/sign-release.sh`

```sh
scripts/sign-release.sh catalog --key /Volumes/INITRK/init-release-1 DIR   # v0.6.0: the tag's catalog and its .sig, before sums
scripts/sign-release.sh sums --version 0.5.3-preview DIR     # DIR/SHA256SUMS over every asset in DIR, valid 180 days
scripts/sign-release.sh sign --key /Volumes/INITRK/init-release-1 DIR   # the offline step: DIR/SHA256SUMS.sig
scripts/sign-release.sh check DIR                             # verify it as get.sh and the Root will
```

DIR holds the release's assets exactly as uploaded. `SHA256SUMS` lists each one's sha256 under
`# version: <V>` and `# expires: <date>`. `SHA256SUMS.sig` is `ssh-keygen -Y sign -n init-release` of it, made with the
offline ed25519 release key. `sums` checks latest.json, the bundle names and their `.sha256` against the version,
that DIR's get.sh pins a release key, and (v0.6.0) that DIR's `uninstall.sh` is the one get.sh pins
(`UNINSTALL_TAG=v<V>`, `UNINSTALL_SHA256`) and every bundle ships as `scripts/uninstall.sh`: the uninstall line
downloads it from the release and runs it only with that sha256 (release-signing.md A13). `sign` refuses a key file others can read, a link, a non-ed25519 key or one
inside a git work tree, shows what it signs, and lets ssh-keygen read the key (and ask its passphrase).
`check` verifies:
- the signature, under the key DIR's get.sh pins;
- every listed sha256, and that every file in DIR is listed;
- the version, against latest.json;
- the uninstaller, as `sums` checks it;
- the days left;
- on a Mac, with the macOS bundle's own `init-root release verify` (its compiled-in key).

The key, the ceremony that makes it, and what to do if it is lost or leaked: release-signing.md §8.

## 5b. The one-command install: `scripts/get.sh`

```sh
curl -fsSL https://github.com/nagisanzenin/INIT-Agent/releases/latest/download/get.sh | sh      # install the latest release
sh get.sh --from init-v0.5.0-preview-macos-arm64.tar.gz [-- <install.sh args>]                 # a local bundle
curl -fsSL …/get.sh | /bin/bash -p -s -- --upgrade                                                      # upgrade an install of 0.4.1 or later
```

POSIX `sh` (checked with dash). It refuses root, and any platform except macOS 14+ on arm64 or Linux on x86_64 or aarch64 with `/usr/bin/bwrap` (install.sh then checks it is 0.13.0 or newer) and `/usr/bin/python3`. On macOS it also refuses a machine without the Command Line Tools. It downloads over HTTPS only (curl `-q`: no `~/.curlrc`), or takes `--from` a local file, which it copies into its own directory first and then checks and unpacks only that copy. It checks the archive's sha256 against `--sha256`, `latest.json`, or the `.sha256` file next to the bundle, and refuses without one. An upgrade from a local file takes `--sha256` only, because the agent can write that file's folder. It unpacks into `~/.local/share/init/<version>/` (`INIT_APP_DIR` overrides the parent), checks `SHA256SUMS`, makes the tree read-only, and installs the Rust toolchain unless `--no-rust`: `1.97.1-<host>`, this machine's by its full name (v0.6.0; a bare `1.97.1` went to rustup's default host, which an x86_64 rustup on Apple silicon sets to `x86_64-apple-darwin`, and install.sh then recorded no toolchain). Then it runs the bundle's `scripts/install.sh --yes` plus any arguments after `--`.

The provider, the key and the model are chosen on the first run of `init-agent`. `INIT_DIST_URL` overrides the release URL. `--version V` picks a release: the tag `vV`, else `vV-preview`, so `0.5.0` finds `v0.5.0-preview`. A version with a label is that tag, and with neither tag get.sh names both. A mirror URL, one not ending in `/latest/download`, holds one release, and `--version` leaves it as it is.

**The signature (v0.5.3; release-signing.md).** A downloaded bundle is installed only when the release's `SHA256SUMS`, beside it, verifies under INIT's release key. That key is the `RELEASE_KEYS` line in get.sh, which the Root pins too. `SHA256SUMS` must list the bundle, and latest.json's version and sha256, any `--sha256` and the bundle's `VERSION` must all be the signed ones. A fresh install verifies with `ssh-keygen -Y verify` (OpenSSH 8.1 or newer: every macOS 14+, and Linux's openssh-client). An upgrade asks the installed Root, `init-root release verify`, with the key compiled into it; an install from before 0.5.3 has no such command and is checked with ssh-keygen. A downgrade is refused, and so is an expired `SHA256SUMS` unless `--allow-expired`. A release with no signature, a machine with no verifier, or a get.sh that pins no key is refused unless `--allow-unsigned`. Each opt-out prints its risk. A bad signature has no opt-out. A local bundle (`--from FILE`) is checked by its sha256 only. Trust on a first install still rests on the get.sh you download: release-signing.md §4.4 shows how to check a release by hand first.

**On an existing install** (`ROOT_HOME/install.json`), get.sh reads the installed release with `init-root --version` and prints the way forward instead of installing:

| Installed | Without `--upgrade` | With `--upgrade` |
|---|---|---|
| 0.5.1 or later | prints `~/.local/bin/init-agent upgrade` (with its path from v0.5.3: the install's bin dir) | upgrades |
| 0.4.1 or 0.5.0 | prints the `--upgrade` command (the pipe) | upgrades |
| before 0.4.1 | prints the uninstall command | refuses, before any download, with the same command |
| unreadable | prints all three | upgrades, and the upgrade's own checks apply |

`install.sh` has the same rule (REL-050, "After the release"). With no install in this `ROOT_HOME` but one in another (its service file or the `init-agent` command names it), both refuse before anything is written and print that install's line with `INIT_ROOT_HOME` filled in: without `--upgrade` from v0.5.2, with `--upgrade` from v0.5.3.

The release's `get.sh` asset is the file users run, so it is checked in its own right: `scripts/install-matrix.sh` runs it against every public release (release-protocol.md §5.5). No asset of a published release is replaced: from v0.5.3 the releases are immutable, and a fix is a patch release (until v0.5.2, get.sh could be replaced with a record).

## 5. What the owner runs

`scripts/install.sh`, then `init-root keys set deepseek`, then `init-agent` (README.md). Notes:
- `install.sh` reuses `target/dist/v<version>/` when its `MANIFEST.json` names HEAD, a clean build, a still-clean tree and files that match their hashes; otherwise it runs `release.sh --skip-tests` (`--with-tests` keeps the guard, `--rebuild` forces a build).
- It builds with, and records for self-evolution, rustup's Rust 1.97 for this machine, whatever rustup's default is (v0.6.0): the toolchain rustup resolves when it is a 1.97 for this host, else an installed `1.97.1-<host>`, then the 1.97 channel, then any 1.97.N, as a bundle install takes it. `release.sh` runs with `RUSTUP_TOOLCHAIN` set to that toolchain and rustup's directory first on `PATH`. rustup is only asked (`which`, `toolchain list`, `target list`; the toolchain it resolves with `RUSTUP_AUTO_INSTALL=0`, so a missing one is not installed on the way): the default stays as it is and nothing is installed. Without a 1.97 toolchain it stops with `need rustc 1.97.x, found: <the default's rustc -V>, and rustup has no 1.97 toolchain for this machine` and the command that adds one beside the default, `rustup toolchain install 1.97.1-<host> --profile minimal --component clippy --target wasm32-wasip2`; a 1.97 toolchain without clippy (the gate's G0 runs it) or `wasm32-wasip2` stops with the command that adds that part. Up to v0.6.0 it took the default only, so a default of another version (`stable` at 1.99.1) was refused with 1.97.1 installed.
- It writes the charter from the release's `assets/charter-template.toml` with the default settings or its flags (`--disk-floor`, `--day-usd`, `--total-usd`, `--max-level`, `--access`, `--purpose`), checks it with the release's own `init-root charter check`, prints the settings and asks one question, `Install with these settings? [Y/n]` (`--yes` skips it). The provider, the model and the key are chosen on the first run of `init-agent`.
- After the install it writes `INIT_HOME/kernel/config.toml`: the model, its prices (kernel/config.md §4.10), soft budgets under the ceilings (`request_max_usd = min(1.00, day/5)`, so the D6 clamp `ceiling − request_max` stays positive), and the `[sandbox]` table the Root wrote, verbatim.
- It frees the build slot `INIT_HOME/cache/build/slot` (a cache the next build resets, supervise.md §3.6.2), installs `init-agent` into `INIT_BIN_DIR` with ROOT_HOME baked in, and loads the LaunchAgent with `launchctl bootstrap` unless `--no-service`.
- The launcher is `init-agent` from v0.4.1; it was `init`, which shadows Linux's `/sbin/init` in user shells (issue nagisanzenin/INIT-Agent#1). v0.4.1 also installed `init` on macOS as a shim (`scripts/init-shim`) that printed a rename notice; v0.5.0 drops it. `install.sh` installs no `init`, removes INIT's own old `init` (the pre-v0.4.1 launcher or the shim, checked by path, regular file and content markers), and refuses a relative `INIT_BIN_DIR` or one that is, or resolves to, `/sbin`, `/usr/sbin`, `/bin` or `/usr/bin`.
- `--mock-upstream` is a test hook: it writes `root.test_mode = true` and a loopback provider, and requires `--no-service`.

## 6. Upgrades (v0.5.0)

`init-agent upgrade` (or `get.sh --upgrade` for an install of 0.4.1) moves an install to a new release and keeps the
evolved body, its extensions, the sessions, the lineage, the keys and the charter (docs/guide.md "Upgrade"). It runs the
release's `scripts/install.sh --upgrade`, which stops the Root, runs the new `init-root upgrade --release <dir>` (version
and body-protocol checks, a snapshot, the replace, a new tuple with the new kernel), installs the launchers, then
`init-root upgrade --probe` and `--commit`, or `--rollback` when the probe fails (root/crates/init-root/src/upgrade.rs).
What it trusts (v0.5.1, after the post-release review). With INIT installed, the agent may have written whatever the
owner can, except ROOT_HOME, the launchers and the service files. So the bundle is checked and unpacked under
`ROOT_HOME/cache/upgrade/`: the download, or a copy of a local `--bundle`, whose sha256 comes from `--sha256` only.
From v0.5.3 the download is installed only when the installed Root verifies the release's signed `SHA256SUMS`, with the
key compiled into it (§5b; release-signing.md §4.3): what the page, a mirror or `INIT_DIST_URL` serves cannot choose
the new Root. `init-agent`, `get.sh --upgrade` and `install.sh --upgrade` from a bundle run the system tools only (PATH
`/usr/bin:/bin:/usr/sbin:/sbin`), from `/`. install.sh writes its scratch files under `ROOT_HOME/cache/` and runs no
rustup, since the toolchain stays the one install.json records. Every Root git call runs from `/` with no system,
global or hook config and `core.fsmonitor=false` (install.rs `git`). Tests: tests/install/test_upgrade_trust.py, and in
tests/upgrade.rs `an_upgrade_started_inside_a_repository_reads_none_of_its_git_config`. An install of 0.5.0 still
upgrades with 0.5.0's own get.sh; docs/guide.md "Upgrade" gives the command that avoids it.
Not done yet: merging a release's new seed into the evolved body, and a live kernel swap (`system.swap`). The check is
`scripts/upgrade-e2e.sh --bundle <new tarball>` on an install changed by a T1 self-change (scripts/upgrade-e2e-t1.sh):
the kept state, the lineage, the sandbox, a broken bundle's rollback and an incompatible body's refusal
(build/status/UPGRADE.md).
