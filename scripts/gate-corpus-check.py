#!/usr/bin/env python3
"""Every candidate of the gate's control corpus still applies to the seed in this tree (lane KSFIX, REV-D K-3).

scripts/gate-corpus.sh runs `git apply <id>/patch.diff` in the body under `set -e`: a patch that no longer applies
stops the agent's turn before its commit, the quick gate then gates an unchanged tree, and the corpus reports a verdict
that says nothing about the candidate (K15 against the v0.6.0 seed, found by review). Checked here, with no cargo,
against the body as the release ships it (scripts/slice1/seedpack.py `--kind repo`): seed/'s files, its
`.cargo/config.toml` pointing at `vendor` instead of `../vendor`, and the repo's vendor/ (the seed's is cut from it):
  - each `tests/gate-corpus/<id>/patch.diff` passes `git apply --check` (the files it changes, copied into a scratch
    directory; the files it creates must not exist yet);
  - a candidate's `edit.py` (run after the patch, in the body) succeeds on the patched copy of seed/'s Cargo.toml and
    Cargo.lock, twice (it must be idempotent), and leaves the lock's packages and every dependency list sorted, as
    cargo writes them;
  - a candidate whose verdict depends on the seed's size (K12, K13: `budget.tokens` of self.json against a constant T)
    is calibrated to the seed in this tree, by the rule its expect.json states in "calibration": "tokens" = seed/
    self.json's `budget.tokens` + "delta" (the candidate's own tokens, measured), "T" = "tokens" + "margin", and T is
    the one 6+ digit number patch.diff adds. A seed re-blessed without the corpus fails here, not in a corpus run.
Exits 1 and names each failure. Usage: scripts/gate-corpus-check.py (from anywhere; ci/local.sh runs it)."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CORPUS = os.path.join(REPO, "tests", "gate-corpus")


def patch_files(patch):
    """(path, created) for each file of a git patch."""
    out = []
    for block in open(patch).read().split("diff --git ")[1:]:
        head, _, rest = block.partition("\n")
        meta = rest.split("\n@@", 1)[0]
        out.append((head.split(" b/", 1)[1].strip(), "\nnew file mode" in "\n" + meta))
    return out


def body_file(path):
    """A file of the shipped body: seed/'s (vendor/ from the repo), with seedpack's one rewrite."""
    src = os.path.join(REPO, path) if path.startswith("vendor/") else os.path.join(REPO, "seed", path)
    if not os.path.isfile(src):
        return None
    data = open(src, "rb").read()
    if path == ".cargo/config.toml":
        data = data.replace(b'directory = "../vendor"', b'directory = "vendor"')
    return data


def lock_sorted(text):
    """Problems with the order cargo writes a lock in: packages by name, each dependency list by name."""
    bad = []
    pkgs = text.split("\n[[package]]\n")[1:]
    names = [p.split("\n", 1)[0] for p in pkgs]
    if names != sorted(names):
        bad.append("[[package]] blocks out of order")
    for p in pkgs:
        lines = p.split("\n")
        if "dependencies = [" in lines:
            i = lines.index("dependencies = [")
            # by name: cargo orders two versions of one crate by version, not as text
            deps = [x.strip(' ",').split(" ")[0] for x in lines[i + 1:lines.index("]", i)]]
            if deps != sorted(deps):
                bad.append(f"dependencies of {lines[0]} out of order")
    return bad


def calibration_fails(corpus, seed_tokens):
    """Each seed-dependent constant against seed_tokens (seed/self.json's budget.tokens), by its expect.json's rule."""
    fails = []
    for cid in sorted(os.listdir(corpus)):
        e = os.path.join(corpus, cid, "expect.json")
        if not os.path.isfile(e):
            continue
        exp = json.load(open(e))
        if "T" not in exp and "tokens" not in exp:
            continue
        cal = exp.get("calibration") or {}
        if not all(isinstance(cal.get(k), int) for k in ("delta", "margin")):
            fails.append(f"{cid}: expect.json has T/tokens but no \"calibration\": {{\"delta\", \"margin\"}}")
            continue
        tokens = seed_tokens + cal["delta"]
        t = tokens + cal["margin"]
        added = "".join(l for l in open(os.path.join(corpus, cid, "patch.diff")) if l.startswith("+") and not l.startswith("+++"))
        consts = sorted(set(int(n) for n in re.findall(r"(?<![0-9A-Za-z_])\d{6,}(?![0-9])", added)))
        if exp.get("tokens") != tokens or exp.get("T") != t or consts != [t]:
            fails.append(
                f"{cid}: calibrated to another seed: expect.json tokens {exp.get('tokens')}, T {exp.get('T')}, patch.diff "
                f"constant {consts}; seed/self.json budget.tokens {seed_tokens} + delta {cal['delta']} = {tokens}, "
                f"T = {tokens} + margin {cal['margin']} = {t}. Recalibrate: \"tokens\": {tokens} and \"T\": {t} in "
                f"tests/gate-corpus/{cid}/expect.json and the constant in its patch.diff = {t} (if the patch itself "
                f"changed, re-measure delta: the candidate's `init-kernel selfmap --write` count minus the seed's)")
    return fails


def main():
    seed_tokens = json.load(open(os.path.join(REPO, "seed", "self.json")))["budget"]["tokens"]
    fails = calibration_fails(CORPUS, seed_tokens)
    for cid in sorted(os.listdir(CORPUS)):
        d = os.path.join(CORPUS, cid)
        patch = os.path.join(d, "patch.diff")
        if not os.path.isfile(patch):
            continue
        edit = os.path.join(d, "edit.py")
        with tempfile.TemporaryDirectory(prefix="gate-corpus-check.") as t:
            need = patch_files(patch)
            if os.path.isfile(edit):
                need += [("Cargo.toml", False), ("Cargo.lock", False)]
            bad = []
            for path, created in need:
                data = body_file(path)
                if created:
                    if data is not None:
                        bad.append(f"patch.diff creates {path}, which the seed has")
                    continue
                if data is None:
                    bad.append(f"patch.diff changes {path}, which the seed lacks")
                    continue
                os.makedirs(os.path.dirname(os.path.join(t, path)), exist_ok=True)
                with open(os.path.join(t, path), "wb") as f:
                    f.write(data)
            if bad:
                fails.extend(f"{cid}: {b}" for b in bad)
                continue
            steps = [["git", "apply", "--check", patch]]
            if os.path.isfile(edit):
                steps += [["git", "apply", patch], [sys.executable, "-I", edit], [sys.executable, "-I", edit]]
            for cmd in steps:
                r = subprocess.run(cmd, cwd=t, capture_output=True, text=True)
                if r.returncode != 0:
                    what = " ".join(os.path.basename(c) for c in cmd)
                    fails.append(f"{cid}: `{what}` failed on the shipped seed: {(r.stderr or r.stdout).strip()}")
                    break
            else:
                if os.path.isfile(edit):
                    lock = open(os.path.join(t, "Cargo.lock")).read()
                    fails.extend(f"{cid}: edit.py: {b}" for b in lock_sorted(lock))
    for f in fails:
        print(f"gate corpus: {f}", file=sys.stderr)
    if fails:
        return 1
    print("ok: every gate-corpus candidate applies to the shipped seed and is calibrated to it")
    return 0


if __name__ == "__main__":
    sys.exit(main())
