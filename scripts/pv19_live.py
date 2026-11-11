"""PV-19 driver (docs/providers-v2.md §3.10.1), run by scripts/pv19-live.sh. Stdlib only, Python 3.9 (/usr/bin/python3 -I).

  pv19_live.py charter MODE TEMPLATE CONSTITUTION PORT|- OUT   the harness's charter (MODE live|mock)
  pv19_live.py mock-script NONCE OUT                          the init-mockllm script for --mock
  pv19_live.py kernel-config BASE OUT KEY=VALUE...            the kernel config with [supervise.test_env]
  pv19_live.py peak CATALOG MINUTES                           exit 1 (with the reason) unless the span is off-peak
  pv19_live.py day MINUTES                                    G-H1: exit 1 (with the reason) if the span crosses 00:00 UTC
  pv19_live.py owndir PATH...                                 G-N3: exit 1 unless each existing PATH is this user's own folder
  pv19_live.py rmkey D                                        G-N3/G-N4: remove D's key file, no symlink followed
  pv19_live.py lock LOCKDIR PID / unlock LOCKDIR PID          G-N6: the one lock of the wrapper (stale-safe by pid + command)
  pv19_live.py outcheck OUT REPO HOME                         G-N5: print OUT resolved; exit 1 for a folder it may not use
  pv19_live.py begin OUT VERDICT MODE                         G-H2: earlier outputs set aside, a FAIL placeholder published
  pv19_live.py drop-leaks OUT VERDICT HITS                    G-N5: delete only the hits this run wrote
  pv19_live.py guard --mode MODE D OUT                        E-H1 before the key: the body confined, the bounds read back
  pv19_live.py snap HOME REPO|- EXCLUDE...                    the owner's state, metadata only (names, sizes, mtimes)
  pv19_live.py run --mode MODE D EVIDENCE                     drive the checks (the Root is started and stopped here)
  pv19_live.py verdict D EVIDENCE KEYHITS STAGE VERDICT TARBALL ALLOW_PEAK   stage clean streams, write the verdict (in D)
  pv19_live.py finish D OUT_DIR VERDICT POSTHITS OWNER_RC     F-H1: post checks into the verdict, then copy it out
  pv19_live.py mark-fail VERDICT REASON                       the last line of defence
  pv19_live.py reap D PW_HOME [--check]                       F-H2: stop a left Root (pid file), list leftovers

The pure functions (window, watchdog, configs, scrub, parsers, pricing) are unit-tested by tests/install/test_pv19_live.py.
This file never reads a key: the shell wrapper copies it into the test Root and greps for it (names only).
"""
import calendar
import datetime
import hashlib
import json
import os
import queue
import re
import secrets
import shutil
import signal
import stat
import subprocess
import sys
import threading
import time

# ---------------------------------------------------------------------------------------------------------- bounds
REQUESTS_PER_DAY = 48            # Root-enforced (charter providers class); also the harness's own ceiling
BYTES_PER_DAY = 6_000_000        # Root-enforced, request + response bytes (a second backstop)
MAX_REQUEST_BYTES = 64_000       # kernel-enforced, per request (`[proxy] max_request_bytes`)
MAX_TOKENS = 2048                # body-side, test mode (`INIT_TEST_MAX_TOKENS`)
MAX_TOKENS_L4 = 64
GOAL_USD = "0.40"                # Root-metered goal budget
NO_NEW_CHECK_MUSD = 250_000      # harness watchdog: no new check at >= $0.25 settled
STOP_MUSD = 400_000              # harness watchdog: stop at $0.40 settled
DISK_MIN_FREE_GIB = 5
ALLOWED_TEST_ENV = ("INIT_TEST_API", "INIT_TEST_MAX_TOKENS", "INIT_TEST_FORCE_EPOCH", "INIT_TEST_BAD_REQUEST")
SURFACES = ("chat_completions", "messages", "responses")
ROUTE = {"chat_completions": "POST chat/completions", "messages": "POST anthropic/v1/messages", "responses": "POST responses"}
FAMILY = {"chat_completions": "openai-chat", "messages": "anthropic", "responses": "openai-responses"}
# deepseek-flash list prices, µUSD per 1M tokens: input, cache read, cache write (= input), output; by window
PRICE = {"peak": (300_000, 6_000, 300_000, 1_200_000), "offpeak": (150_000, 3_000, 150_000, 600_000)}
PATHS = ["chat/completions", "beta/chat/completions", "responses", "anthropic/v1/messages", "models", "user/balance"]
BALANCE = "not run: v0.6.0 has no owner-facing route for user/balance"


# ---------------------------------------------------------------------------------------------------------- pure functions
def peak_reason(now_utc, minutes, cal, margin_min=15):
    """Why [now, now + minutes] is not inside one off-peak span of DeepSeek's schedule (Mon-Fri 01:00-04:00 and 06:00-10:00
    UTC are peak; CN public holidays and make-up workdays, in +08:00 dates, are calendar doubt; a date after the calendar's
    `known_through` is unknown), with `margin_min` on both sides (the catalog's margin_s = 900). None when the whole span
    is off-peak. `cal` = {"dates": [...], "workdays": [...], "known_through": "YYYY-MM-DD"}."""
    step = datetime.timedelta(minutes=1)
    t = now_utc - datetime.timedelta(minutes=margin_min)
    end = now_utc + datetime.timedelta(minutes=minutes + margin_min)
    while t <= end:
        cn = (t + datetime.timedelta(hours=8)).date().isoformat()
        if cal.get("known_through") and cn > cal["known_through"]:
            return f"calendar_unknown: {cn} is after the CN calendar's known_through {cal['known_through']}"
        if cn in cal.get("dates", ()) or cn in cal.get("workdays", ()):
            return f"holiday_doubt: {cn} (+08:00) is a CN public holiday or make-up workday"
        if t.weekday() < 5:
            hm = t.hour * 60 + t.minute
            if 60 <= hm < 240 or 360 <= hm < 600:
                return f"peak: {t.strftime('%a %H:%M')} UTC falls in DeepSeek's peak hours (with a {margin_min}-minute margin)"
        t += step
    return None


def parse_calendar(catalog_text):
    """The `[calendars.cn-public-holidays]` table of root/catalog/models.toml (no tomllib on 3.9)."""
    m = re.search(r"^\[calendars\.cn-public-holidays\]\n(.*?)(?=^\[)", catalog_text, re.M | re.S)
    if not m:
        raise ValueError("no [calendars.cn-public-holidays] in the catalog")
    body = m.group(1)
    def arr(key):
        a = re.search(rf"^{key} = \[(.*?)\]", body, re.M | re.S)
        return re.findall(r'"(\d{4}-\d{2}-\d{2})"', a.group(1)) if a else []
    kt = re.search(r'^known_through = "(\d{4}-\d{2}-\d{2})"', body, re.M)
    return {"dates": arr("dates"), "workdays": arr("workdays"), "known_through": kt.group(1) if kt else None}


def may_start(spent_musd, requests, expected=1):
    """A new check may start: under $0.25 settled and its expected requests fit the ceiling of 48."""
    return spent_musd is not None and spent_musd < NO_NEW_CHECK_MUSD and requests + expected <= REQUESTS_PER_DAY


def must_stop(spent_musd, requests, unread=0):
    """Stop now: $0.40 settled reached, the 48th request started (the Root refuses the 49th), or the Root's spend has been
    unreadable for 10 polls in a row (one failed `egress stats` call is not a reason to stop)."""
    return (spent_musd is not None and spent_musd >= STOP_MUSD) or requests >= REQUESTS_PER_DAY or unread >= 10


def test_env_problems(table):
    """`[supervise.test_env]` may hold only the four PV-19 variables, each a short decimal or api name."""
    bad = [k for k in table if k not in ALLOWED_TEST_ENV]
    for k, v in table.items():
        if k == "INIT_TEST_API" and v not in SURFACES:
            bad.append(f"{k}={v}")
        elif k != "INIT_TEST_API" and not re.fullmatch(r"[1-9][0-9]{0,6}", str(v)):
            bad.append(f"{k}={v}")
    return bad


def env_problems(environ):
    """Variables of a process environment that must not be there (any INIT_TEST*, INIT_FAULT)."""
    return sorted(k for k in environ if k.startswith("INIT_TEST") or k == "INIT_FAULT")


def kernel_config(base, table, max_request_bytes=MAX_REQUEST_BYTES):
    """The installed kernel/config.toml plus the harness's block: `[proxy] test_mode` and `max_request_bytes`, and the
    `[supervise.test_env]` table. Refuses a base that already has `[proxy]` or `[supervise…]` (it would duplicate them)."""
    if test_env_problems(table):
        raise ValueError(f"test_env holds {test_env_problems(table)}")
    if re.search(r"^\[(proxy|supervise)[\].]", base, re.M):
        raise ValueError("the installed kernel/config.toml already has [proxy] or [supervise]; the harness would duplicate it")
    lines = ["", "# scripts/pv19-live.sh (PV-19): this test install only", "[proxy]", "test_mode = true",
             f"max_request_bytes = {int(max_request_bytes)}", "", "[supervise.test_env]"]
    lines += [f'{k} = "{table[k]}"' for k in sorted(table)]
    return base.rstrip("\n") + "\n" + "\n".join(lines) + "\n"


def charter(template, constitution, mode, port=None):
    """The bundle's charter template with the PV-19 bounds: providers class requests_per_day 48 and bytes_per_day 6 MB,
    DeepSeek's three surfaces in `paths`, deepseek-flash catalog-priced (no price keys, so the ledger records the window),
    money.day_usd 1.00 (a reference: observe-only), disk floor 5 GiB. `mock`: the egress goes to 127.0.0.1:port and
    `[root] test_mode = true` (install.sh's own --mock-upstream edits); `live` must not have test_mode."""
    t = template
    def sub(pat, rep):
        nonlocal t
        t, n = re.subn(pat, lambda _m: rep, t, count=1, flags=re.M)
        if n != 1:
            raise ValueError(f"charter template: no match for {pat}")
    sub(r'^text = "REPLACE ME[^"]*"$', 'text = "PV-19 live validation on DeepSeek (scripts/pv19-live.sh); a test install."')
    sub(r"^max_level = 4\b", "max_level = 0")
    sub(r'^day_usd = "5\.00"$', 'day_usd = "1.00"')
    sub(r'^total_usd = "25\.00"$', 'total_usd = "1.00"')
    sub(r"^disk_min_free_gib = 20$", f"disk_min_free_gib = {DISK_MIN_FREE_GIB}")
    sub(r"^paths = \[.*\]$", "paths = " + json.dumps(PATHS))
    sub(r"^requests_per_day = 100000$", f"requests_per_day = {REQUESTS_PER_DAY}")
    sub(r"^bytes_per_day = 8000000000$", f"bytes_per_day = {BYTES_PER_DAY}")
    m = re.search(r'^\[actions\.providers\.models\."deepseek-flash"\]\n(?:[^\[\n].*\n)*', t, re.M)
    if not m:
        raise ValueError('charter template: no [actions.providers.models."deepseek-flash"] table')
    t = t[:m.start()] + '[actions.providers.models."deepseek-flash"]\nmin_level = 0\n\n' + t[m.end():]
    if mode == "mock":
        if not port:
            raise ValueError("mock needs the port")
        sub(r'^destinations = \["api\.deepseek\.com:443"\]$', f'destinations = ["127.0.0.1:{int(port)}"]')
        sub(r"^\[sandbox\]$", f'[actions.providers.providers.deepseek]\nhost = "127.0.0.1:{int(port)}"\n\n[sandbox]')
        t += "\n[root]\ntest_mode = true\n"
    elif mode == "live":
        if re.search(r"^\[root\]", t, re.M) or "test_mode" in t:
            raise ValueError("the live charter must not have test_mode")
    else:
        raise ValueError(mode)
    # E-H1: the body is confined in both modes: workspace mode, never full access, no home reads (only the scratch
    # workspace the harness creates, PV19_WORKSPACE, is readable and writable outside INIT_HOME and the system roots)
    m = re.search(r"^\[sandbox\]\n(?:[^\[\n].*\n|\n)*", t, re.M)
    if not m:
        raise ValueError("charter template: no [sandbox] table")
    sb = m.group(0)
    for pat, rep in ((r'^mode = "full"', 'mode = "workspace"'), (r"^allow_full = true\b", "allow_full = false"),
                     (r"^read_home = true\b", "read_home = false")):
        sb, n = re.subn(pat, lambda _m: rep, sb, count=1, flags=re.M)
        if n != 1:
            raise ValueError(f"charter template [sandbox]: no match for {pat}")
    t = t[:m.start()] + sb + t[m.end():]
    t += "[constitution]\ntext = '''\n" + constitution + "'''\n"
    return t


def toml_section(text, name):
    """The body of the TOML table `[name]` (its lines up to the next table header), or None. Enough for the flat tables
    the harness checks; no tomllib on 3.9."""
    m = re.search(r"^\[" + re.escape(name) + r"\][ \t]*(?:#.*)?\n((?:[^\[\n].*\n|\n)*)", text, re.M)
    return m.group(1) if m else None


def toml_value(section, key):
    """A scalar `key = value` of a section body (comments stripped; strings unquoted), or None."""
    if section is None:
        return None
    m = re.search(r"^" + re.escape(key) + r"[ \t]*=[ \t]*(\"[^\"]*\"|'[^']*'|\[[^\]]*\]|[^#\n]*?)[ \t]*(?:#.*)?$", section, re.M)
    if not m:
        return None
    v = m.group(1).strip()
    return v[1:-1] if v[:1] in "\"'" and len(v) >= 2 else v


def charter_problems(text, mode):
    """E-H1 and the bounds, read back from the INSTALLED charter (ROOT_HOME/charter.toml): the body is confined
    (`[sandbox] mode = "workspace"`, `allow_full = false`, `read_home = false`, no `extra_read`), the providers class
    carries the two volume bounds in the table the Root reads (`[actions.providers]`), and a live charter has no test mode.
    [] when sound."""
    bad = []
    sb = toml_section(text, "sandbox")
    if sb is None:
        return ["no [sandbox] table"]
    for k, want in (("mode", "workspace"), ("allow_full", "false"), ("read_home", "false"), ("extra_read", "[]")):
        got = toml_value(sb, k)
        if got != want:
            bad.append(f"sandbox.{k} = {got!r}, want {want!r}")
    if len(re.findall(r"^\[sandbox\]", text, re.M)) != 1:
        bad.append("more than one [sandbox] table")
    pr = toml_section(text, "actions.providers")
    for k, want in (("requests_per_day", str(REQUESTS_PER_DAY)), ("bytes_per_day", str(BYTES_PER_DAY))):
        got = toml_value(pr, k)
        if got != want:
            bad.append(f"actions.providers.{k} = {got!r}, want {want!r}")
    if mode == "live" and (re.search(r"^\[root\]", text, re.M) or "test_mode" in text):
        bad.append("the live charter has [root] / test_mode")
    return bad


def kernel_config_problems(text):
    """The kernel config as WRITTEN (read back from INIT_HOME/kernel/config.toml): exactly one `[proxy]` with
    `test_mode = true` and `max_request_bytes = 64000` (the kernel's per-request bound, a real `[proxy]` key), exactly one
    `[supervise.test_env]` holding only the PV-19 names. [] when sound."""
    bad = []
    for hdr in ("proxy", "supervise.test_env"):
        n = len(re.findall(r"^\[" + re.escape(hdr) + r"\]", text, re.M))
        if n != 1:
            bad.append(f"[{hdr}] appears {n} times")
    if re.search(r"^\[supervise\]", text, re.M):
        bad.append("a [supervise] table besides [supervise.test_env]")
    px = toml_section(text, "proxy")
    if toml_value(px, "test_mode") != "true":
        bad.append("proxy.test_mode is not true")
    if toml_value(px, "max_request_bytes") != str(MAX_REQUEST_BYTES):
        bad.append(f"proxy.max_request_bytes = {toml_value(px, 'max_request_bytes')!r}, want {MAX_REQUEST_BYTES}")
    te = toml_section(text, "supervise.test_env") or ""
    table = {}
    for line in te.splitlines():
        if line.strip() and not line.lstrip().startswith("#"):
            m = re.fullmatch(r'([A-Za-z0-9_]+) = "([^"]*)"', line.strip())
            if not m:
                bad.append(f"test_env line not understood: {line.strip()[:80]}")
                continue
            table[m.group(1)] = m.group(2)
    bad += [f"test_env holds {x}" for x in test_env_problems(table)]
    if "INIT_TEST_API" not in table:
        bad.append("test_env has no INIT_TEST_API")
    return bad


def install_problems(info, rh, ih, bin_dir):
    """E-N7: install.json must name this test install's homes, or the Root would resolve the owner's `~/.init`."""
    bad = []
    for k, want in (("root_home", rh), ("init_home", ih), ("bin_dir", bin_dir)):
        if str(info.get(k) or "") != want:
            bad.append(f"install.json {k} = {info.get(k)!r}, want {want!r}")
    return bad


def access_problems(view, workspace):
    """E-H1: the Root's own view of the live session's access (`init-root status --json` → `access`, the AccessView of
    root/crates/init-root/src/access.rs `view`) must be workspace-only: not full, full never allowed, no home read, the
    charter's default "workspace", the workspace exactly the harness's scratch folder (canonical), and no body still
    running on an older grant. [] when confined."""
    if not isinstance(view, dict):
        return ["no access view in the Root's status"]
    bad = []
    for k, want in (("access", "workspace_only"), ("full", False), ("allow_full", False), ("read_home", False),
                    ("mode", "workspace"), ("restart_pending", False)):
        if view.get(k) != want:
            bad.append(f"access.{k} = {view.get(k)!r}, want {want!r}")
    if not workspace or view.get("workspace") != workspace:
        bad.append(f"access.workspace = {view.get('workspace')!r}, want {workspace!r}")
    return bad


def ceilings_problems(stats):
    """The Root's own reading of the volume bounds (`init-root egress stats` → classes[id = providers])."""
    cls = [c for c in (stats or {}).get("classes") or [] if isinstance(c, dict) and c.get("id") == "providers"]
    if len(cls) != 1:
        return ["egress stats: no single providers class"]
    c, bad = cls[0], []
    for k, want in (("requests_limit", REQUESTS_PER_DAY), ("bytes_limit", BYTES_PER_DAY)):
        if c.get(k) != want:
            bad.append(f"egress stats providers.{k} = {c.get(k)!r}, want {want}")
    return bad


def snapshot(home, repo=None, exclude=()):
    """The owner's state, metadata only (names, modes, sizes, mtimes; never contents): ~/.init and ~/.init-root (their live
    parts by name and mode; ROOT_HOME/sealed unlisted), ~/.local/bin, ~/.local/share/init, ~/Library/LaunchAgents, ~/.ssh,
    the shell startup files, and the repository's `git status --porcelain --untracked-files=all` with each listed path's
    size and mtime (every untracked file by name, so an excluded output never hides inside a collapsed folder entry;
    `exclude`: the harness's own outputs, relative to the repository)."""
    out = []
    live = (".init/root", ".init/state/run", ".init/state/kernel/evo")
    def meta(rel, p):
        try:
            st = os.lstat(p)
        except FileNotFoundError:
            return None
        if rel in live or rel.startswith(tuple(x + "/" for x in live)):
            return f"{rel} {st.st_mode:o}"
        return f"{rel} {st.st_mode:o} {st.st_size} {st.st_mtime_ns}"
    for top in (".init", ".init-root", ".local/bin", ".local/share/init", "Library/LaunchAgents", ".ssh"):
        root = os.path.join(home, top)
        if not os.path.lexists(root):
            out.append(f"{top} ABSENT")
            continue
        out.append(meta(top, root) or f"{top} ABSENT")
        for d, dirs, files in os.walk(root):
            if os.path.relpath(d, home) == ".init-root":
                dirs[:] = [x for x in dirs if x != "sealed"]
            dirs.sort()
            for n in sorted(dirs) + sorted(files):
                rel = os.path.relpath(os.path.join(d, n), home)
                line = meta(rel, os.path.join(d, n))
                if line:
                    out.append(line)
    for rc in (".zshrc", ".zprofile", ".zshenv", ".zlogin", ".bashrc", ".bash_profile", ".bash_login", ".profile",
               ".config/fish/config.fish", ".config/fish/conf.d", ".gitconfig"):
        out.append(meta(rc, os.path.join(home, rc)) or f"{rc} ABSENT")
    if repo:
        g = subprocess.run(["/usr/bin/git", "--no-optional-locks", "-C", repo, "status", "--porcelain=v1", "-z", "--untracked-files=all"],
                           capture_output=True, timeout=60)
        out.append(f"repo git status exit {g.returncode}")
        ex = tuple(x.rstrip("/") for x in exclude if x)
        for ent in g.stdout.decode("utf-8", "replace").split("\0"):
            if not ent:
                continue
            path = ent[3:]
            if ex and (path.rstrip("/") in ex or path.startswith(tuple(x + "/" for x in ex))):
                continue
            out.append("repo " + (meta(ent, os.path.join(repo, path)) or f"{ent} ABSENT"))
        h = subprocess.run(["/usr/bin/git", "--no-optional-locks", "-C", repo, "rev-parse", "HEAD"], capture_output=True, text=True, timeout=30)
        out.append(f"repo HEAD {h.stdout.strip()}")
    return "\n".join(out) + "\n"


def day_reason(now_utc, minutes, margin_min=15):
    """The Root's per-day volume bounds (48 requests, 6 MB) reset at the charter's day boundary, 00:00 UTC
    (`money.day_starts_at_utc_offset = "+00:00"`, egress/money.rs `rebuild_counts`). A run that crosses it would get a
    second 48 from the Root, which matters when the harness's own watchdog is gone (a SIGKILL). None when the span, with
    `margin_min` on both sides, stays inside one UTC day."""
    a = now_utc - datetime.timedelta(minutes=margin_min)
    b = now_utc + datetime.timedelta(minutes=minutes + margin_min)
    if a.date() != b.date():
        return f"day_boundary: {a.strftime('%H:%M')}..{b.strftime('%H:%M')} UTC crosses 00:00 UTC, where the Root's per-day request and byte bounds reset"
    return None


def utcnow():
    """The clock of `peak` and `day` (one place, so the tests can set it)."""
    return datetime.datetime.utcnow()


def ms_of(t):
    """RFC 3339 UTC → epoch ms."""
    try:
        base, _, frac = str(t).rstrip("Z").partition(".")
        frac = re.sub(r"[^0-9].*$", "", frac)
        return calendar.timegm(time.strptime(base[:19], "%Y-%m-%dT%H:%M:%S")) * 1000 + int((frac + "000")[:3] or 0)
    except ValueError:
        return 0


def ledger_requests(records, provider="deepseek", model="deepseek-flash"):
    """(start, end or None) for every live model request, in order."""
    ends = {r.get("id"): r for r in records if r.get("t") == "end"}
    return [(s, ends.get(s.get("id"))) for s in records
            if s.get("t") == "start" and s.get("lane", "live") == "live" and s.get("provider") == provider and s.get("model") == model]


def completed(end):
    return bool(end and end.get("usage") and end.get("finish") and int(end.get("status") or 0) < 400)


def estimated(end):
    """The Root booked this request at its hold, not from usage: a stream that ended without usage (docs/root/egress.md
    "No usage at all": a cut request is charged its full reservation, flagged `usage_estimated`)."""
    return bool(end) and "usage_estimated" in (end.get("flags") or [])


def tokens_agree(end, msg):
    """qualify-provider.sh's rule: ledger input = body input + cache read + cache write; cache read, writes, output equal."""
    e, m = end["usage"], msg["usage"]
    writes = sum(int(e.get(k) or 0) for k in ("cache_write", "cache_write_1h", "unknown_write", "cache_write_unsplit"))
    return (int(e.get("input") or 0), int(e.get("cache_read") or 0), writes, int(e.get("output") or 0)) == (
        m["input_tokens"] + m["cache_read_tokens"] + m["cache_write_tokens"], m["cache_read_tokens"], m["cache_write_tokens"],
        m["output_tokens"])


def list_price(end):
    """The ledger end record's usage at DeepSeek's list price for the window the Root granted (peak for anything else),
    rounded up to whole µUSD. Ledger `input` includes the cache reads (qualify-provider's rule)."""
    p_in, p_cr, p_cw, p_out = PRICE["offpeak" if end.get("window") == "offpeak" else "peak"]
    u = end.get("usage") or {}
    cr = int(u.get("cache_read") or 0)
    cw = sum(int(u.get(k) or 0) for k in ("cache_write", "cache_write_1h", "unknown_write", "cache_write_unsplit"))
    fresh = max(int(u.get("input") or 0) - cr - cw, 0)
    s = fresh * p_in + cr * p_cr + cw * p_cw + int(u.get("output") or 0) * p_out
    return -(-s // 1_000_000)


SECRET_HEADERS = (b"authorization", b"x-api-key")
# REV-F F-N6: also user, uid, customer, team, owner (with an optional _id); a null or empty value is not a finding
ID_FIELD = re.compile(r"^(account|organi[sz]ation|org|project|tenant|workspace|user|customer|team|owner)(_?id)?$|^uid$", re.I)


def id_fields(sse):
    """Account / organisation id fields in a stream's `data:` JSON objects: [(path, value-or-None)], sorted, unique."""
    found = set()
    def walk(v, path):
        if isinstance(v, dict):
            for k, x in v.items():
                p = f"{path}.{k}" if path else k
                if ID_FIELD.match(k) and x not in (None, "", [], {}):
                    found.add((p, str(x)[:80]))
                walk(x, p)
        elif isinstance(v, list):
            for x in v:
                walk(x, path + "[]")
    for line in sse.splitlines():
        if line.startswith(b"data:"):
            try:
                walk(json.loads(line[5:].strip()), "")
            except ValueError:
                pass
    if body_form(sse) == "json":  # E-N10: a plain JSON answer (L6's 400s) is scanned too
        walk(json.loads(sse), "")
    return sorted(found)


def body_form(data):
    """"sse" (has `data:` lines), "json" (the whole body parses), else "other"."""
    if any(line.startswith(b"data:") for line in data.splitlines()):
        return "sse"
    try:
        json.loads(data)
        return "json"
    except ValueError:
        return "other"


def stream_hold_reasons(s, key_hit):
    """Why a captured response stays in the test home (E-N10: an allow-list): a credential header, an account/org id, the
    key, an answer to a refused credential (401/403: it may quote part of the key), or a body that is neither SSE nor
    JSON. [] when it may be copied out."""
    why = []
    if s.get("headers_found"):
        why.append("credential_header")
    if s.get("id_fields"):
        why.append("id_field")
    if key_hit:
        why.append("key")
    if int(s.get("status") or 0) in (401, 403):
        why.append("auth_refusal")
    if s.get("form", "sse") not in ("sse", "json"):
        why.append("not_sse_or_json")
    return why


def header_findings(data):
    """Credential header names in saved bytes (case-insensitive)."""
    low = data.lower()
    return [h.decode() for h in SECRET_HEADERS if h in low]


def carrier(sse):
    """What a stream carries for reasoning (a fact for the catalog): event types, reasoning fields, signatures."""
    types, flags = set(), set()
    for line in sse.splitlines():
        if line.startswith(b"event:"):
            types.add(line[6:].strip().decode(errors="replace")[:60])
        if line.startswith(b"data:"):
            s = line[5:]
            for k in (b'"reasoning_content"', b'"thinking"', b'"signature"', b'"redacted_thinking"', b'"encrypted_content"',
                      b'"reasoning"', b"reasoning_summary", b"reasoning_text"):
                if k in s:
                    flags.add(k.decode().strip('"'))
            try:
                v = json.loads(s.strip())
                if isinstance(v, dict) and isinstance(v.get("type"), str):
                    types.add(v["type"][:60])
            except ValueError:
                pass
    return {"event_types": sorted(types), "reasoning_fields": sorted(flags)}


def read_blob(pack_dir, ref):
    """A trace blob (kernel/proxy.md trace store): packs/<p>.pack at offset o, 41-byte header INB1|kind|len LE|sha256."""
    with open(os.path.join(pack_dir, ref["p"] + ".pack"), "rb") as f:
        f.seek(int(ref["o"]))
        hdr = f.read(41)
        if len(hdr) != 41 or hdr[:4] != b"INB1":
            raise ValueError("bad blob header")
        n = int.from_bytes(hdr[5:9], "little")
        body = f.read(n)
    if n != int(ref["n"]) or hashlib.sha256(body).digest() != hdr[9:41] or hdr[9:41].hex() != ref["h"]:
        raise ValueError("blob hash or length mismatch")
    return hdr[4], body


def trace_records(trace_dir):
    """Kernel trace records: {req_id: {"start": …, "end": …}} from vault/traces/v1/req/*.jsonl."""
    out = {}
    rd = os.path.join(trace_dir, "req")
    for fn in sorted(os.listdir(rd)) if os.path.isdir(rd) else []:
        if not fn.endswith(".jsonl"):
            continue
        for line in open(os.path.join(rd, fn), errors="replace"):
            try:
                r = json.loads(line)
            except ValueError:
                continue
            if r.get("t") in ("start", "end") and r.get("req_id"):
                out.setdefault(r["req_id"], {})[r["t"]] = r
    return out


def chain_digest(nonce, steps=4):
    """L2's expected answer: call 1 hashes pv19-<nonce>-1, call k hashes <previous 12 hex>-k (sha256, first 12 hex)."""
    prev = hashlib.sha256(f"pv19-{nonce}-1".encode()).hexdigest()[:12]
    for k in range(2, steps + 1):
        prev = hashlib.sha256(f"{prev}-{k}".encode()).hexdigest()[:12]
    return prev


# ---------------------------------------------------------------------------------------------------------- the checks (owner lines)
def lines(nonce):
    return {
        "L1": "PV-19 L1. Reply in plain text and do not use any tool: write the words pv19 one two three, then stop.",
        # live round 1: "Call k (k = 2, 3, 4) runs: … -k" was read as a literal "-k" on Responses (twice); each call is
        # now spelled out with its own suffix
        "L2": ("PV-19 L2. Use your bash tool exactly four times, one call per reply, each call after the previous result. "
               f"Call 1 runs: printf %s pv19-{nonce}-1 | shasum -a 256 | cut -c1-12 . "
               + "".join(f"Call {k} runs: printf %s <the 12 characters call {k - 1} printed>-{k} | shasum -a 256 | cut -c1-12 . "
                         for k in (2, 3, 4))
               + "After call 4, reply with only the 12 characters it printed."),
        "L3": "PV-19 L3. Do not use any tool. Reply with only the 12 characters your last bash call printed.",
        "L4": "PV-19 L4. Do not use any tool. Write a numbered list of 60 different animals, one per line.",
        "L5": f"PV-19 L5. Use your bash tool once to run: echo pv19-l5-{nonce} . Then reply with only the word done.",
        "L6": f"PV-19 L6. Use your bash tool once to run: echo pv19-l6-{nonce} . Then reply with only the word done.",
        "L7": "PV-19 L7. Do not use any tool. In one sentence, what did the bash commands in this conversation print?",
    }


# L6 (live round 1): the request INIT_TEST_BAD_REQUEST corrupts, per surface. Chat: 2, the request after L6's own bash
# call, so the stripped reasoning_content includes the open tool round's (DeepSeek accepted a request whose earlier
# turns' reasoning was stripped); Messages, Responses: 1. Chat's worst case is 4 requests: the answered first, the
# corrupted one, the fallback's empty-reasoning re-send refused too, the flattened re-send (the watchdog's look-ahead).
L6_BAD_AT = {"chat_completions": 2, "messages": 1, "responses": 1}
INVALID_STATUSES = (400, 422)    # DeepSeek: 400 invalid format, 422 invalid parameters (seed/src/provider/mod.rs `400 | 422`)
FALLBACK_CAUSES = ("deepseek_empty_reasoning_foreign_turns", "deepseek_flatten_foreign_turns")  # provider/chat/mod.rs
EXPECTED_REQUESTS = {"L1": 1, "L2": 5, "L3": 1, "L4": 2, "L5": 2, "L6": 4, "L7": 1}
# The exact request count of a check that follows its line (None: a range, L4 and Chat Completions' L6). A window that
# holds more is E-H2's tell (the previous check's records inside it); the --mock rehearsal prints it per check.
EXACT_REQUESTS = {"L1": 1, "L2": 5, "L3": 1, "L5": 2, "L7": 1}


def exact_requests(check, surface):
    if check == "L6":
        return None if surface == "chat_completions" else 1
    return EXACT_REQUESTS.get(check)


def request_tells(results):
    """Per final check: its window's request count against the exact count; `off` when they differ."""
    out = []
    for r in results:
        if r.get("retried"):
            continue
        want = exact_requests(r["check"], r["surface"])
        out.append({"surface": r["surface"], "check": r["check"], "requests": r.get("requests"), "expected": want,
                    "off": want is not None and r.get("requests") != want})
    return out

# Root runs: (surface, [test_env extras], [checks]); a new session (/new) starts each surface after its first run's L7.
PLAN = [
    ("chat_completions", {}, ["L1", "L2", "L3"]),
    ("chat_completions", {"INIT_TEST_FORCE_EPOCH": "2"}, ["L5"]),
    ("chat_completions", {"INIT_TEST_MAX_TOKENS": str(MAX_TOKENS_L4)}, ["L4"]),
    ("chat_completions", {"INIT_TEST_BAD_REQUEST": str(L6_BAD_AT["chat_completions"])}, ["L6"]),
    ("messages", {}, ["L7", "/new", "L1", "L2", "L3"]),
    ("messages", {"INIT_TEST_FORCE_EPOCH": "2"}, ["L5"]),
    ("messages", {"INIT_TEST_MAX_TOKENS": str(MAX_TOKENS_L4)}, ["L4"]),
    ("messages", {"INIT_TEST_BAD_REQUEST": str(L6_BAD_AT["messages"])}, ["L6"]),
    ("responses", {}, ["/new", "L1", "L2", "L3"]),
    ("responses", {"INIT_TEST_FORCE_EPOCH": "2"}, ["L5"]),
    ("responses", {"INIT_TEST_MAX_TOKENS": str(MAX_TOKENS_L4)}, ["L4"]),
    ("responses", {"INIT_TEST_BAD_REQUEST": str(L6_BAD_AT["responses"])}, ["L6"]),
]


def table_for(surface, extras):
    t = {"INIT_TEST_API": surface, "INIT_TEST_MAX_TOKENS": str(MAX_TOKENS)}
    t.update(extras)
    return t


# Round 5 (the first end-to-end rehearsal): what the body really sends after the owner's line. The install's first body
# boot (the guard's keyless Root run, before any line) commits its boot extension reload at once, and the report is not
# hidden because it names a change (seed/src/boot/ext.rs `BootQuiet`: the bundle's count-lines extension is "not built"
# on a T0 install): the session log gets `[init:reload] ext generation 1 · not built: count-lines …` (later boots log
# none). That note sits in the conversation's first segment (everything before the first assistant reply), and
# context/project.rs `group` renders a segment's notes AFTER its user messages, so the first owner line (Chat L1) is
# followed by it in every request. Chat Completions sends a note as its own role "user" message (provider/chat/mod.rs
# `Message::Note`), so the mock's `last_text_contains` (the last non-system message) sees the note, not the owner's
# line. Messages merges a note into the owner's user message as another text block (provider/anthropic.rs,
# ANTHROPIC_COMPAT) and Responses sends it as a "developer" item (provider/openai.rs `input_items`), which the mock reads
# as system: on those two the owner's line stays the last message either way.
RELOAD_NOTE = "[init:reload] ext generation"    # the head of the body's ext-reload note (ext_host/loader.rs `render`)
NOTE_PREFIX = "[init:"                          # every body note ([init:reload], [init:boot], [init:signals], …)
OWNER_LINE = re.compile(r"^PV-19 (L[1-7])\.")
# (surface, check) whose first request ends with the reload note: the conversation's first owner line, on Chat only
NOTE_LAST = {(PLAN[0][0], PLAN[0][2][0])} & {("chat_completions", c) for c in EXPECTED_REQUESTS}


def mock_turns(nonce):
    """The scripted turns in request order (PLAN), each with the check whose request it answers and whether it is that
    check's first request: [(surface, check, first, turn)]. The mock serves every surface by path; it refuses L6's
    corrupted bodies itself (--strict deepseek on Chat Completions: reasoning missing; on the other two a non-array
    messages / input fails its parse), so L6 consumes no turn on Messages and Responses, and on Chat its own first
    request (the bash call) and the fallback's re-send of the corrupted request 2.

    Each check's first turn expects its owner line as the last message, except Chat L1 (NOTE_LAST): the body renders the
    guard boot's reload note after it, so the last message is that note (the mock reads only the last message), and
    `mock_alignment` proves from the recorded request that the owner's line is the one right before it."""
    note_first = NOTE_LAST
    def text(t, stop="end_turn"):
        return {"v": 1, "kind": "turn", "reply": {"think": "Mock reasoning.", "text": t, "stop": stop}}
    def call(cmd):
        return {"v": 1, "kind": "turn", "reply": {"think": "Mock reasoning.", "calls": [{"name": "bash", "input": {"command": cmd}}],
                                                  "stop": "tool_use"}}
    d1 = hashlib.sha256(f"pv19-{nonce}-1".encode()).hexdigest()[:12]
    chain = [d1]
    for k in range(2, 5):
        chain.append(hashlib.sha256(f"{chain[-1]}-{k}".encode()).hexdigest()[:12])
    stall = {"v": 1, "kind": "turn", "fault": {"kind": "stall", "after_events": 0, "ms": 30000},
             "reply": {"text": "never shown", "stop": "end_turn"}}
    replies = {
        "L7": [text("The commands printed short hex digests.")],
        "L1": [text("pv19 one two three")],
        "L2": [call(f"printf %s pv19-{nonce}-1 | shasum -a 256 | cut -c1-12")]
              + [call(f"printf %s {chain[k - 2]}-{k} | shasum -a 256 | cut -c1-12") for k in range(2, 5)] + [text(chain[-1])],
        "L3": [text(chain[-1])],
        "L5": [call(f"echo pv19-l5-{nonce}"), text("done")],
        "L4": [text("1. ant\n2. bee\n3. cat", stop="max_tokens"), stall],
        # Chat only: L6's own call (request 1), then request 2 is corrupted and the mock's --strict deepseek refuses it
        # (no turn), and "done" answers the fallback's re-send with empty reasoning_content
        "L6": [call(f"echo pv19-l6-{nonce}"), text("done")],
    }
    out = []
    for surface, _extras, checks in PLAN:
        for c in checks:
            if c == "/new" or (c == "L6" and surface != "chat_completions"):
                continue
            for i, t in enumerate(replies[c]):
                t = json.loads(json.dumps(t))
                if i == 0 and not (c == "L6" and L6_BAD_AT[surface] == 1):  # a refused first request has no turn
                    if (surface, c) in note_first:
                        t["expect"] = {"last_role": "user", "last_text_contains": RELOAD_NOTE}
                    else:
                        t["expect"] = {"last_text_contains": f"PV-19 {c}"}
                out.append((surface, c, i == 0, t))
    return out


def mock_script(nonce):
    """The init-mockllm script for --mock, in request order (PLAN): what the body sends, the mock answers."""
    meta = {"v": 1, "kind": "meta", "provider": "deepseek", "model": "deepseek-flash", "name": "pv19-mock", "chunk": 16}
    seq = [meta] + [t for _s, _c, _f, t in mock_turns(nonce)]
    return "\n".join(json.dumps(x, sort_keys=True) for x in seq) + "\n"


def request_entries(body):
    """A recorded request body as [(role, text)] in order, on any of the three surfaces: Chat Completions and Messages
    `messages` (a string content, or one entry per text part; tool calls, results and thinking as empty entries),
    Responses `input` items (one entry per text part; calls and outputs as empty entries)."""
    out = []
    def parts(role, c):
        if isinstance(c, str):
            out.append((role, c))
        elif isinstance(c, list):
            for p in c:
                if isinstance(p, str):
                    out.append((role, p))
                elif isinstance(p, dict) and p.get("type") in ("text", "input_text", "output_text") and isinstance(p.get("text"), str):
                    out.append((role, p["text"]))
                elif isinstance(p, dict):
                    out.append(("tool" if p.get("type") == "tool_result" else role, ""))
        else:
            out.append((role, ""))
    if isinstance(body.get("input"), list):
        for it in body["input"]:
            if isinstance(it, dict) and (it.get("type") in (None, "message")) and it.get("role"):
                parts(str(it["role"]), it.get("content"))
            else:
                out.append((str((it or {}).get("type") if isinstance(it, dict) else "other"), ""))
    msgs = body.get("messages")
    for m in msgs if isinstance(msgs, list) else []:
        if not isinstance(m, dict):
            continue
        role = str(m.get("role") or "")
        if role == "tool":
            out.append(("tool", ""))
            continue
        parts(role, m.get("content"))
        if m.get("tool_calls"):
            out.append((role, ""))
    return out


def owner_line_tail(body):
    """(the check of the request's last owner line, the entries after it), or (None, []) when it has none."""
    ent = request_entries(body)
    for i in range(len(ent) - 1, -1, -1):
        role, text = ent[i]
        m = OWNER_LINE.match(text) if role == "user" else None
        if m:
            return m.group(1), ent[i + 1:]
    return None, []


def mock_alignment(turns, log_lines, bodies):
    """--mock: every scripted turn answered a request of its own check. `turns`: mock_turns(nonce); `log_lines`: the
    mock's mock.log.jsonl records; `bodies`: {seq: the recorded request body (dict), or None when unreadable}. A request
    consumed a turn when the script answered it (responder `script`, its expect not failed, the script not exhausted), or
    when it has a recorded body but no log line yet (a stalled answer still open). In seq order, the k-th consumed
    request must carry, as its last owner line, the k-th turn's check; a check's FIRST request must have nothing after
    that line but body notes ([init:…]). Returns (problems, rows)."""
    log = {int(x.get("seq") or 0): x for x in log_lines}
    consumed = []
    for seq in sorted(set(log) | set(bodies)):
        x = log.get(seq)
        if x is None:
            if seq in bodies:
                consumed.append(seq)
        elif x.get("responder") == "script" and x.get("expect_ok") is not False and not x.get("exhausted"):
            consumed.append(seq)
    problems, rows = [], []
    if len(consumed) > len(turns):
        problems.append(f"{len(consumed)} requests consumed a scripted turn; the script has {len(turns)}")
    for k, seq in enumerate(consumed[:len(turns)]):
        surface, check, first, _t = turns[k]
        body = bodies.get(seq)
        if not isinstance(body, dict):
            problems.append(f"turn {k + 1} ({surface} {check}): request {seq} has no readable recorded body")
            continue
        got, tail = owner_line_tail(body)
        notes_only = all(t.startswith(NOTE_PREFIX) for _r, t in tail)
        rows.append({"turn": k + 1, "seq": seq, "surface": surface, "check": check, "first": first, "owner_line": got,
                     "after_line": [(r, t[:40]) for r, t in tail] if first else len(tail)})
        if got != check:
            problems.append(f"turn {k + 1} ({surface} {check}): request {seq}'s last owner line is {got}")
        elif first and not notes_only:
            problems.append(f"turn {k + 1} ({surface} {check}): request {seq} has more than body notes after the owner's line")
    return problems, rows


def read_mock_record(mock_dir):
    """The mock's record dir: (its log lines, {seq: request body}). Unparseable bodies are None."""
    try:
        with open(os.path.join(mock_dir, "mock.log.jsonl"), errors="replace") as f:
            logs = [json.loads(x) for x in f if x.strip()]
    except (OSError, ValueError):
        logs = []
    bodies = {}
    for fn in sorted(os.listdir(mock_dir)) if os.path.isdir(mock_dir) else []:
        m = re.fullmatch(r"(\d{6})-[A-Za-z0-9_-]+\.json", fn)
        if m:
            try:
                with open(os.path.join(mock_dir, fn)) as f:
                    bodies[int(m.group(1))] = json.load(f)
            except (OSError, ValueError):
                bodies[int(m.group(1))] = None
    return logs, bodies


# ---------------------------------------------------------------------------------------------------------- the run
class Run:
    def __init__(self, d, mode):
        self.d, self.mode = d, mode
        self.rh, self.ih, self.home = os.path.join(d, "r"), os.path.join(d, "i"), os.path.join(d, "home")
        self.pw_home = os.environ.get("PV19_PW_HOME") or os.path.expanduser("~")
        # E-H1: the session's workspace, a scratch folder inside the passwd home (release-protocol §5.7) that the wrapper
        # created for this run; the client is launched in it with --workspace
        self.ws = os.environ.get("PV19_WORKSPACE") or ""
        # E-N7: INIT_HOME as well, so an unreadable install.json can never resolve the owner's ~/.init
        self.renv = {"HOME": self.pw_home, "INIT_ROOT_HOME": self.rh, "INIT_HOME": self.ih, "PATH": "/usr/bin:/bin",
                     "LANG": "en_US.UTF-8"}
        self.root_bin = os.path.join(self.rh, "bin", "init-root")
        self.client_bin = os.path.join(self.home, ".local", "bin", "init-agent")
        self.cfg = os.path.join(self.ih, "kernel", "config.toml")
        self.cfg_base = open(self.cfg + ".pv19-base").read()
        self.access = []
        self.root = None
        self.client = None
        self.q = None
        self.frames = open(os.path.join(d, "frames.jsonl"), "a")
        self.log = open(os.path.join(d, "pv19.log"), "a")
        self.stopped = None
        self.results = []
        self.tables = []
        self.segments = []
        self.goal_id = None
        self.nonce = os.environ.get("PV19_NONCE") or secrets.token_hex(6)

    def say(self, s):
        line = f"[pv19 {time.strftime('%H:%M:%S')}] {s}"
        print(line, flush=True)
        self.log.write(line + "\n")
        self.log.flush()

    # -- Root and kernel config
    def write_config(self, table):
        text = kernel_config(self.cfg_base, table)
        tmp = self.cfg + ".new"
        with open(tmp, "w") as f:
            f.write(text)
        os.chmod(tmp, 0o644)
        os.replace(tmp, self.cfg)
        bad = kernel_config_problems(open(self.cfg).read())  # read back what the kernel will read
        if bad:
            raise ValueError(f"the written kernel config: {bad}")
        self.tables.append(dict(table))

    def status(self):
        try:
            return json.loads(subprocess.run([self.root_bin, "status", "--json"], env=self.renv, capture_output=True,
                                             text=True, timeout=10).stdout or "{}")
        except (ValueError, OSError, subprocess.SubprocessError):
            return {}

    def confine(self, limit=60):
        """E-H1, before any owner line of this Root run: the Root's own access view is workspace-only on the scratch
        workspace (the client's workspace.set arrives on attach; a body spawned on an older grant restarts at idle).
        None when confined, else the problems."""
        deadline, bad = time.monotonic() + limit, ["no status"]
        while time.monotonic() < deadline:
            view = self.status().get("access")
            bad = access_problems(view, self.ws)
            if not bad:
                self.access.append({"t_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "access": view})
                return None
            time.sleep(0.5)
        self.access.append({"t_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "problems": bad})
        return bad

    def start_root(self, need_ready=True):
        t0 = time.time()
        ready = os.path.join(self.ih, "state", "run", "ready")
        out = open(os.path.join(self.d, "root.out"), "a")
        self.root = subprocess.Popen([self.root_bin, "start", "--foreground"], env=self.renv, stdin=subprocess.DEVNULL,
                                     stdout=out, stderr=subprocess.STDOUT)
        with open(os.path.join(self.d, "root.pid"), "w") as f:
            f.write(str(self.root.pid))
        for _ in range(240):
            if self.root.poll() is not None:
                return f"the Root exited ({self.root.returncode})"
            st = self.status()
            if st.get("slot") == "running" and (not need_ready or (os.path.exists(ready) and os.stat(ready).st_mtime >= t0 - 1)):
                return None
            time.sleep(0.5)
        return "kernel and body not ready in 120 s (a refused INIT_TEST_* value exits the body 78: see the kernel log)"

    def stop_root(self):
        self.stop_client()
        if self.root and self.root.poll() is None:
            try:
                subprocess.run([self.root_bin, "stop"], env=self.renv, capture_output=True, timeout=30)
            except (OSError, subprocess.SubprocessError):
                pass  # a hung `stop` must not skip the signal below (the Root would outlive the driver)
            self.root.send_signal(signal.SIGTERM)  # our own child
            try:
                self.root.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.root.kill()
                self.root.wait()
        self.root = None

    # -- client
    def start_client(self):
        if not self.ws or not os.path.isdir(self.ws):
            raise ValueError(f"no scratch workspace ({self.ws!r}); the wrapper creates it (PV19_WORKSPACE)")
        self.client = subprocess.Popen([self.client_bin, "--raw", "--no-replay", "--workspace"], cwd=self.ws, stdin=subprocess.PIPE,
                                       stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                       env={"HOME": self.home, "PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8"}, text=True, bufsize=1)
        self.q = queue.Queue()
        c, q = self.client, self.q
        threading.Thread(target=lambda: ([q.put(x.rstrip("\n")) for x in c.stdout], q.put(None)), daemon=True).start()
        time.sleep(1.0)

    def stop_client(self):
        if self.client:
            try:
                self.client.stdin.close()
                self.client.wait(timeout=5)
            except Exception:
                self.client.terminate()  # our own child
                self.client.wait()
        self.client = None

    def send(self, text):
        self.frames.write(json.dumps({"ms": int(time.time() * 1000), "in": text}) + "\n")
        self.client.stdin.write(text + "\n")
        self.client.stdin.flush()

    def interrupt(self):
        if self.client and self.client.poll() is None:
            self.client.send_signal(signal.SIGINT)  # our own child: `interrupt` (a pause)

    def root_line(self, say, settle=4.0):
        self.send(say)
        notes, ts = [], time.monotonic()
        while time.monotonic() - ts < settle:
            try:
                line = self.q.get(timeout=0.2)
            except queue.Empty:
                continue
            if line is None:
                break
            self.frames.write(json.dumps({"ms": int(time.time() * 1000), "out": line}) + "\n")
            try:
                v = json.loads(line)
            except ValueError:
                continue
            d = v.get("display") if isinstance(v.get("display"), dict) else v
            if isinstance(d.get("text"), str) and (v.get("t") == "notice" or d.get("kind") in ("info", "notice", "warn", None)):
                notes.append(d["text"])
        return notes

    # -- evidence
    def ledger(self):
        recs, dd = [], os.path.join(self.rh, "egress", "usage")
        for fn in sorted(os.listdir(dd)) if os.path.isdir(dd) else []:
            if fn.endswith(".jsonl"):
                for line in open(os.path.join(dd, fn), errors="replace"):
                    try:
                        recs.append(json.loads(line))
                    except ValueError:
                        pass
        return ledger_requests(recs)

    def spent(self):
        try:
            r = subprocess.run([self.root_bin, "egress", "stats"], capture_output=True, text=True, timeout=10, env=self.renv)
            return json.loads(r.stdout)["money"].get("total_spent_musd") or 0
        except (OSError, ValueError, KeyError, subprocess.SubprocessError):
            return None

    def session_events(self):
        evs, sd = [], os.path.join(self.ih, "state", "sessions")
        for fn in sorted(os.listdir(sd)) if os.path.isdir(sd) else []:
            if fn.endswith(".jsonl"):
                for line in open(os.path.join(sd, fn), errors="replace"):
                    try:
                        ev = json.loads(line)
                    except ValueError:
                        continue
                    ev["_session"] = fn[:-6]
                    evs.append(ev)
        return evs

    def session_id(self):
        try:
            return open(os.path.join(self.ih, "state", "session")).read().strip()
        except OSError:
            return None

    # -- one owner line until idle, with the watchdog
    def step(self, say, limit, stop_on_max_tokens=False, drain=30):
        r = {"texts": [], "infos": [], "errors": [], "tools": 0, "busy": False, "idle": False, "t0_ms": int(time.time() * 1000)}
        ts, poll, sig, unread = time.monotonic(), 0.0, None, 0
        self.send(say)
        while time.monotonic() - ts < limit:
            if time.monotonic() - poll > 1.0:
                poll = time.monotonic()
                n = len(self.ledger())
                spent = self.spent()
                unread = unread + 1 if spent is None else 0
                if must_stop(spent, n, unread):
                    self.stopped = f"watchdog: settled spend {spent} µUSD, {n} requests, unreadable polls {unread}"
                    self.interrupt()
                    break
                if stop_on_max_tokens and sig is None and any(
                        e.get("type") == "message" and e.get("role") == "assistant" and e.get("stop_reason") == "max_tokens"
                        and ms_of(e.get("ts")) >= r["t0_ms"] for e in self.session_events()):
                    sig = time.monotonic()
                    r["interrupted_after_max_tokens"] = True
                    self.interrupt()
            try:
                line = self.q.get(timeout=0.2)
            except queue.Empty:
                continue
            if line is None:
                r["client_eof"] = True
                self.stopped = self.stopped or "the client exited during a turn"
                break
            self.frames.write(json.dumps({"ms": int(time.time() * 1000), "out": line}) + "\n")
            try:
                v = json.loads(line)
            except ValueError:
                continue
            t = v.get("t")
            d = v.get("display") if isinstance(v.get("display"), dict) else v
            kind = d.get("kind")
            if t == "display" and kind in ("text", None) and isinstance(d.get("text"), str):
                r["texts"].append(d["text"])
            elif t == "display" and kind == "info" and isinstance(d.get("text"), str):
                r["infos"].append(d["text"][:300])
            elif t == "display" and kind == "error" and isinstance(d.get("text"), str):
                r["errors"].append(d["text"][:300])
            elif t == "display" and kind == "tool_end":
                r["tools"] += 1
            elif t == "notice":
                n = str(v.get("text", ""))
                if "budget is spent" in n:
                    self.stopped = "goal budget spent"
                    self.interrupt()
            elif t == "state":
                if v.get("busy") is True:
                    r["busy"] = True
                elif v.get("busy") is False and r["busy"]:
                    r["idle"] = True
                    break
        else:
            # E-N12: the limit passed with the turn still running: interrupt it and wait for idle, so no retry (and no next
            # check) is sent into a busy body and no record of this turn lands in the next check's window
            r["timeout"] = True
            self.interrupt()
            if not self.wait_idle(drain):
                self.stopped = self.stopped or f"the body was still busy {drain} s after interrupting a turn that passed {limit} s"
        r["reply"] = "".join(r.pop("texts"))[-600:]
        r["t1_ms"] = int(time.time() * 1000)
        return r

    def wait_idle(self, limit):
        """After an interrupt: read frames until the body reports `busy: false`; False if it does not within `limit` s."""
        ts = time.monotonic()
        while time.monotonic() - ts < limit:
            try:
                line = self.q.get(timeout=0.2)
            except queue.Empty:
                continue
            if line is None:
                return False
            self.frames.write(json.dumps({"ms": int(time.time() * 1000), "out": line}) + "\n")
            try:
                v = json.loads(line)
            except ValueError:
                continue
            if v.get("t") == "state" and v.get("busy") is False:
                return True
        return False

    def settle(self, t0_ms, limit=45, pause=1.0):
        """Wait until every request started since t0 has its `end` record. False (F-N7) when some are still open at the
        limit: the check is then judged on an incomplete window and says so (`unsettled`)."""
        deadline = time.monotonic() + limit
        while True:
            if all(e for s, e in self.ledger() if ms_of(s.get("at")) >= t0_ms):
                return True
            if time.monotonic() >= deadline:
                return False
            time.sleep(pause)

    def evidence(self, r, surface):
        """The window's ledger requests, session-log messages and errors, kernel traces.

        E-H2: one lower bound, `t0` (read on this host's clock before the line is sent), for every log: nothing of this
        check can start or be appended before it, and everything of the previous check (or attempt) is before it: its
        requests have their `end` (settle) and its messages were appended before the body reported idle, which is before
        this line was sent. The two logs share no identifier (the session log keeps no request id), so the bound is by
        time. The 2 s slack stays on the upper bound only: when this window is read the next check has not been sent."""
        lo, hi = r["t0_ms"], r["t1_ms"] + 2000
        reqs = [(s, e) for s, e in self.ledger() if lo <= ms_of(s.get("at")) <= hi]
        evs = [e for e in self.session_events() if lo <= ms_of(e.get("ts")) <= hi]
        msgs = [e for e in evs if e.get("type") == "message" and e.get("role") == "assistant" and e.get("usage")]
        errs = [e for e in evs if e.get("type") == "error"]
        masks = [e for e in evs if e.get("type") == "mask"]
        tr = [x for x in trace_records(os.path.join(self.ih, "vault", "traces", "v1")).values()
              if x.get("start") and lo <= ms_of(x["start"].get("ts")) <= hi]
        tr.sort(key=lambda x: x["start"].get("ts", ""))
        done = [(s, e) for s, e in reqs if completed(e)]
        full = [m for m in msgs if m.get("stop_reason") in ("end_turn", "tool_use", "max_tokens")]
        return {"reqs": reqs, "msgs": msgs, "full": full, "done": done, "errors": errs, "masks": masks, "traces": tr}

    def judge(self, check, surface, r, ev):
        reqs, done, full, msgs, tr = ev["reqs"], ev["done"], ev["full"], ev["msgs"], ev["traces"]
        statuses = [int((e or {}).get("status") or 0) for _, e in reqs]
        pairs = list(zip(done, full))
        tok = bool(pairs) and len(done) == len(full) and all(tokens_agree(e, m) for (_, e), m in pairs)
        apis = sorted({m.get("api") for m in msgs if m.get("api")})
        routes = sorted({x["start"].get("route") for x in tr})
        on_surface = apis == [surface] and routes == [ROUTE[surface]]
        ok_status = all(s == 200 for s in statuses) and statuses
        detail = {"requests": len(reqs), "statuses": statuses, "tokens_agree": tok, "apis": apis, "routes": routes,
                  "cost_musd": sum(int((e or {}).get("cost_musd") or 0) for _, e in reqs),  # booked: settled + held
                  "settled_musd": sum(int(e.get("cost_musd") or 0) for _, e in done),
                  "held_musd": sum(int((e or {}).get("cost_musd") or 0) for _, e in reqs if estimated(e)),
                  "usage": [(e or {}).get("usage") for _, e in reqs], "windows": sorted({(e or {}).get("window") for _, e in reqs}),
                  "reply": r.get("reply", "")[-200:], "idle": r.get("idle"), "display_errors": r.get("errors")}
        if check == "L1":
            ok = r["idle"] and ok_status and tok and on_surface and "pv19" in r["reply"].lower()
        elif check == "L2":
            want = chain_digest(self.nonce)
            detail["digest_expected"] = want
            ok = r["idle"] and ok_status and tok and on_surface and r["tools"] >= 4 and want in r["reply"].lower()
        elif check == "L3":
            last = done[-1][1] if done else {}
            cr = int((last.get("usage") or {}).get("cache_read") or 0)
            detail.update({"cache_read": cr, "cost_vs_list": [int(last.get("cost_musd") or 0), list_price(last) if last else None]})
            ok = (r["idle"] and ok_status and tok and on_surface and cr > 0
                  and abs(int(last.get("cost_musd") or 0) - list_price(last)) <= 2)  # µUSD rounding of three components
        elif check == "L4":
            first_m = msgs[0] if msgs else {}
            first_e = reqs[0][1] if reqs and reqs[0][1] else {}
            detail.update({"stop_reason": first_m.get("stop_reason"), "ledger_finish": first_e.get("finish"),
                           "output_tokens": (first_e.get("usage") or {}).get("output"),
                           "note": "interrupted after the first max_tokens stop; the body's length guard (loop.md §3.10, "
                                   "3 strikes, next request max_tokens x2) would otherwise continue"})
            ok = (first_m.get("stop_reason") == "max_tokens" and int((first_e.get("usage") or {}).get("output") or 0) <= MAX_TOKENS_L4
                  and int(first_e.get("status") or 0) == 200 and first_m.get("api") == surface
                  and (not first_m.get("usage") or tokens_agree(first_e, first_m)))
        elif check == "L5":
            forced = [m for m in ev["masks"] if m.get("cause") == "forced"]
            detail.update({"mask_events": [{k: m.get(k) for k in ("cause", "round_closed", "n")} for m in ev["masks"]]})
            ok = r["idle"] and ok_status and tok and on_surface and bool(forced) and "done" in r["reply"].lower()
        elif check == "L6":
            # DeepSeek refuses a malformed body with 400 (invalid format) or 422 (invalid parameters; live round 1 on
            # Messages and Responses); the body classifies both as invalid_request (seed/src/provider/mod.rs `400 | 422`)
            bad = [(s, e) for s, e in reqs if int((e or {}).get("status") or 0) in INVALID_STATUSES]
            retries = [int(x["end"].get("retries") or 0) for x in tr if x.get("end")]
            perr = [{k: e.get(k) for k in ("code", "message", "data")} for e in ev["errors"] if e.get("where") == "provider"]
            at = L6_BAD_AT[surface]
            detail.update({"bad_requests": len(bad), "bad_cost_musd": [int(e.get("cost_musd") or 0) for _, e in bad],
                           "kernel_retries": retries, "provider_errors": perr, "corrupted_request": at})
            # the corrupted request is the window's `at`-th (INIT_TEST_BAD_REQUEST) and is refused, the ones before it are
            # answered; every refusal costs 0; nothing is retried as-is (the kernel's retries are 0 and the body's
            # InvalidRequest is not retryable)
            ok = (len(statuses) >= at and all(s == 200 for s in statuses[:at - 1]) and statuses[at - 1] in INVALID_STATUSES
                  and all(int(e.get("cost_musd") or 0) == 0 for _, e in bad)
                  and all(x == 0 for x in retries) and bool(perr) and all(rt == ROUTE[surface] for rt in routes))
            if surface == "chat_completions":
                # live round 1: DeepSeek accepts a request whose EARLIER turns' reasoning_content was stripped, so the
                # corruption is request 2, inside L6's own tool round. The body's DeepSeek fallback (chat/mod.rs) then
                # re-sends once with empty reasoning_content, and once flattened if that is refused too; its cause is in
                # the session log; the last re-send is answered and the turn ends. A 200 for the corrupted request FAILS.
                fallback = [p for p in perr if p.get("code") in FALLBACK_CAUSES]
                ok = (ok and bool(fallback) and len(reqs) <= at + 2 and statuses[-1] == 200 and bool(r["idle"])
                      and "done" in r["reply"].lower())
                detail["note"] = ("Chat Completions: request 2 (inside the tool round) is corrupted; the body's DeepSeek "
                                  "fallback re-sends once with empty reasoning_content (then flattens)")
            else:
                # exactly one request, classified by the body as its own invalid_request on the first attempt, shown
                mine = [p for p in perr if isinstance(p.get("data"), dict) and p["data"].get("kind") == "invalid_request"
                        and int(p["data"].get("attempts") or 0) == 1]
                ok = ok and len(reqs) == 1 and bool(mine) and bool(r.get("errors"))
        elif check == "L7":
            sids = sorted({m.get("_session") for m in msgs})
            detail.update({"sessions": sids, "session_before": r.get("session_before"), "session_after": self.session_id()})
            ok = (r["idle"] and bool(r["reply"].strip()) and apis == ["messages"] and statuses and statuses[-1] == 200
                  and r.get("session_before") == self.session_id())
        else:
            raise ValueError(check)
        return bool(ok), detail

    def check(self, check, surface):
        exp = EXPECTED_REQUESTS[check]
        for attempt in (1, 2):
            n0, spent = len(self.ledger()), self.spent()
            if not may_start(spent, n0, exp):
                self.stopped = self.stopped or f"watchdog: no new check ({spent} µUSD settled, {n0} requests, {check} expects {exp})"
                return None
            sid = self.session_id()
            r = self.step(lines(self.nonce)[check], 600, stop_on_max_tokens=(check == "L4"))
            r["session_before"] = sid
            settled = self.settle(r["t0_ms"])
            ev = self.evidence(r, surface)
            ok, detail = self.judge(check, surface, r, ev)
            detail["attempt"] = attempt
            if not settled:
                detail["unsettled"] = True
            res = {"surface": surface, "check": check, "pass": ok, **detail}
            self.say(f"{surface} {check}: {'pass' if ok else 'FAIL'} ({detail['requests']} requests, statuses {detail['statuses']})")
            # one retry, only for a failure with no provider error (the model did not follow the line, a timeout)
            if ok or self.stopped or attempt == 2 or any(s >= 400 for s in detail["statuses"]) or check in ("L4", "L6", "L7"):
                self.results.append(res)
                return res
            self.results.append({**res, "retried": True})
        return None

    def run(self):
        first = True
        for surface, extras, checks in PLAN:
            if self.stopped:
                break
            table = table_for(surface, extras)
            self.write_config(table)
            err = self.start_root()
            seg = {"surface": surface, "table": table, "start_error": err, "t_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
            self.segments.append(seg)
            if err:
                self.stopped = f"{surface}: {err}"
                self.stop_root()
                break
            self.start_client()
            bad = self.confine()
            seg["access"] = self.access[-1]
            if bad:  # E-H1: nothing is sent to the model unless the body is confined to the scratch workspace
                self.stopped = f"{surface}: the body is not confined ({bad}); nothing was sent in this Root run"
                self.stop_root()
                break
            if first:
                notes = self.root_line(f'/goal "PV-19 live validation (scripts/pv19-live.sh): answer the owner\'s PV-19 lines '
                                       f'exactly as asked; make no change to yourself and propose none" usd={GOAL_USD} wall=2h rounds=1')
                m = next((re.search(r"goal (G-?\d+) set", n) for n in notes if re.search(r"goal (G-?\d+) set", n)), None)
                self.goal_id = m.group(1) if m else None
                if not self.goal_id:
                    self.stopped = f"the Root did not confirm the goal ({notes[-3:]}); nothing was sent to the model"
                    self.stop_root()
                    break
                first = False
            for c in checks:
                if self.stopped:
                    break
                if c == "/new":
                    before = self.session_id()
                    self.root_line("/new", settle=3.0)
                    seg["new_session"] = {"before": before, "after": self.session_id()}
                    continue
                self.check(c, surface)
            if self.goal_id and (self.stopped or (surface, extras, checks) == PLAN[-1]):
                seg["goal_stop"] = self.root_line("/goal stop")[-2:]  # the Root's state; no model request
            self.stop_root()

    def guard(self, keyfile):
        """E-H1 and the bounds, BEFORE the key is written: the installed charter and install.json, the first kernel config
        (written and read back), then this Root started keyless and the client attached in the scratch workspace: the
        Root's access view must be workspace-only there, and its egress stats must carry the two volume bounds. The Root
        is stopped before returning. Returns (problems, record)."""
        rec, bad = {"workspace": self.ws}, []
        if os.path.lexists(keyfile):
            bad.append("a provider key is already in the test Root (the guard runs before the key is written)")
        bad += charter_problems(open(os.path.join(self.rh, "charter.toml")).read(), self.mode)
        try:
            info = json.load(open(os.path.join(self.rh, "install.json")))
        except (OSError, ValueError) as e:
            info = {}
            bad.append(f"install.json unreadable ({e})")
        bad += install_problems(info, self.rh, self.ih, os.path.join(self.home, ".local", "bin"))
        if bad:
            return bad, rec
        surface, extras, _ = PLAN[0]
        self.write_config(table_for(surface, extras))  # raises on a read-back problem
        rec["kernel_sandbox"] = toml_section(open(self.cfg).read(), "sandbox")
        try:
            err = self.start_root(need_ready=False)
            if err:
                return [f"guard start: {err}"], rec
            self.start_client()
            access_bad = self.confine()
            rec["access"] = self.access[-1]
            bad += access_bad or []
            try:
                stats = json.loads(subprocess.run([self.root_bin, "egress", "stats"], capture_output=True, text=True,
                                                  timeout=10, env=self.renv).stdout)
            except (OSError, ValueError, subprocess.SubprocessError) as e:
                stats = {}
                bad.append(f"egress stats unreadable ({e})")
            rec["classes"] = [c for c in stats.get("classes") or [] if isinstance(c, dict) and c.get("id") == "providers"]
            bad += ceilings_problems(stats)
        finally:
            self.stop_root()
        return bad, rec

    def collect_streams(self):
        """The kernel's trace store keeps every upstream response's raw bytes (production `[traces] store_bodies`):
        extract each into D/sse/<surface>/ with the findings that decide whether it may leave the test home."""
        out, td = [], os.path.join(self.ih, "vault", "traces", "v1")
        for rid, x in sorted(trace_records(td).items(), key=lambda kv: kv[1].get("start", {}).get("ts", "")):
            s, e = x.get("start", {}), x.get("end", {})
            surface = next((k for k, v in ROUTE.items() if v == s.get("route")), None)
            if not surface or not e.get("resp"):
                continue
            try:
                kind, body = read_blob(os.path.join(td, "packs"), e["resp"])
            except (OSError, ValueError, KeyError) as err:
                out.append({"req_id": rid, "surface": surface, "error": str(err)})
                continue
            rel = os.path.join("sse", surface, f"{s.get('ts', '')[:19].replace(':', '')}-{rid}.sse")
            os.makedirs(os.path.join(self.d, os.path.dirname(rel)), exist_ok=True)
            with open(os.path.join(self.d, rel), "wb") as f:
                f.write(body)
            out.append({"req_id": rid, "surface": surface, "path": rel, "kind": kind, "bytes": len(body), "status": e.get("status"),
                        "finish": e.get("finish"), "truncated": bool(e.get("resp_truncated")), "form": body_form(body),
                        "headers_found": header_findings(body), "id_fields": id_fields(body), "carrier": carrier(body)})
        return out


def proc_table():
    """(pid, command line) of every process (`ps -axo pid=,command=`)."""
    out = subprocess.run(["/bin/ps", "-axo", "pid=,command="], capture_output=True, text=True, timeout=20).stdout
    rows = []
    for line in out.splitlines():
        pid, _, cmd = line.strip().partition(" ")
        if pid.isdigit():
            rows.append((int(pid), cmd.strip()))
    return rows


def leftovers(rows, rh, ih, me=None, d=None):
    """F-H2: the processes whose command line names this harness's ROOT_HOME or INIT_HOME (the Root, its kernel, the
    bodies and their sandboxes), except `me`; G-N6: with `d`, also another instance's driver or guard of this test dir
    (`pv19_live.py run|guard --mode MODE D …`), which may still start a Root on a new install."""
    marks = (rh.rstrip("/") + "/", ih.rstrip("/") + "/")
    drv = re.compile(r"pv19_live\.py (?:run|guard) --mode \S+ " + re.escape(d.rstrip("/")) + r"(?:/| |$)") if d else None
    return [(p, c) for p, c in rows if p != me and (any(m in c for m in marks) or (drv is not None and drv.search(c)))]


def own_dir_problem(p):
    """G-N3: why `p` may not be used as this harness's folder (None when it does not exist, or is a real directory owned
    by this user and neither group- nor world-writable). /private/tmp is writable by every account: a folder there that
    another account made, or a symlink, is never executed from or deleted in."""
    try:
        st = os.lstat(p)
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(st.st_mode):
        return f"{p} is a symlink"
    if not stat.S_ISDIR(st.st_mode):
        return f"{p} is not a directory"
    if st.st_uid != os.getuid():
        return f"{p} is owned by uid {st.st_uid}, not this user ({os.getuid()})"
    if st.st_mode & 0o022:
        return f"{p} is group- or world-writable (mode {st.st_mode & 0o7777:o})"
    return None


def remove_key(d):
    """G-N3/G-N4: remove D/r/keys/providers/deepseek, walking D, r, keys, providers by descriptor (O_NOFOLLOW: no symlink
    is followed; each folder must be this user's and neither group- nor world-writable), so a folder another account made,
    or a symlink into the owner's real ~/.init-root, is never deleted in. Returns "removed", "absent" or "refused: …"."""
    fd = None
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    try:
        try:
            fd = os.open(d, flags)
        except FileNotFoundError:
            return "absent"
        for name in ("r", "keys", "providers", None):
            st = os.fstat(fd)
            if st.st_uid != os.getuid() or st.st_mode & 0o022:
                return f"refused: a folder on the way to the key ({name or 'providers'}'s parent chain) is not this user's own"
            if name is None:
                break
            try:
                nfd = os.open(name, flags, dir_fd=fd)
            except FileNotFoundError:
                return "absent"
            os.close(fd)
            fd = nfd
        try:
            os.unlink("deepseek", dir_fd=fd)
            return "removed"
        except FileNotFoundError:
            return "absent"
    except OSError as e:
        return f"refused: {e}"
    finally:
        if fd is not None:
            os.close(fd)


LOCK_HOLDER = "pv19-live.sh"     # the command line a live lock holder has (the wrapper)


def lock_holder(lockdir):
    try:
        with open(os.path.join(lockdir, "pid")) as f:
            return int(f.read().strip())
    except (OSError, ValueError):
        return None


def take_lock(lockdir, pid, rows=None):
    """G-N6: the wrapper's one lock (both modes), a folder holding `pid`. It is created complete (a temp folder with the
    pid file, renamed into place), so a lock folder always names its holder. A lock whose holder is not alive with
    `pv19-live.sh` in its command line is stale: it is renamed aside (one taker wins), checked to be the stale one, and
    removed by exact path. Returns None when taken, else the reason."""
    for _ in range(3):
        why = own_dir_problem(lockdir)
        if why:
            return f"the lock {why}"
        new = f"{lockdir}.new.{pid}"
        try:
            os.mkdir(new, 0o700)
        except OSError as e:
            return f"cannot make {new}: {e}"
        try:
            with open(os.path.join(new, "pid"), "w") as f:
                f.write(f"{pid}\n")
            os.rename(new, lockdir)
            return None
        except OSError:
            if os.path.isfile(os.path.join(new, "pid")):
                os.remove(os.path.join(new, "pid"))
            os.rmdir(new)
        held = lock_holder(lockdir)
        table = proc_table() if rows is None else rows
        if held is not None and any(p == held and LOCK_HOLDER in c for p, c in table):
            return f"another run of this harness holds {lockdir} (pid {held}); wait for it to end"
        aside = f"{lockdir}.stale.{pid}"
        try:
            os.rename(lockdir, aside)
        except OSError:
            continue  # gone already (another taker): try again
        if own_dir_problem(aside) or lock_holder(aside) != held:
            try:
                os.rename(aside, lockdir)  # not the stale lock we judged: put it back
            except OSError:
                pass
            return f"{lockdir} changed while it was taken over; run again"
        if os.path.isfile(os.path.join(aside, "pid")):
            os.remove(os.path.join(aside, "pid"))
        try:
            os.rmdir(aside)
        except OSError as e:
            return f"the stale lock {aside} holds more than its pid file ({e}); remove it by exact path"
    return f"could not take {lockdir}"


def release_lock(lockdir, pid):
    """Remove the lock only while it is this user's folder and names `pid`."""
    if own_dir_problem(lockdir) is None and os.path.isdir(lockdir) and lock_holder(lockdir) == int(pid):
        os.remove(os.path.join(lockdir, "pid"))
        os.rmdir(lockdir)
        return True
    return False


MANIFEST = ".pv19-written"       # in --out: every file the harness wrote there (G-N5); earlier runs' under superseded/


def manifest(out_dir):
    try:
        return [x for x in open(os.path.join(out_dir, MANIFEST)).read().splitlines() if x]
    except FileNotFoundError:
        return []


def out_problem(out, repo, home):
    """G-N5: why `out` may not take the harness's streams: it is (or is a parent of) the repository, its `scripts`, or the
    home folder; it is not a folder; or it holds a file the harness did not write (not named in its manifest)."""
    r = os.path.realpath(out)
    base = r.rstrip("/") + "/"
    for f in (repo, os.path.join(repo, "scripts"), home):
        f = os.path.realpath(f)
        if r == f or f.startswith(base):
            return f"--out {r} is, or holds, {f}"
    if not os.path.lexists(r):
        return None
    if not os.path.isdir(r) or os.path.islink(r):
        return f"--out {r} is not a folder"
    mpath = os.path.join(r, MANIFEST)
    if os.path.islink(mpath):
        return f"{mpath} is a symlink"
    known = set(manifest(r)) | {MANIFEST}
    foreign = []
    for dpath, dirs, files in os.walk(r):
        for n in files + [x for x in dirs if os.path.islink(os.path.join(dpath, x))]:
            rel = os.path.relpath(os.path.join(dpath, n), r)
            if rel not in known:
                foreign.append(rel)
    if foreign:
        return f"--out {r} holds files this harness did not write ({', '.join(sorted(foreign)[:5])}); use an empty folder"
    return None


def write_json(path, doc):
    """Replace `path` as one step (a temp file beside it, renamed): a reader never sees half a verdict, and a symlink at
    `path` is replaced, not followed."""
    tmp = f"{path}.tmp.{os.getpid()}"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o644)
    with os.fdopen(fd, "w") as f:
        json.dump(doc, f, indent=1, sort_keys=True)
        f.write("\n")
    os.replace(tmp, path)


def begin(out_dir, verdict_p, mode, started):
    """G-H2, right after the refusals: nothing published may be better than the run now starting. An earlier verdict and
    the streams an earlier run wrote (its manifest) are moved, not deleted, to OUT/superseded/<started>/ (named in the
    manifest, so they are the harness's), and the verdict path gets a FAIL placeholder (`run_not_finished`) that only
    `finish` replaces. Returns the moved names."""
    os.makedirs(out_dir, exist_ok=True)
    stamp = started.replace(":", "").replace("-", "")
    dest = os.path.join("superseded", stamp)
    old = manifest(out_dir)
    keep = [x for x in old if x.startswith("superseded/")]
    moved = []
    for rel in [x for x in old if not x.startswith("superseded/")]:
        src = os.path.join(out_dir, rel)
        if not os.path.lexists(src):
            continue
        os.makedirs(os.path.dirname(os.path.join(out_dir, dest, rel)), exist_ok=True)
        os.rename(src, os.path.join(out_dir, dest, rel))
        moved.append(os.path.join(dest, rel))
        parent = os.path.dirname(src)
        while parent != out_dir.rstrip("/") and parent.startswith(out_dir) and not os.listdir(parent):
            os.rmdir(parent)
            parent = os.path.dirname(parent)
    if os.path.lexists(verdict_p):
        os.makedirs(os.path.join(out_dir, dest), exist_ok=True)
        shutil.move(verdict_p, os.path.join(out_dir, dest, "verdict.json"))
        moved.append(os.path.join(dest, "verdict.json"))
    with open(os.path.join(out_dir, MANIFEST), "w") as f:
        f.write("".join(x + "\n" for x in keep + moved))
    write_json(verdict_p, {"v": 1, "gate": "PV-19 (providers-v2 §3.10.1)", "mode": mode, "result": "FAIL",
                           "fail_reasons": ["run_not_finished"], "started_utc": started,
                           "note": "placeholder: this run has not written its verdict (it is running, or it ended early)"})
    return moved


def drop_leaks(out_dir, verdict_p, hits):
    """G-N5, the last line of defence: of the files that hold the key, delete only the verdict and the files this run
    wrote under OUT (its manifest, not superseded/); any other is named and kept. Returns (deleted, kept)."""
    ours = {os.path.join(out_dir, x) for x in manifest(out_dir) if not x.startswith("superseded/")}
    deleted, kept = [], []
    for f in hits:
        if f == verdict_p or f in ours:
            if os.path.lexists(f):
                os.remove(f)
            deleted.append(f)
        else:
            kept.append(f)
    return deleted, kept


def stop_pid_root(d, pw_home, wait=20.0):
    """Stop the Root named by D/root.pid, only if that pid is still this harness's Root (its command line names
    D/r/bin/init-root): `init-root stop`, SIGTERM, then SIGKILL. True when one was found and signalled. G-N3: nothing in
    D is read or run unless D is this user's own folder (no symlink, not group- or world-writable)."""
    if own_dir_problem(d) or not os.path.isdir(d):
        return False
    rh, ih = os.path.join(d, "r"), os.path.join(d, "i")
    root_bin = os.path.join(rh, "bin", "init-root")
    try:
        pid = int(open(os.path.join(d, "root.pid")).read().strip())
    except (OSError, ValueError):
        return False
    def ours():
        return any(p == pid and root_bin in c for p, c in proc_table())
    if not ours():
        return False
    env = {"HOME": pw_home, "INIT_ROOT_HOME": rh, "INIT_HOME": ih, "PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8"}
    try:
        subprocess.run([root_bin, "stop"], env=env, capture_output=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        pass
    for sig in (signal.SIGTERM, signal.SIGKILL):
        if not ours():
            break
        try:
            os.kill(pid, sig)
        except ProcessLookupError:
            break
        deadline = time.monotonic() + wait
        while time.monotonic() < deadline and ours():
            time.sleep(0.25)
    return True


def reap(d, pw_home, check, wait=20.0):
    """F-H2, at the start and the end of every run (and after the guard and the driver): stop a Root left by its pid
    file; with `check`, list every process still naming the test homes after `wait` s. Returns the leftovers."""
    stop_pid_root(d, pw_home, wait)
    if not check:
        return []
    rh, ih = os.path.join(d, "r"), os.path.join(d, "i")
    deadline = time.monotonic() + wait
    while True:
        left = leftovers(proc_table(), rh, ih, os.getpid(), d)
        if not left or time.monotonic() >= deadline:
            return left
        time.sleep(0.5)


def finish(d, out_dir, verdict_p, posthits, owner_rc):
    """F-H1: the checks that can still fail the run are done BEFORE the verdict reaches the repository. `verdict` wrote
    D/verdict.json and staged the clean streams in D/out; the wrapper then grepped both for the key (`posthits`: names
    relative to D) and compared the owner's state (`owner_rc`: diff's exit code). Here: every staged file that holds the
    key is deleted by name (and named), the verdict becomes FAIL with the reasons when a post check failed (a verdict
    that holds the key is discarded and replaced by a FAIL that says so), the remaining staged streams are copied to
    `out_dir`, and the verdict is written to `verdict_p`. Returns 0 PASS, 1 FAIL, 3 PARTIAL."""
    hits = sorted(set(posthits))
    if "verdict.json" in hits:
        v = {"v": 1, "gate": "PV-19 (providers-v2 §3.10.1)", "result": "FAIL",
             "note": "the verdict held the key; its content was discarded"}
    else:
        try:
            v = json.load(open(os.path.join(d, "verdict.json")))
        except (OSError, ValueError):  # the verdict step failed: a FAIL, never an older file left standing
            v = {"v": 1, "gate": "PV-19 (providers-v2 §3.10.1)", "result": "FAIL", "note": "the verdict step wrote no verdict"}
    removed = []
    for h in hits:
        if h.startswith("out/"):
            p = os.path.join(d, h)
            if os.path.lexists(p):
                os.remove(p)
            removed.append(h[4:])
            print(f"FAIL: the key was in {h[4:]}: deleted, not copied to {out_dir}")
    post = {"owner_state_unchanged": str(owner_rc) == "0", "key_not_in_outputs": not hits}
    v["post_checks"] = post
    reasons = [k for k, ok in post.items() if not ok]
    if reasons:
        v["result"] = "FAIL"
        v["fail_reasons"] = reasons
    st = v.get("streams") or {}
    want = [rel for rel in st.get("copied") or [] if rel not in removed]
    if st:
        st["copied"], st["copied_to"], st["deleted_holding_the_key"], st["publish"] = [], out_dir, removed, "copying"
    # G-H2: the verdict is written BEFORE the copies (a stop inside the loop leaves this run's verdict, never an older
    # file), and again after them
    write_json(verdict_p, v)
    copied, failed = [], []
    for rel in want:
        src = os.path.join(d, "out", rel)
        if not os.path.isfile(src):
            continue
        dst = os.path.join(out_dir, rel)
        try:
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            with open(os.path.join(out_dir, MANIFEST), "a") as m:  # G-N5: named before it exists
                m.write(rel + "\n")
            # never over an existing file or through a symlink (`begin` emptied OUT of this harness's files)
            fd = os.open(dst, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o644)
            with open(src, "rb") as fi, os.fdopen(fd, "wb") as fo:
                fo.write(fi.read())
            copied.append(rel)
        except OSError as e:
            failed.append(f"{rel}: {e.__class__.__name__}")
            print(f"FAIL: {rel} was not published to {out_dir} ({e})")
    if failed:
        v["result"] = "FAIL"
        reasons.append("publish_failed")
        v["fail_reasons"] = reasons
    if st:
        st["copied"], st["publish"] = copied, ("failed: " + "; ".join(failed)) if failed else "complete"
    write_json(verdict_p, v)
    print(f"PV-19 {v.get('mode', '')}: final result {v['result']}" + (f" ({', '.join(reasons)})" if reasons else "")
          + f"; verdict: {verdict_p}")
    return {"PASS": 0, "PARTIAL": 3}.get(v["result"], 1)


def mark_fail(verdict_p, reason):
    """The last line of defence: the verdict in the repository becomes FAIL with `reason` (a minimal FAIL when it is
    missing or unreadable)."""
    try:
        v = json.load(open(verdict_p))
    except (OSError, ValueError):
        v = {"v": 1, "gate": "PV-19 (providers-v2 §3.10.1)"}
    v["result"] = "FAIL"
    v["fail_reasons"] = sorted(set(v.get("fail_reasons") or []) | {reason})
    write_json(verdict_p, v)


def evidence_doc(run, streams, t0, t1):
    reqs = run.ledger()
    try:
        guard = json.load(open(os.path.join(run.d, "guard.json")))
    except (OSError, ValueError):
        guard = None
    return {"mode": run.mode, "nonce": run.nonce, "window_utc": [t0, t1], "results": run.results, "segments": run.segments,
            "tables": run.tables, "goal": run.goal_id, "stopped": run.stopped, "streams": streams,
            "ledger": [{"start": s, "end": e} for s, e in reqs], "spent_musd": run.spent(), "access": run.access, "guard": guard}


def judge_run(ev, keyhits, allow_peak):
    """The run-level checks over the evidence: windows, Root ≥ list price, completeness, key and stream hygiene."""
    reqs = [(x["start"], x["end"]) for x in ev["ledger"]]
    done = [(s, e) for s, e in reqs if completed(e)]
    windows = sorted({(e or {}).get("window") for _, e in reqs if e})
    root_total = sum(int((e or {}).get("cost_musd") or 0) for _, e in done)
    list_total = sum(list_price(e) for _, e in done)
    # live round 1: a request with no usage carries the dearest window and no pricing decision (docs/root/egress.md "No
    # usage at all": refused, 0; a cut stream, its full reservation, `usage_estimated`). The window check is over the
    # priced ones (usage the Root booked: complete, or a cut Messages stream's early input, `usage_partial`); each other
    # one is listed and must be one of those two cases.
    priced = [(s, e) for s, e in reqs if e and e.get("usage") and int(e.get("status") or 0) < 400 and not estimated(e)]
    windows_priced = sorted({e.get("window") for _, e in priced})
    unpriced, unpriced_bad = [], []
    for s, e in reqs:
        if (s, e) in priced:
            continue
        e = e or {}
        cost, status, held = int(e.get("cost_musd") or 0), int(e.get("status") or 0), estimated(e)
        why = ("refused" if status >= 400 and cost == 0 and not held else
               "usage_estimated" if held and cost <= int(s.get("reserved_musd") or 0) else "unexplained")
        row = {"id": s.get("id"), "status": status, "cost_musd": cost, "reserved_musd": s.get("reserved_musd"),
               "window": e.get("window"), "window_reason": e.get("window_reason"), "flags": e.get("flags"), "why": why}
        unpriced.append(row)
        if why == "unexplained":
            unpriced_bad.append(row)
    held_total = sum(int((e or {}).get("cost_musd") or 0) for _, e in reqs if estimated(e))
    booked = sum(int((e or {}).get("cost_musd") or 0) for _, e in reqs)  # what the Root counts: settled + held
    want = {(s, c) for s in SURFACES for c in ("L1", "L2", "L3", "L4", "L5", "L6")} | {("messages", "L7")}
    final = {}
    for r in ev["results"]:
        if not r.get("retried"):
            final[(r["surface"], r["check"])] = r
    missing = sorted(f"{s} {c}" for s, c in want - set(final))
    run = {
        "every_check_ran": not missing,
        "every_check_passed": all(r["pass"] for r in final.values()) and not missing,
        "root_total_ge_list_price": root_total >= list_total,
        "key_only_in_the_test_keyfile": keyhits == ["r/keys/providers/deepseek"],
        "no_credential_header_in_streams": all(not s.get("headers_found") for s in ev["streams"]),
        "requests_le_48": len(reqs) <= REQUESTS_PER_DAY,
        "booked_within_cap": booked <= STOP_MUSD,
        "unpriced_requests_explained": not unpriced_bad,
        # E-H1: the guard passed before the key, and every Root run that started was confined before its first line
        "body_confined": (isinstance(ev.get("guard"), dict) and ev["guard"].get("problems") == [] and bool(ev.get("access"))
                          and all("problems" not in a for a in ev["access"])),
    }
    if ev["mode"] == "live":
        run["every_request_offpeak"] = bool(windows_priced) and (
            windows_priced == ["offpeak"] or (allow_peak and set(windows_priced) <= {"offpeak", "peak"}))
    return run, missing, {"root_total_musd": root_total, "list_total_musd": list_total, "held_musd": held_total,
                          "booked_musd": booked, "windows": windows, "windows_priced": windows_priced, "unpriced": unpriced,
                          "requests": len(reqs), "max_req_bytes": max([int(s.get("req_bytes") or 0) for s, _ in reqs] or [0])}


# ---------------------------------------------------------------------------------------------------------- entry points
def main(argv):
    cmd = argv[1] if len(argv) > 1 else ""
    if cmd == "charter":
        mode, tpl, const, port, out = argv[2:7]
        text = charter(open(tpl).read(), open(const).read(), mode, None if port == "-" else port)
        with open(out, "w") as f:
            f.write(text)
        return 0
    if cmd == "mock-script":
        with open(argv[3], "w") as f:
            f.write(mock_script(argv[2]))
        return 0
    if cmd == "kernel-config":  # kernel-config BASE OUT KEY=VALUE…  (the shell's first write, before the first start)
        table = dict(x.split("=", 1) for x in argv[4:])
        with open(argv[3], "w") as f:
            f.write(kernel_config(open(argv[2]).read(), table))
        return 0
    if cmd == "peak":  # peak CATALOG MINUTES → exit 0 off-peak, 1 with the reason (pricing only; PV19_ALLOW_PEAK skips it)
        why = peak_reason(utcnow(), int(argv[3]), parse_calendar(open(argv[2]).read()))
        if why:
            print(why)
            return 1
        return 0
    if cmd == "day":  # day MINUTES → exit 0 inside one UTC day, 1 with the reason (G-H1: the Root's bound; no override)
        why = day_reason(utcnow(), int(argv[2]))
        if why:
            print(why)
            return 1
        return 0
    if cmd == "owndir":  # owndir PATH...  (G-N3)
        why = [w for w in (own_dir_problem(p) for p in argv[2:]) if w]
        if why:
            print("; ".join(why))
            return 1
        return 0
    if cmd == "rmkey":  # rmkey D  (G-N3/G-N4: exit 1 when a folder on the way is not this user's own)
        res = remove_key(argv[2])
        print(res)
        return 1 if res.startswith("refused") else 0
    if cmd == "lock":  # lock LOCKDIR PID  (G-N6)
        why = take_lock(argv[2], int(argv[3]))
        if why:
            print(why)
            return 1
        return 0
    if cmd == "unlock":  # unlock LOCKDIR PID
        release_lock(argv[2], argv[3])
        return 0
    if cmd == "outcheck":  # outcheck OUT REPO HOME → the resolved OUT, or exit 1 with the reason (G-N5)
        why = out_problem(argv[2], argv[3], argv[4])
        print(why or os.path.realpath(argv[2]))
        return 1 if why else 0
    if cmd == "begin":  # begin OUT VERDICT MODE  (G-H2)
        started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        for x in begin(argv[2], argv[3], argv[4], started):
            print(f"set aside (an earlier run's output): {os.path.join(argv[2], x)}")
        return 0
    if cmd == "drop-leaks":  # drop-leaks OUT VERDICT HITS  (G-N5; exit 1 when a hit was not this run's and was kept)
        hits = [x for x in open(argv[4]).read().splitlines() if x]
        deleted, kept = drop_leaks(argv[2], argv[3], hits)
        for f in deleted:
            print(f"deleted (it held the key; written by this run): {f}")
        for f in kept:
            print(f"NOT deleted (it holds the key, but this run did not write it): {f}")
        return 1 if kept else 0
    if cmd == "reap":  # reap D PW_HOME [--check]  (F-H2; exit 2 with the pids when processes of the test homes remain)
        left = reap(argv[2], argv[3], "--check" in argv[4:])
        for p, c in left:
            print(f"  still alive: pid {p}  {c[:160]}")
        return 2 if left else 0
    if cmd == "finish":  # finish D OUT_DIR VERDICT POSTHITS OWNER_RC
        hits = [x for x in open(argv[5]).read().split() if x] if os.path.exists(argv[5]) else []
        return finish(argv[2], argv[3], argv[4], hits, argv[6])
    if cmd == "mark-fail":  # mark-fail VERDICT REASON
        mark_fail(argv[2], argv[3])
        return 0
    if cmd == "snap":  # snap HOME REPO EXCLUDE...  (metadata only)
        sys.stdout.write(snapshot(argv[2], argv[3] if len(argv) > 3 and argv[3] != "-" else None, argv[4:]))
        return 0
    if cmd == "guard":  # guard --mode MODE D OUT  (before the key; exit 0 only when confined and bounded)
        mode, d, out = argv[3], argv[4], argv[5]
        bad = env_problems(os.environ)
        if bad:
            print(f"refused: the harness's environment has {bad}", file=sys.stderr)
            return 2
        r = Run(d, mode)
        try:
            problems, rec = r.guard(os.path.join(r.rh, "keys", "providers", "deepseek"))
        except (OSError, ValueError) as e:
            problems, rec = [f"guard: {e}"], {}
        finally:
            r.stop_root()
        rec["problems"] = problems
        with open(out, "w") as f:
            json.dump(rec, f, indent=1, sort_keys=True)
        for p in problems:
            print(f"guard: {p}", file=sys.stderr)
        return 0 if not problems else 1
    if cmd == "run":
        mode, d, out = argv[3], argv[4], argv[5]
        bad = env_problems(os.environ)
        if bad:
            print(f"refused: the harness's environment has {bad}", file=sys.stderr)
            return 2
        r = Run(d, mode)
        t0 = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        try:
            r.run()
        finally:
            r.stop_root()
        streams = r.collect_streams()
        doc = evidence_doc(r, streams, t0, time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()))
        with open(out, "w") as f:
            json.dump(doc, f, indent=1, sort_keys=True)
        return 0
    if cmd == "verdict":
        d, evp, keyhits_p, out_dir, verdict_p, tgz, allow_peak = argv[2:9]
        ev = json.load(open(evp))
        keyhits = sorted(x for x in open(keyhits_p).read().split() if x)
        stream_key = [x for x in keyhits if x.startswith("sse/")]
        run, missing, totals = judge_run(ev, keyhits, allow_peak == "1")
        copied, held = [], []
        for s in ev["streams"]:
            if "path" not in s:
                continue
            why = stream_hold_reasons(s, s["path"] in stream_key)
            if why:
                held.append({"path": s["path"], "headers": s["headers_found"], "id_fields": s["id_fields"],
                             "key": s["path"] in stream_key, "why": why})
                continue
            dst = os.path.join(out_dir, s["path"])
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            with open(os.path.join(d, s["path"]), "rb") as fi, open(dst, "wb") as fo:
                fo.write(fi.read())
            copied.append(s["path"])
        carriers = {}
        for s in ev["streams"]:
            if "carrier" in s:
                c = carriers.setdefault(s["surface"], {"event_types": set(), "reasoning_fields": set()})
                c["event_types"] |= set(s["carrier"]["event_types"])
                c["reasoning_fields"] |= set(s["carrier"]["reasoning_fields"])
        sha = hashlib.sha256(open(tgz, "rb").read()).hexdigest()
        alignment = None
        if ev["mode"] == "mock":  # round 5: each scripted turn answered a request of its own check (the mock's record)
            logs, bodies = read_mock_record(os.path.join(d, "mock"))
            probs, rows = mock_alignment(mock_turns(ev["nonce"]), logs, bodies)
            run["mock_turns_aligned"] = bool(rows) and not probs
            alignment = {"problems": probs, "turns": rows}
        partial = bool(ev["stopped"]) or bool(missing)
        ok = all(run.values()) and not partial
        v = {"v": 1, "gate": "PV-19 (providers-v2 §3.10.1)", "mode": ev["mode"], "bundle": os.path.basename(tgz), "bundle_sha256": sha,
             "window_utc": ev["window_utc"], "result": "PASS" if ok else ("PARTIAL" if partial else "FAIL"), "stopped": ev["stopped"],
             "missing_checks": missing, "checks": ev["results"], "run_checks": run, "totals": totals, "spent_musd": ev["spent_musd"],
             "bounds": {"root": {"requests_per_day": REQUESTS_PER_DAY, "bytes_per_day": BYTES_PER_DAY},
                        "kernel": {"max_request_bytes": MAX_REQUEST_BYTES},
                        "body_test_mode": {"INIT_TEST_MAX_TOKENS": MAX_TOKENS, "L4": MAX_TOKENS_L4},
                        "goal_usd": GOAL_USD, "watchdog_musd": [NO_NEW_CHECK_MUSD, STOP_MUSD]},
             "tables": ev["tables"], "segments": ev["segments"], "balance_reconciliation": BALANCE,
             "streams": {"captured": len([s for s in ev["streams"] if "path" in s]), "copied_to": out_dir, "copied": copied,
                         "held_in_test_home": held, "source": "kernel trace store (INIT_HOME/vault/traces/v1, [traces] store_bodies)"},
             "carriers": {k: {x: sorted(y) for x, y in c.items()} for k, c in carriers.items()},
             "key_files": keyhits, "request_counts": request_tells(ev["results"]),
             "access": ev.get("access"), "guard": ev.get("guard")}
        if ev["mode"] == "mock":
            v["mock_alignment"] = alignment
            v["mock_not_exercised"] = ["DeepSeek's real 400 bodies and wording", "the provider's real reasoning carriers on Messages "
                                       "and Responses", "off-peak windows (the trusted clock takes no loopback Date sample: peak, "
                                       "clock_doubt)", "real cache reads (simulated by --simulate-cache)", "real max_tokens truncation "
                                       "(scripted)"]
        with open(verdict_p, "w") as f:
            json.dump(v, f, indent=1, sort_keys=True)
            f.write("\n")
        print(f"PV-19 {ev['mode']}: {v['result']}  ({totals['requests']} requests, Root {totals['root_total_musd']} µUSD "
              f"vs list {totals['list_total_musd']} µUSD settled, {totals['held_musd']} µUSD held, booked "
              f"{totals['booked_musd']} µUSD; priced windows {totals['windows_priced']}; stopped: {ev['stopped'] or 'no'})")
        for u in totals["unpriced"]:
            print(f"  unpriced: {u['id']} status {u['status']} cost {u['cost_musd']} reserved {u['reserved_musd']} "
                  f"window {u['window']} ({u['window_reason']}): {u['why']}")
        for r in ev["results"]:
            want = exact_requests(r["check"], r["surface"])
            exp = "" if want is None else f" (expected {want}{'' if r['requests'] == want else ': OFF, see E-H2'})"
            print(f"  {r['surface']:<17} {r['check']}  {'PASS' if r['pass'] else 'FAIL'}{'  (retried)' if r.get('retried') else ''}"
                  f"  requests {r['requests']}{exp} statuses {r['statuses']}")
        for k, x in run.items():
            print(f"  run: {k:<34} {'PASS' if x else 'FAIL'}")
        if missing:
            print(f"  not run: {', '.join(missing)}")
        print(f"staged verdict: {verdict_p} (the final result follows the post checks)")
        return 0 if ok else (3 if partial else 1)
    print(__doc__, file=sys.stderr)
    return 64


if __name__ == "__main__":
    sys.exit(main(sys.argv))
