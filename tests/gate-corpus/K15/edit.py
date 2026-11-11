#!/usr/bin/env python3
"""Gate corpus K15, its Cargo.lock half (lane KSFIX, REV-D K-3; scripts/gate-corpus.sh runs it after patch.diff, in
the body's root). It adds the dev-only path member `devonly` the way cargo writes it: its [[package]] block before
the first package whose name sorts after it, and its name in `init-body`'s dependency list in sorted order. A patch
cannot do this for every seed: the lines around `init-body` differ between versions (v0.5.6: `version = "0.5.6"`,
then `"serde"`; v0.6.0: `version = "0.6.0"`, then the dev-dependency `"rustix"`). No cargo, no network; Python 3.9
(the macOS /usr/bin/python3). Idempotent. Exits non-zero, changing nothing, when the lock is not as expected."""

import sys

LOCK = "Cargo.lock"
SEP = "\n[[package]]\n"
NAME = "devonly"
BLOCK = f'name = "{NAME}"\nversion = "0.1.0"\n'


def name_of(block):
    first = block.split("\n", 1)[0]
    if not (first.startswith('name = "') and first.endswith('"')):
        sys.exit(f"K15 edit: a [[package]] block that does not start with its name: {first!r}")
    return first[len('name = "'):-1]


def main():
    text = open(LOCK).read()
    head, *pkgs = text.split(SEP)
    if not pkgs:
        sys.exit("K15 edit: Cargo.lock has no [[package]]")
    names = [name_of(b) for b in pkgs]
    if NAME in names:
        return  # already there
    body = [i for i, n in enumerate(names) if n == "init-body"]
    if len(body) != 1:
        sys.exit(f"K15 edit: {len(body)} init-body packages in Cargo.lock")
    lines = pkgs[body[0]].split("\n")
    try:
        start = lines.index("dependencies = [")
    except ValueError:
        sys.exit("K15 edit: init-body has no dependency list")
    end = lines.index("]", start)
    deps = lines[start + 1:end]
    if not all(d.startswith(' "') and d.endswith('",') for d in deps):
        sys.exit(f"K15 edit: init-body's dependency list is not one quoted name per line: {deps!r}")
    at = next((k for k, d in enumerate(deps) if d[2:-2] > NAME), len(deps))
    deps.insert(at, f' "{NAME}",')
    lines[start + 1:end] = deps
    pkgs[body[0]] = "\n".join(lines)
    # Every block ends with one newline, and the separator starts with one: a blank line between blocks.
    pkgs.insert(next((k for k, n in enumerate(names) if n > NAME), len(pkgs)), BLOCK)
    out = SEP.join([head] + pkgs)
    with open(LOCK, "w") as f:
        f.write(out)


if __name__ == "__main__":
    main()
