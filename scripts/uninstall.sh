#!/bin/bash -p
# Uninstall INIT: stop it, unload the service, and MOVE its homes to the Trash. Nothing is deleted: you empty
# the Trash yourself (or put things back from it).
#
#   scripts/uninstall.sh [--apparmor]
#
# Paths (environment, as for install.sh): INIT_ROOT_HOME (default ~/.init-root), INIT_HOME (default: the one
# ROOT_HOME/install.json names, else ~/.init), INIT_BIN_DIR (default: the one install.json names, else ~/.local/bin).
# The Trash is ~/.Trash on macOS and the freedesktop.org Trash (${XDG_DATA_HOME:-~/.local/share}/Trash, with a
# .trashinfo per item) on Linux.
#
# Steps:
#   1. `init-root stop` through the running Root (the zone stops: kernel and bodies, no demotion).
#   2. Only for the real install (the LaunchAgent dev.init.root, or on Linux the systemd user unit init-root.service,
#      names this ROOT_HOME): `launchctl bootout` / `systemctl --user disable --now`, which stops the Root itself; the
#      plist or unit then goes to the Trash too.
#   3. A Root still running without the service (`init-root start` in a terminal) is never signalled from here:
#      stop it there (Ctrl-C), then run this again. Nothing is moved while a Root holds run/root.lock.
#   4. After you type `uninstall`, ROOT_HOME, INIT_HOME and the `init-agent` command (with init-tui, and INIT's `init`:
#      the launcher's name before v0.4.1, or the macOS shim of v0.4.1) move to the Trash, each with a timestamp in its
#      name. A file named init that is not INIT's stays. Never `rm`.
#   5. Linux, when install.sh's AppArmor step was run (Ubuntu 24.04 and later; docs/platforms.md §3.4.6): the root-owned
#      copies in /usr/local/lib/init-agent/ and the profile /etc/apparmor.d/init-agent need root to remove, so this
#      prints the commands. With --apparmor it asks, then runs them with sudo. It never runs sudo otherwise.
# v0.5.5 (the post-release review of v0.5.4): the whole script is the function main, called on the last line together
# with `exit`. Bash reads a script file as it runs it, and this one waits for the owner to type `uninstall`; v0.5.4's
# line downloaded it to a file in $TMPDIR, which a full-access agent can write. Now bash has read every line before the
# first command runs, so a change to a file it runs from (an append, or a rewrite of the rest) runs nothing, and a
# truncated download defines nothing and runs nothing. From v0.5.5 the line get.sh prints keeps the download in memory
# (`bash -p -c "$s" uninstall.sh`, so $0 is that word and no file): --help prints its text, never "$0".
# v0.6.0: that line downloads this file as a release asset, not from `main`, and runs it only when the sha256 of what
# bash would run is the one the release signed (get.sh uninstall_line). It hashes `printf "%s\n" "$s"`, so this file
# ends with exactly one newline, holds no NUL byte and starts with `#!` (tests/install/test_uninstall.py checks all
# three). Not `echo "$s"` (the §4.3 review, B1): with POSIXLY_CORRECT set, macOS's /bin/bash -p decodes `\\`, `\0nnn`
# and `\c` in echo, so the hash refused this file and could pass a forged one.
# (The body is not indented, to keep it as it was.)
main() {
# v0.5.5: the system tools only, set before any command. This runs as the owner, outside the sandbox, and with full
# access the agent can write the owner's PATH directories (ADR-012); v0.5.4's PATH block puts ~/.local/bin first, so a
# planted ~/.local/bin/env ran here. get.sh, install.sh and the launcher do the same.
PATH=/usr/bin:/bin:/usr/sbin:/sbin; export PATH
set -euo pipefail
umask 077

say() { printf '%s\n' "$*"; }
die() { printf 'uninstall.sh: %s\n' "$*" >&2; exit 1; }
APPARMOR=0
for a in "$@"; do
  case "$a" in
    --apparmor) APPARMOR=1 ;;
    -h|--help) cat <<'EOF'
uninstall.sh [--apparmor]: stop INIT, unload its service, and move its homes and its commands to the Trash
(nothing is deleted: you empty the Trash yourself, or put things back from it). It lists what it moves and asks first.
It also takes INIT's PATH block out of your shell's startup file.
  --apparmor   Linux: also remove the AppArmor step's root-owned files, with /usr/bin/sudo (it asks first)
Paths (environment, as for install.sh): INIT_ROOT_HOME (default ~/.init-root); INIT_HOME and INIT_BIN_DIR (default: as
the install recorded them). More: docs/guide.md, "Uninstall".
EOF
      exit 0 ;;
    *) die "unknown argument $a (scripts/uninstall.sh [--apparmor])" ;;
  esac
done

PW_HOME="$(/usr/bin/python3 -I -c 'import os,pwd;print(pwd.getpwuid(os.getuid()).pw_dir)')"
HOME="${HOME:-$PW_HOME}"
RH="${INIT_ROOT_HOME:-$HOME/.init-root}"
# INIT_HOME and the launchers' directory as the install recorded them (install.json "init_home", "bin_dir"); an
# install with INIT_BIN_DIR set keeps its init-agent there, and before v0.5.2 this looked only in ~/.local/bin
REC="$(/usr/bin/python3 -I -c 'import json,sys
try:
    j = json.load(open(sys.argv[1]))
    print(j.get("init_home") or ""); print(j.get("bin_dir") or "")
except Exception: print("")' "$RH/install.json")"
IH_REC="$(printf '%s\n' "$REC" | sed -n 1p)"; BIN_REC="$(printf '%s\n' "$REC" | sed -n 2p)"
IH="${INIT_HOME:-${IH_REC:-$HOME/.init}}"
BIN_DIR="${INIT_BIN_DIR:-${BIN_REC:-$HOME/.local/bin}}"
OS="$(uname -s)"
# systemctl --user reaches the user's service manager through XDG_RUNTIME_DIR; a run under `env -i` has none, and
# `disable --now` then failed silently and left the Root running (v0.5.3 review; install.sh does the same).
if [ "$OS" = Linux ]; then XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"; export XDG_RUNTIME_DIR; fi
if [ "$OS" = Darwin ]; then
  TRASH="$HOME/.Trash"
  PLIST="$PW_HOME/Library/LaunchAgents/dev.init.root.plist"
  devno() { stat -f %d "$1"; }
else
  TRASH="${XDG_DATA_HOME:-$HOME/.local/share}/Trash/files"
  PLIST="$PW_HOME/.config/systemd/user/init-root.service" # the systemd user unit init-root install writes
  devno() { stat -c %d "$1"; }
fi
ROOT_BIN="$RH/bin/init-root"
# v0.5.4 (the post-release review of v0.5.3): a command this prints names this install's init-root and its home, as the
# other scripts' rcmd does. init-root finds its home in INIT_ROOT_HOME, else ~/.init-root, never from its own path, so a
# bare `<ROOT_HOME>/bin/init-root panic` on a custom home panicked the main install.
shq() { case "$1" in ''|*[!A-Za-z0-9/._+,:@%=-]*) printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")" ;; *) printf '%s' "$1" ;; esac; }
rcmd() { [ "$RH" = "$PW_HOME/.init-root" ] || printf 'INIT_ROOT_HOME=%s ' "$(shq "$RH")"; printf '%s' "$(shq "$ROOT_BIN")"; [ $# = 0 ] || printf ' %s' "$*"; }
STOP_WAIT_S=60 # how long the zone gets to stop
RENV=(env -i HOME="$PW_HOME" INIT_ROOT_HOME="$RH" PATH=/usr/bin:/bin)

[ -e "$RH" ] || [ -e "$IH" ] || die "nothing to uninstall: neither $RH nor $IH exists"
REAL=0
if [ -f "$PLIST" ] && { grep -qF "<string>$RH</string>" "$PLIST" || grep -qxF "Environment=\"INIT_ROOT_HOME=$RH\"" "$PLIST"; }; then REAL=1; fi

lock_free() { # 0 when no process holds ROOT_HOME/run/root.lock (the Root's flock); checks without waiting
  /usr/bin/python3 -I -c 'import fcntl,os,sys
try: fd = os.open(sys.argv[1], os.O_RDONLY)
except FileNotFoundError: sys.exit(0)
try: fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
except BlockingIOError: sys.exit(1)
sys.exit(0)' "$RH/run/root.lock"
}
instances() {
  "${RENV[@]}" "$ROOT_BIN" status --json 2>/dev/null | /usr/bin/python3 -I -c 'import json,sys
try: v = json.load(sys.stdin); print(len(v.get("instances") or []) if v.get("slot") != "down" else 0)
except Exception: print(0)'
}

# ---------------------------------------------------------------- 1. stop the zone through the Root
if [ -x "$ROOT_BIN" ] && [ -S "$RH/run/owner.sock" ] && ! lock_free; then
  say "stopping INIT (init-root stop) …"
  "${RENV[@]}" "$ROOT_BIN" stop >/dev/null 2>&1 || say "  (init-root stop did not answer)"
  for _ in $(seq 1 $((STOP_WAIT_S * 2))); do [ "$(instances)" = 0 ] && break; sleep 0.5; done
  [ "$(instances)" = 0 ] || die "the zone did not stop within ${STOP_WAIT_S} s; try: $(rcmd panic)"
  say "  the zone is stopped"
fi

# ---------------------------------------------------------------- 2. the service (real install only)
if [ $REAL = 1 ] && [ "$OS" = Darwin ]; then
  say "unloading the launchd service dev.init.root …"
  launchctl bootout "gui/$(id -u)/dev.init.root" 2>/dev/null || true
  for _ in $(seq 1 120); do lock_free && break; sleep 0.5; done
elif [ $REAL = 1 ]; then
  say "stopping and disabling the systemd user service init-root.service …"
  systemctl --user disable --now init-root.service 2>/dev/null || true
  for _ in $(seq 1 120); do lock_free && break; sleep 0.5; done
fi

# ---------------------------------------------------------------- 3. never move a running Root's home
if ! lock_free; then
  pid="$(cat "$RH/run/root.pid" 2>/dev/null || echo '?')"
  die "the Root (pid $pid) is still running without the service. Stop it in its terminal (Ctrl-C), then run uninstall.sh again. Nothing was moved."
fi

# ---------------------------------------------------------------- 4. confirm, then move to the Trash
MOVE=()
for p in "$RH" "$IH"; do [ -e "$p" ] && MOVE+=("$p"); done
ours() { [ -f "$1" ] && [ ! -L "$1" ] && grep -qE '^(INIT_ROOT_HOME_DEFAULT=|INIT_AGENT_SHIM=1$)' "$1"; } # a launcher or the shim
LAUNCHER=0
for c in init-agent init; do
  if ours "$BIN_DIR/$c"; then MOVE+=("$BIN_DIR/$c"); LAUNCHER=1; fi
done
[ $LAUNCHER = 1 ] && [ -f "$BIN_DIR/init-tui" ] && MOVE+=("$BIN_DIR/init-tui")
[ $REAL = 1 ] && MOVE+=("$PLIST")
# v0.5.4 (the v0.5.3 user sessions): the release get.sh unpacked for a fresh install, ~/.local/share/init/<version>/
# (INIT_APP_DIR as for get.sh), stayed behind without a word. It is a download, not owner state: init-root install copies
# the binaries into ROOT_HOME/bin, install.json records the release's version and hashes, not its folder, and an
# upgrade unpacks into ROOT_HOME/cache/upgrade/. So each INIT release unpacked there (a folder named as the VERSION
# inside it, with the bundle's SHA256SUMS and MANIFEST.json) goes to the Trash too, as "init-<version>".
APP="${INIT_APP_DIR:-$HOME/.local/share/init}"
RELEASES=()
for d in "$APP"/*; do
  [ -d "$d" ] && [ ! -L "$d" ] && [ -f "$d/SHA256SUMS" ] && [ -f "$d/MANIFEST.json" ] && [ -f "$d/VERSION" ] \
    && [ "$(cat "$d/VERSION")" = "${d##*/}" ] && { MOVE+=("$d"); RELEASES+=("$d"); }
done
# v0.5.4: the block install.sh adds to the owner's shell startup file to put BIN_DIR on PATH (its path_step). Only that
# block goes, from the files install.sh may have written it to, and only when it names this install's BIN_DIR; a file
# without it is not touched (not even rewritten), and the fish file install.sh created goes when nothing else is left.
PATH_BEGIN="# >>> INIT: the init-agent command on PATH (scripts/uninstall.sh removes this block) >>>"
PATH_END="# <<< INIT: the init-agent command on PATH <<<"
path_blocks() { # list|remove: the startup files holding this install's block (one per line), and with remove, take it out
  # v0.5.4 (the release review): the block's middle line must be exactly one install.sh writes for this BIN_DIR (a
  # substring matched another install's ~/.local/bin2); files are read as bytes, so a startup file that is not UTF-8
  # cannot stop the uninstaller half way; a file that cannot be read or written is named and left as it is.
  /usr/bin/python3 -I - "$1" "$PATH_BEGIN" "$PATH_END" "$BIN_DIR" "$HOME" "${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/init-agent.fish" \
    "${ZDOTDIR:-$HOME}/.zshrc" "$HOME/.bashrc" "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile" <<'PY'
import os, re, sys
mode, begin, end, bindir, home, fish, *rest = sys.argv[1:]
sh = lambda d: re.sub(r'([\\"$`])', r"\\\1", d)      # install.sh path_line: inside double quotes
fq = lambda d: "'" + re.sub(r"([\\'])", r"\\\1", d) + "'"  # fish single quotes
h = home.rstrip("/")
# v0.5.4's block put BIN_DIR first, v0.5.5's puts it last: both are INIT's
lines = set()
for d in [sh(bindir)] + (['$HOME/' + sh(bindir[len(h) + 1:])] if h and bindir.startswith(h + "/") and len(bindir) > len(h) + 1 else []):
    lines |= {'export PATH="%s:$PATH"' % d, 'export PATH="$PATH:%s"' % d}
lines |= {"contains -- %s $PATH; or set -gx PATH %s $PATH" % (fq(bindir), fq(bindir)), "contains -- %s $PATH; or set -gx PATH $PATH %s" % (fq(bindir), fq(bindir))}
blocks = [("%s\n%s\n%s\n" % (begin, l, end)).encode("utf-8", "surrogateescape") for l in lines]
def line_start(data, b):  # where b first starts a line in data, or -1
    i = data.find(b)
    while i > 0 and data[i - 1:i] != b"\n":
        i = data.find(b, i + 1)
    return i
for f in dict.fromkeys([fish] + rest):
    try:
        with open(f, "rb") as fh:
            data = fh.read()
    except FileNotFoundError:
        continue
    except Exception as e:
        print("LEFT\t%s\tcannot read it: %s" % (f, e.__class__.__name__))
        continue
    # v0.6.0: every one of this install's blocks, each at the start of a line: a file can hold v0.5.4's and a later one,
    # and until v0.6.0 the second stayed behind
    left, cut = data, 0
    while True:
        at = [(i, b) for b in blocks for i in [line_start(left, b)] if i >= 0]
        if not at:
            break
        i, b = min(at)
        left, cut = left[:i] + left[i + len(b):], cut + 1
    if not cut:
        continue
    if mode == "list":
        print("HAS\t%s" % f)
        continue
    try:
        if f == fish and not left.strip():
            os.unlink(f)
        else:
            with open(f, "r+b") as fh:  # in place: a startup file that is a link stays one
                fh.write(left)
                fh.truncate()
        print("REMOVED\t%s" % f)
    except Exception as e:
        print("LEFT\t%s\tcannot write it: %s" % (f, e.__class__.__name__))
PY
}
RC_SCAN="$(path_blocks list)"
RC_FILES="$(printf '%s\n' "$RC_SCAN" | sed -n 's/^HAS	//p')"
mkdir -p "$TRASH"
for p in "${MOVE[@]}"; do
  [ "$(devno "$p")" = "$(devno "$TRASH")" ] || die "$p is on another volume than $TRASH; move it to the Trash in your file manager instead"
done
say ""
say "This moves to $TRASH (nothing is deleted):"
for p in "${MOVE[@]}"; do say "  $p"; done
[ ${#RELEASES[@]} = 0 ] || say "(${APP}/<version>: the release get.sh unpacked for the install; get.sh downloads it again.)"
[ -z "$RC_FILES" ] || say "It also takes INIT's PATH block (the lines it added to put $BIN_DIR on PATH) out of: $(printf '%s\n' "$RC_FILES" | tr '\n' ' ')"
say "Your provider key ($RH/keys/providers/) goes with ROOT_HOME. Empty the Trash to delete it for good."
printf 'Type uninstall to continue: '
IFS= read -r answer || answer=""
[ "$answer" = uninstall ] || die "not confirmed; nothing was moved"
STAMP="$(date '+%Y-%m-%d %H.%M.%S')"
for p in "${MOVE[@]}"; do
  base="$(basename "$p")"
  case " ${RELEASES[*]-} " in *" $p "*) base="init-$base"; chmod u+w "$p" ;; esac # read-only: a rename needs it on Linux
  dst="$TRASH/$base $STAMP"
  n=1; while [ -e "$dst" ]; do n=$((n + 1)); dst="$TRASH/$base $STAMP $n"; done
  mv -- "$p" "$dst"
  if [ "$OS" != Darwin ]; then # freedesktop.org Trash: the file manager can restore it from this record
    mkdir -p "$TRASH/../info"
    printf '[Trash Info]\nPath=%s\nDeletionDate=%s\n' "$p" "$(date +%Y-%m-%dT%H:%M:%S)" >"$TRASH/../info/$(basename "$dst").trashinfo"
  fi
  say "  moved $p → $dst"
done
if [ $REAL = 1 ] && [ "$OS" != Darwin ]; then systemctl --user daemon-reload 2>/dev/null || true; fi
[ ${#RELEASES[@]} = 0 ] || rmdir "$APP" 2>/dev/null || true # only when nothing else is left in it
if [ -n "$RC_FILES" ]; then
  path_blocks remove | while IFS="$(printf '\t')" read -r what f why; do
    case "$what" in
      REMOVED) say "  removed INIT's PATH block from $f" ;;
      LEFT) say "  left INIT's PATH block in $f ($why): take out the lines between INIT's two PATH markers (# >>> and # <<<) yourself" ;;
    esac
  done
fi
say "INIT is uninstalled. To undo: move the items back from the Trash. To free the space: empty the Trash."

# ---------------------------------------------------------------- 5. the AppArmor step's files (Linux, root-owned)
HELPERS=/usr/local/lib/init-agent; AA_PROFILE=/etc/apparmor.d/init-agent
if [ "$OS" != Darwin ] && { [ -e "$AA_PROFILE" ] || [ -e "$HELPERS" ]; }; then
  aa_remove() {
    [ -e "$AA_PROFILE" ] && printf '/usr/bin/sudo apparmor_parser -R %s\n/usr/bin/sudo rm -f %s\n' "$AA_PROFILE" "$AA_PROFILE"
    [ -e "$HELPERS" ] && printf '/usr/bin/sudo rm -f %s/unshare %s/bwrap\n/usr/bin/sudo rmdir %s\n' "$HELPERS" "$HELPERS" "$HELPERS"
    return 0
  }
  say ""
  say "The AppArmor step left root-owned files that only root can remove (copies of unshare and bwrap, and the profile"
  say "that lets only them create user namespaces). Other INIT installs of this account would use them too. To remove:"
  say ""
  aa_remove
  say ""
  if [ $APPARMOR = 1 ]; then
    if [ -r /dev/tty ] && [ -w /dev/tty ]; then
      printf 'Run these commands now with sudo? [Y/n] ' >/dev/tty
      IFS= read -r aa </dev/tty || aa=n
      # bash -p (v0.5.5, review B of lane J): a child bash without it runs the file BASH_ENV names and imports exported
      # functions, so the environment could put code before or in place of the commands it runs with sudo
      case "$aa" in ""|y|Y|yes|Yes|YES) aa_remove | /bin/bash -p -e && say "removed" || say "the commands failed; run them yourself" ;; *) say "left in place" ;; esac
    else
      say "(--apparmor asks before it runs sudo, and there is no terminal to ask on: run the commands above yourself)"
    fi
  fi
fi
}
main "$@"; exit
