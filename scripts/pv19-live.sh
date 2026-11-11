#!/bin/bash
# PV-19: live validation on DeepSeek's three surfaces (docs/providers-v2.md §3.10.1; lane record
# build/status/lanes-060/PV19.md). COSTS MONEY, except --mock: deepseek-flash on Chat Completions, Anthropic Messages and
# Responses, through the real body, kernel and a PRODUCTION Root installed from the bundle into a test home. The owner's
# install is never touched (snapshotted before and after: it must not change).
#
# E-H1: the body is CONFINED. The harness's charter sets [sandbox] mode = "workspace", allow_full = false and
# read_home = false; the client is launched with --workspace in a scratch project folder inside the passwd home
# (~/init-pv19-live/project, --mock: ~/init-pv19-mock/project; release-protocol §5.7), created empty here and removed
# by exact path. Before the key is written, `pv19_live.py guard` reads back the installed charter, install.json and the
# kernel config, starts this Root keyless, and refuses unless the Root's own access view (`init-root status --json`
# .access) is workspace_only on that folder (not full, full not allowed, no home read) and its `egress stats` carry the
# two volume bounds. The driver checks the access view again after every Root start, before any line.
#
#   PV19_KEYFILE=<file> scripts/pv19-live.sh --bundle TARBALL [--keep] [--out DIR]     (live, off-peak)
#   scripts/pv19-live.sh --mock --bundle TARBALL [--keep] [--out DIR]                  ($0: the bundle's init-mockllm)
#
# Only the kernel of the test install runs in test mode: the harness appends `[proxy] test_mode = true` and
# `max_request_bytes = 64000` to its kernel/config.toml, and a `[supervise.test_env]` table holding exactly the PV-19
# variables (INIT_TEST_API, INIT_TEST_MAX_TOKENS, and INIT_TEST_FORCE_EPOCH for L5 or INIT_TEST_BAD_REQUEST for L6 only).
# The kernel passes them to the body with INIT_TEST=1. The live Root stays in production mode (no [root] test_mode, a real
# key). Each surface switch rewrites the table and restarts this harness's own Root; the session carries over.
#
# Bounds (the strict figure needs all of them; see PV19.md for the arithmetic):
#   Root (charter):       providers class requests_per_day = 48, bytes_per_day = 6,000,000 (request + response bytes)
#   kernel:               [proxy] max_request_bytes = 64,000 per request
#   body (test mode):     INIT_TEST_MAX_TOKENS = 2048 on every request (64 for L4)
#   Root-metered goal:    /goal "…" usd=0.40
#   harness watchdog:     no new check at >= $0.25 settled, stop at $0.40 or the 48th request; one retry per check at most
# A refusal by any bound ends the run cleanly as PARTIAL (exit 3); nothing raises a bound.
#
# Refusals before anything (exit 2): a test dir that is a symlink, another account's or group/world-writable (G-N3);
# another run holding /private/tmp/pv19-harness.lock (G-N6; a leftover key file is removed right after the lock, G-N4);
# no bundle; a test home over 64 bytes; under 21 GiB free; a live span that crosses 00:00 UTC, where the Root's per-day
# bounds restart (G-H1; no override); inside DeepSeek's peak hours, a CN holiday or make-up workday, or within 15 minutes
# of either, for the next 150 minutes (live; PV19_ALLOW_PEAK=1 overrides this one only); any INIT_TEST* or INIT_FAULT in
# this script's environment; live without PV19_KEYFILE, or a key file that is not exactly one line without CR, space or
# tab; a scratch folder ~/init-pv19-<mode> this harness did not make; an --out that is (or holds) the repository,
# scripts/ or the home folder, or holds a file the harness did not write (G-N5).
# Key hygiene: the key is copied (tr -d '\r\n') into the test Root's keys/providers/deepseek and never printed or read by
# the driver; before the test dir is removed the key may be in exactly that one file of it. That file is removed at exit
# even with --keep (a SIGKILL of this script leaves it, 0600 in a 0700 folder, until the next run removes the test dir).
# Streams: the kernel trace store's raw response bytes, copied to --out only when SSE or JSON and free of the key,
# credential headers, account/org id fields and 401/403 answers. The verdict file is grepped for the key too.
# Owner state (before and after, must not change; metadata only, never contents): ~/.init, ~/.init-root (sealed/
# unlisted), ~/.local/bin, ~/.local/share/init, ~/Library/LaunchAgents, ~/.ssh, the shell startup files and
# ~/.gitconfig, and this repository's `git status --porcelain` (with sizes and mtimes; the harness's own outputs
# excluded). Run it while no other lane writes the repository, or their edits show as a change.
# Verdict: build/status/pv19-live.json (--mock: build/status/pv19-mock.json), written only after every check that can
# fail the run (F-H1: staged in the test dir first; the key grep and the owner diff go into it). G-H2: right after the
# refusals it is a FAIL placeholder (run_not_finished) and an earlier run's verdict and streams move to
# OUT/superseded/<start>/; an early end leaves the placeholder. Exit 0 PASS, 1 FAIL,
# 3 PARTIAL, 2 refused. F-H2: a run starts and ends by stopping a Root its pid file names (only this harness's) and
# refuses while anything naming the test homes is alive. After an abnormal end: /usr/bin/pgrep -fl /private/tmp/pv19/
# Signals go only to the PIDs this script (or its driver) spawned. The test dir is removed (exact path) unless --keep.
set -euo pipefail
umask 077

REPO="$(cd "$(dirname "$0")/.." && pwd -P)"
MOCK=0; KEEP=0; TGZ=""; OUT=""
USAGE="usage: [PV19_KEYFILE=<file>] $0 [--mock] [--keep] --bundle TARBALL [--out DIR]"
while [ $# -gt 0 ]; do
  case "$1" in
    --mock) MOCK=1; shift ;;
    --keep) KEEP=1; shift ;;
    --bundle) TGZ="${2:-}"; shift 2 || { echo "$USAGE" >&2; exit 64; } ;;
    --out) OUT="${2:-}"; shift 2 || { echo "$USAGE" >&2; exit 64; } ;;
    -h|--help) sed -n '2,55p' "$0"; exit 0 ;;
    *) echo "$USAGE" >&2; exit 64 ;;
  esac
done
log() { printf '[pv19 %s] %s\n' "$(date +%H:%M:%S)" "$*"; }
refuse() { log "refused: $*"; exit 2; }
die() { log "FAIL: $*"; exit 1; }
PY=(/usr/bin/python3 -I "$REPO/scripts/pv19_live.py")
if [ $MOCK = 1 ]; then
  D=/private/tmp/pv19-mock; MODE=mock; VERDICT="$REPO/build/status/pv19-mock.json"; OUT="${OUT:-$REPO/build/status/pv19-mock}"
else
  D=/private/tmp/pv19; MODE=live; VERDICT="$REPO/build/status/pv19-live.json"; OUT="${OUT:-$REPO/build/status/pv19}"
fi
H="$D/home"; RH="$D/r"; IH="$D/i"; BIN="$H/.local/bin"
PW_HOME="$(/usr/bin/python3 -I -c 'import os,pwd;print(os.path.realpath(pwd.getpwuid(os.getuid()).pw_dir))')"
WSP="$PW_HOME/init-pv19-$MODE"; WS="$WSP/project"; WS_MARK="$WSP/.pv19-harness"; WS_MADE=0

# ---------------------------------------------------------------- before anything runs in, or deletes from, $D
# G-N3: /private/tmp is writable by every account; $D (and the key's folders) are used only when absent or this user's own
# real folders, neither group- nor world-writable
WHY="$("${PY[@]}" owndir "$D" "$RH" "$RH/keys" "$RH/keys/providers")" || refuse "$WHY: not this harness's test folder; move it away (by exact path)"
# G-N6: one run of this harness at a time, both modes (stale-safe: the holder's pid must be alive as pv19-live.sh)
LOCK=/private/tmp/pv19-harness.lock; LOCKED=0
WHY="$("${PY[@]}" lock "$LOCK" $$)" || refuse "$WHY"
LOCKED=1
unlock() { if [ $LOCKED = 1 ]; then "${PY[@]}" unlock "$LOCK" $$ || true; LOCKED=0; fi; }
trap unlock EXIT
# G-N4: a key file an earlier run left (a SIGKILL) is removed before any refusal below can end this start (G-N3: walked
# by descriptor, no symlink followed, each folder this user's own)
KR="$("${PY[@]}" rmkey "$D")" || refuse "$KR"

# ---------------------------------------------------------------- refusals (nothing spent, nothing written)
[ -n "$TGZ" ] && [ -f "$TGZ" ] || refuse "no bundle (--bundle TARBALL; scripts/bundle.sh builds it)"
TGZ="$(cd "$(dirname "$TGZ")" && pwd -P)/$(basename "$TGZ")"
NAME="$(basename "$TGZ" .tar.gz)"
[ ${#RH} -le 64 ] && [ ${#IH} -le 64 ] || refuse "test homes exceed 64 bytes ($RH)"
BAD_ENV="$( { env | grep -oE '^(INIT_TEST[A-Za-z0-9_]*|INIT_FAULT)=' || true; } | tr -d '=' | tr '\n' ' ')"
[ -z "$BAD_ENV" ] || refuse "this script's environment has $BAD_ENV(unset them: the test Root and its kernel must not inherit any)"
FREE_GIB="$(df -g / | awk 'NR==2 {print $4}')"
[ "${FREE_GIB:-0}" -ge 21 ] || refuse "only ${FREE_GIB} GiB free; keep at least 21"
KEYFILE=
if [ $MOCK = 0 ]; then
  KEYFILE="${PV19_KEYFILE:-}"
  [ -n "$KEYFILE" ] && [ -f "$KEYFILE" ] && [ -s "$KEYFILE" ] || refuse "live needs PV19_KEYFILE=<a file holding the DeepSeek key>"
  # the key grep uses the file as its pattern list: an empty line would match every file (nothing is printed here)
  ! grep -qx '' "$KEYFILE" || refuse "PV19_KEYFILE has an empty line; keep only the key on one line"
  # E-N11: the grep below uses the file's line as its pattern and the install strips CR/LF: a CR, a space or a tab, or a
  # second line, would make the two differ (no hit after the money is spent, or 401s). Nothing is printed here.
  [ "$(grep -c '' "$KEYFILE")" = 1 ] || refuse "PV19_KEYFILE must hold exactly one line (the key)"
  ! LC_ALL=C grep -q "$(printf '[\r \t]')" "$KEYFILE" || refuse "PV19_KEYFILE has a CR, a space or a tab; keep only the key"
  # G-H1: the Root's per-day bounds (48 requests, 6 MB) restart at 00:00 UTC, so a run may not cross it; no override
  WHY="$("${PY[@]}" day 150)" || refuse "$WHY; start between 00:15 and 21:15 UTC (the run and its margins inside one UTC day; this check has no override)"
  if [ "${PV19_ALLOW_PEAK:-0}" != 1 ]; then
    WHY="$("${PY[@]}" peak "$REPO/root/catalog/models.toml" 150)" || refuse "$WHY (run off-peak, or PV19_ALLOW_PEAK=1)"
  else
    log "PV19_ALLOW_PEAK=1: peak-hour pricing accepted"
  fi
  log "LIVE: DeepSeek, three surfaces; bounds: 48 requests, 6 MB/day, 64,000 B/request, max_tokens 2048, goal \$0.40, watchdog \$0.25/\$0.40"
fi

[ ! -e "$WSP" ] || [ -f "$WS_MARK" ] || refuse "$WSP exists and is not this harness's scratch folder (no .pv19-harness); move it away"
# G-N5: --out takes only the harness's own files: never the repository, scripts/, the home folder or a parent of one,
# and never a folder holding a file the harness did not write (its manifest .pv19-written names each one)
R="$("${PY[@]}" outcheck "$OUT" "$REPO" "$PW_HOME")" || refuse "$R"
OUT="$R"

# ---------------------------------------------------------------- the owner's state, before (metadata only)
REL_OUT="${OUT#"$REPO"/}"; REL_VERDICT="${VERDICT#"$REPO"/}"
snap() { "${PY[@]}" snap "$PW_HOME" "$REPO" "$REL_OUT" "$REL_VERDICT"; }
MOCK_PID=
# F-H2: the Root named by $D/root.pid, only while that pid's command line names $RH/bin/init-root (`init-root stop`,
# TERM, KILL); never fails the script (F-N8: a dead pid or a non-zero stop must not end it before its own message)
stop_pidfile() { "${PY[@]}" reap "$D" "$PW_HOME" || true; }
LEFTOVER_CHECK="/usr/bin/pgrep -fl $D/"
cleanup() {
  set +e
  [ -z "$MOCK_PID" ] || kill -TERM "$MOCK_PID" 2>/dev/null # our own child
  # E-N8: the key never outlives the run, --keep or not (G-N3: only in this user's own folders, no symlink followed)
  "${PY[@]}" rmkey "$D" >/dev/null || log "WARNING: $D is not this user's own folder; nothing in it was removed"
  if ! "${PY[@]}" reap "$D" "$PW_HOME" --check; then
    # F-H2: never remove the pid file and homes from under a live process tree: the next run must find it
    log "WARNING: processes of this run are still alive (above); $D is kept. Check: $LEFTOVER_CHECK"
    KEEP=1
  fi
  wait 2>/dev/null
  if [ $KEEP = 0 ] && [ -e "$D" ] && "${PY[@]}" owndir "$D" >/dev/null; then chmod -R u+w "$D" 2>/dev/null; rm -rf -- "$D"; fi
  # the scratch workspace: ours (made this run, or a leftover with our marker), by exact path
  if [ $KEEP = 0 ] && [ $WS_MADE = 1 ] && [ -f "$WS_MARK" ]; then chmod -R u+w "$WSP" 2>/dev/null; rm -rf -- "$WSP"; fi
  if [ $KEEP = 1 ] && [ $WS_MADE = 1 ]; then log "kept: $D and $WSP (remove both by exact path)"; fi
  unlock
}
# F-H2, before anything else: a Root an earlier run left (its pid file) is stopped, and nothing naming the test homes
# (nor another instance's driver of $D, G-N6) may still be alive; the leftover key file was removed above
if ! "${PY[@]}" reap "$D" "$PW_HOME" --check; then
  refuse "processes of an earlier run of this harness are still alive (above; they name $RH or $IH, or drive $D): stop them, then run again. Check: $LEFTOVER_CHECK"
fi
# G-H2: from here until `finish`, the published verdict is a FAIL placeholder (run_not_finished), and an earlier run's
# verdict and streams are set aside under $OUT/superseded/: whatever ends this run, nothing published is better than it
"${PY[@]}" begin "$OUT" "$VERDICT" "$MODE" || die "could not set the placeholder verdict at $VERDICT"
trap cleanup EXIT
# G-N3 at the point of use: $D may have appeared since the first check; it is removed only when this user's own, and made
# anew with a plain mkdir (which fails if another account made it in between)
if [ -e "$D" ]; then WHY="$("${PY[@]}" owndir "$D")" || die "$WHY"; chmod -R u+w "$D"; rm -rf -- "$D"; fi
mkdir -m 700 "$D"
mkdir -p "$H" "$D/tmp" "$D/mock"
snap >"$D/owner-before.txt"
# ---------------------------------------------------------------- the scratch workspace (E-H1; inside the passwd home)
if [ -e "$WSP" ]; then chmod -R u+w "$WSP"; rm -rf -- "$WSP"; fi # carries our marker (checked above)
mkdir -m 700 "$WSP"; WS_MADE=1
: >"$WS_MARK"
mkdir -m 700 "$WS"
WS="$(cd "$WS" && pwd -P)"
[ "$WS" = "$PW_HOME/init-pv19-$MODE/project" ] || die "the scratch workspace resolved to $WS"

# ---------------------------------------------------------------- the charter (and, for --mock, the mock upstream)
/usr/bin/tar -xzf "$TGZ" -C "$D" "$NAME/assets/charter-template.toml" "$NAME/assets/CONSTITUTION.md"
PORT=-
if [ $MOCK = 1 ]; then
  /usr/bin/tar -xzf "$TGZ" -C "$D" "$NAME/init-mockllm"
  mv "$D/$NAME/init-mockllm" "$D/init-mockllm"
  NONCE="$(/usr/bin/python3 -I -c 'import secrets; print(secrets.token_hex(6))')"
  "${PY[@]}" mock-script "$NONCE" "$D/pv19.mock.jsonl"
  "$D/init-mockllm" --mode upstream --listen 127.0.0.1:0 --strict deepseek --simulate-cache --port-file "$D/mock.port" \
    --script "$D/pv19.mock.jsonl" --record-dir "$D/mock" >"$D/mock.out" 2>&1 &
  MOCK_PID=$!
  for _ in $(seq 1 100); do [ -s "$D/mock.port" ] && break; sleep 0.1; done
  PORT="$(tr -d '\n' <"$D/mock.port")"
  [ -n "$PORT" ] || die "the mock did not start ($(tail -3 "$D/mock.out"))"
  log "mock upstream on 127.0.0.1:$PORT (pid $MOCK_PID)"
  export PV19_NONCE="$NONCE"
fi
"${PY[@]}" charter "$MODE" "$D/$NAME/assets/charter-template.toml" "$D/$NAME/assets/CONSTITUTION.md" "$PORT" "$D/charter.toml"
if [ $MOCK = 0 ] && grep -q 'test_mode' "$D/charter.toml"; then die "the live charter has test_mode"; fi

# ---------------------------------------------------------------- install (no Rust, no service, our charter)
set +e
env -i HOME="$H" PATH=/usr/bin:/bin:/usr/sbin:/sbin TMPDIR="$D/tmp/" LANG=en_US.UTF-8 INIT_ROOT_HOME="$RH" INIT_HOME="$IH" \
  RUSTUP_HOME="$H/.rustup" CARGO_HOME="$H/.cargo" \
  /bin/sh "$REPO/scripts/get.sh" --from "$TGZ" --no-modify-path --no-rust -- --no-service --charter "$D/charter.toml" \
  >"$D/get.log" 2>&1 </dev/null
GRC=$?
set -e
[ $GRC = 0 ] || { tail -40 "$D/get.log"; die "get.sh (exit $GRC)"; }
[ -x "$BIN/init-agent" ] || die "no $BIN/init-agent"
cmp -s "$D/charter.toml" "$RH/charter.toml" || die "the installed charter is not the harness's"
if [ $MOCK = 0 ] && grep -q '^\[root\]' "$RH/charter.toml"; then die "the live Root has a [root] table (test_mode)"; fi
# E-H1, the review's three lines (the guard below reads them back by table, with the bounds)
grep -q '^mode = "workspace"' "$RH/charter.toml" && grep -q '^allow_full = false' "$RH/charter.toml" \
  && grep -q '^read_home = false' "$RH/charter.toml" || die "the installed charter does not confine the body"
cp "$IH/kernel/config.toml" "$IH/kernel/config.toml.pv19-base"
log "installed into $D (charter: workspace mode, no full access, no home reads; requests_per_day 48, bytes_per_day 6,000,000, three DeepSeek surfaces, catalog-priced)"

# ---------------------------------------------------------------- the guard (E-H1), BEFORE the key is written anywhere
set +e
env -i HOME="$H" PATH=/usr/bin:/bin LANG=en_US.UTF-8 PV19_PW_HOME="$PW_HOME" PV19_WORKSPACE="$WS" \
  "${PY[@]}" guard --mode "$MODE" "$D" "$D/guard.json" 2>"$D/guard.err"
GDRC=$?
set -e
stop_pidfile
[ $GDRC = 0 ] || { cat "$D/guard.err"; die "the confinement guard refused (exit $GDRC; $D/guard.json); no key was written"; }
log "guard: the Root reports access workspace_only on $WS (no full access, no home read); egress bounds 48 requests, 6,000,000 bytes"

# ---------------------------------------------------------------- the key (harness only)
if [ $MOCK = 0 ]; then
  (umask 077; tr -d '\r\n' <"$KEYFILE" >"$RH/keys/providers/deepseek")
  KEYGREP="$KEYFILE"
else
  (umask 077; printf 'test-pv19-mock-key' >"$RH/keys/providers/deepseek")
  printf 'test-pv19-mock-key' >"$D/mock.key"; KEYGREP="$D/mock.key"
fi

# ---------------------------------------------------------------- the run (the driver starts and stops our Root)
set +e
env -i HOME="$H" PATH=/usr/bin:/bin LANG=en_US.UTF-8 PV19_PW_HOME="$PW_HOME" PV19_WORKSPACE="$WS" \
  ${PV19_NONCE:+PV19_NONCE="$PV19_NONCE"} "${PY[@]}" run --mode "$MODE" "$D" "$D/evidence.json"
RRC=$?
set -e
stop_pidfile
[ -z "$MOCK_PID" ] || { kill -TERM "$MOCK_PID" 2>/dev/null || true; wait "$MOCK_PID" 2>/dev/null || true; MOCK_PID=; }
[ $RRC = 0 ] && [ -f "$D/evidence.json" ] || die "the driver failed (exit $RRC; $D/pv19.log)"

# ---------------------------------------------------------------- key hygiene, the post checks, then the verdict
# F-H1: everything that can still fail the run is checked BEFORE anything reaches the repository. The verdict and the
# clean streams are staged in the test dir ($D/verdict.json, $D/out/); `finish` writes the verdict to $VERDICT with the
# post checks in it (a failed one makes it FAIL) and only then copies the staged streams to $OUT.
# names only: every file of the test dir that holds the key (the mock key file itself is not a finding)
{ grep -rlF -f "$KEYGREP" "$D" 2>/dev/null | sed "s|^$D/||" | grep -vx 'mock.key'
  grep -rlF -f "$KEYGREP" "$WSP" 2>/dev/null | sed "s|^$WSP/|workspace/|"; } >"$D/keyhits.txt" || true
set +e
"${PY[@]}" verdict "$D" "$D/evidence.json" "$D/keyhits.txt" "$D/out" "$D/verdict.json" "$TGZ" "${PV19_ALLOW_PEAK:-0}"
# the staged verdict and streams, grepped for the key (E-N9, F-H1 b; names only)
{ grep -rlF -f "$KEYGREP" "$D/out" 2>/dev/null; grep -lF -f "$KEYGREP" "$D/verdict.json" 2>/dev/null; } | sed "s|^$D/||" >"$D/posthits.txt"
# the owner's state, after: the harness's own outputs ($OUT, $VERDICT) are not written yet, and are excluded by exact path
snap >"$D/owner-after.txt"
diff -u "$D/owner-before.txt" "$D/owner-after.txt" >"$D/owner.diff"
ORC=$?
[ $ORC = 0 ] || { head -20 "$D/owner.diff"; log "FAIL: the owner's state changed ($D/owner.diff)"; }
mkdir -p "$OUT"
"${PY[@]}" finish "$D" "$OUT" "$VERDICT" "$D/posthits.txt" "$ORC"
VRC=$?
set -e
# the last line of defence: nothing holding the key is left under the repository (deleted by name, the verdict FAILs)
LEAK="$( { grep -rlF -f "$KEYGREP" "$OUT" 2>/dev/null; grep -lF -f "$KEYGREP" "$VERDICT" 2>/dev/null; } || true)"
if [ -n "$LEAK" ]; then
  # G-N5: only the verdict and the files this run wrote under $OUT (its manifest) are deleted; any other is named, kept
  printf '%s\n' "$LEAK" >"$D/leaks.txt"
  "${PY[@]}" drop-leaks "$OUT" "$VERDICT" "$D/leaks.txt" || true
  "${PY[@]}" mark-fail "$VERDICT" "key_reached_the_repository"
  die "the key reached $OUT or $VERDICT (the files above; $VERDICT says FAIL)"
fi
[ $ORC = 0 ] || die "the owner's state changed; $VERDICT says FAIL"
log "owner state unchanged (metadata): ~/.init, ~/.init-root (sealed/ unlisted), ~/.local/bin, ~/.local/share/init, ~/Library/LaunchAgents, ~/.ssh, rc files, ~/.gitconfig, the repository's git status"
exit $VRC
