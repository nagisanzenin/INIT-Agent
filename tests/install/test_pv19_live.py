"""scripts/pv19-live.sh and scripts/pv19_live.py (v0.6.0 PV-19, providers-v2 §3.10.1; build/status/lanes-060/PV19.md).

The parts that need no bundle and spend nothing: the off-peak refusal (DeepSeek's schedule, the CN calendar parsed from
root/catalog/models.toml), the watchdog thresholds ($0.25 / $0.40 / 48 requests), the kernel-config and charter writers
(only the PV-19 test variables; no test_mode on the live charter; the bounds), the ledger / session-log comparison and the
list price, the trace-store reader, the stream scrub (credential headers, account / organisation ids, the key), the mock
script, the verdict on synthetic evidence, and the wrapper's refusals. Stdlib only.
"""
import datetime
import hashlib
import importlib.util
import json
import os
import re
import shutil
import subprocess
import contextlib
import io
import tempfile
import time
import unittest
from unittest import mock

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SCRIPT = os.path.join(REPO, "scripts", "pv19-live.sh")
spec = importlib.util.spec_from_file_location("pv19_live", os.path.join(REPO, "scripts", "pv19_live.py"))
pv = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pv)
CAL = pv.parse_calendar(open(os.path.join(REPO, "root", "catalog", "models.toml")).read())
TEMPLATE = open(os.path.join(REPO, "root", "crates", "init-root", "assets", "charter-template.toml")).read()
CONST = open(os.path.join(REPO, "root", "crates", "init-root", "assets", "CONSTITUTION.md")).read()


def utc(s):
    return datetime.datetime.strptime(s, "%Y-%m-%d %H:%M")


class Window(unittest.TestCase):
    def test_calendar_parsed_from_the_catalog(self):
        self.assertIn("2026-10-01", CAL["dates"])
        self.assertIn("2026-10-10", CAL["workdays"])
        self.assertRegex(CAL["known_through"], r"^\d{4}-12-31$")

    def test_offpeak_span_passes(self):
        # Tue 2026-11-10: 10:00-01:00 UTC is off-peak; 150 minutes from 10:30 stays inside it
        self.assertIsNone(pv.peak_reason(utc("2026-11-10 10:30"), 150, CAL))
        self.assertIsNone(pv.peak_reason(utc("2026-11-14 02:00"), 150, CAL), "Saturday")

    def test_peak_and_margins_refuse(self):
        for t, why in [("2026-11-10 02:00", "peak"), ("2026-11-10 09:59", "peak"),
                       ("2026-11-10 04:20", "peak"),      # 06:00 within 150 min
                       ("2026-11-10 10:05", "peak"),      # inside the 15-minute margin after 10:00
                       ("2026-11-10 22:40", "peak")]:     # 01:00 next day within 150 min
            self.assertTrue((pv.peak_reason(utc(t), 150, CAL) or "").startswith(why), t)

    def test_calendar_doubt_and_unknown_dates_refuse(self):
        # 2026-10-10 is a make-up workday (a Saturday): billed with doubt, so refused
        self.assertTrue(pv.peak_reason(utc("2026-10-10 12:00"), 60, CAL).startswith("holiday_doubt"))
        self.assertTrue(pv.peak_reason(utc("2026-10-02 12:00"), 60, CAL).startswith("holiday_doubt"))
        late = dict(CAL, known_through="2026-11-10")
        self.assertTrue(pv.peak_reason(utc("2026-11-10 20:00"), 60, late).startswith("calendar_unknown"))


class Watchdog(unittest.TestCase):
    def test_no_new_check_at_025(self):
        self.assertTrue(pv.may_start(249_999, 0))
        self.assertFalse(pv.may_start(250_000, 0))
        self.assertFalse(pv.may_start(None, 0), "no reading, no new check")

    def test_request_ceiling_counts_the_checks_expected_requests(self):
        self.assertTrue(pv.may_start(0, 43, 5))
        self.assertFalse(pv.may_start(0, 44, 5))
        self.assertFalse(pv.may_start(0, 48, 1))

    def test_stop_at_040_or_48_requests(self):
        self.assertFalse(pv.must_stop(399_999, 47))
        self.assertTrue(pv.must_stop(400_000, 0))
        self.assertTrue(pv.must_stop(0, 48))
        self.assertFalse(pv.must_stop(None, 0), "one unreadable poll")
        self.assertFalse(pv.must_stop(None, 0, 9))
        self.assertTrue(pv.must_stop(None, 0, 10), "ten in a row")

    def test_bounds_are_the_coordinators(self):
        self.assertEqual((pv.REQUESTS_PER_DAY, pv.BYTES_PER_DAY, pv.MAX_REQUEST_BYTES, pv.MAX_TOKENS, pv.MAX_TOKENS_L4),
                         (48, 6_000_000, 64_000, 2048, 64))
        self.assertEqual((pv.GOAL_USD, pv.NO_NEW_CHECK_MUSD, pv.STOP_MUSD), ("0.40", 250_000, 400_000))
        # the strict figure (PV19.md): input ≤ min(48 × 64,000, 6 MB) / 3.5 B per token at $0.30/M, output ≤ 48 × 2048 at $1.20/M
        worst = min(48 * 64_000, 6_000_000) / 3.5 * 0.30 / 1e6 + 48 * 2048 * 1.20 / 1e6
        self.assertLess(worst, 0.40)


class Configs(unittest.TestCase):
    BASE = "schema_version = 2\n[model]\nprovider = \"deepseek\"\nid = \"deepseek-flash\"\n"

    def test_kernel_config_holds_only_the_pv19_variables(self):
        for surface in pv.SURFACES:
            for extras in ({}, {"INIT_TEST_FORCE_EPOCH": "2"}, {"INIT_TEST_BAD_REQUEST": "1"}, {"INIT_TEST_MAX_TOKENS": "64"}):
                t = pv.table_for(surface, extras)
                text = pv.kernel_config(self.BASE, t)
                self.assertTrue(text.startswith(self.BASE))
                block = text[len(self.BASE):]
                self.assertIn("[proxy]\ntest_mode = true\nmax_request_bytes = 64000\n", block)
                got = dict(re.findall(r'^(INIT_TEST_[A-Z_]+) = "([^"]*)"$', block, re.M))
                self.assertEqual(got, t)
                self.assertLessEqual(set(got), set(pv.ALLOWED_TEST_ENV))
        self.assertEqual(pv.table_for("messages", {})["INIT_TEST_MAX_TOKENS"], "2048")

    def test_kernel_config_refusals(self):
        for bad in ({"INIT_TEST_API": "messages", "INIT_TEST_IDLE_TIMEOUT_MS": "1"}, {"INIT_TEST_API": "converse"},
                    {"PATH": "/x"}, {"INIT_TEST_API": "messages", "INIT_TEST_MAX_TOKENS": "0"},
                    {"INIT_TEST_API": "messages", "INIT_TEST_BAD_REQUEST": "1;x"}):
            with self.assertRaises(ValueError, msg=str(bad)):
                pv.kernel_config(self.BASE, bad)
        for base in (self.BASE + "[proxy]\nx = 1\n", self.BASE + "[supervise]\nsettle_s = 1\n", self.BASE + "[supervise.disk]\n"):
            with self.assertRaises(ValueError):
                pv.kernel_config(base, pv.table_for("messages", {}))

    def test_env_problems(self):
        self.assertEqual(pv.env_problems({"PATH": "/bin", "HOME": "/h"}), [])
        self.assertEqual(pv.env_problems({"INIT_TEST": "1", "INIT_TEST_API": "m", "INIT_FAULT": "x", "INIT_HOME": "/i"}),
                         ["INIT_FAULT", "INIT_TEST", "INIT_TEST_API"])

    def test_live_charter(self):
        t = pv.charter(TEMPLATE, CONST, "live")
        self.assertNotIn("test_mode", t)
        self.assertNotRegex(t, r"(?m)^\[root\]")
        self.assertIn('destinations = ["api.deepseek.com:443"]', t)
        self.assertIn("requests_per_day = 48\n", t)
        self.assertIn("bytes_per_day = 6000000\n", t)
        self.assertIn('day_usd = "1.00"', t)
        self.assertIn("disk_min_free_gib = 5\n", t)
        paths = json.loads(re.search(r"(?m)^paths = (\[.*\])$", t).group(1))
        self.assertTrue({"chat/completions", "responses", "anthropic/v1/messages"} <= set(paths))
        m = re.search(r'(?m)^\[actions\.providers\.models\."deepseek-flash"\]\n((?:[^\[\n].*\n|\n)*)', t)
        self.assertEqual(m.group(1).strip(), "min_level = 0", "no price key: the catalog prices it, with windows")
        self.assertIn("[constitution]", t)
        # install.sh reads the model from the first models header
        self.assertEqual(re.findall(r'(?m)^\[actions\.providers\.models\."(.*)"\]$', t), ["deepseek-flash"])

    def test_charter_confines_the_body_in_both_modes(self):
        # E-H1: the review's three lines, inside [sandbox], and nothing else changed there
        for t in (pv.charter(TEMPLATE, CONST, "live"), pv.charter(TEMPLATE, CONST, "mock", 4242)):
            sb = pv.toml_section(t, "sandbox")
            self.assertEqual([pv.toml_value(sb, k) for k in ("mode", "allow_full", "read_home", "extra_read", "read_deny")],
                             ["workspace", "false", "false", "[]", "[]"])
            self.assertEqual(pv.charter_problems(t, "live" if "test_mode" not in t else "mock"), [])
        self.assertEqual(pv.toml_value(pv.toml_section(TEMPLATE, "sandbox"), "mode"), "full", "the template's default is full")

    def test_charter_problems_read_back(self):
        live = pv.charter(TEMPLATE, CONST, "live")
        for old, new, why in (('mode = "workspace"', 'mode = "full"', "sandbox.mode"),
                              ("allow_full = false", "allow_full = true", "sandbox.allow_full"),
                              ("read_home = false", "read_home = true", "sandbox.read_home"),
                              ("extra_read = []", 'extra_read = ["/Users/o"]', "sandbox.extra_read"),
                              ("requests_per_day = 48\n", "requests_per_day = 49\n", "requests_per_day"),
                              ("bytes_per_day = 6000000\n", "bytes_per_day = 8000000000\n", "bytes_per_day")):
            bad = pv.charter_problems(live.replace(old, new, 1), "live")
            self.assertTrue(any(why in b for b in bad), (why, bad))
        # a bound under another table (one the Root does not read for the class) is not the bound
        moved = live.replace("requests_per_day = 48\n", "", 1).replace("[sandbox]\n", "[sandbox]\nrequests_per_day = 48\n", 1)
        self.assertTrue(any("actions.providers.requests_per_day" in b for b in pv.charter_problems(moved, "live")))
        self.assertTrue(any("test_mode" in b for b in pv.charter_problems(live + "\n[root]\ntest_mode = true\n", "live")))
        self.assertTrue(any("more than one" in b for b in pv.charter_problems(live + "\n[sandbox]\nmode = \"full\"\n", "live")))

    def test_kernel_config_read_back(self):
        good = pv.kernel_config(self.BASE + "[sandbox]\ntoolchain = \"\"\n", pv.table_for("messages", {"INIT_TEST_FORCE_EPOCH": "2"}))
        self.assertEqual(pv.kernel_config_problems(good), [])
        for text, why in ((good.replace("max_request_bytes = 64000", "max_request_bytes = 33554432"), "max_request_bytes"),
                          (good.replace("test_mode = true", "test_mode = false"), "test_mode"),
                          (good + 'INIT_TEST_IDLE_TIMEOUT_MS = "1"\n', "INIT_TEST_IDLE_TIMEOUT_MS"),
                          (good + "[proxy]\nmax_request_bytes = 1\n", "[proxy] appears 2"),
                          (good.replace("[proxy]\ntest_mode = true\nmax_request_bytes = 64000\n", "[proxy]\ntest_mode = true\n"),
                           "max_request_bytes"),
                          (good.replace('INIT_TEST_API = "messages"\n', ""), "no INIT_TEST_API")):
            bad = pv.kernel_config_problems(text)
            self.assertTrue(any(why in b for b in bad), (why, bad))

    def test_install_json_names_the_test_homes(self):
        info = {"root_home": "/p/r", "init_home": "/p/i", "bin_dir": "/p/home/.local/bin"}
        self.assertEqual(pv.install_problems(info, "/p/r", "/p/i", "/p/home/.local/bin"), [])
        self.assertTrue(pv.install_problems(dict(info, init_home="/Users/o/.init"), "/p/r", "/p/i", "/p/home/.local/bin"))
        self.assertTrue(pv.install_problems(dict(info, root_home=None), "/p/r", "/p/i", "/p/home/.local/bin"))

    def test_access_view_must_be_workspace_only_on_the_scratch_folder(self):
        self.assertEqual(pv.access_problems(ACCESS_OK, WS), [])
        for k, v in (("access", "full"), ("access", "workspace"), ("access", "none"), ("full", True), ("allow_full", True),
                     ("read_home", True), ("mode", "full"), ("restart_pending", True), ("workspace", "/Users/o"),
                     ("workspace", None)):
            self.assertTrue(pv.access_problems(dict(ACCESS_OK, **{k: v}), WS), (k, v))
        self.assertTrue(pv.access_problems(ACCESS_OK, ""), "no scratch workspace given")
        self.assertTrue(pv.access_problems(None, WS))

    def test_egress_stats_carry_the_volume_bounds(self):
        st = {"classes": [{"id": "crates", "requests_limit": 1}, {"id": "providers", "requests_limit": 48, "bytes_limit": 6_000_000}]}
        self.assertEqual(pv.ceilings_problems(st), [])
        self.assertTrue(pv.ceilings_problems({"classes": [{"id": "providers", "requests_limit": 100000, "bytes_limit": 6_000_000}]}))
        self.assertTrue(pv.ceilings_problems({"classes": [{"id": "providers", "requests_limit": 48, "bytes_limit": 8_000_000_000}]}))
        self.assertTrue(pv.ceilings_problems({}))

    def test_mock_charter(self):
        t = pv.charter(TEMPLATE, CONST, "mock", 4242)
        self.assertIn('destinations = ["127.0.0.1:4242"]', t)
        self.assertIn('[actions.providers.providers.deepseek]\nhost = "127.0.0.1:4242"', t)
        self.assertIn("[root]\ntest_mode = true\n", t)
        with self.assertRaises(ValueError):
            pv.charter(TEMPLATE, CONST, "mock")
        with self.assertRaises(ValueError):
            pv.charter(TEMPLATE + "\n[root]\ntest_mode = true\n", CONST, "live")


def end(input_, cr, out, status=200, window="offpeak", cost=None, finish="stop"):
    e = {"t": "end", "status": status, "finish": finish, "window": window,
         "usage": {"input": input_, "cache_read": cr, "output": out} if status < 400 else None}
    e["cost_musd"] = pv.list_price(e) if cost is None and status < 400 else (cost or 0)
    return e


class Parsers(unittest.TestCase):
    def test_tokens_agree_rule(self):
        e = end(1000, 600, 50)
        m = {"usage": {"input_tokens": 400, "cache_read_tokens": 600, "cache_write_tokens": 0, "output_tokens": 50}}
        self.assertTrue(pv.tokens_agree(e, m))
        m["usage"]["output_tokens"] = 51
        self.assertFalse(pv.tokens_agree(e, m))

    def test_list_price_by_window(self):
        e = end(1_000_000, 0, 0, window="peak")
        self.assertEqual(pv.list_price(e), 300_000)
        self.assertEqual(pv.list_price(end(1_000_000, 0, 0, window="offpeak")), 150_000)
        self.assertEqual(pv.list_price(end(1_000_000, 1_000_000, 1_000_000, window="offpeak")), 3_000 + 600_000)
        self.assertEqual(pv.list_price(end(1, 0, 0, window="standard")), 1, "anything but offpeak is priced at peak, rounded up")

    def test_ledger_requests_pairs_starts_and_ends(self):
        recs = [{"t": "start", "id": "a", "provider": "deepseek", "model": "deepseek-flash", "lane": "live", "at": "2026-11-10T12:00:00Z"},
                {"t": "start", "id": "b", "provider": "deepseek", "model": "deepseek-flash", "lane": "sealed"},
                {"t": "end", "id": "a", "status": 200}]
        got = pv.ledger_requests(recs)
        self.assertEqual([(s["id"], e and e["status"]) for s, e in got], [("a", 200)])
        self.assertEqual(pv.ms_of("2026-11-10T12:00:00.250Z"), 1_794_312_000_250)

    def test_chain_digest(self):
        n = "abc123"
        prev = hashlib.sha256(b"pv19-abc123-1").hexdigest()[:12]
        for k in (2, 3, 4):
            prev = hashlib.sha256(f"{prev}-{k}".encode()).hexdigest()[:12]
        self.assertEqual(pv.chain_digest(n), prev)
        sh = subprocess.run(["/bin/sh", "-c", "printf %s pv19-abc123-1 | shasum -a 256 | cut -c1-12"], capture_output=True, text=True)
        self.assertEqual(sh.stdout.strip(), hashlib.sha256(b"pv19-abc123-1").hexdigest()[:12], "the owner line's command")


def pack(path, blobs):
    """A trace pack (INB1 | kind | len LE | sha256 | payload); returns the refs."""
    refs, off = [], 0
    with open(path, "wb") as f:
        for kind, data in blobs:
            h = hashlib.sha256(data).digest()
            f.write(b"INB1" + bytes([kind]) + len(data).to_bytes(4, "little") + h + data)
            refs.append({"h": h.hex(), "o": off, "n": len(data)})
            off += 41 + len(data)
    return refs


CC_SSE = (b'data: {"id":"x","object":"chat.completion.chunk","choices":[{"delta":{"reasoning_content":"r"}}]}\n\n'
          b'data: {"id":"x","choices":[{"delta":{"content":"pv19"}}],"usage":{"prompt_tokens":5}}\n\ndata: [DONE]\n\n')


class Streams(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="pv19t-", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.tmp)

    def test_trace_store_reader(self):
        td = os.path.join(self.tmp, "v1")
        os.makedirs(os.path.join(td, "packs", "202611"))
        os.makedirs(os.path.join(td, "req"))
        refs = pack(os.path.join(td, "packs", "202611", "000001.pack"), [(1, b"head"), (3, CC_SSE)])
        ref = dict(refs[1], p="202611/000001")
        with open(os.path.join(td, "req", "2026-11-10.jsonl"), "w") as f:
            f.write(json.dumps({"t": "start", "req_id": "r1", "ts": "2026-11-10T12:00:00Z", "route": "POST chat/completions"}) + "\n")
            f.write("not json\n")
            f.write(json.dumps({"t": "end", "req_id": "r1", "status": 200, "resp": ref}) + "\n")
        recs = pv.trace_records(td)
        self.assertEqual(recs["r1"]["start"]["route"], "POST chat/completions")
        kind, body = pv.read_blob(os.path.join(td, "packs"), recs["r1"]["end"]["resp"])
        self.assertEqual((kind, body), (3, CC_SSE))
        with self.assertRaises(ValueError):
            pv.read_blob(os.path.join(td, "packs"), dict(ref, n=ref["n"] + 1))
        with self.assertRaises(ValueError):
            pv.read_blob(os.path.join(td, "packs"), dict(ref, h="0" * 64))

    def test_scrub_headers_ids_and_carrier(self):
        self.assertEqual(pv.header_findings(CC_SSE), [])
        self.assertEqual(pv.header_findings(b"x\nAuthorization: Bearer sk\nX-Api-Key: k"), ["authorization", "x-api-key"])
        self.assertEqual(pv.id_fields(CC_SSE), [])
        s = b'data: {"type":"response.created","response":{"id":"resp_1","organization":"org-9","user":null,"account_id":""}}\n'
        self.assertEqual(pv.id_fields(s), [("response.organization", "org-9")])
        s2 = b'data: {"message":{"usage":{}},"items":[{"project_id":"p1"}]}\n'
        self.assertEqual(pv.id_fields(s2), [("items[].project_id", "p1")])
        c = pv.carrier(CC_SSE)
        self.assertIn("reasoning_content", c["reasoning_fields"])
        m = pv.carrier(b'event: content_block_delta\ndata: {"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"t"}}\n')
        self.assertIn("content_block_delta", m["event_types"])
        self.assertIn("thinking", m["reasoning_fields"])


class Lines(unittest.TestCase):
    def test_l2_spells_out_each_call(self):
        # live round 1: "Call k (k = 2, 3, 4) runs: …-k" was read as a literal -k on Responses, twice
        line = pv.lines("n0")["L2"]
        self.assertNotIn("-k ", line)
        self.assertNotIn("Call k", line)
        self.assertIn("printf %s pv19-n0-1 | shasum -a 256 | cut -c1-12 .", line)
        for k in (2, 3, 4):
            self.assertIn(f"Call {k} runs: printf %s <the 12 characters call {k - 1} printed>-{k} | shasum -a 256 | cut -c1-12 .",
                          line)
        # following the line literally gives the judged digest
        prev = hashlib.sha256(b"pv19-n0-1").hexdigest()[:12]
        for k in (2, 3, 4):
            prev = hashlib.sha256(f"{prev}-{k}".encode()).hexdigest()[:12]
        self.assertEqual(prev, pv.chain_digest("n0"))
        self.assertTrue(line.startswith("PV-19 L2. ") and line.endswith("reply with only the 12 characters it printed."))


class MockScript(unittest.TestCase):
    def test_turns_in_plan_order(self):
        lines = [json.loads(x) for x in pv.mock_script("n0").splitlines()]
        self.assertEqual(lines[0]["kind"], "meta")
        turns = lines[1:]
        # per surface: L1 1, L2 5, L3 1, L5 2, L4 2 (max_tokens + a stall the harness interrupts); CC L6's fallback 2; L7 1
        self.assertEqual(len(turns), 3 * 11 + 2 + 1)
        self.assertEqual([t["reply"]["stop"] for t in turns if t.get("reply", {}).get("stop") == "max_tokens"], ["max_tokens"] * 3)
        l2_last = [t for t in turns if t.get("reply", {}).get("text") == pv.chain_digest("n0")]
        self.assertEqual(len(l2_last), 6, "L2's answer and L3's, per surface")
        self.assertEqual(sum(1 for t in turns if t.get("fault", {}).get("kind") == "stall"), 3)
        for t in turns:
            self.assertEqual(t["v"], 1)
            self.assertEqual(t["kind"], "turn")


def evidence(results, keyhits_ok=True, windows=("offpeak",), streams=None, stopped=None, mode="live"):
    ledger = [{"start": {"t": "start", "id": str(i), "req_bytes": 30_000}, "end": end(30_000, 20_000, 100, window=w)}
              for i, w in enumerate(windows)]
    return {"mode": mode, "window_utc": ["a", "b"], "results": results, "segments": [], "tables": [], "stopped": stopped,
            "streams": streams or [], "ledger": ledger, "spent_musd": 1234, "guard": {"problems": []},
            "access": [{"t_utc": "a", "access": ACCESS_OK}]}


WS = "/Users/o/init-pv19-live/project"
ACCESS_OK = {"access": "workspace_only", "allow_full": False, "full": False, "mode": "workspace", "read_home": False,
             "restart_pending": False, "snapshot": None, "workspace": WS}


def all_results():
    out = [{"surface": s, "check": c, "pass": True, "requests": 1, "statuses": [200]} for s in pv.SURFACES
           for c in ("L1", "L2", "L3", "L4", "L5", "L6")]
    return out + [{"surface": "messages", "check": "L7", "pass": True, "requests": 1, "statuses": [200]}]


class RunVerdict(unittest.TestCase):
    KEY = ["r/keys/providers/deepseek"]

    def test_all_pass(self):
        run, missing, totals = pv.judge_run(evidence(all_results()), self.KEY, False)
        self.assertEqual(missing, [])
        self.assertTrue(all(run.values()), run)
        self.assertGreaterEqual(totals["root_total_musd"], totals["list_total_musd"])
        self.assertEqual(totals["max_req_bytes"], 30_000)

    def test_offpeak_is_judged_over_priced_requests_and_each_other_is_explained(self):
        ev = evidence(all_results(), windows=("offpeak", "offpeak"))
        cut = {"t": "end", "status": 200, "finish": None, "window": "peak", "window_reason": "clock_doubt", "usage": None,
               "cost_musd": 10_616, "flags": ["usage_estimated"]}
        refused = {"t": "end", "status": 422, "finish": None, "window": "peak", "usage": None, "cost_musd": 0, "flags": []}
        ev["ledger"] += [{"start": {"t": "start", "id": "cut", "req_bytes": 35_000, "reserved_musd": 10_700}, "end": cut},
                         {"start": {"t": "start", "id": "ref", "req_bytes": 35_000, "reserved_musd": 10_700}, "end": refused}]
        # a cut Messages stream is booked from its early input usage (`usage_partial`): priced, in the window check
        partial = {"t": "end", "status": 200, "finish": None, "window": "offpeak", "window_reason": "cheap",
                   "usage": {"input": 7505, "cache_read": 7360, "output": 1, "partial": True}, "cost_musd": 165,
                   "flags": ["client_gone", "usage_partial"]}
        ev["ledger"].append({"start": {"t": "start", "id": "part", "req_bytes": 30_000, "reserved_musd": 9_084}, "end": partial})
        run, _m, totals = pv.judge_run(ev, self.KEY, False)
        self.assertTrue(run["every_request_offpeak"], totals)
        self.assertTrue(run["unpriced_requests_explained"], totals["unpriced"])
        self.assertEqual([(u["id"], u["why"]) for u in totals["unpriced"]], [("cut", "usage_estimated"), ("ref", "refused")])
        self.assertEqual(totals["windows"], ["offpeak", "peak"])
        self.assertEqual(totals["windows_priced"], ["offpeak"])
        self.assertEqual(totals["held_musd"], 10_616)
        self.assertEqual(totals["booked_musd"], totals["root_total_musd"] + 10_616 + 165, "settled + held + the partial")
        self.assertTrue(run["booked_within_cap"])
        # a hold above its reservation, a refusal that cost money, a request with no end: unexplained
        for bad in ({**cut, "cost_musd": 10_701}, {**refused, "cost_musd": 5}, None):
            ev2 = json.loads(json.dumps(ev))
            ev2["ledger"][-2]["end"] = bad
            r2, _m, t2 = pv.judge_run(ev2, self.KEY, False)
            self.assertFalse(r2["unpriced_requests_explained"], bad)
            self.assertIn("unexplained", [u["why"] for u in t2["unpriced"]])
        # a priced request in the peak window still fails: a completed one, or the partial one
        for i in (0, -1):
            ev3 = json.loads(json.dumps(ev))
            ev3["ledger"][i]["end"]["window"] = "peak"
            self.assertFalse(pv.judge_run(ev3, self.KEY, False)[0]["every_request_offpeak"], i)
        # a hold is never a pricing decision, even if its record carried a usage object
        ev4 = json.loads(json.dumps(ev))
        ev4["ledger"][-3]["end"]["usage"] = {"input": 1, "cache_read": 0, "output": 1}
        self.assertTrue(pv.judge_run(ev4, self.KEY, False)[0]["every_request_offpeak"])

    def test_the_cap_is_judged_on_settled_plus_held(self):
        ev = evidence(all_results())
        held = {"t": "end", "status": 200, "finish": None, "window": "peak", "usage": None,
                "cost_musd": pv.STOP_MUSD, "flags": ["usage_estimated"]}
        ev["ledger"].append({"start": {"t": "start", "id": "h", "req_bytes": 1, "reserved_musd": pv.STOP_MUSD}, "end": held})
        run, _m, totals = pv.judge_run(ev, self.KEY, False)
        self.assertLessEqual(totals["root_total_musd"], pv.STOP_MUSD, "settled alone is under the cap")
        self.assertFalse(run["booked_within_cap"], "settled + held is what the Root counts")

    def test_peak_window_fails_unless_allowed(self):
        ev = evidence(all_results(), windows=("offpeak", "peak"))
        self.assertFalse(pv.judge_run(ev, self.KEY, False)[0]["every_request_offpeak"])
        self.assertTrue(pv.judge_run(ev, self.KEY, True)[0]["every_request_offpeak"])
        self.assertNotIn("every_request_offpeak", pv.judge_run(dict(ev, mode="mock"), self.KEY, False)[0])

    def test_key_elsewhere_fails(self):
        self.assertFalse(pv.judge_run(evidence(all_results()), self.KEY + ["frames.jsonl"], False)[0]["key_only_in_the_test_keyfile"])
        self.assertFalse(pv.judge_run(evidence(all_results()), [], False)[0]["key_only_in_the_test_keyfile"])

    def test_missing_and_retried(self):
        res = [r for r in all_results() if not (r["surface"] == "responses" and r["check"] == "L6")]
        res.append({"surface": "responses", "check": "L6", "pass": True, "retried": True, "requests": 1, "statuses": [200]})
        run, missing, _ = pv.judge_run(evidence(res), self.KEY, False)
        self.assertEqual(missing, ["responses L6"], "a retried attempt does not count")
        self.assertFalse(run["every_check_ran"])

    def test_body_confined_needs_the_guard_and_every_run(self):
        ok = evidence(all_results())
        self.assertTrue(pv.judge_run(ok, self.KEY, False)[0]["body_confined"])
        for ev in (dict(ok, guard=None), dict(ok, guard={"problems": ["x"]}), dict(ok, access=[]),
                   dict(ok, access=ok["access"] + [{"t_utc": "b", "problems": ["access.full = True"]}])):
            self.assertFalse(pv.judge_run(ev, self.KEY, False)[0]["body_confined"])

    def test_request_tells(self):
        res = [{"surface": "chat_completions", "check": "L2", "requests": 6}, {"surface": "chat_completions", "check": "L3", "requests": 1},
               {"surface": "chat_completions", "check": "L6", "requests": 3}, {"surface": "messages", "check": "L6", "requests": 2},
               {"surface": "messages", "check": "L4", "requests": 2}, {"surface": "messages", "check": "L2", "requests": 9, "retried": True}]
        got = {(t["surface"], t["check"]): (t["expected"], t["off"]) for t in pv.request_tells(res)}
        self.assertEqual(got, {("chat_completions", "L2"): (5, True), ("chat_completions", "L3"): (1, False),
                               ("chat_completions", "L6"): (None, False), ("messages", "L6"): (1, True), ("messages", "L4"): (None, False)})

    def test_root_under_list_price_fails(self):
        ev = evidence(all_results())
        ev["ledger"][0]["end"]["cost_musd"] -= 1
        self.assertFalse(pv.judge_run(ev, self.KEY, False)[0]["root_total_ge_list_price"])

    def test_verdict_copies_clean_streams_and_holds_the_rest(self):
        tmp = tempfile.mkdtemp(prefix="pv19v-", dir="/tmp")
        self.addCleanup(shutil.rmtree, tmp)
        d, out = os.path.join(tmp, "d"), os.path.join(tmp, "out")
        os.makedirs(os.path.join(d, "sse", "responses"))
        os.makedirs(os.path.join(d, "sse", "chat_completions"))
        files = {"sse/chat_completions/a.sse": CC_SSE, "sse/responses/b.sse": b'data: {"organization":"org-1"}\n',
                 "sse/responses/c.sse": b"data: {}\n", "sse/responses/k.sse": b"data: {}\n",
                 "sse/chat_completions/j.sse": b'{"error":{"message":"bad","type":"invalid_request_error"}}',
                 "sse/messages/o.sse": b'{"error":{"account_id":"acct-7"}}',
                 "sse/messages/u.sse": b'{"error":{"message":"Authentication Fails"}}', "sse/messages/h.sse": b"<html>busy</html>"}
        os.makedirs(os.path.join(d, "sse", "messages"))
        for p, b in files.items():
            with open(os.path.join(d, p), "wb") as f:
                f.write(b)
        streams = [{"path": p, "surface": p.split("/")[1], "headers_found": pv.header_findings(b), "id_fields": pv.id_fields(b),
                    "carrier": pv.carrier(b), "form": pv.body_form(b), "status": 401 if p.endswith("u.sse") else 200}
                   for p, b in files.items()]
        streams[2]["headers_found"] = ["authorization"]
        with open(os.path.join(d, "evidence.json"), "w") as f:
            json.dump(evidence(all_results(), streams=streams), f)
        with open(os.path.join(d, "keyhits.txt"), "w") as f:
            f.write("r/keys/providers/deepseek\nsse/responses/k.sse\n")
        tgz = os.path.join(tmp, "b.tar.gz")
        open(tgz, "wb").write(b"bundle")
        vp = os.path.join(tmp, "v.json")
        rc = pv.main(["x", "verdict", d, os.path.join(d, "evidence.json"), os.path.join(d, "keyhits.txt"), out, vp, tgz, "0"])
        v = json.load(open(vp))
        self.assertEqual(v["streams"]["copied"], ["sse/chat_completions/a.sse", "sse/chat_completions/j.sse"])
        held = {h["path"]: h["why"] for h in v["streams"]["held_in_test_home"]}
        self.assertEqual(held, {"sse/responses/b.sse": ["id_field"], "sse/responses/c.sse": ["credential_header"],
                                "sse/responses/k.sse": ["key"], "sse/messages/o.sse": ["id_field"],
                                "sse/messages/u.sse": ["auth_refusal"], "sse/messages/h.sse": ["not_sse_or_json"]})
        self.assertTrue(os.path.isfile(os.path.join(out, "sse/chat_completions/a.sse")))
        self.assertFalse(os.path.exists(os.path.join(out, "sse/responses")))
        self.assertFalse(os.path.exists(os.path.join(out, "sse/messages")))
        self.assertEqual(v["balance_reconciliation"], pv.BALANCE)
        self.assertFalse(v["run_checks"]["key_only_in_the_test_keyfile"], "the key in a stream is a finding")
        self.assertEqual((rc, v["result"]), (1, "FAIL"))
        self.assertEqual(v["bundle_sha256"], hashlib.sha256(b"bundle").hexdigest())

    def test_partial_when_stopped(self):
        tmp = tempfile.mkdtemp(prefix="pv19p-", dir="/tmp")
        self.addCleanup(shutil.rmtree, tmp)
        ev = evidence(all_results()[:5], stopped="watchdog: no new check")
        ep, kp, vp, tgz = (os.path.join(tmp, n) for n in ("e.json", "k.txt", "v.json", "b.tgz"))
        json.dump(ev, open(ep, "w"))
        open(kp, "w").write("r/keys/providers/deepseek\n")
        open(tgz, "wb").write(b"b")
        self.assertEqual(pv.main(["x", "verdict", tmp, ep, kp, os.path.join(tmp, "o"), vp, tgz, "0"]), 3)
        self.assertEqual(json.load(open(vp))["result"], "PARTIAL")


class Stub:
    nonce = "n0"
    judge = pv.Run.judge

    def session_id(self):
        return "s1"


def msg(api, stop="end_turn", usage=(400, 600, 0, 50), session="s1"):
    i, cr, cw, o = usage
    return {"type": "message", "role": "assistant", "api": api, "stop_reason": stop, "_session": session,
            "usage": {"input_tokens": i, "cache_read_tokens": cr, "cache_write_tokens": cw, "output_tokens": o}}


def ev_of(surface, ends, msgs, errors=(), masks=(), retries=0):
    reqs = [({"t": "start"}, e) for e in ends]
    tr = [{"start": {"route": pv.ROUTE[surface]}, "end": {"retries": retries}} for _ in ends]
    return {"reqs": reqs, "msgs": msgs, "full": [m for m in msgs if m["stop_reason"] in ("end_turn", "tool_use", "max_tokens")],
            "done": [(s, e) for s, e in reqs if pv.completed(e)], "errors": list(errors), "masks": list(masks), "traces": tr}


class Judge(unittest.TestCase):
    R = {"idle": True, "reply": "pv19 one two three", "tools": 0, "errors": []}

    def test_l1_passes_and_fails_on_a_token_mismatch_or_the_wrong_surface(self):
        s = Stub()
        ok, d = s.judge("L1", "messages", self.R, ev_of("messages", [end(1000, 600, 50)], [msg("messages")]))
        self.assertTrue(ok, d)
        self.assertFalse(s.judge("L1", "messages", self.R, ev_of("messages", [end(1000, 600, 51)], [msg("messages")]))[0])
        self.assertFalse(s.judge("L1", "responses", self.R, ev_of("messages", [end(1000, 600, 50)], [msg("messages")]))[0])

    def test_l2_needs_the_digest_and_four_calls(self):
        s, want = Stub(), pv.chain_digest("n0")
        ends = [end(1000, 600, 50)] * 5
        msgs = [msg("chat_completions", "tool_use")] * 4 + [msg("chat_completions")]
        r = dict(self.R, reply=want, tools=4)
        self.assertTrue(s.judge("L2", "chat_completions", r, ev_of("chat_completions", ends, msgs))[0])
        self.assertFalse(s.judge("L2", "chat_completions", dict(r, tools=3), ev_of("chat_completions", ends, msgs))[0])
        self.assertFalse(s.judge("L2", "chat_completions", dict(r, reply="0" * 12), ev_of("chat_completions", ends, msgs))[0])

    def test_l3_needs_a_cache_read_billed_at_list(self):
        s = Stub()
        self.assertTrue(s.judge("L3", "responses", self.R, ev_of("responses", [end(1000, 600, 50)], [msg("responses")]))[0])
        self.assertFalse(s.judge("L3", "responses", self.R,
                                 ev_of("responses", [end(400, 0, 50)], [msg("responses", usage=(400, 0, 0, 50))]))[0])
        over = end(1000, 600, 50)
        over["cost_musd"] += 5
        self.assertFalse(s.judge("L3", "responses", self.R, ev_of("responses", [over], [msg("responses")]))[0])

    def test_l4_needs_the_max_tokens_stop_within_64(self):
        s = Stub()
        e = end(1000, 600, 64, finish="length")
        ok, d = s.judge("L4", "chat_completions", self.R, ev_of("chat_completions", [e], [msg("chat_completions", "max_tokens", (400, 600, 0, 64))]))
        self.assertTrue(ok, d)
        self.assertIn("length guard", d["note"])
        self.assertFalse(s.judge("L4", "chat_completions", self.R, ev_of("chat_completions", [e], [msg("chat_completions", "end_turn", (400, 600, 0, 64))]))[0])
        e65 = end(1000, 600, 65)
        self.assertFalse(s.judge("L4", "chat_completions", self.R, ev_of("chat_completions", [e65], [msg("chat_completions", "max_tokens", (400, 600, 0, 65))]))[0])

    def test_l5_needs_a_forced_mask(self):
        s, r = Stub(), dict(self.R, reply="done")
        ends, msgs = [end(1000, 600, 50)] * 2, [msg("messages", "tool_use"), msg("messages")]
        self.assertTrue(s.judge("L5", "messages", r, ev_of("messages", ends, msgs, masks=[{"cause": "forced"}]))[0])
        self.assertFalse(s.judge("L5", "messages", r, ev_of("messages", ends, msgs))[0])
        self.assertFalse(s.judge("L5", "messages", r, ev_of("messages", ends, msgs, masks=[{"cause": "handoff"}]))[0])

    def test_l6_a_free_unretried_classified_refusal(self):
        s, r = Stub(), dict(self.R, errors=["model request failed: HTTP 422 invalid_request: …"])
        perr = [{"where": "provider", "code": "provider", "data": {"kind": "invalid_request", "attempts": 1}}]
        for status in (400, 422):  # live round 1: DeepSeek's Messages and Responses refuse the corrupted body with 422
            bad = end(0, 0, 0, status=status)
            self.assertTrue(s.judge("L6", "messages", r, ev_of("messages", [bad], [], errors=perr))[0], status)
            self.assertTrue(s.judge("L6", "responses", r, ev_of("responses", [bad], [], errors=perr))[0], status)
        bad = end(0, 0, 0, status=422)
        self.assertFalse(s.judge("L6", "messages", r, ev_of("messages", [end(0, 0, 0, status=404)], [], errors=perr))[0],
                         "another 4xx is not a refusal of the body")
        self.assertFalse(s.judge("L6", "messages", r, ev_of("messages", [bad], [], errors=[]))[0], "not classified")
        other = [{"where": "provider", "code": "provider", "data": {"kind": "server", "attempts": 1}}]
        self.assertFalse(s.judge("L6", "messages", r, ev_of("messages", [bad], [], errors=other))[0], "not invalid_request")
        again = [{"where": "provider", "code": "provider", "data": {"kind": "invalid_request", "attempts": 2}}]
        self.assertFalse(s.judge("L6", "messages", r, ev_of("messages", [bad], [], errors=again))[0], "a second attempt")
        self.assertFalse(s.judge("L6", "messages", self.R, ev_of("messages", [bad], [], errors=perr))[0], "not shown")
        self.assertFalse(s.judge("L6", "messages", r, ev_of("messages", [bad], [], errors=perr, retries=1))[0], "retried")
        costly = end(0, 0, 0, status=422, cost=7)
        self.assertFalse(s.judge("L6", "messages", r, ev_of("messages", [costly], [], errors=perr))[0], "not free")
        self.assertFalse(s.judge("L6", "messages", r, ev_of("messages", [bad, bad], [], errors=perr))[0], "resent")

    def test_l6_chat_refuses_request_2_and_the_fallback_resends(self):
        s, r = Stub(), dict(self.R, reply="done")
        fb = [{"where": "provider", "code": "deepseek_empty_reasoning_foreign_turns", "data": None}]
        bad = end(0, 0, 0, status=400)
        msgs = [msg("chat_completions", "tool_use"), msg("chat_completions")]
        cc = ev_of("chat_completions", [end(1000, 600, 50), bad, end(1000, 600, 5)], msgs, errors=fb)
        ok, d = s.judge("L6", "chat_completions", r, cc)
        self.assertTrue(ok, d)
        self.assertEqual(d["corrupted_request"], 2)
        # the fallback refused once more, then flattened: 4 requests
        flat = fb + [{"where": "provider", "code": "deepseek_flatten_foreign_turns", "data": None}]
        cc4 = ev_of("chat_completions", [end(1000, 600, 50), bad, bad, end(1000, 600, 5)], msgs, errors=flat)
        self.assertTrue(s.judge("L6", "chat_completions", r, cc4)[0])
        # DeepSeek accepts the corrupted request: FAIL (decided before the run; no "not exercised" state)
        acc = ev_of("chat_completions", [end(1000, 600, 50), end(1000, 600, 5)], msgs, errors=[])
        self.assertFalse(s.judge("L6", "chat_completions", r, acc)[0], "a 200 for the corrupted request fails")
        self.assertFalse(s.judge("L6", "chat_completions", r, ev_of("chat_completions", [bad, end(1000, 600, 5)], msgs,
                                                                     errors=fb))[0], "request 2 is the corrupted one")
        for errs in ([], [{"where": "provider", "code": "provider", "data": {"kind": "invalid_request", "attempts": 1}}]):
            self.assertFalse(s.judge("L6", "chat_completions", r, ev_of("chat_completions", [end(1000, 600, 50), bad,
                                                                         end(1000, 600, 5)], msgs, errors=errs))[0],
                             "the fallback must have run")
        five = ev_of("chat_completions", [end(1000, 600, 50), bad, bad, bad, end(1000, 600, 5)], msgs, errors=flat)
        self.assertFalse(s.judge("L6", "chat_completions", r, five)[0], "more than the fallback's two re-sends")
        unanswered = ev_of("chat_completions", [end(1000, 600, 50), bad, bad], msgs, errors=flat)
        self.assertFalse(s.judge("L6", "chat_completions", r, unanswered)[0], "the last re-send must be answered")
        self.assertFalse(s.judge("L6", "chat_completions", dict(r, reply=""), cc)[0], "the turn must end with done")

    def test_l6_plan_corrupts_request_2_on_chat_only(self):
        tables = {s: x.get("INIT_TEST_BAD_REQUEST") for s, x, c in pv.PLAN if c == ["L6"]}
        self.assertEqual(tables, {"chat_completions": "2", "messages": "1", "responses": "1"})
        self.assertEqual(pv.EXPECTED_REQUESTS["L6"], 4, "the watchdog's look-ahead covers Chat's worst case")

    def test_l7_same_session_other_api(self):
        s, r = Stub(), dict(self.R, reply="hex digests", session_before="s1")
        self.assertTrue(s.judge("L7", "messages", r, ev_of("messages", [end(1000, 600, 50)], [msg("messages")]))[0])
        self.assertFalse(s.judge("L7", "messages", dict(r, session_before="s0"),
                                 ev_of("messages", [end(1000, 600, 50)], [msg("messages")]))[0])
        self.assertFalse(s.judge("L7", "messages", r, ev_of("messages", [end(1000, 600, 50)], [msg("chat_completions")]))[0])


def iso(ms):
    return datetime.datetime.utcfromtimestamp(ms / 1000).strftime("%Y-%m-%dT%H:%M:%S.") + f"{ms % 1000:03d}Z"


class Evidence(unittest.TestCase):
    """E-H2: `Run.evidence` over fixture files (the Root ledger, the session log, the kernel trace store)."""
    T0 = 1_794_312_000_000

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="pv19e-", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.run_ = pv.Run.__new__(pv.Run)
        self.run_.rh, self.run_.ih = os.path.join(self.tmp, "r"), os.path.join(self.tmp, "i")
        for p in ("r/egress/usage", "i/state/sessions", "i/vault/traces/v1/req"):
            os.makedirs(os.path.join(self.tmp, p))
        self.n = 0

    def write(self, rel, rec):
        with open(os.path.join(self.tmp, rel), "a") as f:
            f.write(json.dumps(rec) + "\n")

    def request(self, start_ms, end_ms, surface="chat_completions", stop="end_turn"):
        """One completed request: ledger start/end, the trace start/end, and the assistant message appended at the end."""
        self.n += 1
        rid = f"q{self.n}"
        self.write("r/egress/usage/2026-11-10.jsonl", {"t": "start", "id": rid, "provider": "deepseek", "model": "deepseek-flash",
                                                       "lane": "live", "at": iso(start_ms)})
        e = dict(end(1000, 600, 50), id=rid, at=iso(end_ms))
        self.write("r/egress/usage/2026-11-10.jsonl", e)
        self.write("i/vault/traces/v1/req/2026-11-10.jsonl", {"t": "start", "req_id": rid, "ts": iso(start_ms), "route": pv.ROUTE[surface]})
        self.write("i/vault/traces/v1/req/2026-11-10.jsonl", {"t": "end", "req_id": rid, "ts": iso(end_ms), "retries": 0})
        self.write("i/state/sessions/s1.jsonl", dict(msg(surface, stop), ts=iso(end_ms + 5)))

    def ev(self, t0, t1):
        return self.run_.evidence({"t0_ms": t0, "t1_ms": t1}, "chat_completions")

    def test_slow_previous_reply_is_in_neither_log(self):
        # the review's case: the previous check's request started at t0 - 5000 ms, its message appended at t0 - 400 ms
        self.request(self.T0 - 5000, self.T0 - 405)
        t = self.T0 + 100
        for k in range(5):
            self.request(t, t + 3000, stop="tool_use" if k < 4 else "end_turn")
            t += 3500
        ev = self.ev(self.T0, t)
        self.assertEqual((len(ev["reqs"]), len(ev["msgs"]), len(ev["full"]), len(ev["traces"])), (5, 5, 5, 5))
        self.assertNotIn("q1", [s["id"] for s, _ in ev["reqs"]])
        r = {"idle": True, "reply": pv.chain_digest("n0"), "tools": 4, "errors": []}
        ok, d = Stub().judge("L2", "chat_completions", r, ev)
        self.assertTrue(ok, d)
        self.assertTrue(d["tokens_agree"])

    def test_back_to_back_checks_keep_their_own_records(self):
        # check A, then check B sent 50 ms after A's idle; A's window is read before B is sent (as Run.check does)
        self.request(self.T0 + 100, self.T0 + 4000)
        a = self.ev(self.T0, self.T0 + 4100)
        t0b = self.T0 + 4150
        self.request(t0b + 20, t0b + 900)
        b = self.ev(t0b, t0b + 1000)
        self.assertEqual([s["id"] for s, _ in a["reqs"]], ["q1"])
        self.assertEqual([s["id"] for s, _ in b["reqs"]], ["q2"])
        self.assertEqual((len(a["msgs"]), len(b["msgs"])), (1, 1))

    def test_a_retry_sees_only_its_own_attempt(self):
        # attempt 1 (the model stopped after two calls), attempt 2 right after its idle
        self.request(self.T0 + 50, self.T0 + 6000, stop="tool_use")
        self.request(self.T0 + 6100, self.T0 + 9000)
        t0 = self.T0 + 9100
        for k in range(5):
            self.request(t0 + 10 + k * 3000, t0 + 2900 + k * 3000, stop="tool_use" if k < 4 else "end_turn")
        ev = self.ev(t0, t0 + 15000)
        self.assertEqual([s["id"] for s, _ in ev["reqs"]], ["q3", "q4", "q5", "q6", "q7"])
        self.assertEqual(len(ev["full"]), 5)


class FakeQ:
    def __init__(self, lines):
        self.lines = list(lines)

    def get(self, timeout=None):
        if self.lines:
            return self.lines.pop(0)
        import queue
        import time
        time.sleep(min(timeout or 0, 0.05))
        raise queue.Empty


class StepRun(pv.Run):
    def __init__(self, after_interrupt):
        self.after, self.stopped, self.sent, self.interrupts = after_interrupt, None, [], 0
        self.frames = open(os.devnull, "w")
        self.q = FakeQ([json.dumps({"t": "state", "busy": True})])

    def send(self, text):
        self.sent.append(text)

    def ledger(self):
        return []

    def spent(self):
        return 0

    def session_events(self):
        return []

    def interrupt(self):
        self.interrupts += 1
        self.q.lines += self.after


class Step(unittest.TestCase):
    """E-N12: a turn past its limit is interrupted, and the run stops unless the body then goes idle."""

    def test_timeout_interrupts_and_waits_for_idle(self):
        s = StepRun([json.dumps({"t": "state", "busy": False})])
        r = s.step("PV-19 L1.", 0.3, drain=2)
        self.assertTrue(r["timeout"])
        self.assertEqual(s.interrupts, 1)
        self.assertIsNone(s.stopped, "idle after the interrupt: the run may go on")
        self.assertFalse(r["idle"])

    def test_still_busy_after_the_interrupt_stops_the_run(self):
        s = StepRun([])
        r = s.step("PV-19 L1.", 0.3, drain=0.5)
        self.assertTrue(r["timeout"])
        self.assertIn("still busy", s.stopped)

    def test_an_idle_turn_is_not_a_timeout(self):
        s = StepRun([])
        s.q.lines.append(json.dumps({"t": "state", "busy": False}))
        r = s.step("PV-19 L1.", 5, drain=0.5)
        self.assertTrue(r["idle"])
        self.assertNotIn("timeout", r)
        self.assertEqual(s.interrupts, 0)


class Snapshot(unittest.TestCase):
    """The owner-state snapshot: metadata only, the extended folders, the repository's status."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="pv19s-", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.h = os.path.join(self.tmp, "h")
        for p in (".ssh", ".local/bin", ".local/share/init", "Library/LaunchAgents", ".init-root/sealed"):
            os.makedirs(os.path.join(self.h, p))
        for p, b in ((".ssh/id_ed25519", "SECRET-KEY-MATERIAL"), (".zshrc", "export SECRET_RC=1\n"),
                     (".local/bin/init-agent", "#!/bin/sh\n"), (".init-root/sealed/s", "SEALED-NAME")):
            with open(os.path.join(self.h, p), "w") as f:
                f.write(b)

    def test_metadata_only_and_changes_show(self):
        a = pv.snapshot(self.h)
        for s in ("SECRET-KEY-MATERIAL", "SECRET_RC", "sealed/s"):
            self.assertNotIn(s, a)
        for s in (".ssh/id_ed25519 ", ".zshrc ", ".local/bin/init-agent ", "Library/LaunchAgents ", ".bashrc ABSENT"):
            self.assertIn(s, a)
        os.utime(os.path.join(self.h, ".zshrc"), ns=(1, 1))  # same size, other mtime
        self.assertNotEqual(pv.snapshot(self.h), a)
        b = pv.snapshot(self.h)
        with open(os.path.join(self.h, ".ssh", "known_hosts"), "w") as f:
            f.write("x")
        self.assertNotEqual(pv.snapshot(self.h), b)

    def test_repository_status_with_the_harness_outputs_excluded(self):
        repo = os.path.join(self.tmp, "repo")
        os.makedirs(os.path.join(repo, "build", "status"))
        env = {"PATH": "/usr/bin:/bin", "HOME": self.tmp, "GIT_CONFIG_NOSYSTEM": "1"}
        subprocess.run(["/usr/bin/git", "init", "-q", repo], check=True, env=env)
        a = pv.snapshot(self.h, repo, ["build/status/pv19", "build/status/pv19-live.json"])
        self.assertIn("repo git status exit 0", a)
        os.makedirs(os.path.join(repo, "build", "status", "pv19"))
        for p in ("build/status/pv19/x.sse", "build/status/pv19-live.json"):
            with open(os.path.join(repo, p), "w") as f:
                f.write("x")
        self.assertEqual(pv.snapshot(self.h, repo, ["build/status/pv19", "build/status/pv19-live.json"]), a,
                         "the harness's own outputs are not a change")
        with open(os.path.join(repo, "README"), "w") as f:
            f.write("x")
        c = pv.snapshot(self.h, repo, ["build/status/pv19", "build/status/pv19-live.json"])
        self.assertNotEqual(c, a)
        self.assertIn("repo ?? README ", c)


class Guard(unittest.TestCase):
    """`pv19_live.py guard`: a full-access charter, a key already written, or install.json naming other homes refuse
    before any Root is started (no root.pid), exit 1, with the reasons in guard.json."""

    def test_refuses_before_starting_anything(self):
        tmp = tempfile.mkdtemp(prefix="pv19g-", dir="/tmp")
        self.addCleanup(shutil.rmtree, tmp)
        d = os.path.join(tmp, "d")
        for p in ("r/keys/providers", "i/kernel", "home/.local/bin", "ws"):
            os.makedirs(os.path.join(d, p))
        open(os.path.join(d, "i/kernel/config.toml.pv19-base"), "w").write(Configs.BASE)
        open(os.path.join(d, "r/charter.toml"), "w").write(TEMPLATE)  # the bundle's template: full access
        json.dump({"root_home": os.path.join(d, "r"), "init_home": "/Users/o/.init", "bin_dir": os.path.join(d, "home/.local/bin")},
                  open(os.path.join(d, "r/install.json"), "w"))
        open(os.path.join(d, "r/keys/providers/deepseek"), "w").write("test-x")
        out = os.path.join(d, "guard.json")
        old = os.environ.get("PV19_WORKSPACE")
        os.environ["PV19_WORKSPACE"] = os.path.join(d, "ws")
        try:
            rc = pv.main(["x", "guard", "--mode", "live", d, out])
        finally:
            os.environ.pop("PV19_WORKSPACE") if old is None else os.environ.__setitem__("PV19_WORKSPACE", old)
        self.assertEqual(rc, 1)
        probs = json.load(open(out))["problems"]
        for why in ("a provider key is already", "sandbox.mode", "sandbox.allow_full", "sandbox.read_home", "requests_per_day",
                    "install.json init_home"):
            self.assertTrue(any(why in p for p in probs), (why, probs))
        self.assertFalse(os.path.exists(os.path.join(d, "root.pid")), "no Root was started")
        self.assertFalse(os.path.exists(os.path.join(d, "i/kernel/config.toml")), "no kernel config was written")


class Finish(unittest.TestCase):
    """F-H1: the post checks (owner state, the key in the staged outputs) decide the verdict before it reaches the
    repository; a file holding the key is deleted by name and never copied out."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="pv19f-", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.d, self.out, self.vp = (os.path.join(self.tmp, x) for x in ("d", "out", "v.json"))
        os.makedirs(os.path.join(self.d, "out", "sse", "messages"))
        for n in ("a.sse", "k.sse"):
            open(os.path.join(self.d, "out", "sse", "messages", n), "w").write("data: {}\n")
        self.staged = {"v": 1, "mode": "live", "result": "PASS", "reply": "staged reply text",
                       "streams": {"copied": ["sse/messages/a.sse", "sse/messages/k.sse"], "copied_to": "x"}}
        json.dump(self.staged, open(os.path.join(self.d, "verdict.json"), "w"))

    def test_clean_run_passes_and_copies(self):
        self.assertEqual(pv.finish(self.d, self.out, self.vp, [], "0"), 0)
        v = json.load(open(self.vp))
        self.assertEqual((v["result"], v["post_checks"]), ("PASS", {"owner_state_unchanged": True, "key_not_in_outputs": True}))
        self.assertTrue(os.path.isfile(os.path.join(self.out, "sse/messages/k.sse")))
        self.assertEqual(v["streams"]["copied_to"], self.out)

    def test_owner_state_change_fails_the_written_verdict(self):
        self.assertEqual(pv.finish(self.d, self.out, self.vp, [], "1"), 1)
        v = json.load(open(self.vp))
        self.assertEqual((v["result"], v["fail_reasons"]), ("FAIL", ["owner_state_unchanged"]))

    def test_key_in_a_staged_stream_is_deleted_and_never_copied(self):
        self.assertEqual(pv.finish(self.d, self.out, self.vp, ["out/sse/messages/k.sse"], "0"), 1)
        v = json.load(open(self.vp))
        self.assertEqual(v["result"], "FAIL")
        self.assertIn("key_not_in_outputs", v["fail_reasons"])
        self.assertFalse(os.path.exists(os.path.join(self.d, "out/sse/messages/k.sse")), "deleted at once")
        self.assertFalse(os.path.exists(os.path.join(self.out, "sse/messages/k.sse")), "never under the repository")
        self.assertTrue(os.path.isfile(os.path.join(self.out, "sse/messages/a.sse")))
        self.assertEqual(v["streams"]["deleted_holding_the_key"], ["sse/messages/k.sse"])

    def test_key_in_the_verdict_discards_its_content(self):
        self.assertEqual(pv.finish(self.d, self.out, self.vp, ["verdict.json"], "0"), 1)
        text = open(self.vp).read()
        self.assertNotIn("staged reply text", text)
        self.assertEqual(json.loads(text)["result"], "FAIL")

    def test_no_staged_verdict_is_a_fail_not_an_old_file(self):
        open(self.vp, "w").write(json.dumps({"result": "PASS"}))  # an older run's file
        os.remove(os.path.join(self.d, "verdict.json"))
        self.assertEqual(pv.finish(self.d, self.out, self.vp, [], "0"), 1)
        self.assertEqual(json.load(open(self.vp))["result"], "FAIL")

    def test_a_publish_error_fails_over_an_older_pass(self):
        # G-H2, the review's case: an older PASS at the verdict path, a file where `finish` needs the folder out/sse
        open(self.vp, "w").write(json.dumps({"result": "PASS", "bundle_sha256": "old"}))
        os.makedirs(self.out)
        open(os.path.join(self.out, "sse"), "w").write("in the way")
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(pv.finish(self.d, self.out, self.vp, [], "0"), 1)
        v = json.load(open(self.vp))
        self.assertEqual((v["result"], v["fail_reasons"]), ("FAIL", ["publish_failed"]))
        self.assertTrue(v["streams"]["publish"].startswith("failed"))
        self.assertNotIn("bundle_sha256", v)

    def test_the_verdict_is_written_before_the_copies(self):
        # a stop inside the copy loop (Ctrl-C) leaves this run's verdict, never the older file
        open(self.vp, "w").write(json.dumps({"result": "PASS", "bundle_sha256": "old"}))
        with mock.patch.object(pv.os, "makedirs", side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                pv.finish(self.d, self.out, self.vp, [], "0")
        v = json.load(open(self.vp))
        self.assertEqual((v["reply"], v["streams"]["publish"]), ("staged reply text", "copying"))

    def test_finish_names_what_it_wrote(self):
        self.assertEqual(pv.finish(self.d, self.out, self.vp, [], "0"), 0)
        self.assertEqual(pv.manifest(self.out), ["sse/messages/a.sse", "sse/messages/k.sse"])
        self.assertIsNone(pv.out_problem(self.out, REPO, self.tmp))

    def test_mark_fail(self):
        open(self.vp, "w").write(json.dumps({"result": "PASS", "fail_reasons": []}))
        pv.mark_fail(self.vp, "key_reached_the_repository")
        self.assertEqual(json.load(open(self.vp))["result"], "FAIL")
        os.remove(self.vp)
        pv.mark_fail(self.vp, "key_reached_the_repository")
        self.assertEqual(json.load(open(self.vp))["fail_reasons"], ["key_reached_the_repository"])


class Reap(unittest.TestCase):
    """F-H2: a Root left by an earlier run (its pid file) is stopped only when it is this harness's; anything still
    naming the test homes is reported."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="pv19r-", dir="/tmp")
        self.d = os.path.join(self.tmp, "d")
        for p in ("r/bin", "i/kernel", "other"):
            os.makedirs(os.path.join(self.d, p))
        self.procs = []
        self.addCleanup(self.cleanup)

    def cleanup(self):
        for p in self.procs:
            if p.poll() is None:
                p.kill()  # our own child
            p.wait()
        shutil.rmtree(self.tmp)

    def sleeper(self, path):
        os.symlink("/bin/sleep", path)
        p = subprocess.Popen([path, "300"])
        self.procs.append(p)
        return p

    def test_stops_the_harness_root_named_by_the_pid_file(self):
        p = self.sleeper(os.path.join(self.d, "r", "bin", "init-root"))
        open(os.path.join(self.d, "root.pid"), "w").write(str(p.pid))
        left = pv.reap(self.d, self.tmp, True, wait=3)
        self.assertEqual(left, [])
        p.wait(timeout=5)
        self.assertIsNotNone(p.returncode)

    def test_a_pid_that_is_not_the_harness_root_is_not_signalled(self):
        p = self.sleeper(os.path.join(self.d, "other", "init-root"))
        open(os.path.join(self.d, "root.pid"), "w").write(str(p.pid))
        self.assertFalse(pv.stop_pid_root(self.d, self.tmp, wait=1))
        self.assertIsNone(p.poll())

    def test_a_process_naming_the_test_homes_is_reported(self):
        p = self.sleeper(os.path.join(self.d, "i", "kernel", "init-kernel"))
        left = pv.reap(self.d, self.tmp, True, wait=0.5)
        self.assertEqual([x for x, _ in left], [p.pid])
        self.assertIsNone(p.poll(), "reported, not signalled")

    def test_leftovers_match_the_homes_only(self):
        rows = [(1, "/private/tmp/pv19/r/bin/init-root start --foreground"), (2, "sandbox-exec -D BODY=/private/tmp/pv19/i/body x"),
                (3, "/usr/bin/python3 -I scripts/pv19_live.py run --mode live /private/tmp/pv19 /private/tmp/pv19/evidence.json"),
                (4, "/private/tmp/pv19-mock/r/bin/init-root start"), (5, "env INIT_HOME=/private/tmp/pv19/i"), (6, "/private/tmp/pv19/r/bin/init-root")]
        self.assertEqual([p for p, _ in pv.leftovers(rows, "/private/tmp/pv19/r", "/private/tmp/pv19/i", me=6)], [1, 2])
        # G-N6: with the test dir, another instance's driver (or guard) of that dir is a leftover; the other mode's is not
        rows += [(7, "/usr/bin/python3 -I s/pv19_live.py run --mode mock /private/tmp/pv19-mock /private/tmp/pv19-mock/e.json"),
                 (8, "/usr/bin/python3 -I s/pv19_live.py guard --mode live /private/tmp/pv19 /private/tmp/pv19/guard.json"),
                 (9, "/usr/bin/python3 -I s/pv19_live.py reap /private/tmp/pv19 /Users/o --check")]
        self.assertEqual([p for p, _ in pv.leftovers(rows, "/private/tmp/pv19/r", "/private/tmp/pv19/i", me=6, d="/private/tmp/pv19")],
                         [1, 2, 3, 8])

    def test_another_instances_driver_is_reported(self):
        # G-N6: the wrapper alone was killed; its driver lives on (named by the test dir only, not the homes)
        p = subprocess.Popen(["/usr/bin/python3", "-c", "import time; time.sleep(300)", "pv19_live.py", "run", "--mode", "live",
                              self.d, os.path.join(self.d, "evidence.json")])
        self.procs.append(p)
        time.sleep(0.3)
        left = pv.reap(self.d, self.tmp, True, wait=0.5)
        self.assertEqual([x for x, _ in left], [p.pid])
        self.assertIsNone(p.poll(), "reported, not signalled")

    def fake_root(self):
        """A stand-in at D/r/bin/init-root: `stop` touches D/ran; anything else sleeps under the stand-in's own name."""
        path = os.path.join(self.d, "r", "bin", "init-root")
        with open(path, "w") as f:
            f.write('#!/bin/bash\nif [ "$1" = stop ]; then : >"$(dirname "$0")/../../ran"; exit 0; fi\nexec -a "$0" /bin/sleep "$1"\n')
        os.chmod(path, 0o700)
        p = subprocess.Popen([path, "300"])
        self.procs.append(p)
        open(os.path.join(self.d, "root.pid"), "w").write(str(p.pid))
        time.sleep(0.3)
        return p

    def test_a_test_dir_others_can_write_is_never_run_from(self):
        # G-N3: /private/tmp is writable by every account; a test dir that is not this user's own folder is not trusted
        p = self.fake_root()
        ran = os.path.join(self.d, "ran")
        os.chmod(self.d, 0o777)
        self.assertFalse(pv.stop_pid_root(self.d, self.tmp, wait=1))
        link = os.path.join(self.tmp, "link")
        os.symlink(self.d, link)
        os.chmod(self.d, 0o700)
        self.assertFalse(pv.stop_pid_root(link, self.tmp, wait=1), "a symlinked test dir")
        self.assertFalse(os.path.exists(ran), "its init-root was not executed")
        self.assertIsNone(p.poll(), "and its process was not signalled")
        # the control: the same folder, this user's and 0700, is used
        self.assertTrue(pv.stop_pid_root(self.d, self.tmp, wait=3))
        self.assertTrue(os.path.exists(ran))

    def test_the_key_is_removed_only_through_this_users_own_folders(self):
        # G-N3/G-N4: D/r a symlink into another tree (the owner's real ~/.init-root, in the review's scenario)
        real = os.path.join(self.tmp, "owner-root")
        os.makedirs(os.path.join(real, "keys", "providers"))
        open(os.path.join(real, "keys", "providers", "deepseek"), "w").write("x")
        os.rmdir(os.path.join(self.d, "r", "bin"))
        os.rmdir(os.path.join(self.d, "r"))
        os.symlink(real, os.path.join(self.d, "r"))
        self.assertTrue(pv.remove_key(self.d).startswith("refused"))
        self.assertTrue(os.path.isfile(os.path.join(real, "keys", "providers", "deepseek")), "not followed")
        os.remove(os.path.join(self.d, "r"))
        os.makedirs(os.path.join(self.d, "r", "keys", "providers"))
        key = os.path.join(self.d, "r", "keys", "providers", "deepseek")
        open(key, "w").write("x")
        os.chmod(self.d, 0o777)
        self.assertTrue(pv.remove_key(self.d).startswith("refused"), "a test dir others can write")
        self.assertTrue(os.path.isfile(key))
        os.chmod(self.d, 0o700)
        self.assertEqual(pv.remove_key(self.d), "removed")
        self.assertFalse(os.path.exists(key))
        self.assertEqual(pv.remove_key(self.d), "absent")
        self.assertEqual(pv.remove_key(os.path.join(self.tmp, "none")), "absent")

    def test_own_dir_problem(self):
        self.assertIsNone(pv.own_dir_problem(os.path.join(self.tmp, "absent")))
        os.chmod(self.d, 0o700)
        self.assertIsNone(pv.own_dir_problem(self.d))
        os.chmod(self.d, 0o755)
        self.assertIsNone(pv.own_dir_problem(self.d))
        for mode in (0o777, 0o770, 0o702):
            os.chmod(self.d, mode)
            self.assertIn("writable", pv.own_dir_problem(self.d), oct(mode))
        os.chmod(self.d, 0o700)
        os.symlink(self.d, os.path.join(self.tmp, "l"))
        self.assertIn("symlink", pv.own_dir_problem(os.path.join(self.tmp, "l")))
        open(os.path.join(self.tmp, "f"), "w").close()
        self.assertIn("not a directory", pv.own_dir_problem(os.path.join(self.tmp, "f")))
        self.assertEqual(pv.main(["x", "owndir", self.d, os.path.join(self.tmp, "l")]), 1)


class Lock(unittest.TestCase):
    """G-N6: one wrapper at a time; a lock whose holder is gone (or is not the wrapper) is stale and taken over."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="pv19l-", dir="/tmp")
        self.lock = os.path.join(self.tmp, "pv19-harness.lock")
        self.procs = []
        self.addCleanup(self.cleanup)

    def cleanup(self):
        for p in self.procs:
            if p.poll() is None:
                p.kill()  # our own child
            p.wait()
        shutil.rmtree(self.tmp)

    def holder(self, name):
        path = os.path.join(self.tmp, name)
        if not os.path.lexists(path):
            os.symlink("/bin/sleep", path)
        p = subprocess.Popen([path, "300"])
        self.procs.append(p)
        time.sleep(0.2)
        return p

    def test_a_live_wrapper_holds_it(self):
        w = self.holder("pv19-live.sh")
        self.assertIsNone(pv.take_lock(self.lock, w.pid))
        self.assertEqual(open(os.path.join(self.lock, "pid")).read().strip(), str(w.pid))
        why = pv.take_lock(self.lock, os.getpid())
        self.assertIn("another run", why or "")
        self.assertFalse(pv.release_lock(self.lock, os.getpid()), "only the holder releases it")
        self.assertTrue(pv.release_lock(self.lock, w.pid))
        self.assertFalse(os.path.exists(self.lock))

    def test_a_stale_lock_is_taken_over(self):
        gone = subprocess.Popen(["/usr/bin/true"])
        gone.wait()
        os.mkdir(self.lock, 0o700)
        open(os.path.join(self.lock, "pid"), "w").write(f"{gone.pid}\n")
        self.assertIsNone(pv.take_lock(self.lock, os.getpid()), "a dead holder")
        self.assertEqual(pv.lock_holder(self.lock), os.getpid())
        pv.release_lock(self.lock, os.getpid())
        other = self.holder("not-the-wrapper")  # a live pid that is not pv19-live.sh (a reused pid)
        os.mkdir(self.lock, 0o700)
        open(os.path.join(self.lock, "pid"), "w").write(f"{other.pid}\n")
        self.assertIsNone(pv.take_lock(self.lock, os.getpid()))
        self.assertEqual(sorted(os.listdir(self.tmp)), ["not-the-wrapper", "pv19-harness.lock"], "nothing left beside it")

    def test_a_lock_that_is_not_this_users_folder_refuses(self):
        os.mkdir(self.lock, 0o777)
        os.chmod(self.lock, 0o777)
        self.assertIn("writable", pv.take_lock(self.lock, os.getpid()) or "")
        os.rmdir(self.lock)
        os.symlink(self.tmp, self.lock)
        self.assertIn("symlink", pv.take_lock(self.lock, os.getpid()) or "")


class Outputs(unittest.TestCase):
    """G-H2 (nothing published is better than the run that just ended) and G-N5 (--out takes only the harness's files)."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="pv19o-", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.out, self.vp = os.path.join(self.tmp, "out"), os.path.join(self.tmp, "v.json")

    def test_out_may_not_be_the_repository_scripts_home_or_a_parent(self):
        home = os.path.join(self.tmp, "home")
        os.makedirs(home)
        for bad in (REPO, os.path.join(REPO, "scripts"), home, os.path.dirname(REPO), "/", os.path.join(REPO, "scripts", "..")):
            self.assertTrue(pv.out_problem(bad, REPO, home), bad)
        self.assertIsNone(pv.out_problem(os.path.join(REPO, "build", "status", "pv19"), REPO, home), "the default")
        self.assertIsNone(pv.out_problem(self.out, REPO, home), "absent")
        os.makedirs(os.path.join(self.out, "sse"))
        self.assertIsNone(pv.out_problem(self.out, REPO, home), "empty")
        open(os.path.join(self.out, "sse", "a.sse"), "w").write("x")
        self.assertIn("did not write", pv.out_problem(self.out, REPO, home))
        open(os.path.join(self.out, pv.MANIFEST), "w").write("sse/a.sse\n")
        self.assertIsNone(pv.out_problem(self.out, REPO, home), "only the harness's files")
        os.symlink("/etc", os.path.join(self.out, "sse", "l"))
        self.assertIn("sse/l", pv.out_problem(self.out, REPO, home))

    def test_begin_sets_aside_the_earlier_run_and_publishes_a_fail(self):
        os.makedirs(os.path.join(self.out, "sse", "messages"))
        open(os.path.join(self.out, "sse", "messages", "a.sse"), "w").write("old")
        open(os.path.join(self.out, pv.MANIFEST), "w").write("sse/messages/a.sse\n")
        json.dump({"result": "PASS", "bundle_sha256": "old"}, open(self.vp, "w"))
        moved = pv.begin(self.out, self.vp, "live", "2026-11-10T12:00:00Z")
        v = json.load(open(self.vp))
        self.assertEqual((v["result"], v["fail_reasons"], v["started_utc"]), ("FAIL", ["run_not_finished"], "2026-11-10T12:00:00Z"))
        dest = "superseded/20261110T120000Z"
        self.assertEqual(moved, [f"{dest}/sse/messages/a.sse", f"{dest}/verdict.json"])
        self.assertEqual(json.load(open(os.path.join(self.out, dest, "verdict.json")))["bundle_sha256"], "old", "moved, not deleted")
        self.assertFalse(os.path.exists(os.path.join(self.out, "sse")), "no earlier stream stands as this run's")
        self.assertIsNone(pv.out_problem(self.out, REPO, self.tmp), "what was set aside is still the harness's")

    def test_an_early_end_leaves_the_placeholder_not_an_older_pass(self):
        # the wrapper's order: begin, then (here) the driver fails and `finish` never runs
        json.dump({"result": "PASS"}, open(self.vp, "w"))
        pv.begin(self.out, self.vp, "mock", "2026-11-10T12:00:00Z")
        self.assertEqual(json.load(open(self.vp))["result"], "FAIL")

    def test_drop_leaks_deletes_only_what_this_run_wrote(self):
        os.makedirs(os.path.join(self.out, "sse"))
        os.makedirs(os.path.join(self.out, "superseded", "x"))
        for rel in ("sse/a.sse", "notes.txt", "superseded/x/b.sse"):
            open(os.path.join(self.out, rel), "w").write("test-key")
        open(os.path.join(self.out, pv.MANIFEST), "w").write("superseded/x/b.sse\nsse/a.sse\n")
        open(self.vp, "w").write("test-key")
        hits = [os.path.join(self.out, r) for r in ("sse/a.sse", "notes.txt", "superseded/x/b.sse")] + [self.vp]
        deleted, kept = pv.drop_leaks(self.out, self.vp, hits)
        self.assertEqual(deleted, [os.path.join(self.out, "sse/a.sse"), self.vp])
        self.assertEqual(kept, [os.path.join(self.out, "notes.txt"), os.path.join(self.out, "superseded/x/b.sse")])
        self.assertTrue(os.path.isfile(os.path.join(self.out, "notes.txt")), "a bystander is never deleted")
        pv.mark_fail(self.vp, "key_reached_the_repository")
        self.assertEqual(json.load(open(self.vp))["result"], "FAIL")


class Bounds(unittest.TestCase):
    def test_a_run_may_not_cross_the_roots_day_boundary(self):
        self.assertIsNone(pv.day_reason(utc("2026-11-10 12:00"), 150))
        self.assertTrue(pv.day_reason(utc("2026-11-10 22:00"), 150).startswith("day_boundary"))
        self.assertTrue(pv.day_reason(utc("2026-11-10 00:05"), 60).startswith("day_boundary"), "the margin before")
        self.assertIsNone(pv.day_reason(utc("2026-11-10 00:20"), 150))

    def run_at(self, t, *args):
        with mock.patch.object(pv, "utcnow", return_value=utc(t)), contextlib.redirect_stdout(io.StringIO()) as o:
            return pv.main(["x", *args]), o.getvalue()

    def test_day_is_its_own_step(self):
        # G-H1: `day` refuses across 00:00 UTC on its own; `peak` (which PV19_ALLOW_PEAK=1 skips) no longer carries it
        rc, why = self.run_at("2026-11-10 22:00", "day", "150")
        self.assertEqual(rc, 1)
        self.assertTrue(why.startswith("day_boundary"), why)
        self.assertEqual(self.run_at("2026-11-10 12:00", "day", "150")[0], 0)
        cat = os.path.join(REPO, "root", "catalog", "models.toml")
        self.assertEqual(self.run_at("2026-11-10 22:00", "peak", cat, "150"), (0, ""), "Tue 22:00 is off-peak pricing")
        self.assertEqual(self.run_at("2026-11-10 02:00", "peak", cat, "150")[0], 1)

    def test_more_id_fields_hold_a_stream(self):
        for k in ("user", "user_id", "uid", "customer_id", "team_id", "owner"):
            self.assertEqual(pv.id_fields(('data: {"%s":"v1"}\n' % k).encode()), [(k, "v1")], k)
        self.assertEqual(pv.id_fields(b'data: {"user":null,"role":"user","id":"x"}\n'), [])

    def test_settle_says_when_requests_are_still_open(self):
        class L(pv.Run):
            def __init__(self, recs):
                self.recs = recs

            def ledger(self):
                return self.recs
        start = {"at": "2026-11-10T12:00:01.000Z"}
        self.assertFalse(L([(start, None)]).settle(pv.ms_of("2026-11-10T12:00:00Z"), limit=0.2, pause=0.05))
        self.assertTrue(L([(start, {"status": 200})]).settle(pv.ms_of("2026-11-10T12:00:00Z"), limit=0.2, pause=0.05))


class WrapperOrder(unittest.TestCase):
    """The wrapper's order (its steps need a bundle, so the order is read from the script): F-H2's reap runs before the
    test dir is removed, at start and at exit; F-H1's post checks run before the verdict reaches the repository."""
    S = open(SCRIPT).read()

    def pos(self, needle, start=0):
        i = self.S.find(needle, start)
        self.assertGreaterEqual(i, 0, needle)
        return i

    def test_reap_before_the_test_dir_is_removed(self):
        first_rm = self.pos('rm -rf -- "$D"; fi\nmkdir -m 700 "$D"')
        self.assertLess(self.pos('if ! "${PY[@]}" reap "$D" "$PW_HOME" --check; then\n  refuse'), first_rm)
        c = self.pos("cleanup() {")
        self.assertLess(self.pos('reap "$D" "$PW_HOME" --check', c), self.pos('rm -rf -- "$D"; fi', c))

    def test_post_checks_before_the_verdict_is_written(self):
        v = self.pos('"${PY[@]}" verdict "$D" "$D/evidence.json" "$D/keyhits.txt" "$D/out" "$D/verdict.json"')
        f = self.pos('"${PY[@]}" finish "$D" "$OUT" "$VERDICT" "$D/posthits.txt" "$ORC"')
        for step in ('>"$D/posthits.txt"', 'snap >"$D/owner-after.txt"', "ORC=$?"):
            self.assertTrue(v < self.pos(step) < f, step)
        self.assertNotIn('"$OUT" "$VERDICT" "$TGZ"', self.S, "verdict never writes into the repository directly")

    def body(self):
        return self.S[self.pos("\nset -euo pipefail\n"):]

    def test_day_check_is_unconditional_in_live_mode(self):
        # G-H1: before the PV19_ALLOW_PEAK branch, and its refusal never suggests the variable
        b = self.body()
        day = b.find('"${PY[@]}" day 150')
        self.assertGreater(day, 0)
        self.assertLess(day, b.find('if [ "${PV19_ALLOW_PEAK:-0}" != 1 ]; then'))
        self.assertLess(b.find("if [ $MOCK = 0 ]; then\n  KEYFILE="), day)
        line = b[b.rfind("\n", 0, day):b.find("\n", day)]
        self.assertNotIn("PV19_ALLOW_PEAK", line)
        peak = b.find('"${PY[@]}" peak ')
        self.assertNotIn("day", b[peak:b.find("\n", peak)])

    def test_placeholder_verdict_before_anything_can_fail_the_run(self):
        # G-H2: after the last refusal, before the install; every `die` stands after it
        b = self.body()
        beg = b.find('"${PY[@]}" begin "$OUT" "$VERDICT" "$MODE"')
        self.assertGreater(beg, 0)
        self.assertLess(b.find('if ! "${PY[@]}" reap "$D" "$PW_HOME" --check; then'), beg)
        self.assertLess(b.find('"${PY[@]}" outcheck'), beg)
        self.assertLess(beg, b.find('"$REPO/scripts/get.sh"'))
        self.assertLess(beg, b.find("trap cleanup EXIT"))
        dies = [m.start() for m in re.finditer(r'\bdie "', b)]
        self.assertTrue(dies)
        self.assertLess(beg, min(dies))
        refusals = [m.start() for m in re.finditer(r'\brefuse "', b)]
        self.assertLess(max(refusals), beg)

    def test_test_dir_checked_and_lock_taken_before_anything_in_it(self):
        # G-N3, G-N6: the ownership check, then the lock, before the first read, run or delete in $D
        b = self.body()
        own = b.find('"${PY[@]}" owndir "$D" "$RH" "$RH/keys" "$RH/keys/providers"')
        lock = b.find('"${PY[@]}" lock "$LOCK" $$')
        self.assertTrue(0 < own < lock)
        for step in ('rmkey "$D"', 'reap "$D"', 'rm -rf -- "$D"', 'begin "$OUT"'):
            self.assertLess(lock, b.find(step), step)
        self.assertIn("  unlock\n}", b, "cleanup releases the lock")

    def test_every_delete_of_the_test_dir_checks_it_at_that_point(self):
        # G-N3 (the re-read): $D may appear after the first check; each `rm -rf "$D"` line checks it itself, and $D is
        # made with a plain mkdir (fails if another account made it in between) before `mkdir -p` of its folders
        b = self.body()
        lines = [x for x in b.splitlines() if 'rm -rf -- "$D"' in x]
        self.assertEqual(len(lines), 2)
        for x in lines:
            self.assertIn('"${PY[@]}" owndir "$D"', x)
        self.assertLess(self.pos('\nmkdir -m 700 "$D"\n'), self.pos('mkdir -p "$H" "$D/tmp" "$D/mock"'))

    def test_leftover_key_removed_before_the_refusals(self):
        # G-N4: only the ownership and lock refusals precede the removal (a held lock means the key is in use)
        b = self.body()
        rm = b.find('"${PY[@]}" rmkey "$D"')
        self.assertGreater(rm, 0)
        self.assertNotIn('rm -f -- "$RH/keys', b, "the key is removed only by descriptor (G-N3)")
        before = [m.start() for m in re.finditer(r'\brefuse "', b) if m.start() < rm]
        self.assertEqual(len(before), 2, "owndir and lock only")
        self.assertLess(rm, b.find('refuse "no bundle'))

    def test_leak_step_deletes_only_this_runs_files(self):
        # G-N5: the last grep's hits go through drop-leaks, never straight to rm
        b = self.body()
        leak = b.find('LEAK="$(')
        self.assertGreater(b.find('"${PY[@]}" drop-leaks "$OUT" "$VERDICT"', leak), leak)
        self.assertNotIn('do rm -f -- "$f"', b)


LOCK = "/private/tmp/pv19-harness.lock"
MOCK_D = "/private/tmp/pv19-mock"


class Wrapper(unittest.TestCase):
    """The wrapper's refusals, run for real (they end before any install). They take the harness's real lock for a moment,
    so they are skipped while a run holds it; the ones that make /private/tmp/pv19-mock need it absent and remove it."""

    def setUp(self):
        if os.path.lexists(LOCK):
            self.skipTest(f"{LOCK} exists (a run of the harness may be going on)")

    def make_mock_d(self, mode=0o700):
        if os.path.lexists(MOCK_D):
            self.skipTest(f"{MOCK_D} exists")
        os.mkdir(MOCK_D, mode)
        os.chmod(MOCK_D, mode)
        self.addCleanup(lambda: os.path.lexists(MOCK_D) and shutil.rmtree(MOCK_D))  # made here, by exact path

    def test_leftover_key_is_removed_even_when_refused_early(self):
        # G-N4: a run SIGKILLed after the key was written; the next start is refused (no bundle) and still removes it
        self.make_mock_d()
        os.makedirs(os.path.join(MOCK_D, "r", "keys", "providers"), 0o700)
        key = os.path.join(MOCK_D, "r", "keys", "providers", "deepseek")
        open(key, "w").write("test-pv19-mock-key")
        r = self.run_sh("--mock", "--bundle", "/nonexistent.tar.gz")
        self.assertEqual(r.returncode, 2, r.stdout)
        self.assertIn("no bundle", r.stdout)
        self.assertFalse(os.path.exists(key))
        self.assertFalse(os.path.lexists(LOCK), "the lock is released at a refusal")

    def test_a_test_dir_others_can_write_is_refused(self):
        # G-N3: before anything in it is read, run or deleted
        self.make_mock_d(0o777)
        os.makedirs(os.path.join(MOCK_D, "r", "keys", "providers"))
        key = os.path.join(MOCK_D, "r", "keys", "providers", "deepseek")
        open(key, "w").write("x")
        r = self.run_sh("--mock", "--bundle", SCRIPT)
        self.assertEqual(r.returncode, 2, r.stdout)
        self.assertIn("writable", r.stdout)
        self.assertTrue(os.path.exists(key), "nothing in it was touched")

    def test_a_held_lock_refuses(self):
        # G-N6: another wrapper alive (its command line names pv19-live.sh) holds the lock
        tmp = tempfile.mkdtemp(prefix="pv19w-", dir="/tmp")
        self.addCleanup(shutil.rmtree, tmp)
        os.symlink("/bin/sleep", os.path.join(tmp, "pv19-live.sh"))
        p = subprocess.Popen([os.path.join(tmp, "pv19-live.sh"), "300"])
        self.addCleanup(lambda: (p.kill(), p.wait()))  # our own child
        time.sleep(0.2)
        self.assertIsNone(pv.take_lock(LOCK, p.pid))
        self.addCleanup(pv.release_lock, LOCK, p.pid)
        r = self.run_sh("--mock", "--bundle", SCRIPT)
        self.assertEqual(r.returncode, 2, r.stdout)
        self.assertIn("another run", r.stdout)
        self.assertEqual(pv.lock_holder(LOCK), p.pid, "the refused start did not take or remove it")

    def test_out_refusals(self):
        # G-N5: scripts/ (which holds the mock key's text), the repository, the home; a folder holding a foreign file
        free = int(subprocess.run(["/bin/df", "-g", "/"], capture_output=True, text=True).stdout.splitlines()[1].split()[3])
        if free < 21 or os.path.lexists(os.path.expanduser("~/init-pv19-mock")):
            self.skipTest("the wrapper would refuse earlier")
        for out in (os.path.join(REPO, "scripts"), REPO, os.path.dirname(REPO)):
            r = self.run_sh("--mock", "--bundle", SCRIPT, "--out", out)
            self.assertEqual(r.returncode, 2, (out, r.stdout))
            self.assertIn("--out", r.stdout)
        tmp = tempfile.mkdtemp(prefix="pv19w-", dir="/tmp")
        self.addCleanup(shutil.rmtree, tmp)
        open(os.path.join(tmp, "bystander.txt"), "w").write("test-pv19-mock-key")
        r = self.run_sh("--mock", "--bundle", SCRIPT, "--out", tmp)
        self.assertEqual(r.returncode, 2, r.stdout)
        self.assertIn("did not write", r.stdout)
        self.assertTrue(os.path.isfile(os.path.join(tmp, "bystander.txt")))
        self.assertTrue(os.path.isfile(SCRIPT))

    def run_sh(self, *args, env=None):
        e = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": "/tmp", "LANG": "C"}
        e.update(env or {})
        return subprocess.run(["/bin/bash", SCRIPT, *args], env=e, capture_output=True, text=True, timeout=60)

    def test_refusals_before_anything(self):
        r = self.run_sh("--mock", "--bundle", SCRIPT, env={"INIT_TEST_API": "messages"})
        self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
        self.assertIn("INIT_TEST_API", r.stdout)
        r = self.run_sh("--mock", "--bundle", SCRIPT, env={"INIT_FAULT": "x"})
        self.assertEqual(r.returncode, 2)
        r = self.run_sh("--mock", "--bundle", "/nonexistent.tar.gz")
        self.assertEqual(r.returncode, 2)
        self.assertIn("no bundle", r.stdout)
        r = self.run_sh("--bundle", SCRIPT)
        self.assertEqual(r.returncode, 2)
        self.assertIn("PV19_KEYFILE", r.stdout)
        self.assertEqual(self.run_sh("--bogus").returncode, 64)
        tmp = tempfile.mkdtemp(prefix="pv19k-", dir="/tmp")
        self.addCleanup(shutil.rmtree, tmp)
        kf = os.path.join(tmp, "k")
        open(kf, "w").write("test-not-a-key\n\n")
        r = self.run_sh("--bundle", SCRIPT, env={"PV19_KEYFILE": kf})
        self.assertEqual(r.returncode, 2)
        self.assertIn("empty line", r.stdout)
        self.assertNotIn("test-not-a-key", r.stdout + r.stderr)
        # E-N11: a CRLF key, a trailing space, or two lines are refused before anything (nothing printed)
        for body, why in (b"test-not-a-key\r\n", "CR"), (b"test-not-a-key \n", "space"), (b"test-not-a-key\ntest-two\n", "one line"):
            open(kf, "wb").write(body)
            r = self.run_sh("--bundle", SCRIPT, env={"PV19_KEYFILE": kf})
            self.assertEqual(r.returncode, 2, (body, r.stdout))
            self.assertIn(why, r.stdout)
            self.assertNotIn("test-not-a-key", r.stdout + r.stderr)


# ---------------------------------------------------------------------------------------------------- round 5 (PV19FIX5)
NOTE = "[init:reload] ext generation 1\n· not built: count-lines (looked for work/target/wasm32-wasip2/{debug,release}/count_lines.wasm)"
BOOT = "[init:boot] Cold start: no running predecessor handed over to you. New session."


def chat_body(check, tail="note"):
    """A Chat Completions request as the body sends it (the c2 rehearsal's first request): boot notes, the owner's line,
    then (a check that opens a body process) the ext-reload note as its own user message; `tail="call"`: a follow-up."""
    msgs = [{"role": "system", "content": "You are INIT."}, {"role": "user", "content": BOOT},
            {"role": "user", "content": pv.lines("n0")[check]}]
    if tail == "note":
        msgs.append({"role": "user", "content": NOTE})
    elif tail == "call":
        msgs += [{"role": "assistant", "content": "", "reasoning_content": "r",
                  "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{}"}}]},
                 {"role": "tool", "tool_call_id": "c1", "content": "abc"}]
    return {"model": "deepseek-flash", "messages": msgs, "stream": True}


def messages_body(check):
    """Anthropic Messages: the note is a second text block of the owner's user message (anthropic.rs, ANTHROPIC_COMPAT)."""
    return {"system": [{"type": "text", "text": "You are INIT."}], "messages": [
        {"role": "user", "content": [{"type": "text", "text": BOOT}]},
        {"role": "user", "content": [{"type": "text", "text": pv.lines("n0")[check]}, {"type": "text", "text": NOTE}]}]}


def responses_body(check):
    """Responses: the note is a `developer` item after the owner's line (openai.rs `input_items`)."""
    return {"input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": pv.lines("n0")[check]}]},
                      {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": NOTE}]}]}


def aligned_record(turns):
    """A mock record where turn k answered a request of its own check: a first request ends with the owner's line and
    a note, a follow-up with a tool round. Each consumed request has a `script` log line; an expect failure (not consumed,
    the mock's 500) and a strict refusal (responder null, never reaches the script) are mixed in."""
    logs, bodies, seq = [], {}, 0
    for k, (surface, check, first, _t) in enumerate(turns):
        if k == 0:
            seq += 1
            logs.append({"seq": seq, "responder": "script", "expect_ok": False, "status": 500})
            bodies[seq] = chat_body(check)
        if k == 5:
            seq += 1
            logs.append({"seq": seq, "responder": None, "protocol_error": "reasoning missing", "status": 400})
            bodies[seq] = chat_body(check, tail="call")
        seq += 1
        mk = {"chat_completions": chat_body, "messages": messages_body, "responses": responses_body}[surface]
        bodies[seq] = mk(check) if first else chat_body(check, tail="call")
        logs.append({"seq": seq, "responder": "script", "expect_ok": True if "expect" in _t else None, "status": 200})
    return logs, bodies


class MockTurns(unittest.TestCase):
    def test_the_note_follows_the_conversations_first_line_on_chat_only(self):
        self.assertEqual(pv.NOTE_LAST, {("chat_completions", "L1")})
        self.assertEqual((pv.PLAN[0][0], pv.PLAN[0][2][0]), ("chat_completions", "L1"))

    def test_each_first_turn_expects_what_the_body_sends_last(self):
        turns = pv.mock_turns("n0")
        script = [json.loads(x) for x in pv.mock_script("n0").splitlines()][1:]
        self.assertEqual(script, [t for _s, _c, _f, t in turns], "the script is the turns, in order")
        seen = {}
        for surface, check, first, t in turns:
            if not first:
                self.assertNotIn("expect", t, f"{surface} {check}: only a check's first turn has an expectation")
                continue
            seen[(surface, check)] = t["expect"]
            if (surface, check) == ("chat_completions", "L1"):
                # the guard boot's ext-reload note is the request's last message (its own role:user message on Chat)
                self.assertEqual(t["expect"], {"last_role": "user", "last_text_contains": pv.RELOAD_NOTE})
            else:
                self.assertEqual(t["expect"], {"last_text_contains": f"PV-19 {check}"})
        self.assertEqual(len(seen), 3 * 5 + 1 + 1, "L1, L2, L3, L5, L4 on each surface, L7, and Chat L6's own call")
        self.assertEqual(seen[("chat_completions", "L6")], {"last_text_contains": "PV-19 L6"})
        self.assertTrue(NOTE.startswith(pv.RELOAD_NOTE))


class MockAlignment(unittest.TestCase):
    def test_owner_line_and_what_follows_it_on_each_surface(self):
        self.assertEqual(pv.owner_line_tail(chat_body("L1")), ("L1", [("user", NOTE)]))
        self.assertEqual(pv.owner_line_tail(messages_body("L7")), ("L7", [("user", NOTE)]))
        self.assertEqual(pv.owner_line_tail(responses_body("L1")), ("L1", [("developer", NOTE)]))
        self.assertEqual(pv.owner_line_tail(chat_body("L2", tail="call")), ("L2", [("assistant", ""), ("assistant", ""), ("tool", "")]))
        self.assertEqual(pv.owner_line_tail({"messages": [{"role": "user", "content": BOOT}]}), (None, []))
        # a note quoting an owner line is not the owner's line (role user only, at the start of the text)
        self.assertEqual(pv.owner_line_tail({"input": [{"type": "message", "role": "developer", "content": [
            {"type": "input_text", "text": pv.lines("n0")["L3"]}]}]}), (None, []))

    def test_every_turn_answered_its_own_check(self):
        turns = pv.mock_turns("n0")
        logs, bodies = aligned_record(turns)
        probs, rows = pv.mock_alignment(turns, logs, bodies)
        self.assertEqual(probs, [])
        self.assertEqual(len(rows), len(turns))
        self.assertEqual(rows[0]["after_line"], [("user", NOTE[:40])])

    def test_a_turn_spent_on_another_checks_request_fails(self):
        turns = pv.mock_turns("n0")
        logs, bodies = aligned_record(turns)
        first = [x["seq"] for x in logs if x.get("expect_ok") is not False and x.get("responder") == "script"]
        bodies[first[1]] = chat_body("L1", tail="call")  # L2's first turn served on an L1 request
        probs, _ = pv.mock_alignment(turns, logs, bodies)
        self.assertEqual(len(probs), 1)
        self.assertIn("chat_completions L2", probs[0])
        self.assertIn("last owner line is L1", probs[0])

    def test_a_first_request_with_more_than_notes_after_the_line_fails(self):
        turns = pv.mock_turns("n0")
        logs, bodies = aligned_record(turns)
        first = [x["seq"] for x in logs if x.get("expect_ok") is not False and x.get("responder") == "script"]
        bodies[first[0]]["messages"].append({"role": "user", "content": "PV-19 L1 is done; now reply."})
        probs, _ = pv.mock_alignment(turns, logs, bodies)
        self.assertEqual(len(probs), 1)
        self.assertIn("more than body notes", probs[0])

    def test_consumption_follows_the_mock(self):
        turns = pv.mock_turns("n0")
        logs, bodies = aligned_record(turns)
        # a stalled answer still open has a recorded body and no log line: it consumed its turn
        stall = [x["seq"] for x in logs if x.get("expect_ok") is not False and x.get("responder") == "script"][10]
        self.assertEqual(turns[10][3].get("fault", {}).get("kind"), "stall")
        self.assertEqual(pv.mock_alignment(turns, [x for x in logs if x["seq"] != stall], bodies)[0], [])
        # an expect failure did not consume a turn; counting it would shift every later turn
        logs2 = [dict(x, expect_ok=True) if x.get("expect_ok") is False else x for x in logs]
        self.assertNotEqual(pv.mock_alignment(turns, logs2, bodies)[0], [])
        # a request past the script's end that the script answered is a problem
        extra = max(bodies) + 1
        bodies[extra] = chat_body("L6", tail="call")
        probs = pv.mock_alignment(turns, logs + [{"seq": extra, "responder": "script", "status": 200}], bodies)[0]
        self.assertEqual(probs, [f"{len(turns) + 1} requests consumed a scripted turn; the script has {len(turns)}"])
        # an exhausted script is not a consumed turn
        self.assertEqual(pv.mock_alignment(turns, logs + [{"seq": extra, "responder": "script", "exhausted": True}], bodies)[0], [])

    def test_the_mock_verdict_needs_the_alignment(self):
        for broken in (False, True):
            tmp = tempfile.mkdtemp(prefix="pv19a-", dir="/tmp")
            self.addCleanup(shutil.rmtree, tmp)
            md = os.path.join(tmp, "mock")
            os.makedirs(md)
            turns = pv.mock_turns("n0")
            logs, bodies = aligned_record(turns)
            if broken:
                bodies[max(bodies)] = chat_body("L5", tail="call")
            with open(os.path.join(md, "mock.log.jsonl"), "w") as f:
                f.write("".join(json.dumps(x) + "\n" for x in logs))
            for seq, b in bodies.items():
                with open(os.path.join(md, f"{seq:06}-turn.json"), "w") as f:
                    json.dump(b, f)
            ev = dict(evidence(all_results(), mode="mock"), nonce="n0")
            ep, kp, vp, tgz = (os.path.join(tmp, n) for n in ("e.json", "k.txt", "v.json", "b.tgz"))
            json.dump(ev, open(ep, "w"))
            open(kp, "w").write("r/keys/providers/deepseek\n")
            open(tgz, "wb").write(b"b")
            with contextlib.redirect_stdout(io.StringIO()):
                rc = pv.main(["x", "verdict", tmp, ep, kp, os.path.join(tmp, "o"), vp, tgz, "0"])
            v = json.load(open(vp))
            self.assertEqual(v["run_checks"]["mock_turns_aligned"], not broken)
            self.assertEqual((rc, v["result"]), (1, "FAIL") if broken else (0, "PASS"))
            self.assertEqual(len(v["mock_alignment"]["turns"]), len(turns))
            self.assertEqual(bool(v["mock_alignment"]["problems"]), broken)

    def test_the_live_verdict_has_no_mock_check(self):
        run, _missing, _totals = pv.judge_run(evidence(all_results()), ["r/keys/providers/deepseek"], False)
        self.assertNotIn("mock_turns_aligned", run)


if __name__ == "__main__":
    unittest.main()
