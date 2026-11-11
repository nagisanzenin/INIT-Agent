"""scripts/publish-public.sh's scans (REV-D-EDGE D2, N7).

D2: the "private-key headers" scan refused the v0.6.0 tree, because the Root's Google service-account code and its
tests held a PEM header as a string (no key: the test key is base64 with no header, in auth/testdata). Those sources
now build the header from two parts, so the scan stays as strict as it was and needs no list of exceptions.
- `RealTree`: no file of this repository's work tree that git tracks holds the header the scan looks for (the pattern
  is read from the script, so the test and the scan cannot drift apart).
- `Scratch`: the script itself, run in a scratch repository against a scratch mirror (its origin names the public
  repository, nothing is fetched or pushed): a clean tree passes every scan; a PEM block planted in another file fails
  the publish with "private-key headers 1"; the lane-record pointer count is printed and never refuses (N7).
No key file is read (INIT_PUBLISH_KEYFILE names a missing file, so the DeepSeek-prefix scan says "skipped"). Stdlib only.
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SCRIPT = os.path.join(REPO, "scripts", "publish-public.sh")
EXCLUDE = os.path.join(REPO, "scripts", "public-exclude.txt")
PUBLIC = "https://github.com/nagisanzenin/INIT-Agent.git"
# Built at run time, so this file never holds the whole header itself.
HEADER = "-----BEGIN " + "PRIVATE KEY-----"
FOOTER = "-----END " + "PRIVATE KEY-----"


def scan_pattern(label):
    """The extended regular expression the script's scan `label` passes to git grep."""
    with open(SCRIPT) as f:
        for line in f:
            m = re.match(r"""scan "%s" -E -e '([^']+)'$""" % re.escape(label), line.strip())
            if m:
                return m.group(1)
    raise AssertionError("no scan %r in %s" % (label, SCRIPT))


def git(cwd, *args, env=None):
    return subprocess.run(["git", "-C", cwd, *args], check=True, capture_output=True, text=True, env=env).stdout


class RealTree(unittest.TestCase):
    def test_no_tracked_file_holds_a_private_key_header(self):
        pat = scan_pattern("private-key headers")
        self.assertIn("PRIVATE KEY", pat)
        r = subprocess.run(["git", "-C", REPO, "grep", "-l", "-E", "-e", pat, "--", "."], capture_output=True, text=True)
        self.assertEqual(r.returncode, 1, "files the publish scan refuses:\n" + r.stdout)


class Scratch(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="ipp-", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.env = {"PATH": "/usr/bin:/bin", "HOME": self.tmp, "LANG": "C", "TMPDIR": self.tmp,
                    "GIT_CONFIG_NOSYSTEM": "1", "INIT_PUBLISH_KEYFILE": os.path.join(self.tmp, "no-such.key")}
        # the development repository: the script and its exclude list, as in this repository
        self.dev = os.path.join(self.tmp, "dev")
        os.makedirs(os.path.join(self.dev, "scripts"))
        shutil.copy(SCRIPT, os.path.join(self.dev, "scripts", "publish-public.sh"))
        shutil.copy(EXCLUDE, os.path.join(self.dev, "scripts", "public-exclude.txt"))
        self.put("README.md", "Install init-agent with get.sh.\n")
        git(self.dev, "init", "-q", env=self.env)
        git(self.dev, "config", "user.email", "dev@example.invalid", env=self.env)
        git(self.dev, "config", "user.name", "dev", env=self.env)
        git(self.dev, "remote", "add", "origin", "https://example.invalid/someone/dev-repo-name.git", env=self.env)
        # the mirror: a clone of the public repository as far as the script can tell (its origin), with one commit
        self.mirror = os.path.join(self.tmp, "mirror")
        os.makedirs(self.mirror)
        git(self.mirror, "init", "-q", env=self.env)
        git(self.mirror, "remote", "add", "origin", PUBLIC, env=self.env)
        git(self.mirror, "-c", "user.email=m@example.invalid", "-c", "user.name=m", "commit", "-q", "--allow-empty", "-m", "0",
            env=self.env)

    def put(self, rel, text):
        p = os.path.join(self.dev, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text)

    def publish(self):
        git(self.dev, "add", "-A", env=self.env)
        git(self.dev, "commit", "-q", "-m", "x", env=self.env)
        return subprocess.run(["/bin/bash", os.path.join(self.dev, "scripts", "publish-public.sh"), self.mirror], env=self.env,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)

    def row(self, out, label):
        m = re.search(r"^  %s +(\d+)" % re.escape(label), out, re.M)
        self.assertIsNotNone(m, out)
        return int(m.group(1))

    def test_a_clean_tree_passes_every_scan(self):
        # the way the Root's sources name the header now: two parts, never the whole line
        self.put("root/src/jwt.rs", 'pub const PEM_BEGIN: &str = concat!("-----BEGIN", " PRIVATE KEY-----");\n')
        r = self.publish()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(self.row(r.stdout, "private-key headers"), 0)
        self.assertIn("DeepSeek key prefix                (no key file; skipped)", r.stdout)
        self.assertIn("ready: review", r.stdout)

    def test_a_planted_key_header_in_another_file_fails_the_publish(self):
        self.put("docs/notes.md", "a key someone pasted:\n%s\n%s\n%s\n" % (HEADER, "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7" * 2, FOOTER))
        r = self.publish()
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertEqual(self.row(r.stdout, "private-key headers"), 1)
        self.assertIn("a scan matched", r.stderr)
        # an RSA (PKCS#1) header is the same class
        git(self.mirror, "reset", "-q", "--hard", env=self.env)
        git(self.mirror, "clean", "-qfdx", env=self.env)
        self.put("docs/notes.md", "%s\nx\n" % HEADER.replace("BEGIN ", "BEGIN RSA "))
        r = self.publish()
        self.assertEqual((r.returncode, self.row(r.stdout, "private-key headers")), (1, 1), r.stdout + r.stderr)

    def test_lane_record_pointers_are_counted_never_refused(self):
        self.put("docs/a.md", "see build/status/lanes-060/X.md\n")
        self.put("docs/b.md", "see build/status/lanes-060/Y.md and build/status/REL-060.md\n")
        r = self.publish()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertRegex(r.stdout, r"(?m)^  lane-record pointers +2 \(report only\)$")


if __name__ == "__main__":
    unittest.main()
