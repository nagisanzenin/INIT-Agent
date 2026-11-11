#!/bin/bash -p
# Install INIT on this Mac or Linux machine with one command (root/root.md §4.3; RELEASE_PLAN.md "What v0.1.0 means" item 1).
# Two modes: from a source checkout (builds with release.sh), or from an unpacked release bundle (scripts/bundle.sh;
# scripts/get.sh runs it there), detected by SHA256SUMS and body/BODY.json next to scripts/. The bundle mode installs
# the prebuilt body (hash-equal to the maintainer's build). get.sh installs the Rust toolchain first (rustup 1.97.1 +
# wasm32-wasip2, unless --no-rust), which this script records for self-evolution T1/T2; without a toolchain
# self-evolution is T0 only.
#
#   scripts/install.sh [--yes] [--no-service] [--no-modify-path] [--rebuild | --reuse] [--with-tests] [--allow-dirty]
#                      [--disk-floor GIB] [--day-usd X] [--total-usd X] [--max-level N] [--access full|workspace]
#                      [--purpose TEXT] [--charter FILE]
#   scripts/install.sh --upgrade [--yes] [--probe-timeout S]     upgrade the installed INIT to this release
#   scripts/install.sh --print-apparmor                          print the one-time sudo commands for Ubuntu's AppArmor
#
#   --yes          install with the settings shown, ask nothing (non-interactive)
#   --no-service   do not write or load the service (launchd on macOS, a systemd user unit on Linux); you run
#                  `init-root start` yourself
#   --no-modify-path  leave your shell's startup file alone. Without it, when the init-agent command's directory is not
#                  on PATH, the install adds a marked block that puts it there to the startup file of your shell ($SHELL:
#                  zsh ~/.zshrc, bash ~/.bashrc on Linux or ~/.bash_profile on macOS, fish
#                  ~/.config/fish/conf.d/init-agent.fish, any other ~/.profile); uninstall.sh removes that block
#   --rebuild      run scripts/release.sh even when target/dist/v<version>/ is fresh
#   --reuse        use target/dist/v<version>/ as it is (its files verified against MANIFEST.json), never rebuild
#   --with-tests   let release.sh run its release-mode test guard (root + seed); slower
#   --allow-dirty  allow building from a tree with uncommitted kernel/ root/ seed/ wit/ changes
#   The installer asks one question: it prints the settings it will write into the charter and asks "Install with these
#   settings? [Y/n]". Each setting has a flag, and each can be changed later in ROOT_HOME/charter.toml (then
#   `init-root charter check --apply`). The provider, the model and the key are chosen on the first run of init-agent.
#   --disk-floor N the free-space floor in GiB INIT keeps (default 20, the owner's rule)
#   --day-usd X    the daily spending INIT shows its spend against (default 5); tracked, not a cap
#   --total-usd X  the total spending reference (default 25, at least the daily one); tracked, not a cap. The dollar
#                  limit the Root enforces is a goal's budget (/goal ... usd=); set a hard limit at your provider too
#   --max-level N  the highest autonomy level INIT may earn, 0-4 (default 4; it starts at L0)
#   --access M     full (default, ADR-012: anything you can, except INIT's Root files) or workspace (ADR-009: writes
#                  only the folder init-agent starts in)
#   --purpose TEXT what INIT is for, one line (default: a personal agent that improves itself within your limits)
#   --charter FILE use this charter instead (it is still validated; the flags above do not apply)
#   --upgrade      INIT is installed: upgrade it to this release instead (docs/guide.md "Upgrade"). It keeps the
#                  evolved body, the extensions, the sessions, the lineage, the keys and the charter byte for byte, and
#                  replaces the Root, the kernel and the launchers: stop the Root, `init-root upgrade --release` (this
#                  release's Root: version and body checks, a snapshot, the replace), the new launchers, a health probe,
#                  then commit, or roll back to the old binaries if the probe fails. `init-agent upgrade` and
#                  `get.sh --upgrade` run this from a verified copy of the release under ROOT_HOME/cache/upgrade/.
#                  The agent may have written the owner's PATH directories, the working directory and TMPDIR (full
#                  access), so an upgrade from a bundle runs the system tools (PATH /usr/bin:/bin:/usr/sbin:/sbin) from
#                  /, keeps its scratch files under ROOT_HOME/cache/, and keeps the Rust toolchain install.json records
#                  (it runs no rustup).
#   --probe-timeout S  how long the health probe waits for the upgraded Root, kernel and body (default 120)
#   --apparmor     Linux, when AppArmor restricts unprivileged user namespaces (Ubuntu 24.04 and later,
#                  kernel.apparmor_restrict_unprivileged_userns = 1): show the one-time commands below, ask, and run them
#                  with sudo. Without this flag the installer only prints them and stops. They copy util-linux unshare
#                  and bubblewrap, owned by root, to /usr/local/lib/init-agent/ and load an AppArmor profile that lets
#                  only those two copies create a user namespace (docs/platforms.md §3.4.6). INIT never asks you to
#                  lift the restriction for every program (the sysctl), and never runs sudo without --apparmor and a yes.
#   --print-apparmor  print those commands and exit
#   (bundle mode ignores --rebuild, --reuse, --with-tests and --allow-dirty: the bundle is the release)
#
# Paths (environment): INIT_ROOT_HOME (default ~/.init-root), INIT_HOME (default ~/.init), INIT_BIN_DIR (where the
# `init-agent` command goes; default ~/.local/bin). Homes are at most 64 bytes long (the Root's sockets must fit sun_path).
# INIT_BIN_DIR is refused when it is relative or is (or resolves to) /sbin, /usr/sbin, /bin or /usr/bin: INIT never
# writes into a system bin directory (nagisanzenin/INIT-Agent#1).
#
# Steps: preflight → release binaries (release.sh, or reuse a fresh target/dist/v<version>/) → the charter (shown, one Y/n) →
# `init-root install --release … --charter … --seed-source <release>/seed/seed-v<version>.bundle` (the Root runs the
# kernel in install mode: it imports the seed, builds the body cold, and the Root forms the genesis tuple; WP21b,
# FIX4) → kernel/config.toml (model, prices, reference budgets) → the `init-agent` command → the service (launchd, or systemd --user; loaded) →
# the next steps. The command was `init` before v0.4.1 (renamed: on Linux `init` shadows /sbin/init, issue #1). No file
# named `init` is installed, and INIT's own old one (the pre-v0.4.1 launcher, or v0.4.1's macOS shim) is removed. This
# script never reads, writes or asks for a provider key: the first run of init-agent asks for it (or init-root keys set).
#
# Test hook (never for a real install): --mock-upstream 127.0.0.1:PORT writes a test-mode charter whose provider
# egress goes to a loopback init-mockllm (as scripts/slice1/s1.sh mock does). It requires --no-service.
set -euo pipefail
umask 077

YES=0; NO_SERVICE=0; NO_MODIFY_PATH=0; REBUILD=0; REUSE=0; WITH_TESTS=0; ALLOW_DIRTY=0; FLOOR=""; CHARTER_IN=""; MOCK=""; UPGRADE=0; PROBE_S=120
APPARMOR=0; PRINT_APPARMOR=0
DAY=5; TOTAL=25; LEVEL=4; ACCESS=full; PURPOSE="My personal agent on this computer: it helps me with my work and improves itself, within my limits."
while [ $# -gt 0 ]; do
  case "$1" in
    --yes|-y) YES=1; shift ;;
    --no-service) NO_SERVICE=1; shift ;;
    --no-modify-path) NO_MODIFY_PATH=1; shift ;;
    --rebuild) REBUILD=1; shift ;;
    --reuse) REUSE=1; shift ;;
    --with-tests) WITH_TESTS=1; shift ;;
    --allow-dirty) ALLOW_DIRTY=1; shift ;;
    --disk-floor) FLOOR="$2"; shift 2 ;;
    --charter) CHARTER_IN="$2"; shift 2 ;;
    --day-usd) DAY="$2"; shift 2 ;;
    --total-usd) TOTAL="$2"; shift 2 ;;
    --max-level) LEVEL="$2"; shift 2 ;;
    --access) ACCESS="$2"; shift 2 ;;
    --purpose) PURPOSE="$2"; shift 2 ;;
    --mock-upstream) MOCK="$2"; shift 2 ;;
    --upgrade) UPGRADE=1; shift ;;
    --probe-timeout) PROBE_S="$2"; shift 2 ;;
    --apparmor) APPARMOR=1; shift ;;
    --print-apparmor) PRINT_APPARMOR=1; shift ;;
    -h|--help) sed -n '2,69p' "$0"; exit 0 ;;
    *) echo "install.sh: unknown argument $1 (see --help)" >&2; exit 64 ;;
  esac
done
# This script's directory, with builtins only (nothing on PATH has run yet), and whether it is an unpacked bundle
case "$0" in */*) HERE="${0%/*}" ;; *) HERE=. ;; esac
REPO="$(cd "$HERE/.." && pwd -P)"
BUNDLE=0
if [ -f "$REPO/SHA256SUMS" ] && [ -f "$REPO/body/BODY.json" ] && [ -f "$REPO/MANIFEST.json" ]; then BUNDLE=1; fi
# An upgrade from a bundle runs with INIT installed, and with full access its agent can write the owner's PATH
# directories and the working directory (ADR-012). The upgrade replaces the Root, so nothing it runs comes from them:
# the system tools, from /. (An upgrade from a source checkout builds that checkout with your cargo: it trusts the
# checkout and your PATH as they are.)
if [ $UPGRADE = 1 ] && [ $BUNDLE = 1 ]; then
  PATH=/usr/bin:/bin:/usr/sbin:/sbin; export PATH
  cd /
fi

say() { printf '%s\n' "$*"; }
step() { printf '\n==> %s\n' "$*"; }
die() { printf '\ninstall.sh: %s\n' "$*" >&2; exit 1; }
free_mb() { df -Pm "${HOME:-/}" | awk 'NR==2{print $4}'; }
OS="$(uname -s)"
# systemctl --user reaches the user's service manager through XDG_RUNTIME_DIR (or DBUS_SESSION_BUS_ADDRESS). A run
# under `env -i HOME="$HOME" …` (how the v0.5.3 release notes have an upgrade drop a planted INIT_DIST_URL) has
# neither, and every systemctl --user call failed: the upgrade stopped the agent, then waited 60 s for a Root it could
# not stop (the release review of v0.5.3). /run/user/<uid> is where systemd-logind puts it.
if [ "$OS" = Linux ]; then XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"; export XDG_RUNTIME_DIR; fi
# sha256 tools: shasum on macOS, coreutils sha256sum on Linux (same `<hash>  <file>` format)
if [ "$OS" = Darwin ]; then SHA_CHECK=(/usr/bin/shasum -a 256 -c --quiet); else SHA_CHECK=(sha256sum -c --quiet); fi
gt() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a + 0 > b + 0) }'; } # decimal a > b, without bc
ge() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a + 0 >= b + 0) }'; }

# AppArmor on Ubuntu 24.04 and later (docs/platforms.md §3.4.6): the zone starts with util-linux unshare, then bubblewrap
# inside it, and both create a user namespace. Ubuntu's own profiles do not cover that nesting (REL-050: with
# bwrap-userns-restrict and unshare-userns-restrict loaded, bwrap inside unshare is still refused). So the owner copies
# both binaries, owned by root, to $HELPERS and loads a profile that grants only those two paths `userns`, Ubuntu's
# documented way for an application that needs user namespaces. The Root uses the copies only if nobody but root can
# change them (init-sandbox-profiles entry.rs); inside the zone, bwrap --disable-userns and seccomp still refuse every
# namespace. The copies are mode 0750 with your group, so other users cannot run them.
HELPERS=/usr/local/lib/init-agent
AA_PROFILE=/etc/apparmor.d/init-agent
apparmor_commands() { # the one-time commands, printed verbatim (one per line); run only with --apparmor and a yes
  local g; g="$(id -g)"
  cat <<EOF
/usr/bin/sudo install -d -o root -g root -m 0755 $HELPERS
/usr/bin/sudo install -o root -g $g -m 0750 /usr/bin/unshare $HELPERS/unshare
/usr/bin/sudo install -o root -g $g -m 0750 /usr/bin/bwrap $HELPERS/bwrap
printf '%s\n' 'abi <abi/4.0>,' 'include <tunables/global>' 'profile init-agent-unshare $HELPERS/unshare flags=(unconfined) {' '  userns,' '}' 'profile init-agent-bwrap $HELPERS/bwrap flags=(unconfined) {' '  userns,' '}' | /usr/bin/sudo tee $AA_PROFILE >/dev/null
/usr/bin/sudo apparmor_parser -r $AA_PROFILE
EOF
}
if [ $PRINT_APPARMOR = 1 ]; then apparmor_commands; exit 0; fi

T_START=$(date +%s)
PW_HOME="$(/usr/bin/python3 -I -c 'import os,pwd;print(pwd.getpwuid(os.getuid()).pw_dir)' 2>/dev/null || true)"
HOME="${HOME:-$PW_HOME}"
# rustup and cargo keep their state in the passwd home, even when HOME is elsewhere (a test home)
export RUSTUP_HOME="${RUSTUP_HOME:-$PW_HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$PW_HOME/.cargo}"
RH="${INIT_ROOT_HOME:-$HOME/.init-root}"
IH="${INIT_HOME:-$HOME/.init}"
BIN_DIR="${INIT_BIN_DIR:-$HOME/.local/bin}"
# ROOT-MSG (v0.5.1): `init-root <args>` as you type it in a new terminal, the form the Root prints (util::root_cmd).
# init-root is not on PATH (only init-agent is), so a bare `init-root …` is "command not found"; a ROOT_HOME other than
# ~/.init-root needs INIT_ROOT_HOME= in front, because init-root finds its home there, else in ~/.init-root.
# tests/install/test_printed_commands.py checks that no command this script prints is a bare one.
shq() { case "$1" in ''|*[!A-Za-z0-9/._+,:@%=-]*) printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")" ;; *) printf '%s' "$1" ;; esac; }
# rh_env: "INIT_ROOT_HOME=<ROOT_HOME> " when a new terminal would not find this ROOT_HOME (not ~/.init-root), else ""
rh_env() { [ -n "$PW_HOME" ] && [ "$RH" = "$PW_HOME/.init-root" ] || printf 'INIT_ROOT_HOME=%s ' "$(shq "$RH")"; }
# The uninstaller, as get.sh prints it (its uninstall_line; tests/install checks they are the same). v0.6.0: release
# UNI_TAG's uninstall.sh asset, downloaded and run from memory only when its sha256 is UNI_SHA. From a bundle, that is the
# bundle's own scripts/uninstall.sh, which get.sh checked against the release's signed SHA256SUMS before it ran this
# script; from a source checkout, the uninstaller its get.sh pins (at a release's tag, that release's). It needs no
# working INIT. Until v0.5.6 the line ran main's uninstall.sh, unsigned (REL-056 N2). Never a copy by its path, which
# install.sh printed until v0.5.4: a fresh install's release folder (~/.local/share/init/<version>/), like a checkout, is
# the owner's, and a full-access agent can change it.
UNI_TAG=""; UNI_SHA="" # set below
uninstall_line() {
  printf '%s/bin/bash -p -c %s' "$(rh_env)" "'s=\"\$(/usr/bin/curl -q -fsSL https://github.com/nagisanzenin/INIT-Agent/releases/download/$UNI_TAG/uninstall.sh)\" && printf \"%s\\n\" \"\$s\" | /usr/bin/python3 -Ic \"import hashlib,sys;sys.exit(hashlib.sha256(sys.stdin.buffer.read()).hexdigest()!=sys.argv[1] and sys.argv[2])\" $UNI_SHA \"the download is not the uninstall.sh of INIT $UNI_TAG: nothing ran\" && /bin/bash -p -c \"\$s\" uninstall.sh'"
}
rcmd() { printf '%s%s' "$(rh_env)" "$(shq "$RH/bin/init-root")"; [ $# = 0 ] || printf ' %s' "$*"; }
# v0.5.3 (the post-release review of v0.5.2): `init-agent` is printed with its path too (get.sh's tilde and agent). A
# bare `init-agent …` is "command not found" on a fresh Mac, whose PATH lacks ~/.local/bin. Under HOME the path is
# written `~/…` (the shell expands it there), else as shq prints it.
tilde() { local h="${HOME%/}"; if [ -n "$h" ] && [[ "$1" == "$h"/?* ]]; then printf '~/%s' "$(shq "${1#"$h"/}")"; else shq "$1"; fi; }
agent() { # the init-agent command of the INIT in ROOT_HOME: in the bin_dir its install.json records, else BIN_DIR
  local b
  b="$(/usr/bin/python3 -I -c 'import json,sys
try: print(json.load(open(sys.argv[1])).get("bin_dir") or "")
except Exception: pass' "$RH/install.json" 2>/dev/null || true)"
  [ -n "$b" ] && [ -x "$b/init-agent" ] || b="$BIN_DIR"
  tilde "$b/init-agent"
}
# v0.5.3: the PATH hint names the startup file of the owner's shell ($SHELL); it always said ~/.zshrc, which a Linux
# bash user never reads. zsh: ~/.zshrc (in ZDOTDIR when set). bash: ~/.bashrc on Linux; on macOS, whose terminals open
# login shells, the file a login bash reads (~/.bash_profile, else ~/.bash_login, else ~/.profile; a new
# ~/.bash_profile would hide an existing ~/.profile). fish: ~/.config/fish/config.fish. Any other shell: ~/.profile.
# v0.5.5 (the coordinator's review of lane J): <dir> goes LAST on PATH, never first. With it first, every bare command
# the owner types (sudo, bash, git, launchctl) can be shadowed by a file a full-access agent drops into ~/.local/bin; at
# the end the system's own tools win, and init-agent, which exists nowhere else, still resolves. (fish_add_path, the
# v0.5.4 fish hint, puts it first even with --append: fish_user_paths go before PATH.)
path_add() { # <dir>: the command that puts <dir> on PATH in the owner's new terminals, after the system's folders
  local d="$1" h="${HOME%/}" rc f
  [ -n "$h" ] && [[ "$d" == "$h"/?* ]] && d="\$HOME/${d#"$h"/}"
  case "${SHELL##*/}" in
    fish) printf 'echo %s >> %s' "$(shq "$(BIN_DIR="$1" path_line)")" "$(tilde "${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish")"; return ;;
    zsh) rc="$(tilde "${ZDOTDIR:-$HOME}/.zshrc")" ;;
    bash)
      if [ "$OS" = Darwin ]; then
        rc="$HOME/.bash_profile"
        for f in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do [ -e "$f" ] && { rc="$f"; break; }; done
        rc="$(tilde "$rc")"
      else
        rc="$(tilde "$HOME/.bashrc")"
      fi ;;
    *) rc="$(tilde "$HOME/.profile")" ;;
  esac
  printf 'echo %s >> %s' "$(shq "export PATH=\"\$PATH:$d\"")" "$rc"
}
# v0.5.4 (the owner's call, rustup and uv style; docs/ux-v1.md §3.2.5): the install puts BIN_DIR on PATH for new
# terminals itself, so the README's install block is the one-liner. A marked block in the startup file path_add names
# (fish: a file of its own, conf.d/init-agent.fish), added once (a re-install or an upgrade never adds a second), only
# when BIN_DIR is not on PATH already, never with --no-modify-path. uninstall.sh removes exactly that block.
PATH_BEGIN="# >>> INIT: the init-agent command on PATH (scripts/uninstall.sh removes this block) >>>"
PATH_END="# <<< INIT: the init-agent command on PATH <<<"
path_file() { # the startup file the block goes in, by $SHELL (path_add's choice)
  local f
  case "${SHELL##*/}" in
    fish) printf '%s' "${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/init-agent.fish" ;;
    zsh) printf '%s' "${ZDOTDIR:-$HOME}/.zshrc" ;;
    bash)
      if [ "$OS" = Darwin ]; then
        for f in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do [ -e "$f" ] && { printf '%s' "$f"; return; }; done
        printf '%s' "$HOME/.bash_profile"
      else printf '%s' "$HOME/.bashrc"; fi ;;
    sh|dash|ksh|mksh|ash|"") printf '%s' "$HOME/.profile" ;;
    *) return 1 ;; # csh, tcsh, nu, xonsh, …: no file of theirs reads export lines; the line is printed instead
  esac
}
path_line() { # the line that puts BIN_DIR LAST on PATH (v0.5.5; path_add says why), quoted for that shell: $HOME/… under
  # HOME (sh family). v0.5.4's put it first: path_old says how that one read.
  local h="${HOME%/}" d="$BIN_DIR" esc
  if [ "${SHELL##*/}" = fish ]; then # fish's single quotes: only \ and \' are escapes
    esc="'$(printf '%s' "$d" | sed "s/[\\\\']/\\\\&/g")'"
    printf 'contains -- %s $PATH; or set -gx PATH $PATH %s' "$esc" "$esc"; return
  fi
  if [ -n "$h" ] && [[ "$d" == "$h"/?* ]]; then esc="\$HOME/$(printf '%s' "${d#"$h"/}" | sed 's/[\\"$`]/\\&/g')"
  else esc="$(printf '%s' "$d" | sed 's/[\\"$`]/\\&/g')"; fi
  printf 'export PATH="$PATH:%s"' "$esc"
}
path_old() { # v0.5.4's INIT blocks for this BIN_DIR (BIN_DIR first on PATH), one per line: <startup file> TAB <line
  # number> TAB <that line> TAB <the line that adds BIN_DIR last instead>. The same scan as the launcher's doctor (v0.6.0).
  /usr/bin/python3 -I - "$PATH_BEGIN" "$BIN_DIR" "$HOME" "${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/init-agent.fish" \
    "${ZDOTDIR:-$HOME}/.zshrc" "$HOME/.bashrc" "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile" <<'PY' 2>/dev/null || true
import os, re, sys
begin, bindir, home, *files = sys.argv[1:]
sh = lambda d: re.sub(r'([\\"$`])', r"\\\1", d)
fq = lambda d: "'" + re.sub(r"([\\'])", r"\\\1", d) + "'"
h = home.rstrip("/")
ds = [sh(bindir)] + (["$HOME/" + sh(bindir[len(h) + 1:])] if h and bindir.startswith(h + "/") and len(bindir) > len(h) + 1 else [])
old = {'export PATH="%s:$PATH"' % d: 'export PATH="$PATH:%s"' % d for d in ds}
old["contains -- %s $PATH; or set -gx PATH %s $PATH" % (fq(bindir), fq(bindir))] = \
    "contains -- %s $PATH; or set -gx PATH $PATH %s" % (fq(bindir), fq(bindir))
for f in dict.fromkeys(files):
    try:
        with open(f, "rb") as fh:
            lines = fh.read().decode("utf-8", "surrogateescape").split("\n")
    except Exception:
        continue
    for i, (a, b) in enumerate(zip(lines, lines[1:])):
        if a == begin and b in old:
            sys.stdout.buffer.write(os.fsencode(f) + ("\t%d\t%s\t%s\n" % (i + 2, b, old[b])).encode())
PY
}
PATH_OLD="" # 1: a v0.5.4 block is there; the install's last lines warn about it
path_old_warn() { # v0.6.0 (the owner, 2 Nov): INIT never edits a startup file for this, so every install and upgrade
  # ends with this warning while v0.5.4's block is there: the risk in one sentence, each file and line, and the line to
  # put in its place. 1 when there is no such block.
  local out f n line new
  out="$(path_old)"
  [ -n "$out" ] || return 1
  say ""
  say "WARNING: INIT's PATH block from v0.5.4 puts $(tilde "$BIN_DIR") before the system's folders on your PATH."
  say "  With it first, a file INIT's agent puts in $(tilde "$BIN_DIR") (it can, with full access) runs instead of the system's command of the same name, such as sudo, git or bash."
  while IFS="$(printf '\t')" read -r f n line new; do
    say "  In $(tilde "$f"), line $n, change"
    say "    $line"
    say "  to"
    say "    $new"
  done <<EOF
$out
EOF
  say "  INIT never edits your startup files, so this change is yours to make; then open a new terminal. Until then every"
  say "  upgrade repeats this warning, and $(tilde "$BIN_DIR/init-agent") doctor checks for it at any time."
}
path_into() { # <file>: nothing when the block may go in it; `out` for a link out of HOME or not a regular file; else why
  # not, as words after the file's name. INIT's folders: ROOT_HOME, INIT_HOME, BIN_DIR, the defaults ~/.init-root and
  # ~/.init, ~/.config/init-agent (the key files), ~/.init-release, the releases get.sh unpacks, every ~/.init-root* and
  # top-level folder of HOME with keys/ and an install.json (another install, as the Root finds them), and each one's
  # INIT_HOME; and the service files (the LaunchAgent and the systemd user unit).
  # v0.5.5 (review B of lane J): compared by file identity (device and inode), never as text. macOS's file systems
  # ignore case and Unicode normalization, so ~/.zshrc linked to ~/.INIT-ROOT/charter.toml resolved to a path that no
  # string matched, and the block went into the Root's charter. Each existing folder on the resolved path is compared,
  # and a regular file with another hard link is refused too (it may be a name of a file in those folders).
  /usr/bin/python3 -I - "$1" "$HOME" "$PW_HOME/Library/LaunchAgents/dev.init.root.plist" "$PW_HOME/.config/systemd/user/init-root.service" \
    "$RH" "$IH" "$BIN_DIR" "${INIT_APP_DIR:-$HOME/.local/share/init}" <<'PY' 2>/dev/null || echo "cannot be checked"
import json, os, sys
f, home, *rest = sys.argv[1:]
services, own = rest[:2], rest[2:]
def ident(p):  # (device, inode), or None when p does not exist
    try:
        st = os.stat(p)
        return (st.st_dev, st.st_ino)
    except (OSError, ValueError):
        return None
def chain(p):  # the identities of p and each folder above it that exists
    out = []
    while True:
        i = ident(p)
        if i:
            out.append(i)
        if p in ("/", ""):
            return out
        p = os.path.dirname(p)
dirs = [d for d in own if d] + [os.path.join(home, n) for n in (".init-root", ".init", ".config/init-agent", ".init-release")]
try:
    dirs += [os.path.join(home, n) for n in sorted(os.listdir(home))
             if n.lower().startswith(".init-root") or os.path.isdir(os.path.join(home, n, "keys")) and os.path.isfile(os.path.join(home, n, "install.json"))]
except OSError:
    pass
for d in list(dirs):
    try:
        with open(os.path.join(d, "install.json")) as j:
            ih = json.load(j).get("init_home")
        if isinstance(ih, str) and ih:
            dirs.append(ih)
    except Exception:
        pass
holds_home = set(chain(os.path.realpath(home or "/")))  # never a folder that holds HOME itself
inits = {}
for d in dirs:
    i = ident(d)
    if i and i not in holds_home and os.path.isdir(d):
        inits.setdefault(i, d)
real, link = os.path.realpath(f), os.path.islink(f)
if link and not os.path.exists(f):
    print("is a link to %s, which does not exist" % real)
    sys.exit(0)
for s in services:
    if ident(s) and ident(s) == ident(real):
        print("leads to %s, INIT's service file" % s)
        sys.exit(0)
for i in chain(real):
    if i in inits:
        print("leads into %s, one of INIT's own folders" % inits[i])
        sys.exit(0)
if os.path.isfile(real) and os.stat(real).st_nlink > 1:
    print("has another hard link (another name for the same file, which may be in INIT's folders)")
    sys.exit(0)
h = ident(os.path.realpath(home or "/"))
if (link and h not in chain(os.path.dirname(real))) or (os.path.exists(f) and not os.path.isfile(f)):
    print("out")
PY
}
path_login_first() { # Linux, BIN_DIR not on PATH: the login file that puts BIN_DIR before $PATH from the next login, if any
  # REV-D-EDGE D8: the stock ~/.profile of Ubuntu and Debian puts $HOME/.local/bin first `if [ -d … ]`. On an account
  # that never had the folder it is not on PATH at install; the install creates it, and from the next login it is first
  [ "$OS" = Linux ] || return 1
  local h="${HOME%/}" forms f
  forms="$(printf '%s' "$BIN_DIR" | sed 's/[][\\.*^$+?(){}|]/\\&/g')"
  if [ -n "$h" ] && [[ "$BIN_DIR" == "$h"/?* ]]; then
    local rel; rel="$(printf '%s' "${BIN_DIR#"$h"/}" | sed 's/[][\\.*^$+?(){}|]/\\&/g')"
    forms="$forms|\\\$HOME/$rel|\\\$\\{HOME\\}/$rel|~/$rel"
  fi
  for f in "$HOME/.profile" "$HOME/.bash_profile" "$HOME/.bash_login"; do
    [ -f "$f" ] && grep -qE "^[[:space:]]*(export[[:space:]]+)?PATH=[\"']?($forms):[\"']?\\\$\\{?PATH([^A-Za-z0-9_]|\$)" "$f" 2>/dev/null \
      && { printf '%s' "$f"; return 0; }
  done
  return 1
}
path_step() { # step 6: the block, or why not; prints one line
  local f
  # v0.5.5: a v0.5.4 block is there already: add no second one. v0.6.0: the install's last lines warn about it
  local old o where=""; old="$(path_old)"
  if [ -n "$old" ]; then
    while IFS=$'\t' read -r o _; do case "$where" in *"$(tilde "$o")"*) ;; *) where="$where${where:+, }$(tilde "$o")" ;; esac; done <<<"$old"
    PATH_OLD=1; say "  INIT's PATH block from v0.5.4 is in $where: no second block is added (see the WARNING at the end)"; return 0
  fi
  local p=":$PATH:"
  case "$p" in *":$BIN_DIR:"*)
    # the §4.3 review (S8): on PATH already, and before /usr/bin through another line (the stock ~/.profile of Ubuntu and
    # Debian, pipx, uv): a command typed may be found there first. The doctor's warning, once, here (v0.5.5 listed it as
    # a known limit; the install used to print nothing)
    case "${p%%:"$BIN_DIR":*}:" in *":/usr/bin:"*) ;; *)
      say "  WARNING: $(tilde "$BIN_DIR") comes before /usr/bin on this terminal's PATH. INIT's block adds it after the system's folders, so something else put it first (the stock ~/.profile of Ubuntu and Debian does whenever ~/.local/bin exists, and so do the installers of pipx and uv): look in your shell's startup files. $(tilde "$BIN_DIR/init-agent") doctor shows it again" ;;
    esac
    return 0 ;;
  esac
  local lf
  if lf="$(path_login_first)"; then
    say "  WARNING: $(tilde "$BIN_DIR") comes before /usr/bin on your PATH from your next login: $(tilde "$lf") puts it first once the folder exists (the stock ~/.profile of Ubuntu and Debian does), and this install creates it. INIT's block adds it after the system's folders, so look in $(tilde "$lf"). $(tilde "$BIN_DIR/init-agent") doctor shows it again"
  fi
  if [ $NO_MODIFY_PATH = 1 ]; then say "  note: $BIN_DIR is not on your PATH (--no-modify-path: left as it is); add it: $(path_add "$BIN_DIR")"; return 0; fi
  f="$(path_file)" || { say "  note: $BIN_DIR is not on your PATH, and INIT does not edit the startup files of ${SHELL##*/}: add it yourself"; return 0; }
  # a link that leads out of HOME, or anything but a regular file: not written through (v0.5.4, the release review).
  # v0.5.5 (the post-release review of v0.5.4): nor a link that leads nowhere, nor a path that leads into INIT's own
  # folders. A link an earlier agent left (~/.zshrc to ~/.init-root/charter.toml) had a fresh install append the block
  # to that file, and a dangling link created its target. For those the note prints the line itself: path_add's
  # `echo … >> <file>` would write through the same link.
  local why
  why="$(path_into "$f")"
  case "$why" in
    "") ;;
    out) say "  note: $BIN_DIR is not on your PATH, and $(tilde "$f") is a link out of your home or not a regular file, so INIT leaves it alone: add it yourself: $(path_add "$BIN_DIR")"; return 0 ;;
    *) say "  note: $BIN_DIR is not on your PATH, and $(tilde "$f") $why, so INIT does not write to it. Check it, then add this line to your shell's startup file yourself: $(path_line)"; return 0 ;;
  esac
  # this install's block only: another install's block names another directory (v0.5.4, the release review)
  # v0.6.0 (user session us-new2: "added … to .zshrc", then "… is not on your PATH"): the closing hint then says what a new
  # terminal has, not "not on your PATH"
  if [ -f "$f" ] && grep -qxF "$PATH_BEGIN" "$f" && grep -qxF "$(path_line)" "$f"; then PATH_ADDED="$f"; say "  $(tilde "$f") already puts $BIN_DIR on PATH (INIT's block); open a new terminal, or run $(tilde "$BIN_DIR/init-agent") now"; return 0; fi
  mkdir -p "$(dirname "$f")" || { say "  note: cannot create $(dirname "$f"); add $BIN_DIR to PATH yourself: $(path_add "$BIN_DIR")"; return 0; }
  { if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then echo; fi; printf '%s\n%s\n%s\n' "$PATH_BEGIN" "$(path_line)" "$PATH_END"; } >>"$f" \
    || { say "  note: cannot write $(tilde "$f"); add $BIN_DIR to PATH yourself: $(path_add "$BIN_DIR")"; return 0; }
  PATH_ADDED="$f"
  say "  added $(tilde "$BIN_DIR") to PATH in $(tilde "$f"); open a new terminal, or run $(tilde "$BIN_DIR/init-agent") now (--no-modify-path skips this)"
}
PATH_ADDED=""
# The upgrade to the latest release with its get.sh and the system's curl and bash -p: what an install of 0.4.1 or 0.5.0
# runs (0.5.0's own `init-agent upgrade` runs 0.5.0's get.sh, without 0.5.1's fixes; docs/guide.md "Upgrade"; get.sh's
# up_pipe, which says why bash -p and not /bin/sh)
up_pipe() {
  # the published get.sh, never one an INIT_DIST_URL in the environment names (v0.5.4, the review of lane J)
  printf '/usr/bin/curl -q -fsSL https://github.com/nagisanzenin/INIT-Agent/releases/latest/download/get.sh | %s/bin/bash -p -s -- --upgrade' "$(rh_env)"
}
if [ $BUNDLE = 1 ]; then # an unpacked release bundle: the release dir is this directory
  VERSION="$(sed -n 's/^ "version": "\(.*\)",*$/\1/p' "$REPO/MANIFEST.json" | head -1)"
  DIST="$REPO"
  # v0.6.0: the release this bundle is (VERSION, as get.sh reads it: the tag without its v) and its uninstaller's sha256
  UNI_TAG="$(head -n 1 "$REPO/VERSION" 2>/dev/null || true)"
  case "$UNI_TAG" in ""|*[!0-9A-Za-z.-]*) UNI_TAG="" ;; *) UNI_TAG="v$UNI_TAG"
    UNI_SHA="$(/usr/bin/python3 -I -c 'import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$REPO/scripts/uninstall.sh" 2>/dev/null || true)" ;;
  esac
else
  VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO/root/Cargo.toml" | head -1)"
  DIST="$REPO/target/dist/v$VERSION"
fi
if [ -z "$UNI_TAG" ] || [ -z "$UNI_SHA" ]; then # a source checkout (or a bundle without them): what its get.sh pins
  UNI_TAG="$(sed -n 's/^UNINSTALL_TAG=\([0-9A-Za-z.-]*\)$/\1/p' "$REPO/scripts/get.sh" 2>/dev/null || true)"
  UNI_SHA="$(sed -n 's/^UNINSTALL_SHA256=\([0-9a-f]\{64\}\)$/\1/p' "$REPO/scripts/get.sh" 2>/dev/null || true)"
fi

# ---------------------------------------------------------------- 1. preflight
step "1/7 preflight"
# Issue #1: INIT's commands never go into a system bin directory, even when INIT_BIN_DIR names one, directly or through
# a symlink (/bin -> /usr/bin on merged-/usr systems, or a link of your own): `-ef` compares device and inode, so links,
# `..`, doubled or trailing slashes and case-insensitive names all match. Checked before anything is written.
case "$BIN_DIR" in /*) ;; *) die "INIT_BIN_DIR ($BIN_DIR) is not an absolute path" ;; esac
for d in /sbin /usr/sbin /bin /usr/bin; do
  if [ "$BIN_DIR" -ef "$d" ] || [ "${BIN_DIR%/}" = "$d" ]; then
    die "refusing INIT_BIN_DIR=$BIN_DIR: it is the system directory $d, and INIT never writes into /sbin, /usr/sbin, /bin or /usr/bin. Use a directory of your own, such as ~/.local/bin (the default)."
  fi
done
case "$OS" in
  Darwin)
    MACOS="$(sw_vers -productVersion)"
    [ "${MACOS%%.*}" -ge 14 ] || die "macOS 14 or newer is needed (this is $MACOS)"
    [ -x /usr/bin/sandbox-exec ] || die "/usr/bin/sandbox-exec is missing"
    [ -x /usr/bin/python3 ] || die "/usr/bin/python3 is missing: install the Command Line Tools (xcode-select --install)"
    PLATFORM="macOS $MACOS" ;;
  Linux)
    # The zone (docs/platforms.md §3.4): bubblewrap >= 0.13.0 at /usr/bin/bwrap (fd-pinned binds), util-linux unshare,
    # unprivileged user namespaces. The Root checks the same at install; these say how to fix it first.
    [ -x /usr/bin/python3 ] || die "/usr/bin/python3 is missing: install python3 (apt install python3 / dnf install python3)"
    [ -x /usr/bin/unshare ] || die "/usr/bin/unshare is missing: install util-linux"
    [ -x /usr/bin/bwrap ] || die "/usr/bin/bwrap is missing: INIT needs bubblewrap 0.13.0 or newer (see docs/platforms.md, Linux install)"
    bwrap_new_enough() { # <bwrap>
      BWV="$("$1" --version 2>/dev/null | awk '{print $NF}')"
      /usr/bin/python3 -I -c 'import sys; v=tuple(int(x) for x in sys.argv[1].split(".")[:3]); sys.exit(0 if v>=(0,13,0) else 1)' "${BWV:-0}" 2>/dev/null \
        || die "bubblewrap $BWV at $1 is too old: INIT needs 0.13.0 or newer for its fd-pinned mounts (see docs/platforms.md, Linux install)"
    }
    bwrap_new_enough /usr/bin/bwrap
    # The zone's entry binaries (init-sandbox-profiles entry.rs): the root-owned copies in $HELPERS when present, else
    # /usr/bin's. A copy that anyone but root can change is refused, never skipped.
    root_only() { # <path>: its canonical file and every directory above it owned by root, writable by root alone
      local p m; p="$(readlink -f -- "$1")" && [ -f "$p" ] || return 1
      while :; do
        set -- $(stat -c '%u %a' -- "$p") && [ "$1" = 0 ] || return 1
        m=$((8#$2)); [ $((m & 8#22)) = 0 ] || return 1
        [ "$p" = / ] && return 0
        p="$(dirname -- "$p")"
      done
    }
    entries() {
      UNSHARE=/usr/bin/unshare; BWRAP=/usr/bin/bwrap
      if [ -e "$HELPERS/unshare" ] || [ -L "$HELPERS/unshare" ]; then
        root_only "$HELPERS/unshare" || die "$HELPERS/unshare is not owned by root and writable by root alone (or a directory above it is not): INIT will not start its sandbox through it. Remove it, or run the commands of install.sh --print-apparmor again"
        UNSHARE="$(readlink -f -- "$HELPERS/unshare")"
      fi
      if [ -e "$HELPERS/bwrap" ] || [ -L "$HELPERS/bwrap" ]; then
        root_only "$HELPERS/bwrap" || die "$HELPERS/bwrap is not owned by root and writable by root alone (or a directory above it is not): INIT will not start its sandbox through it. Remove it, or run the commands of install.sh --print-apparmor again"
        BWRAP="$(readlink -f -- "$HELPERS/bwrap")"; bwrap_new_enough "$BWRAP"
      fi
    }
    # The namespaces the zone needs, as it creates them: bwrap's user and pid namespaces with /proc; unshare's user and
    # network namespaces; and bwrap started inside unshare's namespace (the zone's nesting).
    ns_bwrap() { "$BWRAP" --unshare-user --unshare-pid --die-with-parent --ro-bind / / --proc /proc --dev /dev /bin/true 2>/dev/null; }
    ns_unshare() { "$UNSHARE" --user --map-root-user --net /bin/true 2>/dev/null; }
    ns_nested() { "$UNSHARE" --user --map-root-user --net -- "$BWRAP" --die-with-parent --new-session --unshare-user --unshare-pid \
      --unshare-ipc --unshare-uts --disable-userns --cap-drop ALL --ro-bind / / --proc /proc --dev /dev /bin/true 2>/dev/null; }
    entries
    if ! { ns_bwrap && ns_unshare && ns_nested; } \
      && [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null)" = 1 ]; then
      if [ "$BWRAP" = "$HELPERS/bwrap" ] && [ "$UNSHARE" = "$HELPERS/unshare" ]; then
        die "INIT's copies in $HELPERS are there, but they still cannot create user namespaces: is the AppArmor profile loaded? Run: /usr/bin/sudo apparmor_parser -r $AA_PROFILE (the commands of install.sh --print-apparmor; docs/platforms.md, Linux install)"
      fi
      say ""
      say "This Linux restricts unprivileged user namespaces through AppArmor (kernel.apparmor_restrict_unprivileged_userns = 1),"
      say "and INIT's sandbox needs them. Run these commands once. They copy unshare and bubblewrap, owned by root, to"
      say "$HELPERS and load an AppArmor profile that lets only those two copies create a user namespace"
      say "(docs/platforms.md, Linux install). INIT does not ask you to lift the restriction for every program."
      say ""
      apparmor_commands
      say ""
      [ $APPARMOR = 1 ] || die "run the commands above, then the installer again (or run the installer with --apparmor: it asks first, then runs them with sudo)"
      [ -r /dev/tty ] && [ -w /dev/tty ] || die "--apparmor asks before it runs sudo, and there is no terminal to ask on: run the commands above yourself"
      printf 'Run these commands now with sudo? [Y/n] ' >/dev/tty
      IFS= read -r AA_ANSWER </dev/tty || AA_ANSWER=n
      case "$AA_ANSWER" in ""|y|Y|yes|Yes|YES) ;; *) die "nothing was changed; run the commands above yourself, then the installer again" ;; esac
      # bash -p (v0.5.5, review B of lane J): without it the child bash runs BASH_ENV's file and imports exported functions
      apparmor_commands | /bin/bash -p -e || die "the commands failed (see above)"
      entries
    fi
    ns_bwrap \
      || die "bubblewrap cannot create user and pid namespaces here (unprivileged user namespaces disabled, an AppArmor/SELinux rule, or a container without them); see docs/platforms.md, Linux install"
    ns_unshare \
      || die "unshare cannot create a user and network namespace here (needed to keep the zone off the network); see docs/platforms.md, Linux install"
    ns_nested \
      || die "bubblewrap cannot start inside unshare's namespace here (the zone's nesting); see docs/platforms.md, Linux install"
    if [ $NO_SERVICE = 0 ] && [ $UPGRADE = 0 ] && ! systemctl --user show-environment >/dev/null 2>&1; then
      die "no systemd user session here (systemctl --user does not answer), so the service cannot be installed: pass --no-service and start the Root yourself after the install, in a terminal of its own ($(rcmd start --foreground)), or log in through a systemd session"
    fi
    DISTRO="$( (. /etc/os-release 2>/dev/null && printf '%s' "${PRETTY_NAME:-}") || true)" # a subshell: os-release sets VERSION
    PLATFORM="Linux $DISTRO $(uname -r) $(uname -m) · bwrap $BWV" ;;
  *) die "v$VERSION installs on macOS and Linux only (this is $OS)" ;;
esac
[ -n "$PW_HOME" ] || die "cannot read your home directory from the passwd database"
GITV="$(git --version | awk '{print $3}')"
/usr/bin/python3 -I -c 'import sys; v=tuple(int(x) for x in sys.argv[1].split(".")[:3]); sys.exit(0 if v>=(2,39,4) else 1)' "$GITV" \
  || die "git 2.39.4 or newer is needed (found $GITV)"
RUSTUP_CMD="curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.97.1 --target wasm32-wasip2 --component clippy"
# TC and TCV for a bundle install: rustup's Rust 1.97.x (get.sh's, or the owner's with --no-rust): the toolchain rustup
# resolves, else an installed 1.97 one (1.97.1, then the 1.97 channel, then any 1.97.N; through `rustup run … --print
# sysroot` where rustup has no `which --toolchain`) when the default is another; each for this machine's host. v0.5.4 (review 6): each state says
# what is missing. A rustc without rustup (Homebrew's rust, a distribution's) was "no Rust toolchain"; a default 1.98 hid
# an installed 1.97.1; and a rustc whose -V failed stopped the install under set -e without a line, after which get.sh
# said "fix the cause above". Every command here that can fail is now in a condition or ends in `|| …`.
RUST_ADD="rustup toolchain install 1.97.1 --profile minimal --component clippy --target wasm32-wasip2"
# v0.5.4 (the review of lane J): what the closing T0 lines run. Without rustup: rustup-init (RUSTUP_CMD) and a plain
# `toolchain --set`, which records rustup's default, then 1.97.1. With rustup: never RUSTUP_CMD, whose
# --default-toolchain would change the owner's default; the missing part only, and --set with the 1.97 toolchain's
# folder (a plain --set records the default, which may be another version, and the Root then refuses it).
RUST_FIX="$RUSTUP_CMD"; RUST_SET=""
case "$OS/$(uname -m)" in # the host a toolchain must be for (an x86_64 one runs under Rosetta, and builds for x86_64)
  Darwin/arm64) HOST_TRIPLE=aarch64-apple-darwin ;; Linux/x86_64) HOST_TRIPLE=x86_64-unknown-linux-gnu ;;
  Linux/aarch64) HOST_TRIPLE=aarch64-unknown-linux-gnu ;; *) HOST_TRIPLE="" ;;
esac
# v0.5.5 (review B of lane J): this host's toolchain, by its full name. `rustup toolchain install 1.97.1` installs it for
# rustup's default host, which an x86_64 rustup on Apple silicon (Rosetta) sets to x86_64-apple-darwin; the folder the
# closing steps name (RUST_SET, 1.97.1-<this host>) then did not exist. Checked with rustup 1.29.0 (an arm64 binary) in a
# scratch RUSTUP_HOME whose default host is x86_64-apple-darwin: `1.97.1` resolves to 1.97.1-x86_64-apple-darwin, and
# `1.97.1-aarch64-apple-darwin` is taken without --force-non-host (it went on to the download). An x86_64 rustup binary
# was not at hand to check, so the closing steps also say what `rustup toolchain list` shows once it worked.
[ -z "$HOST_TRIPLE" ] || RUST_ADD="rustup toolchain install 1.97.1-$HOST_TRIPLE --profile minimal --component clippy --target wasm32-wasip2"
rustc_info() { # <rustc>: "<rustc -V>|<host>", or "" when it does not run
  local i; i="$("$1" -vV 2>/dev/null || true)"
  [ -n "$i" ] && printf '%s|%s' "$(printf '%s\n' "$i" | sed -n 1p)" "$(printf '%s\n' "$i" | sed -n 's/^host: //p')"
  return 0
}
rust197() { # rustup's Rust 1.97 for this host, into its caller's RUSTC, v (its rustc -V, else the default's, else ""),
  # h (its host), def (the rustc -V of the toolchain rustup resolves: RUSTUP_TOOLCHAIN, else the default) and alt (1 when
  # that toolchain is not the one taken). The toolchain rustup resolves when it is one; else (the default is another Rust,
  # another host's, or none) an installed 1.97 toolchain for this host: 1.97.1, then the 1.97 channel, then any 1.97.N
  local c r i tcs
  RUSTC="$(RUSTUP_AUTO_INSTALL=0 "$RUSTUP" which rustc 2>/dev/null || true)" # asked only: never an install
  if [ -x "$RUSTC" ]; then i="$(rustc_info "$RUSTC")"; def="${i%%|*}"; v="$def"; h="${i#*|}"; fi
  case "$v" in rustc\ 1.97.*) [ -z "$HOST_TRIPLE" ] || [ "$h" = "$HOST_TRIPLE" ] || v="" ;; esac
  case "$v" in rustc\ 1.97.*) ;; *) # the default is another Rust (or another host's), or none: an installed 1.97 toolchain
    # for this host: 1.97.1, then the 1.97 channel, then any 1.97.N
    tcs="$("$RUSTUP" toolchain list 2>/dev/null | awk '{print $1}' || true)"
    for c in $(printf '%s\n' "$tcs" | grep -E '^1\.97\.1-' || true) $(printf '%s\n' "$tcs" | grep -E '^1\.97-' || true) \
      $(printf '%s\n' "$tcs" | grep -E '^1\.97\.[0-9]+-' || true); do
      r="$("$RUSTUP" which --toolchain "$c" rustc 2>/dev/null || true)"
      # a rustup without `which --toolchain`: the toolchain's sysroot through `rustup run`
      [ -x "$r" ] || r="$("$RUSTUP" run "$c" rustc --print sysroot 2>/dev/null || true)/bin/rustc"
      [ -x "$r" ] || continue
      i="$(rustc_info "$r")"
      case "${i%%|*}" in rustc\ 1.97.*) [ -z "$HOST_TRIPLE" ] || [ "${i#*|}" = "$HOST_TRIPLE" ] || continue
        RUSTC="$r"; v="${i%%|*}"; h="${i#*|}"; alt=1; break ;; esac
    done ;;
  esac
}
bundle_toolchain() {
  local v="" h="" def="" alt="" r tl dir name
  TC=none; TCV="no Rust toolchain (self-evolution T0 only)"
  if ! RUSTUP="$(command -v rustup)"; then
    if RUSTC="$(command -v rustc)"; then # T1 and T2 build with rustup's toolchain: its wasm32-wasip2 target and clippy
      v="$("$RUSTC" -V 2>/dev/null || true)"
      TCV="${v:-a rustc} at $RUSTC, but no rustup (self-evolution T0 only: T1 and T2 build with rustup's Rust 1.97.1 and its wasm32-wasip2 target; the steps to add rustup are printed at the end)"
    fi
    return 0
  fi
  # v0.5.5 (the post-release review of v0.5.4): the toolchain RUST_ADD installs, by its folder, which is
  # RUSTUP_HOME/toolchains/1.97.1-<host> (and only this host's is taken, below). It was
  # "$(rustup run 1.97.1 rustc --print sysroot)", which fish before 3.4 cannot read (Ubuntu 22.04 ships fish 3.3.1).
  RUST_FIX="$RUST_ADD"; RUST_SET='"$(rustup run 1.97.1 rustc --print sysroot)"'
  [ -z "$HOST_TRIPLE" ] || RUST_SET="$(shq "${RUSTUP_HOME:-$HOME/.rustup}/toolchains/1.97.1-$HOST_TRIPLE")"
  rust197
  case "$v" in
    rustc\ 1.97.*)
      dir="$(cd "$(dirname "$RUSTC")/.." 2>/dev/null && pwd -P)" || { TCV="the folder of $RUSTC cannot be read (self-evolution T0 only)"; return 0; }
      name="${dir##*/}"; RUST_SET="$(shq "$dir")"
      tl="$("$RUSTUP" target list --installed --toolchain "$name" 2>/dev/null || true)"
      if ! [ -x "$(dirname "$RUSTC")/cargo-clippy" ]; then # the gate's G0 runs cargo clippy
        RUST_FIX="rustup component add --toolchain $name clippy"
        TCV="Rust without clippy (self-evolution T0 only until: $RUST_FIX, then the steps printed at the end)"
      elif printf '%s\n' "$tl" | grep -qx wasm32-wasip2; then
        TC="$dir"; r=""
        if [ -n "$alt" ]; then r=", rustup's toolchain $name"; [ -z "$def" ] || r="$r (your default is $def)"; fi
        TCV="$v$r (self-evolution T0+T1+T2)"
      else
        RUST_FIX="rustup target add --toolchain $name wasm32-wasip2"
        TCV="Rust without wasm32-wasip2 (self-evolution T0 only until: $RUST_FIX, then the steps printed at the end)"
      fi ;;
    "")
      if [ -n "$def" ] && [ -n "$HOST_TRIPLE" ] && [ "$h" != "$HOST_TRIPLE" ]; then
        TCV="$def is built for ${h:-another host}, not this machine ($HOST_TRIPLE), and rustup has no 1.97 toolchain for it (self-evolution T0 only until: $RUST_ADD, then the steps printed at the end)"
      elif [ -x "$RUSTC" ]; then TCV="rustup's rustc ($RUSTC) does not run: rustc -V failed (self-evolution T0 only)"
      else TCV="rustup, but no Rust 1.97 toolchain (self-evolution T0 only until: $RUST_ADD, then the steps printed at the end)"; fi ;;
    *) TCV="$v is not 1.97.x, and rustup has no 1.97 toolchain (self-evolution T0 only until: $RUST_ADD, then the steps printed at the end)" ;;
  esac
}
checkout_toolchain() { # a source checkout: rustup's Rust 1.97 for this host (rust197), or the install stops
  # v0.6.0: it was the toolchain `rustup which rustc` resolves, so a default of another version (`stable`, 1.99.1 since
  # 3 Nov) was refused with 1.97.1 installed. release.sh builds with the one found (RUST_TC); the owner's default stays
  # as it is, and nothing is installed.
  local v="" h="" def="" alt="" w tl dir
  command -v rustup >/dev/null || [ -x "$PW_HOME/.cargo/bin/rustup" ] || die "rustup not found: install Rust from https://rustup.rs (toolchain 1.97), or install a release bundle with scripts/get.sh, which installs Rust 1.97.1 for you"
  RUSTUP="$(command -v rustup || echo "$PW_HOME/.cargo/bin/rustup")"
  rust197
  case "$v" in rustc\ 1.97.*) ;; *) w="${def:-no default toolchain}"
    [ -z "$def" ] || [ -z "$HOST_TRIPLE" ] || [ "$h" = "$HOST_TRIPLE" ] || w="$w, built for $h"
    die "need rustc 1.97.x, found: $w, and rustup has no 1.97 toolchain for this machine. Add it (your default toolchain stays as it is): $RUST_ADD" ;;
  esac
  dir="$(cd "$(dirname "$RUSTC")/.." && pwd -P)" || die "the folder of $RUSTC cannot be read"
  RUST_TC="${dir##*/}"
  [ -x "$(dirname "$RUSTC")/cargo-clippy" ] || die "rustup's toolchain $RUST_TC has no clippy, which the gate's G0 runs: rustup component add --toolchain $RUST_TC clippy"
  tl="$("$RUSTUP" target list --installed --toolchain "$RUST_TC" 2>/dev/null || true)"
  printf '%s\n' "$tl" | grep -qx wasm32-wasip2 || die "missing target: rustup target add --toolchain $RUST_TC wasm32-wasip2"
  TC="$dir"; TCV="$v"; [ -z "$alt" ] || TCV="$v, rustup's toolchain $RUST_TC${def:+ (your default is $def)}"
}
if [ $UPGRADE = 1 ] && [ $BUNDLE = 1 ]; then
  # the upgrade keeps the toolchain install.json records (init-root toolchain --set changes it); a rustup found on
  # PATH would run as you, and the agent can write the directories it lives in
  TC=kept; TCV="the Rust toolchain install.json records (kept)"
elif [ $BUNDLE = 1 ]; then
  # get.sh installs Rust 1.97.1 with wasm32-wasip2 before this runs (unless --no-rust). A rustup on PATH with 1.97.x and
  # wasm32-wasip2 is recorded for self-evolution T1/T2; anything else installs without a toolchain (T0: skills, prompts,
  # extension source).
  bundle_toolchain
else
  checkout_toolchain
fi
# The launcher bakes ROOT_HOME into a double-quoted bash line, and from v0.5.4 its upgrade trusts that value alone: a
# character the shell would read there is refused, never written.
case "$RH" in *[\"\$\`\\]*|*"
"*) die "INIT_ROOT_HOME ($RH) contains a character INIT cannot write into its launcher (\", \$, \`, \\ or a newline): choose another directory" ;; esac
for h in "$RH" "$IH"; do
  case "$h" in /*) ;; *) die "$h is not an absolute path" ;; esac
  [ ${#h} -le 64 ] || die "$h is ${#h} bytes; a home may be at most 64 (the Root's sockets must fit sun_path)"
done
# The installed release ("" when its Root cannot say; every release prints "init-root X.Y.Z"). The upgrade starts at
# 0.4.1, the oldest release it was tested from; an older install is uninstalled first (scripts/get.sh says the same).
installed() { [ -x "$RH/bin/init-root" ] || return 0; { "$RH/bin/init-root" --version 2>/dev/null || true; } | sed -n 's/^init-root \([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\).*/\1/p' | head -n 1; }
ver_lt() { /usr/bin/python3 -I -c 'import sys; v = lambda s: tuple(int(x) for x in s.split("."))
sys.exit(0 if v(sys.argv[1]) < v(sys.argv[2]) else 1)' "$1" "$2"; }
too_old() { # <version>
  die "INIT $1 is installed ${ELSEWHERE:-in $RH}. An upgrade from a release before 0.4.1 is not supported: uninstall it first (it moves INIT, its record and your provider key to the Trash; nothing is deleted), then run this again:
  $(uninstall_line)$SECOND"
}
# INIT installed in another ROOT_HOME (v0.5.2; get.sh checks the same, with the same two functions). An owner who
# installed with INIT_ROOT_HOME=X and installs again without it would get a second install: step 7 rewrites the one
# service file (the LaunchAgent dev.init.root, or the systemd user unit init-root.service) for the new home and step 6
# overwrites the init-agent launcher, which leaves the INIT in X, and everything it has become, behind.
svc_file() { # the service file this install would write: none with --no-service, or with HOME not the passwd home
  # (install.sh then refuses the service)
  [ "$NO_SERVICE" = 0 ] && [ -n "$PW_HOME" ] && [ "$HOME" = "$PW_HOME" ] || return 0
  if [ "$OS" = Darwin ]; then printf '%s' "$PW_HOME/Library/LaunchAgents/dev.init.root.plist"
  else printf '%s' "$PW_HOME/.config/systemd/user/init-root.service"; fi
}
other_home() { # [<service file>]: the ROOT_HOME of an INIT this install would take over, and what names it (two
  # lines), or nothing. Read from the service file (the INIT_ROOT_HOME the Root wrote into it) and from INIT's
  # launchers in BIN_DIR (the INIT_ROOT_HOME_DEFAULT install.sh baked into them), when that home holds an install.json.
  # Run only when this ROOT_HOME has none.
  /usr/bin/python3 -I - "${1:-}" "$BIN_DIR/init-agent" "$BIN_DIR/init" <<'PY' 2>/dev/null || true
import os, plistlib, re, sys
svc, launchers = sys.argv[1], sys.argv[2:]
def found(home, by):
    if isinstance(home, str) and os.path.isabs(home) and os.path.isfile(os.path.join(home, "install.json")):
        print(home)
        print(by)
        sys.exit(0)
try:
    if svc.endswith(".plist") and os.path.isfile(svc):
        with open(svc, "rb") as f:
            found((plistlib.load(f).get("EnvironmentVariables") or {}).get("INIT_ROOT_HOME"), "the LaunchAgent dev.init.root runs it")
    elif svc and os.path.isfile(svc):
        for line in open(svc, errors="replace"):
            m = re.fullmatch(r'Environment="INIT_ROOT_HOME=(.*)"\n?', line)
            if m:  # systemd quoting (install.rs service_file): \\ and \" inside the quotes, %% for %
                found(re.sub(r'\\(.)', r'\1', m.group(1)).replace("%%", "%"), "the systemd user unit init-root.service runs it")
except Exception:
    pass
for p in launchers:
    try:
        if os.path.isfile(p) and not os.path.islink(p):
            for line in open(p, errors="replace"):
                m = re.fullmatch(r'INIT_ROOT_HOME_DEFAULT="(.*)"\n?', line)
                if m:
                    found(m.group(1), "the %s command in %s opens it" % (os.path.basename(p), os.path.dirname(p)))
    except OSError:
        pass
PY
}
ELSEWHERE=""; SECOND="" # set when the INIT found is in another ROOT_HOME than this run's
# v0.5.3 (the post-release review of v0.5.2): --upgrade looks too, as get.sh's does. Without INIT_ROOT_HOME on a
# custom-home install it said "not installed … run this without --upgrade", and only that run printed the right line.
if [ ! -e "$RH/install.json" ]; then
  OTHER="$(other_home "$(svc_file)")"
  if [ -n "$OTHER" ]; then
    NEW="$RH"; RH="$(printf '%s\n' "$OTHER" | sed -n 1p)" # every line below names that INIT's home
    if [ $UPGRADE = 1 ]; then
      ELSEWHERE="in $RH: $(printf '%s\n' "$OTHER" | sed -n 2p). It is not in $NEW, the home this upgrade looked in (INIT_ROOT_HOME was not set)"
    else
      ELSEWHERE="in $RH: $(printf '%s\n' "$OTHER" | sed -n 2p). A second install, in $NEW, would take that over and leave this one behind"
      SECOND="
(For a separate, second INIT instead: give it its own INIT_ROOT_HOME, INIT_HOME and INIT_BIN_DIR, and pass --no-service --no-modify-path.)"
    fi
  fi
fi
if [ -e "$RH/install.json" ]; then
  HAVE="$(installed)"
  [ -z "$HAVE" ] || ! ver_lt "$HAVE" 0.4.1 || too_old "$HAVE"
fi
if [ $UPGRADE = 0 ] && [ -e "$RH/install.json" ]; then
  UP_HERE="$(rh_env)$(shq "$REPO/scripts/install.sh") --upgrade"
  if [ -n "$HAVE" ] && ver_lt "$HAVE" 0.5.1; then
    if ver_lt "$HAVE" 0.5.0; then WHY="0.4.1 has no init-agent upgrade"; else WHY="0.5.0's own init-agent upgrade runs 0.5.0's get.sh, which 0.5.1 fixed"; fi
    die "INIT $HAVE is already installed ${ELSEWHERE:-($RH/install.json exists)}. Upgrade it to v$VERSION instead, which keeps what INIT has become ($WHY):
  $UP_HERE
or, to the latest release, once from your own shell: $(up_pipe)$SECOND"
  fi
  [ -n "$HAVE" ] && ALT="" || ALT="
(from 0.4.1 or 0.5.0, init-agent upgrade does not apply: $UP_HERE, or the latest release: $(up_pipe))"
  # v0.5.4 (get.sh's up_agent): before 0.5.4 the launcher's upgrade took INIT_ROOT_HOME and the rest from the
  # environment, so its line runs under env -i with the home inside; from 0.5.4 it uses its baked home only
  if [ -n "$HAVE" ] && ! ver_lt "$HAVE" 0.5.4; then UPA="$(agent) upgrade"; else UPA="/usr/bin/env -i HOME=\"\$HOME\" $(rh_env)$(agent) upgrade"; fi
  die "INIT ${HAVE:+$HAVE }is already installed ${ELSEWHERE:-($RH/install.json exists)}. Upgrade it to v$VERSION instead, which keeps what INIT has become:
  $UPA        (or: $UP_HERE)$ALT$SECOND"
fi
if [ $UPGRADE = 1 ]; then
  [ -z "$ELSEWHERE" ] || die "INIT ${HAVE:+$HAVE }is installed $ELSEWHERE. Upgrade it to v$VERSION with its home given to install.sh:
  $(rh_env)$(shq "$REPO/scripts/install.sh") --upgrade"
  [ -e "$RH/install.json" ] || die "INIT is not installed ($RH/install.json is missing): run this without --upgrade to install it"
  [ -z "$MOCK" ] && [ -z "$CHARTER_IN" ] || die "--upgrade keeps the installed charter: --mock-upstream and --charter do not apply"
  case "$PROBE_S" in ""|*[!0-9]*) die "--probe-timeout takes a number of seconds" ;; esac
  # the install's own record wins: INIT_HOME and the launchers' directory are where the install put them
  IHB="$(/usr/bin/python3 -I -c 'import json,sys; j=json.load(open(sys.argv[1])); print(j.get("init_home") or ""); print(j.get("bin_dir") or "")' "$RH/install.json")" \
    || die "$RH/install.json is unreadable"
  IH="$(printf '%s\n' "$IHB" | sed -n 1p)"; [ -n "$IH" ] || die "$RH/install.json names no init_home"
  [ -n "${INIT_BIN_DIR:-}" ] || BIN_DIR="$(printf '%s\n' "$IHB" | sed -n 2p)"; BIN_DIR="${BIN_DIR:-$HOME/.local/bin}"
fi
if [ -n "$MOCK" ]; then
  [ $NO_SERVICE = 1 ] || die "--mock-upstream is a test hook and requires --no-service"
  case "$MOCK" in 127.0.0.1:[0-9]*) ;; *) die "--mock-upstream takes 127.0.0.1:PORT" ;; esac
fi
if [ $NO_SERVICE = 0 ] && [ $UPGRADE = 0 ] && [ "$HOME" != "$PW_HOME" ]; then
  die "HOME ($HOME) is not your passwd home ($PW_HOME); the service needs the real HOME (or pass --no-service)"
fi
# v0.6.0 (user session v0.6.0-new): the toolchain INIT will use, named as that (get.sh's line says what its run installed)
say "$PLATFORM · Rust for INIT: $TCV · git $GITV · free $(( $(free_mb) / 1024 )) GiB"
[ $BUNDLE = 1 ] && say "release bundle $REPO"
say "ROOT_HOME $RH"
say "INIT_HOME $IH"

# ---------------------------------------------------------------- 2. release binaries
step "2/7 release binaries (v$VERSION)"
fresh() { # <any>: the files match their recorded sha256; unless <any>, the manifest also names HEAD, a clean build
  # and a still-clean tree
  [ -f "$DIST/MANIFEST.json" ] || return 1
  if [ "${1:-}" != any ]; then
    [ -z "$(git -C "$REPO" status --porcelain -- kernel root seed wit $([ -f "$REPO/tui/Cargo.toml" ] && echo tui))" ] || return 1
  fi
  /usr/bin/python3 -I - "$DIST" "$(git -C "$REPO" rev-parse HEAD)" "${1:-}" <<'PY'
import hashlib, json, os, sys
d, head, any_ = sys.argv[1:4]
m = json.load(open(os.path.join(d, "MANIFEST.json")))
if any_ != "any" and (m.get("commit") != head or m.get("dirty")):
    sys.exit(1)
for f, e in m["files"].items():
    p = os.path.join(d, f)
    if not os.path.isfile(p) or hashlib.sha256(open(p, "rb").read()).hexdigest() != e["sha256"]:
        sys.exit(1)
PY
}
if [ $BUNDLE = 1 ]; then
  (cd "$DIST" && "${SHA_CHECK[@]}" SHA256SUMS) || die "the bundle's files do not match its SHA256SUMS; download it again"
  say "release bundle v$VERSION: every file matches SHA256SUMS"
elif [ ! -d "$REPO/vendor" ]; then
  say "vendor/ is missing (a fresh clone): ci/vendor.sh --locked downloads the pinned crates from crates.io"
  "$REPO/ci/vendor.sh" --locked || die "ci/vendor.sh --locked failed"
fi
if [ $BUNDLE = 1 ]; then
  :
elif [ $REUSE = 1 ]; then
  fresh any || die "--reuse: $DIST has no MANIFEST.json, or its files do not match it"
  say "reusing $DIST as it is (--reuse; built from $(sed -n 's/.*"commit": "\(.\{12\}\).*/\1/p' "$DIST/MANIFEST.json"), files verified)"
elif [ $REBUILD = 0 ] && fresh; then
  say "reusing $DIST (built from HEAD, files verified)"
else
  ARGS=()
  [ $WITH_TESTS = 1 ] || ARGS+=(--skip-tests)
  [ $ALLOW_DIRTY = 1 ] && ARGS+=(--allow-dirty)
  say "building with scripts/release.sh ${ARGS[*]:-} (the first build takes about 10 minutes on an idle machine; later builds reuse cargo's cache)"
  # with the toolchain checkout_toolchain found, through rustup's cargo and rustc (v0.6.0)
  PATH="$(dirname "$RUSTUP"):$PATH" RUSTUP_TOOLCHAIN="$RUST_TC" "$REPO/scripts/release.sh" ${ARGS[@]+"${ARGS[@]}"} || die "release build failed"
fi
SEED_BUNDLE="$(ls "$DIST"/seed/seed-v*.bundle | head -1)"
for f in init-root init-kernel initctl; do [ -x "$DIST/$f" ] || die "the release has no $f"; done
[ -f "$SEED_BUNDLE" ] || die "the release has no seed bundle"

# ---------------------------------------------------------------- INIT's launchers (step 6, and --upgrade)
put_bin() { # <name> <file>: install <file> as BIN_DIR/<name>, mode 755 (a new file, then a rename)
  case "$1" in */*|""|.*) die "put_bin: bad command name '$1'" ;; esac
  # issue #1: on Linux a command named init would shadow /sbin/init
  [ "$OS" = Linux ] && [ "$1" = init ] && die "refusing to install a command named init on Linux (it would shadow /sbin/init)"
  cp "$2" "$BIN_DIR/.$1.new"
  chmod 755 "$BIN_DIR/.$1.new"
  mv "$BIN_DIR/.$1.new" "$BIN_DIR/$1"
}
old_launcher() { # <file>: INIT's launcher from before v0.4.1 (scripts/init, ROOT_HOME baked in): a regular file, not
  # a link, with that launcher's header line and the INIT_ROOT_HOME_DEFAULT line install.sh wrote
  [ -f "$1" ] && [ ! -L "$1" ] || return 1
  case "$(sed -n 2p "$1")" in '# `init`: open INIT (docs/tui.md'*) ;; *) return 1 ;; esac
  grep -q '^INIT_ROOT_HOME_DEFAULT=' "$1"
}
init_shim() { [ -f "$1" ] && [ ! -L "$1" ] && grep -qx 'INIT_AGENT_SHIM=1' "$1"; } # <file>: v0.4.1's macOS `init` shim
launchers() { # [upgrade]: init-agent (ROOT_HOME baked in) and init-tui into BIN_DIR. INIT's own `init` goes on every
  # platform: the launcher's name before v0.4.1, and v0.4.1's one-release macOS shim (checked by path, regular file and
  # content markers); anything else named init stays. An upgrade touches only BIN_DIR, which its snapshot covers.
  mkdir -p "$BIN_DIR"
  # the home inside double quotes in a sed replacement: preflight refuses ", $, `, \ and newlines in it; & and | escaped
  sed "s|^INIT_ROOT_HOME_DEFAULT=.*|INIT_ROOT_HOME_DEFAULT=\"$(printf '%s' "$RH" | sed 's/[&|]/\\&/g')\"|" "$REPO/scripts/init-agent" >"$WORK/init-agent"
  put_bin init-agent "$WORK/init-agent"
  if [ -x "$DIST/init-tui" ]; then # docs/tui.md §9 item 3: next to the launcher, a new file then a rename
    put_bin init-tui "$DIST/init-tui"
    say "  $BIN_DIR/init-tui (the TUI)"
  fi
  say "  $BIN_DIR/init-agent (opens the TUI when it is installed, else init-root attach)"
  local f old=("$BIN_DIR/init")
  [ "${1:-}" = upgrade ] || [ "$BIN_DIR/init" -ef "$HOME/.local/bin/init" ] || old+=("$HOME/.local/bin/init")
  for f in "${old[@]}"; do
    if old_launcher "$f"; then rm -f -- "$f"; say "  removed $f, INIT's launcher under its old name (now init-agent)"
    elif init_shim "$f"; then rm -f -- "$f"; say "  removed $f, the v0.4.1 shim for INIT's old name (the command is init-agent)"
    elif [ -e "$f" ] || [ -L "$f" ]; then say "  note: $f is not INIT's; left as it is"; fi
  done
}
keep_get() { # get.sh into ROOT_HOME/cache/ (the zone cannot write ROOT_HOME): what `init-agent upgrade` runs
  [ -f "$REPO/scripts/get.sh" ] || return 0
  cp "$REPO/scripts/get.sh" "$RH/cache/.get.sh.new" && chmod 755 "$RH/cache/.get.sh.new" && mv "$RH/cache/.get.sh.new" "$RH/cache/get.sh"
}

# ---------------------------------------------------------------- --upgrade (instead of steps 3-7)
if [ $UPGRADE = 1 ]; then
  # the launcher is written here before it is copied into BIN_DIR: under ROOT_HOME, which the agent cannot write (it
  # can write TMPDIR, and so swap the file between the two)
  [ -d "$RH/cache" ] && [ ! -L "$RH/cache" ] || die "$RH/cache is not a directory"
  WORK="$(mktemp -d "$RH/cache/.install.XXXXXX")"
  trap 'rm -rf -- "$WORK"' EXIT
  IENV=(env -i HOME="$PW_HOME" INIT_ROOT_HOME="$RH" INIT_HOME="$IH" PATH=/usr/bin:/bin)
  ROOT_BIN="$RH/bin/init-root"
  # The service, found as uninstall.sh finds it: the LaunchAgent or systemd user unit that names this ROOT_HOME.
  if [ "$OS" = Darwin ]; then SVCF="$PW_HOME/Library/LaunchAgents/dev.init.root.plist"; else SVCF="$PW_HOME/.config/systemd/user/init-root.service"; fi
  SVC=0
  if [ -f "$SVCF" ] && { grep -qF "<string>$RH</string>" "$SVCF" || grep -qxF "Environment=\"INIT_ROOT_HOME=$RH\"" "$SVCF"; }; then SVC=1; fi
  lock_free() { # 0 when no process holds ROOT_HOME/run/root.lock (the Root's flock); never waits
    /usr/bin/python3 -I -c 'import fcntl,os,sys
try: fd = os.open(sys.argv[1], os.O_RDONLY)
except FileNotFoundError: sys.exit(0)
try: fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
except BlockingIOError: sys.exit(1)
sys.exit(0)' "$RH/run/root.lock"
  }
  # The service's stop and start (v0.5.3, the release review: their errors were thrown away, so a stop that failed read
  # as a Root that would not stop): svc runs one, svc_cmd prints it as the owner types it, svc_err is what it said.
  svc() { # stop|start
    if [ "$OS" = Darwin ] && [ "$1" = stop ]; then launchctl bootout "gui/$(id -u)/dev.init.root"
    elif [ "$OS" = Darwin ]; then launchctl bootstrap "gui/$(id -u)" "$SVCF" || launchctl kickstart "gui/$(id -u)/dev.init.root"
    else systemctl --user "$1" init-root.service; fi
  }
  svc_cmd() { # stop|start
    if [ "$OS" = Darwin ] && [ "$1" = stop ]; then printf 'launchctl bootout gui/%s/dev.init.root' "$(id -u)"
    elif [ "$OS" = Darwin ]; then printf 'launchctl bootstrap gui/%s %s' "$(id -u)" "$(shq "$SVCF")"
    else printf 'systemctl --user %s init-root.service' "$1"; fi
  }
  svc_err() { # <its output file>: its last lines, on one line
    tail -n 3 "$1" | tr -s '\n' ' ' | sed 's/ *$//'
  }
  svc_start() { # the service again (if INIT has one); else how to start the Root
    if [ $SVC = 0 ]; then
      say "  start the Root again as before, in its own terminal: $(rcmd start --foreground)"
    elif ! svc start >"$WORK/svc.out" 2>&1; then
      say "  warning: $(svc_cmd start) failed: $(svc_err "$WORK/svc.out")"
      say "  The Root is not running. Start it: $(svc_cmd start)   (or, in a terminal of its own: $(rcmd start --foreground))"
    else
      for _ in $(seq 1 120); do [ -S "$RH/run/owner.sock" ] && ! lock_free && break; sleep 0.25; done
      lock_free && say "  warning: the Root did not come back under the service; see $RH/logs/" || say "  the Root runs again under the service"
    fi
  }
  # A commit or a rollback that fails leaves the upgrade half way, and the Root stopped. It is not started here: both
  # take run/root.lock and refuse a running Root, and a Root started before the commit would run the new tuple while
  # lkg and the rollback anchors still name the old one. So the message says it is stopped and how to start it after.
  left_stopped() { # <the command to run first> [<the other way>]: the rest of the die message
    local svc start alt=""
    [ -z "${2:-}" ] || alt="  (or $2)
"
    if [ $SVC = 0 ]; then
      svc="The Root is not running (it was not running before the upgrade, and has no service)"; start="$(rcmd start --foreground)   (in a terminal of its own)"
    elif [ "$OS" = Darwin ]; then
      svc="The Root's LaunchAgent stays stopped (the upgrade stopped it)"; start="launchctl bootstrap gui/$(id -u) $(shq "$SVCF")"
    else
      svc="The Root's systemd user unit stays stopped (the upgrade stopped it)"; start="systemctl --user start init-root.service"
    fi
    printf '%s, and this step needs it stopped. Run:\n  %s\n%sthen start the Root: %s' "$svc" "$1" "$alt" "$start"
  }
  # 1. stop: the zone through the Root, then the Root itself (service); a Root in a terminal is never signalled from here
  stop_root() {
    local why="" n=120 agent="its agent stopped by the upgrade (start it again: $(rcmd start))"
    [ $SVC = 1 ] || die "the Root (pid $(cat "$RH/run/root.pid" 2>/dev/null || echo '?')) runs without the service. Stop it in its terminal (Ctrl-C), then run the upgrade again. Nothing was changed."
    "${IENV[@]}" "$ROOT_BIN" stop >/dev/null 2>&1 || agent="its agent as it was (the Root did not answer the upgrade's stop)"
    # a stop the service refused stops nothing: a short wait, then what it said
    svc stop >"$WORK/svc.out" 2>&1 || { why=" ($(svc_cmd stop) failed: $(svc_err "$WORK/svc.out"))"; n=20; }
    for _ in $(seq 1 $n); do lock_free && break; sleep 0.5; done
    lock_free || die "the Root did not stop within $((n / 2)) s$why. Nothing was changed: the Root (pid $(cat "$RH/run/root.pid" 2>/dev/null || echo '?')) still runs the version you had, with $agent. To upgrade, stop the Root yourself ($(svc_cmd stop)), then run the upgrade again."
    say "  stopped (the service)"
  }
  step "upgrade 1/5 stop INIT"
  if ! lock_free; then stop_root; else say "  the Root is not running"; fi
  # 2. the replace step, by this release's own Root (refusals change nothing). --by-installer: this script runs the
  #    probe and the commit itself, so the Root prints no "next" hint for them (v0.5.2)
  step "upgrade 2/5 replace the Root and the kernel (v$VERSION)"
  set +e
  "${IENV[@]}" "$DIST/init-root" upgrade --release "$DIST" --bin-dir "$BIN_DIR" --by-installer
  URC=$?
  set -e
  case $URC in
    0) ;;
    4) svc_start; say ""; say "INIT already runs v$VERSION; nothing to do."; path_old_warn || true; exit 0 ;;
    3) svc_start; die "the upgrade was refused (above); nothing was changed" ;;
    *) svc_start; die "the upgrade failed (exit $URC, above); the old install was left as it was" ;;
  esac
  # 3. the launchers
  step "upgrade 3/5 the init-agent command"
  launchers upgrade
  # 4. the health probe on the new binaries
  step "upgrade 4/5 health probe (the new Root starts the kernel and the body, then stops)"
  if "${IENV[@]}" "$ROOT_BIN" upgrade --probe --timeout "$PROBE_S"; then
    step "upgrade 5/5 commit"
    "${IENV[@]}" "$ROOT_BIN" upgrade --commit \
      || die "the commit failed (above). $(left_stopped "$(rcmd upgrade --commit)" "to go back to the old version instead: $(rcmd upgrade --rollback)")"
    keep_get
    svc_start
    # v0.5.4 (review 6): named for what it measures, as the fresh install's line is; get.sh prints the whole run's total
    ELAPSED=$(( $(date +%s) - T_START ))
    cat <<EOF

INIT is upgraded to v$VERSION (install.sh took $(( ELAPSED / 60 )) min $(( ELAPSED % 60 )) s). Kept as they were: the
body INIT evolved, its extensions, the sessions, the lineage, your keys and your charter. INIT keeps running the body
it evolved: this release's new starting body (its prompts, skills and tools) is not merged into it. Nothing for you
to do; merging is planned.
Open INIT: $(tilde "$BIN_DIR/init-agent")
EOF
    path_old_warn || true # v0.5.5: a v0.5.4 PATH block puts BIN_DIR first; the upgrade says so and edits nothing
    exit 0
  fi
  # the probe failed: back to the old binaries (this release's Root rolls back; an older Root that knows how is the fallback)
  step "upgrade 5/5 roll back (the health probe failed)"
  set +e
  "${IENV[@]}" "$DIST/init-root" upgrade --rollback
  RRC=$?
  if [ $RRC != 0 ]; then
    UID_="$("${IENV[@]}" "$DIST/init-root" upgrade --status --json 2>/dev/null | /usr/bin/python3 -I -c 'import json,sys; print(json.load(sys.stdin).get("id",""))' 2>/dev/null)"
    OLD="$RH/state/upgrade/$UID_/rh/bin/init-root"
    if [ -n "$UID_" ] && [ -x "$OLD" ]; then "${IENV[@]}" "$OLD" upgrade --rollback; RRC=$?; fi
  fi
  set -e
  [ $RRC = 0 ] || die "the rollback did not finish (above). The snapshot of the old install is in $RH/state/upgrade/. $(left_stopped "INIT_ROOT_HOME=$(shq "$RH") $(shq "$DIST/init-root") upgrade --rollback")"
  svc_start
  say ""
  say "The upgrade to v$VERSION failed its health probe and was rolled back: INIT runs its old version, unchanged."
  say "The probe's log: $RH/logs/upgrade-probe.log"
  path_old_warn || true
  exit 1
fi

# ---------------------------------------------------------------- 3. the charter: the settings, one confirmation
step "3/7 charter (your limits; root/root.md §3.12)"
money_ok() { [[ "$1" =~ ^[0-9]{1,7}(\.[0-9]{1,6})?$ ]]; }
if [ $YES = 0 ] && ! { : </dev/tty; } 2>/dev/null; then die "no terminal to confirm the settings: pass --yes to install with them"; fi
WORK="$(mktemp -d "${TMPDIR:-/tmp}/init-install.XXXXXX")"
trap 'rm -rf -- "$WORK"' EXIT
CHARTER="$WORK/charter.toml"
MODEL=deepseek-flash # the charter's and the kernel config's starting model; the first run of init-agent picks yours
if [ -n "$CHARTER_IN" ]; then
  cp "$CHARTER_IN" "$CHARTER"
  MODEL="$(sed -n 's/^\[actions\.providers\.models\."\(.*\)"\]$/\1/p' "$CHARTER" | head -1)"
  MODEL="${MODEL:-deepseek-flash}"
  DAY="$(sed -n 's/^day_usd = "\(.*\)".*/\1/p' "$CHARTER" | head -1)"; DAY="${DAY:-5.00}"
  FLOOR="$(sed -n 's/^disk_min_free_gib = \([0-9]*\).*/\1/p' "$CHARTER" | head -1)"; FLOOR="${FLOOR:-20}"
  say "using the charter $CHARTER_IN"
else
  FLOOR="${FLOOR:-20}"
  money_ok "$DAY" && gt "$DAY" 0 || die "--day-usd takes a positive amount like 5 or 2.50"
  money_ok "$TOTAL" && ge "$TOTAL" "$DAY" || die "--total-usd takes an amount at least the daily one ($DAY)"
  [[ "$LEVEL" =~ ^[0-4]$ ]] || die "--max-level takes 0, 1, 2, 3 or 4"
  [[ "$FLOOR" =~ ^[0-9]+$ ]] && [ "$FLOOR" -ge 1 ] || die "--disk-floor takes a whole number of GiB, at least 1"
  case "$ACCESS" in full|workspace) ;; *) die "--access takes full or workspace" ;; esac
  [ -n "$PURPOSE" ] && [ ${#PURPOSE} -le 4096 ] || die "--purpose takes one line of 1-4096 bytes"
  /usr/bin/python3 -I - "$DIST/assets" "$CHARTER" "$PURPOSE" "$DAY" "$TOTAL" "$LEVEL" "$MODEL" "$FLOOR" "$MOCK" "$ACCESS" <<'PY'
import json, os, re, sys
assets, out, purpose, day, total, level, model, floor, mock, access = sys.argv[1:11]
t = open(os.path.join(assets, "charter-template.toml")).read()
const = open(os.path.join(assets, "CONSTITUTION.md")).read()
q = lambda s: json.dumps(s, ensure_ascii=False)  # a TOML basic string
fix = lambda x: f"{float(x):.2f}" if re.fullmatch(r"[0-9]+(\.[0-9]{1,2})?", x) else x
def sub(pat, rep):
    global t
    t, n = re.subn(pat, lambda _m: rep, t, count=1, flags=re.M)
    if n != 1:
        sys.exit(f"charter template: no match for {pat}")
sub(r'^text = "REPLACE ME[^"]*"$', "text = " + q(purpose))
sub(r"^max_level = 4\b", f"max_level = {int(level)}")
sub(r'^day_usd = "5\.00"$', f'day_usd = "{fix(day)}"')
sub(r'^total_usd = "25\.00"$', f'total_usd = "{fix(total)}"')
sub(r"^disk_min_free_gib = 20$", f"disk_min_free_gib = {int(floor)}")
sub(r'^mode = "full"', f'mode = "{access}"')
# the model table: the header names the model; each price line present in the template gets that model's price
prices = {"deepseek-flash": {"input": 300000, "cache_read": 6000, "output": 1200000},
          "deepseek-v4-pro": {"input": 1320000, "cache_read": 44000, "output": 3960000}}[model]
m = re.search(r'^\[actions\.providers\.models\."deepseek-flash"\]\n(?:[^\[\n].*\n)*', t, re.M)
if not m:
    sys.exit("charter template: no [actions.providers.models.\"deepseek-flash\"] table")
block = m.group(0).replace('"deepseek-flash"', f'"{model}"', 1)
for k, v in prices.items():
    block = re.sub(rf"^{k}_musd_per_mtok = [0-9]+$", f"{k}_musd_per_mtok = {v}", block, flags=re.M)
t = t[:m.start()] + block + t[m.end():]
if mock:  # test hook: the egress forwards to a loopback init-mockllm (root.test_mode; scripts/slice1/s1.sh mock)
    sub(r'^destinations = \["api\.deepseek\.com:443"\]$', f'destinations = ["{mock}"]')
    sub(r'^paths = \[.*\]$', 'paths = ["chat/completions", "models", "user/balance"]')
    sub(r"^\[sandbox\]$", f'[actions.providers.providers.deepseek]\nhost = "{mock}"\n\n[sandbox]')
    t += "\n[root]\ntest_mode = true\n"
t += "[constitution]\ntext = '''\n" + const + "'''\n"
with open(out, "w") as f:
    f.write(t)
PY
fi
"$DIST/init-root" --version >/dev/null || die "the release's init-root does not run"
set +e
CHECK="$(env -i HOME="$PW_HOME" INIT_ROOT_HOME="$RH" INIT_HOME="$IH" PATH=/usr/bin:/bin "$DIST/init-root" charter check "$CHARTER" 2>&1)"
CRC=$?
set -e
[ $CRC = 0 ] || { say "$CHECK"; die "the charter is invalid (exit $CRC)"; }
val() { printf '%s\n' "$CHECK" | sed -n "s/^$1 = //p" | head -1 | tr -d '"'; } # from the validated charter itself
ACCESS_EFF="$(val sandbox.mode)"; ACCESS_EFF="${ACCESS_EFF:-full}"
say "INIT installs with these settings (its charter, $RH/charter.toml):"
say "  disk floor   keep $(val quotas.disk_min_free_gib) GiB free; INIT pauses new work below it                       (--disk-floor N)"
say "  spending     shown against \$$(val money.day_usd) a day and \$$(val money.total_usd) in total; tracked, not a cap     (--day-usd X --total-usd X)"
say "               the one dollar limit the Root enforces is a goal's budget (/goal ... usd=1.00); set a limit at your provider too"
say "  autonomy     starts at L0; levels above L0 are not built yet (the charter allows up to L$(val autonomy.max_level))  (--max-level N)"
if [ "$ACCESS_EFF" = workspace ]; then
  say "  access       workspace: reads your home except secrets, writes the folder init-agent starts in    (--access full|workspace)"
else
  say "  access       full: reads and writes what you can, never INIT's Root files                           (--access full|workspace)"
  say "               $(tilde "$BIN_DIR/init-agent") --workspace confines a session"
fi
[ -z "$MOCK" ] || say "  TEST MODE    the provider egress goes to the mock at $MOCK"
say "Change any of them later: edit $RH/charter.toml, then run $(rcmd charter check --apply). The provider, model and key: the first run of init-agent."
if [ $YES = 0 ]; then
  printf '\nInstall with these settings? [Y/n] ' >/dev/tty
  IFS= read -r ok </dev/tty || ok=n
  case "${ok:-y}" in y|Y|yes) ;; *) die "stopped; nothing was installed" ;; esac
fi
NEED_MB=$(( FLOOR * 1024 + 2000 )); [ $BUNDLE = 1 ] && NEED_MB=$(( FLOOR * 1024 + 500 )) # the bundle builds nothing
[ "$(free_mb)" -ge "$NEED_MB" ] || die "only $(free_mb) MB free; the floor is $FLOOR GiB and the install needs about $(( NEED_MB - FLOOR * 1024 )) MB more ($NEED_MB MB). Free some disk, or choose a lower floor (--disk-floor N)."

# ---------------------------------------------------------------- 4. init-root install (minutes: the cold body build)
PRE=()
if [ $BUNDLE = 1 ]; then
  step "4/7 init-root install (the prebuilt body, hash-equal to the maintainer's build: seconds)"
  BODY_SHA="$(sed -n 's/.*"sha256": "\([0-9a-f]\{64\}\)".*/\1/p' "$DIST/body/BODY.json" | head -1)"
  BODY_COMMIT="$(sed -n 's/.*"commit": "\([0-9a-f]\{40\}\)".*/\1/p' "$DIST/body/BODY.json" | head -1)"
  [ -n "$BODY_SHA" ] && [ -n "$BODY_COMMIT" ] || die "body/BODY.json has no sha256 or commit"
  PRE=(--prebuilt-body "$DIST/body/init-body" --prebuilt-sha256 "$BODY_SHA" --prebuilt-commit "$BODY_COMMIT")
else
  step "4/7 init-root install (the kernel builds the body from the seed: about 3-4 minutes)"
fi
SVC=(); [ $NO_SERVICE = 1 ] && SVC=(--no-service)
# HOME is your passwd home for every init-root call: the broker's class rules compare the kernel's HOME_REAL (the
# passwd home) with the Root's HOME. With --no-service nothing is written under it.
IENV=(env -i HOME="$PW_HOME" INIT_ROOT_HOME="$RH" INIT_HOME="$IH" PATH=/usr/bin:/bin)
LOG="$WORK/install.out"
T0=$(date +%s)
# --bin-dir: the Root write-denies the dir that holds `init`/`init-tui` to the zone in every mode (ADR-009 Z3a).
"${IENV[@]}" "$DIST/init-root" install --release "$DIST" --charter "$CHARTER" --toolchain "$TC" \
  --bin-dir "$BIN_DIR" --seed-source "$SEED_BUNDLE" ${PRE[@]+"${PRE[@]}"} ${SVC[@]+"${SVC[@]}"} >"$LOG" 2>&1 &
IPID=$!
LOWEST=$(free_mb)
while kill -0 $IPID 2>/dev/null; do
  sleep 1 # a prebuilt install takes seconds; a build prints its progress every second
  f=$(free_mb); [ "$f" -lt "$LOWEST" ] && LOWEST=$f
  kill -0 $IPID 2>/dev/null && printf '  … %3d s, free %d MB\r' $(( $(date +%s) - T0 )) "$f"
done
IRC=0; wait $IPID || IRC=$?
printf '\n'
if [ $IRC != 0 ]; then
  cat "$LOG" >&2
  tail -30 "$IH/state/kernel/logs/install-build.log" 2>/dev/null >&2 || true
  die "init-root install failed (exit $IRC) after $(( $(date +%s) - T0 )) s. Fix the cause above and run install.sh again."
fi
sed 's/^/  /' "$LOG"
say "  the Root's install step took $(( $(date +%s) - T0 )) s; lowest free space $LOWEST MB"
# The build slot is a cache that the next build resets (kernel/supervise.md §3.6.2); free it now (exact path).
if [ -e "$IH/cache/build/slot" ]; then rm -rf -- "$IH/cache/build/slot"; say "  build slot freed; free $(free_mb) MB"; fi

# ---------------------------------------------------------------- 5. kernel/config.toml (yours to edit)
step "5/7 kernel/config.toml (model, prices, reference budgets)"
/usr/bin/python3 -I - "$IH/kernel/config.toml" "$MODEL" "$DAY" <<'PY'
import os, re, sys
from decimal import Decimal, ROUND_DOWN
path, model, day = sys.argv[1:4]
old = open(path).read()
sb = re.search(r"^\[sandbox\]\n(?:[^\[\n].*\n?)*", old, re.M)  # the Root wrote [sandbox] = install.json; keep it verbatim
if not sb:
    sys.exit("kernel/config.toml has no [sandbox] table")
d = Decimal(day)
cents = lambda x: str(x.quantize(Decimal("0.01"), rounding=ROUND_DOWN))
req = min(Decimal("1.00"), d / 5)          # D6: the soft day is clamped to ceiling - request_max, so keep it small
task = min(Decimal("0.50"), d / 2)
prices = {"deepseek-flash": ('{ input = "0.30", cache_read = "0.006", output = "1.20" }', '{ input = "0.15", cache_read = "0.003", output = "0.60" }'),
          "deepseek-v4-pro": ('{ input = "1.32", cache_read = "0.044", output = "3.96" }', '{ input = "0.66", cache_read = "0.022", output = "1.98" }')}[model]
text = f"""# INIT kernel config (docs/kernel/config.md), written by scripts/install.sh. Edit freely, then restart the Root.
# The key, the day boundary and the spending references are in ROOT_HOME/charter.toml. [sandbox] must stay equal to
# ROOT_HOME/install.json, because the Root's broker compares them.
schema_version = 2

[model]
provider = "deepseek"
id = "{model}"

[budget]                 # soft budgets (config.md §4.3); the Root's money policy is observe-only (root/egress.md)
day_usd = "{cents(d)}"
task_usd = "{cents(task)}"
request_max_usd = "{cents(req)}"

{sb.group(0).rstrip()}

[providers.deepseek.schedule]
tz      = "+00:00"
default = "offpeak"
windows = [
  {{ days = "mon-fri", from = "01:00", to = "04:00", use = "peak" }},
  {{ days = "mon-fri", from = "06:00", to = "10:00", use = "peak" }},
]
default_dates_tz = "+08:00"
default_dates    = []

[providers.deepseek.models."{model}"]
max_output            = 393216
reserve_output_tokens = 65536
reference_window      = "peak"
prices.peak    = {prices[0]}
prices.offpeak = {prices[1]}
"""
tmp = path + ".new"
with open(tmp, "w") as f:
    f.write(text)
    f.flush()
    os.fsync(f.fileno())
os.chmod(tmp, 0o644)
os.replace(tmp, path)
PY
say "  $IH/kernel/config.toml: model $MODEL"

# ---------------------------------------------------------------- 6. the `init-agent` command
step "6/7 the init-agent command"
launchers
keep_get
path_step

# ---------------------------------------------------------------- 7. the service
step "7/7 the Root service"
PLIST="$PW_HOME/Library/LaunchAgents/dev.init.root.plist"
UNIT="$PW_HOME/.config/systemd/user/init-root.service"
if [ $NO_SERVICE = 1 ]; then
  say "  skipped (--no-service). Start the Root yourself, in its own terminal:"
  say "    $(rcmd start --foreground)"
elif [ "$OS" = Linux ]; then
  # LINUX: the systemd user unit init-root install wrote (Restart=always, Delegate=memory for the per-workload
  # memory.max). It runs while you are logged in; `loginctl enable-linger` keeps it running after logout.
  [ -f "$UNIT" ] || die "init-root install wrote no $UNIT"
  systemctl --user daemon-reload 2>/dev/null || die "systemctl --user is not available (no systemd user session); reinstall with --no-service and start the Root yourself, in a terminal of its own: $(rcmd start --foreground)"
  systemctl --user enable --now init-root.service || die "systemctl --user enable --now init-root.service failed; see: journalctl --user -u init-root"
  for _ in $(seq 1 120); do [ -S "$RH/run/owner.sock" ] && break; sleep 0.25; done
  [ -S "$RH/run/owner.sock" ] || die "the Root did not open $RH/run/owner.sock within 30 s; see: journalctl --user -u init-root"
  say "  enabled $UNIT (systemd --user keeps the Root running and starts it at login; for after logout: loginctl enable-linger)"
  "${IENV[@]}" "$RH/bin/init-root" status 2>/dev/null | sed 's/^/  /' | head -12 || true
else
  [ -f "$PLIST" ] || die "init-root install wrote no $PLIST"
  launchctl bootout "gui/$(id -u)/dev.init.root" 2>/dev/null || true
  launchctl bootstrap "gui/$(id -u)" "$PLIST" || die "launchctl bootstrap $PLIST failed"
  for _ in $(seq 1 120); do [ -S "$RH/run/owner.sock" ] && break; sleep 0.25; done
  [ -S "$RH/run/owner.sock" ] || die "the Root did not open $RH/run/owner.sock within 30 s; see $RH/logs/launchd.log"
  say "  loaded $PLIST (launchd keeps the Root running and starts it at login)"
  "${IENV[@]}" "$RH/bin/init-root" status 2>/dev/null | sed 's/^/  /' | head -12 || true
fi

ELAPSED=$(( $(date +%s) - T_START ))
PATH_HINT="" # the README's bare `init-agent` needs BIN_DIR on PATH; a default macOS PATH lacks ~/.local/bin (REL-051)
if [ -n "$PATH_ADDED" ]; then PATH_HINT="   (in a new terminal, init-agent alone: $(tilde "$PATH_ADDED") puts $(tilde "$BIN_DIR") on PATH; this terminal does not have it yet)"
elif [ -z "$PATH_OLD" ]; then case ":$PATH:" in *":$BIN_DIR:"*) ;; *) PATH_HINT="   ($BIN_DIR is not on your PATH; to type just init-agent, add: $(path_add "$BIN_DIR"))" ;; esac; fi
cat <<EOF

INIT v$VERSION is installed (install.sh took $(( ELAPSED / 60 )) min $(( ELAPSED % 60 )) s).

Next: $(tilde "$BIN_DIR/init-agent")$PATH_HINT
  The first run picks the provider and the model and asks for your key (hidden; stored 0600 in $RH/keys/, never by
  this script). Then type a task. /stop stops the agent's current body; /panic stops everything and demotes one level.

Your limits: $RH/charter.toml (edit, then: $(rcmd charter check --apply)).
             Spending is tracked, not capped: /usage in the chat shows it;
             a goal's usd= budget is enforced; set a limit at your provider.
Logs:        $RH/logs/ (the Root), $IH/state/kernel/logs/ (the kernel and the body)
Upgrade:     $(tilde "$BIN_DIR/init-agent") upgrade (keeps what INIT has become: its body, lineage, keys and charter)
Uninstall:   $(uninstall_line)
             (moves both homes to the Trash; it downloads the uninstaller of INIT $UNI_TAG from its release page and runs it
             from memory, only when its SHA-256 is the one in the line, which that release signed; it needs no working INIT)
EOF
if [ "$ACCESS_EFF" = workspace ]; then
  cat <<EOF
Access:      WORKSPACE: the agent writes only the folder you start init-agent in. Full access for a session: /full on
             (or sandbox.mode = "full" in the charter; docs/adr/009-codex-style-permissions.md).
EOF
else
  cat <<EOF
Access:      FULL (default): the agent can read and write your files and use the network; INIT's Root ($RH) stays
             off-limits. To confine it: $(tilde "$BIN_DIR/init-agent") --workspace, /full off, or sandbox.mode = "workspace" in the charter
             (docs/adr/012-full-access-by-default.md).
EOF
fi
# GATEWAIT (user session v0.6.0-new: the first self-change waited 31 min for this build, and nothing had said it would):
# with a toolchain recorded, the kernel builds the dependency cache in the background (L5-3, `[supervise] deps_prewarm`)
# when it has no entry for the running body's dependencies and the toolchain is there: 120 s after its gate environment
# is ready, with 2 jobs. That is a fresh install, and an upgrade from v0.5.6 or older (v0.6.0's key scheme is new); a
# later upgrade that keeps the dependency set, or a toolchain that is gone, builds nothing, so the line says "if"
# (REV-I I2-N3). The band is the kernel's own first-run estimate for this platform (promote/wait.rs `PREWARM_PRIORS`:
# 900-2,000 s on macOS, 1,250-2,750 s on Linux; the top on macOS is the one measured run, 33 min at load 50-67). With no
# toolchain (--no-rust and no rustup Rust: T0) nothing is built and nothing is said. REV-I I-S5: an upgrade keeps
# install.json's record; it is read here.
bg_build_line() {
  local band="about 15-33 min on a Mac"
  [ "$OS" = Linux ] && band="about 21-46 min on Linux"
  cat <<EOF
Self-changes: if INIT needs to build its dependency cache (on a fresh install, and after an upgrade from v0.5.6 or
             older), it does so in the background about 2 min after the Root starts
             (2 compiler jobs, $band, a rough estimate). A self-change asked for while that build
             runs waits for it, and the checks panel says so; one asked for before it starts builds the
             dependencies itself.
EOF
}
case "$TC" in
  none) ;;
  kept) if /usr/bin/python3 -I -c 'import json,sys; sys.exit(0 if isinstance(json.load(open(sys.argv[1])).get("toolchain"), str) else 1)' "$RH/install.json" 2>/dev/null; then bg_build_line; fi ;;
  *) bg_build_line ;;
esac
if [ "$TC" = none ]; then
  # `init-root toolchain --set` needs the Root's lock, and `init-root stop` (/root stop) stops only the agent: stop the
  # Root itself, as the Root's own hint says (install.rs `evolution`, `stop_hint`, `start_hint`)
  if [ $NO_SERVICE = 1 ]; then
    RSTOP="Ctrl-C in the Root's terminal (if you started it)"; RSTART="$(rcmd start --foreground)   (in a terminal of its own)"
  elif [ "$OS" = Darwin ]; then
    RSTOP="launchctl bootout gui/$(id -u)/dev.init.root"; RSTART="launchctl bootstrap gui/$(id -u) $(shq "$PLIST")"
  else
    RSTOP="systemctl --user stop init-root.service"; RSTART="systemctl --user start init-root.service"
  fi
  cat <<EOF

Self-evolution: T0 only (skills, prompts, extension source). Rebuilding itself (T1/T2) needs Rust 1.97.1 with
wasm32-wasip2. get.sh installs it unless you passed --no-rust (or rustup failed). To add it now$([ "$RUST_FIX" = "$RUSTUP_CMD" ] || echo " (your default toolchain stays as it is)"):
  $RUST_FIX
then$([ "$RUST_FIX" != "$RUST_ADD" ] || [ -z "$HOST_TRIPLE" ] || echo ", once rustup toolchain list shows 1.97.1-$HOST_TRIPLE,") record it with the Root stopped (/root stop stops only the agent, and the Root holds the lock):
  $RSTOP
  $(rcmd toolchain --set)${RUST_SET:+ $RUST_SET}
  $RSTART
EOF
fi
# v0.6.0: the last lines, so that they are seen (get.sh prints only its total after them)
[ -z "$PATH_OLD" ] || path_old_warn || true
