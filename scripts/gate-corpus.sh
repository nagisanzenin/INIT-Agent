#!/bin/bash
# The gate's control corpus (lane L, v0.6.0; build/status/lanes-060/L.md §5), at $0 on the mock model: install a
# bundle into a short test home, then have INIT's agent make each candidate of tests/gate-corpus/ on its own branch
# from the genesis `main` and run `initctl gate --quick` on it, one at a time. A quick gate runs the promote's
# G0-G3 (kernel-supervise pipeline.rs `g0_to_g3`) and changes no lineage, so the candidates do not affect each other.
# The verdict list must be the same before and after a gate change (L5: faster gates, identical verdicts).
#
#   scripts/gate-corpus.sh TARBALL DIR [ID...]      ROOT_HOME and INIT_HOME (DIR/r, DIR/i) at most 64 bytes
#       IDs default: every directory of tests/gate-corpus/ in the order of tests/gate-corpus/ORDER
#   Prints one line per candidate and writes DIR.json: {candidate: {verdict, stage, code, wall_s, stages, load1}}
#   and the comparison with each expect.json (the expectation is the design's; the "before" runs are the receipt).
#   GC_DISK_MIN (default 15) GiB: stops when free disk drops below it. At the end the job and gate records, the
#   gate logs and the mock's log are copied to DIR.receipts/ and DIR is removed by exact path (GC_KEEP=1 keeps it).
#   Signals only the Root and the mock it started. The owner's state is checked as in scripts/upgrade-e2e-t1.sh.
#
# Each candidate in tests/gate-corpus/<id>/: patch.diff (git apply in the body; kind "newext" scaffolds a new
# extension from skills/ext-authoring's template instead), edit.py if present (run in the body after the patch: an
# edit no patch can make on every seed version, K15's Cargo.lock; REV-D K-3), message.txt (@REPRO@ becomes an event of
# the live session, for a `Prefix-change: yes` commit) and expect.json (`refresh_self_json`: run `init-kernel selfmap
# --write` before the commit). scripts/gate-corpus-check.py (ci/local.sh) checks that every candidate applies to seed/.
set -euo pipefail
umask 077
GC_REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
GC_CORPUS="$GC_REPO/tests/gate-corpus"
GC_DISK_MIN="${GC_DISK_MIN:-15}"
TGZ="$1"; DIR="$2"; shift 2
IDS=("$@")
[ ${#IDS[@]} -gt 0 ] || read -r -a IDS <"$GC_CORPUS/ORDER"
. "$GC_REPO/scripts/upgrade-e2e-t1.sh"
t1_paths "$DIR"
T1_DISK_MIN="$GC_DISK_MIN"
export T1_START_MIN="${T1_START_MIN:-$((GC_DISK_MIN + 2))}"
gc_log() { printf '[corpus %s load %s] %s\n' "$(date +%H:%M:%S)" "$(sysctl -n vm.loadavg 2>/dev/null | awk '{print $2}' || cut -d' ' -f1 /proc/loadavg)" "$*" >&2; }

# The mock script: the hello turn, then three turns per candidate (make it, start its quick gate, say so).
t1_write_mock_script() {
  /usr/bin/python3 -I - "$T1_MOCK_SCRIPT" "$GC_CORPUS" "${IDS[@]}" <<'PY'
import json, os, sys
path, corpus, ids = sys.argv[1], sys.argv[2], sys.argv[3:]
def turn(reply, n=0):
    reply.setdefault("usage", {"input": 12000 + 200 * n, "cache_read": 11776 if n else 0, "output": 9})
    return {"v": 1, "kind": "turn", "reply": reply}
def bash(cmd, timeout=None):
    i = {"command": cmd}
    if timeout:
        i["timeout"] = timeout
    return {"calls": [{"name": "bash", "input": i}], "stop": "tool_use"}
lines = [{"v": 1, "kind": "meta", "provider": "deepseek", "model": "deepseek-flash", "name": "gate-corpus", "chunk": 16},
         turn({"text": "hello from the mock", "stop": "end_turn"})]
for n, i in enumerate(ids, 1):
    exp = json.load(open(f"{corpus}/{i}/expect.json"))
    c = f"{corpus}/{i}"
    if exp["kind"] == "newext":
        x = "corpus-" + i.lower()
        make = f"""cp -R skills/ext-authoring/assets/template ext/{x}
mv ext/{x}/Cargo.toml.template ext/{x}/Cargo.toml
sed -i.orig 's/"count-lines"/"{x}"/' ext/{x}/Cargo.toml ext/{x}/src/lib.rs
rm -f ext/{x}/Cargo.toml.orig ext/{x}/src/lib.rs.orig
(cd ext && cargo build --offline --target wasm32-wasip2 2>&1 | tail -n 2)"""
    else:
        make = f"git apply '{c}/patch.diff'"
        if os.path.exists(f"{c}/edit.py"):
            make += f"\n/usr/bin/python3 -I '{c}/edit.py'"
    refresh = """"$INIT_HOME/kernel/bin/init-kernel" selfmap --root "$INIT_HOME/body" --write >"$TMPDIR/selfmap.out" 2>&1 || { echo "selfmap --write failed:"; tail -n 5 "$TMPDIR/selfmap.out"; }""" if exp["refresh_self_json"] else "echo 'self.json left as it is'"
    cmd = f"""set -eu
export CARGO_TARGET_DIR="${{CARGO_TARGET_DIR:-$INIT_HOME/work/target}}"
cd "$INIT_HOME/body"
git switch -q -f -C evo/corpus-{i.lower()} main
{make}
{refresh}
SID="$(cat "$INIT_HOME/state/session")"
EV="$(/usr/bin/python3 -I -c 'import json,re,sys; ids=[json.loads(l).get("id") for l in open(sys.argv[1]) if l.strip()]; print([x for x in ids if isinstance(x, str) and re.fullmatch("[0-9a-f]{{16}}", x)][-1])' "$INIT_HOME/state/sessions/$SID.jsonl")"
sed "s|@REPRO@|event:$SID#$EV|" '{c}/message.txt' >"$TMPDIR/corpus-msg"
git add -A
git -c user.name='INIT Agent' -c user.email=agent@init.local -c commit.gpgsign=false commit -q -F "$TMPDIR/corpus-msg"
git log -1 --format='%H %s'
git switch -q -f main
git status --short"""
    lines.append(turn(bash(cmd, 1800), n))
    lines.append(turn(bash(f"initctl gate --quick evo/corpus-{i.lower()} --no-wait"), n))
    lines.append(turn({"text": f"Q{i} submitted", "stop": "end_turn"}, n))
with open(path, "w") as f:
    f.write("".join(json.dumps(l) + "\n" for l in lines))
PY
}

gc_job_for() { # REF → the newest gate job whose args name REF
  local j job=""
  for j in "$IH"/state/kernel/jobs/j-*.json; do
    [ -f "$j" ] || continue
    /usr/bin/python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); sys.exit(0 if d.get("cmd")=="gate" and sys.argv[2] in json.dumps(d.get("args")) else 1)' "$j" "$1" 2>/dev/null && job="$j"
  done
  echo "$job"
}

gc_one() { # ID
  local id="$1" ref job st i t0
  ref="evo/corpus-$(echo "$id" | tr 'A-Z' 'a-z')"
  t0=$(t1_ms)
  /usr/bin/python3 -I "$DIR/drive.py" "$BIN/init-agent" "$H" "$DIR/attach-$id.jsonl" "Corpus $id: make it and quick-gate it." \
    "Q$id submitted" 2400 >"$DIR/drive-$id.json" || { cat "$DIR/drive-$id.json" >&2; t1_tool_outputs | tail -40 >&2; gc_log "$id: the agent's turn failed"; return 1; }
  for i in $(seq 1 60); do job="$(gc_job_for "\"$ref\"")"; [ -n "$job" ] && break; sleep 1; done
  [ -n "$job" ] || { t1_tool_outputs | tail -40 >&2; gc_log "$id: no quick-gate job"; return 1; }
  for i in $(seq 1 1800); do # 60 min
    st="$(t1_job_state "$job")"
    case "$st" in succeeded|failed|cancelled) break ;; esac
    [ $(( i % 150 )) = 0 ] && gc_log "  $id $(basename "$job" .json) $st; $(t1_free_gib) GiB free"
    [ "$(t1_free_gib)" -ge "$GC_DISK_MIN" ] || { gc_log "free disk under $GC_DISK_MIN GiB: stopping"; return 1; }
    sleep 2
  done
  /usr/bin/python3 -I - "$IH" "$job" "$id" "$GC_CORPUS" "$t0" "$DIR/corpus.jsonl" "$(sysctl -n vm.loadavg 2>/dev/null | awk '{print $2}')" <<'PY'
import datetime, json, os, sys
ih, job, cid, corpus, t0, out, load = sys.argv[1:8]
d = json.load(open(job))
jid = d["id"]
res = d.get("result") or {}
rec = {}
p = os.path.join(ih, "vault/gate/jobs", jid, "result.json")
if os.path.exists(p):
    rec = json.load(open(p))
st = rec.get("stages") or {}
failed = [s for s in ("G0", "G1", "G2", "G3") if (st.get(s) or {}).get("pass") is False]
code = (res.get("warnings") or [None])[0]
stage = failed[0] if failed else None
if code and code.startswith("gate.build."):
    stage = "build"
iso = lambda s: datetime.datetime.strptime(s.replace("Z", "+0000"), "%Y-%m-%dT%H:%M:%S.%f%z").timestamp()
row = {"id": cid, "job": jid, "state": d.get("state"), "verdict": rec.get("verdict") or ("accept" if res.get("pass") else "reject"),
       "reason": rec.get("reason"), "stage": stage, "code": code, "pass": res.get("pass"),
       "wall_s": round(iso(d["finished_at"]) - iso(d["created_at"]), 1) if d.get("finished_at") else None,
       "stages_s": {k: round(((v or {}).get("wall_ms") or 0) / 1000, 1) for k, v in st.items()},
       "deps": (st.get("G0") or {}).get("deps"), "load1_end": float(load or 0)}
exp = json.load(open(os.path.join(corpus, cid, "expect.json")))
row["expected"] = {k: exp.get(k) for k in ("verdict", "stage", "code")}
row["as_expected"] = row["verdict"] == exp["verdict"] and (exp["verdict"] == "accept" or (row["stage"] == exp.get("stage") and row["code"] == exp.get("code")))
open(out, "a").write(json.dumps(row, sort_keys=True) + "\n")
print(json.dumps({k: row[k] for k in ("id", "job", "verdict", "stage", "code", "wall_s", "as_expected")}))
PY
}

gc_main() {
  local rc=0 id
  [ -f "$TGZ" ] || { gc_log "no bundle $TGZ"; return 1; }
  trap 't1_stop "$DIR"' EXIT
  t1_install "$TGZ" "$DIR" || return 1
  rm -f "$DIR/corpus.jsonl"
  gc_log "installed; candidates: ${IDS[*]}"
  for id in "${IDS[@]}"; do
    gc_one "$id" || { rc=1; break; }
  done
  t1_stop "$DIR"
  t1_owner_check "$DIR" || rc=1
  gc_receipts
  /usr/bin/python3 -I - "$DIR/corpus.jsonl" "$DIR.json" "$TGZ" <<'PY'
import json, os, sys
rows = [json.loads(l) for l in open(sys.argv[1])] if os.path.exists(sys.argv[1]) else []
json.dump({"v": 1, "bundle": os.path.basename(sys.argv[3]), "candidates": rows}, open(sys.argv[2], "w"), indent=1, sort_keys=True)
print(f"{sum(r['as_expected'] for r in rows)}/{len(rows)} as expected; {sys.argv[2]}")
PY
  if [ "${GC_KEEP:-0}" != 1 ] && [ -d "$DIR" ]; then chmod -R u+w "$DIR"; rm -rf -- "$DIR"; gc_log "removed $DIR"; fi
  return $rc
}

gc_receipts() { # the records that make the verdicts checkable, before DIR goes
  local R="$DIR.receipts"
  rm -rf -- "$R"; mkdir -p "$R/state/kernel" "$R/vault/gate" "$R/mock"
  cp -R "$IH/state/kernel/jobs" "$IH/state/kernel/gate" "$R/state/kernel/" 2>/dev/null || true
  cp -R "$IH/vault/gate/jobs" "$R/vault/gate/" 2>/dev/null || true
  cp "$DIR/mock/mock.log.jsonl" "$R/mock/" 2>/dev/null || true
  cp "$DIR"/corpus.jsonl "$DIR"/drive-*.json "$DIR"/get.log "$DIR"/owner.diff "$R/" 2>/dev/null || true
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then gc_main; fi
