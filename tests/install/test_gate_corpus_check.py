"""scripts/gate-corpus-check.py: the seed-dependent constants of the gate's control corpus (K12, K13) follow seed/
self.json, by the rule each candidate's expect.json states (v0.6.0 release night: both were still calibrated to
v0.5.6's seed and rejected one stage early on the release's). Stdlib only, no cargo.
"""
import importlib.util
import json
import os
import shutil
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
spec = importlib.util.spec_from_file_location("gate_corpus_check", os.path.join(REPO, "scripts", "gate-corpus-check.py"))
gcc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gcc)
SEED = json.load(open(os.path.join(REPO, "seed", "self.json")))["budget"]["tokens"]


class Calibration(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="gcc-test.")
        self.corpus = os.path.join(self.tmp, "gate-corpus")
        shutil.copytree(gcc.CORPUS, self.corpus)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def test_the_corpus_is_calibrated_to_this_trees_seed(self):
        self.assertEqual(gcc.calibration_fails(gcc.CORPUS, SEED), [])

    def test_the_seed_dependent_candidates_are_checked(self):
        ids = [c for c in os.listdir(self.corpus) if os.path.isfile(os.path.join(self.corpus, c, "expect.json"))
               and "T" in json.load(open(os.path.join(self.corpus, c, "expect.json")))]
        self.assertEqual(sorted(ids), ["K12", "K13"])

    def test_a_seed_that_grew_fails_with_how_to_recalibrate(self):
        fails = gcc.calibration_fails(self.corpus, SEED + 1)
        self.assertEqual([f.split(":")[0] for f in fails], ["K12", "K13"])
        exp = json.load(open(os.path.join(self.corpus, "K12", "expect.json")))
        tokens = SEED + 1 + exp["calibration"]["delta"]
        self.assertIn(f'Recalibrate: "tokens": {tokens} and "T": {tokens + exp["calibration"]["margin"]}', fails[0])

    def test_a_patch_constant_out_of_step_fails(self):
        p = os.path.join(self.corpus, "K13", "patch.diff")
        t = json.load(open(os.path.join(self.corpus, "K13", "expect.json")))["T"]
        s = open(p).read()
        open(p, "w").write(s.replace(str(t), str(t + 1)))
        fails = gcc.calibration_fails(self.corpus, SEED)
        self.assertEqual(len(fails), 1)
        self.assertTrue(fails[0].startswith("K13: calibrated to another seed"), fails[0])

    def test_expect_tokens_out_of_step_fails(self):
        p = os.path.join(self.corpus, "K12", "expect.json")
        d = json.load(open(p))
        d["tokens"] += 1
        json.dump(d, open(p, "w"))
        self.assertEqual([f.split(":")[0] for f in gcc.calibration_fails(self.corpus, SEED)], ["K12"])

    def test_a_constant_without_its_rule_fails(self):
        p = os.path.join(self.corpus, "K12", "expect.json")
        d = json.load(open(p))
        del d["calibration"]
        json.dump(d, open(p, "w"))
        fails = gcc.calibration_fails(self.corpus, SEED)
        self.assertEqual(len(fails), 1)
        self.assertIn("no \"calibration\"", fails[0])


if __name__ == "__main__":
    unittest.main()
