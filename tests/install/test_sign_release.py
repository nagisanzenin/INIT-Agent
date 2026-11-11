"""scripts/sign-release.sh (v0.5.3, PLAN-052 L4; docs/release-signing.md §8): SHA256SUMS, its signature, the check.

With a throwaway key in the test's scratch directory (tests/install/signing.py) and a stand-in release directory: the
three steps in order; what it refuses about the key file (others can read it, a link, inside a git work tree, not
ed25519); a signature by a key the release's get.sh does not pin; an asset changed after the signature; a stale
.sha256; and that no key material reaches its output. Needs ssh-keygen with -Y (OpenSSH 8.1+). Stdlib only.
"""
import datetime
import json
import os
import shlex
import subprocess
import tempfile
import unittest

import signing
from test_printed_commands import shq
from test_upgrade_trust import rm_tree, sha, tgz

UNINSTALLER = b"#!/bin/bash -p\necho the release's uninstaller\n"


def a_bundle(uninstaller=UNINSTALLER):
    """A stand-in bundle (a real tar.gz) whose scripts/uninstall.sh is `uninstaller` (v0.6.0: sums and check read it)."""
    return tgz("init-v9.9.9-test-macos-arm64", [("VERSION", b"9.9.9-test\n", 0o644), ("scripts/uninstall.sh", uninstaller, 0o755)])

SIGN = os.path.join(signing.REPO, "scripts", "sign-release.sh")


@unittest.skipUnless(signing.ssh_keygen_signs(), "needs ssh-keygen with -Y (OpenSSH 8.1+)")
class SignRelease(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="isr-", dir="/tmp")
        self.addCleanup(rm_tree, self.tmp)
        self.keys = os.path.join(self.tmp, "keys")
        self.k1, self.pub1 = signing.keypair(self.keys, "k1")
        self.k2, _ = signing.keypair(self.keys, "k2")
        self.dir = os.path.join(self.tmp, "assets")
        os.makedirs(self.dir)
        self.pin = ("v9.9.9-test", sha(UNINSTALLER))
        signing.get_sh(self.dir, [self.pub1], self.pin)
        self.bundle = "init-v9.9.9-test-macos-arm64.tar.gz"
        self.put_bundle(a_bundle())
        self.put("latest.json", json.dumps({"v": 1, "version": "9.9.9-test", "file": self.bundle}).encode())
        self.put("uninstall.sh", UNINSTALLER)  # v0.6.0: the release's uninstaller is one of its assets

    def put_bundle(self, data):
        self.put(self.bundle, data)
        self.put(self.bundle + ".sha256", f"{sha(data)}  {self.bundle}\n".encode())

    def put(self, name, data):
        with open(os.path.join(self.dir, name), "wb") as f:
            f.write(data)

    def run_sr(self, *args):
        env = {"PATH": "/usr/bin:/bin", "HOME": self.tmp, "LANG": "C", "TMPDIR": self.tmp}
        return subprocess.run(["/bin/bash", SIGN, *args], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                              timeout=60)

    def test_sums_sign_check_in_order(self):
        p = self.run_sr("sums", "--version", "9.9.9-test", self.dir)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        with open(os.path.join(self.dir, "SHA256SUMS")) as f:
            text = f.read()
        exp = (datetime.datetime.now(datetime.timezone.utc).date() + datetime.timedelta(days=180)).isoformat()
        self.assertTrue(text.startswith(f"# INIT release SHA256SUMS v1\n# version: 9.9.9-test\n# expires: {exp}\n"), text)
        self.assertEqual([l.split("  ")[1] for l in text.splitlines()[3:]],
                         ["get.sh", self.bundle, self.bundle + ".sha256", "latest.json", "uninstall.sh"])
        p = self.run_sr("sign", "--key", self.k1, "--yes", self.dir)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("wrote %s/SHA256SUMS.sig" % os.path.realpath(self.dir), p.stdout)
        self.assertIn('Good "init-release" signature for init-release with ED25519 key', p.stdout)
        self.assertIn("every asset matches SHA256SUMS (INIT 9.9.9-test)", p.stdout)
        self.assertIn("  ok  uninstall.sh is the uninstaller get.sh pins (v9.9.9-test, %s…) and every bundle ships\n"
                      % sha(UNINSTALLER)[:16], p.stdout)
        with open(self.k1) as f:
            secret = [l for l in f.read().splitlines() if not l.startswith("-----")]
        for line in secret:
            self.assertNotIn(line, p.stdout + p.stderr, "key material in the output")
        # an asset changed after the signature: check finds it
        self.put("get.sh", b"#!/bin/sh\necho changed\n")
        p = self.run_sr("check", self.dir)
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("pins no release key", p.stderr)  # this get.sh pins nothing: the check stops there first
        signing.get_sh(self.dir, [self.pub1], self.pin)
        self.put(self.bundle, b"another bundle\n")
        p = self.run_sr("check", self.dir)
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("FAIL %s: sha256" % self.bundle, p.stdout)

    def test_a_key_others_can_read_is_refused(self):
        self.assertEqual(self.run_sr("sums", "--version", "9.9.9-test", self.dir).returncode, 0)
        for mode in (0o640, 0o604, 0o660):
            os.chmod(self.k1, mode)
            p = self.run_sr("sign", "--key", self.k1, "--yes", self.dir)
            self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
            self.assertIn("is readable or writable by others (mode %o): run chmod 600 on it first" % mode, p.stderr)
            self.assertFalse(os.path.exists(os.path.join(self.dir, "SHA256SUMS.sig")))
        os.chmod(self.k1, 0o400)
        self.assertEqual(self.run_sr("sign", "--key", self.k1, "--yes", self.dir).returncode, 0)

    def test_a_link_a_key_in_a_git_work_tree_and_another_key_type_are_refused(self):
        self.assertEqual(self.run_sr("sums", "--version", "9.9.9-test", self.dir).returncode, 0)
        link = os.path.join(self.tmp, "link")
        os.symlink(self.k1, link)
        self.assertIn("is a link, not a regular file", self.run_sr("sign", "--key", link, "--yes", self.dir).stderr)
        repo = os.path.join(self.tmp, "repo")
        os.makedirs(os.path.join(repo, ".git"))
        os.makedirs(os.path.join(repo, "sub"))
        inside = os.path.join(repo, "sub", "key")
        os.rename(self.k1, inside)
        p = self.run_sr("sign", "--key", inside, "--yes", self.dir)
        self.assertIn("lies inside the git work tree %s" % os.path.realpath(repo), p.stderr)
        rsa = os.path.join(self.keys, "rsa")
        subprocess.run([signing.SSH_KEYGEN, "-q", "-t", "rsa", "-b", "2048", "-N", "", "-f", rsa], check=True)
        self.assertIn("is not an ed25519 key", self.run_sr("sign", "--key", rsa, "--yes", self.dir).stderr)
        self.assertFalse(os.path.exists(os.path.join(self.dir, "SHA256SUMS.sig")))

    def test_the_catalog_is_signed_in_its_own_namespace_listed_and_checked(self):
        # v0.6.0 (providers v2, docs/root/catalog.md §4): the release key signs the model catalog under init-catalog
        cat = os.path.join(self.tmp, "models.toml")
        with open(cat, "w") as f:
            f.write('schema = 1\nversion = "2026.11.03.1"\nverified_through = "2026-11-02"\n')
        p = self.run_sr("catalog", "--key", self.k1, "--yes", "--catalog", cat, self.dir)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        cf = os.path.join(self.dir, "catalog-2026.11.03.1.toml")
        self.assertIn("wrote %s.sig; it verifies: Good \"init-catalog\" signature" % os.path.realpath(cf), p.stdout)
        allowed = os.path.join(self.tmp, "allowed")
        with open(allowed, "w") as f:
            f.write('x namespaces="init-catalog,init-release" %s\n' % self.pub1)
        with open(cf, "rb") as f:
            data = f.read()
        verify = lambda ns: subprocess.run([signing.SSH_KEYGEN, "-Y", "verify", "-f", allowed, "-I", "x", "-n", ns, "-s", cf + ".sig"],
                                           input=data, capture_output=True).returncode
        self.assertEqual((verify("init-catalog"), verify("init-release") != 0), (0, True), "a catalog signature is not a release signature")
        self.assertEqual(self.run_sr("catalog", "--key", self.k1, "--yes", "--catalog", cat, self.dir).returncode, 1, "signed once")
        # sums lists both files; the release's signature and its check cover the catalog
        p = self.run_sr("sums", "--version", "9.9.9-test", self.dir)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        with open(os.path.join(self.dir, "SHA256SUMS")) as f:
            names = [l.split("  ")[1] for l in f.read().splitlines()[3:]]
        self.assertIn("catalog-2026.11.03.1.toml", names)
        self.assertIn("catalog-2026.11.03.1.toml.sig", names)
        p = self.run_sr("sign", "--key", self.k1, "--yes", self.dir)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("  ok  catalog-2026.11.03.1.toml is signed in the init-catalog namespace", p.stdout)
        # after sums, no catalog is signed (it would not be listed)
        self.assertIn("sign the catalog before sums", self.run_sr("catalog", "--key", self.k1, "--yes", "--catalog", cat, self.dir).stderr)
        # a catalog signed by a key get.sh does not pin, or in the release namespace: sums refuses it
        for name, key, ns in [("by-k2", self.k2, "init-catalog"), ("as-release", self.k1, "init-release")]:
            d = os.path.join(self.tmp, name)
            os.makedirs(d)
            for n in os.listdir(self.dir):
                if not n.startswith(("SHA256SUMS", "catalog-")):
                    with open(os.path.join(self.dir, n), "rb") as src, open(os.path.join(d, n), "wb") as dst:
                        dst.write(src.read())
            c = os.path.join(d, "catalog-2026.11.03.1.toml")
            with open(cat, "rb") as src, open(c, "wb") as dst:
                dst.write(src.read())
            subprocess.run([signing.SSH_KEYGEN, "-q", "-Y", "sign", "-f", key, "-n", ns, c], check=True, capture_output=True)
            p = self.run_sr("sums", "--version", "9.9.9-test", d)
            self.assertEqual(p.returncode, 1, name)
            self.assertIn("does not verify under the key(s) get.sh pins in the init-catalog namespace", p.stderr, name)
        with open(self.k1) as f:
            secret = [l for l in f.read().splitlines() if not l.startswith("-----")]
        for line in secret:
            self.assertNotIn(line, p.stdout + p.stderr, "key material in the output")

    def test_the_catalog_is_the_tagged_commits(self):
        # the §4.3 review (S9): the release's Root embeds the tagged commit's root/catalog/models.toml (include_str!), so
        # sign-release.sh signs that one, never the working tree's; a lane commit after the tag, or an edit in the shared
        # checkout, would give a second signed catalog of the same version. A copy of the script in a scratch repository
        # whose tag (get.sh's UNINSTALL_TAG, v9.9.9-test) holds one catalog and whose working tree holds another
        repo = os.path.join(self.tmp, "repo")
        os.makedirs(os.path.join(repo, "scripts"))
        os.makedirs(os.path.join(repo, "root", "catalog"))
        with open(SIGN, "rb") as src, open(os.path.join(repo, "scripts", "sign-release.sh"), "wb") as dst:
            dst.write(src.read())
        models = os.path.join(repo, "root", "catalog", "models.toml")
        tagged, edited = (b'schema = 1\nversion = "2026.11.03.1"\nverified_through = "2026-11-02"\n' + x for x in (b"", b"# an edit\n"))
        with open(models, "wb") as f:
            f.write(tagged)
        git = lambda *a: subprocess.run(["/usr/bin/git", "-C", repo, "-c", "user.name=t", "-c", "user.email=t@example.invalid", *a],
                                        env={"PATH": "/usr/bin:/bin", "HOME": self.tmp}, check=True, capture_output=True)
        git("init", "-q")
        git("add", "-A")
        git("commit", "-q", "-m", "release")
        git("tag", "v9.9.9-test")
        with open(models, "wb") as f:
            f.write(edited)
        script = os.path.join(repo, "scripts", "sign-release.sh")
        run = lambda *a: subprocess.run(["/bin/bash", script, *a], env={"PATH": "/usr/bin:/bin", "HOME": self.tmp, "LANG": "C", "TMPDIR": self.tmp},
                                        stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        p = run("catalog", "--key", self.k1, "--yes", "--catalog", models, self.dir)
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("is not v9.9.9-test's root/catalog/models.toml, which the release's Root embeds", p.stderr)
        p = run("catalog", "--key", self.k1, "--yes", self.dir)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("from v9.9.9-test's root/catalog/models.toml", p.stdout)
        with open(os.path.join(self.dir, "catalog-2026.11.03.1.toml"), "rb") as f:
            self.assertEqual(f.read(), tagged, "the tag's catalog, not the working tree's")
        self.assertEqual(run("sums", "--version", "9.9.9-test", self.dir).returncode, 0)
        p = run("sign", "--key", self.k1, "--yes", self.dir)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("  ok  catalog-2026.11.03.1.toml is v9.9.9-test's root/catalog/models.toml", p.stdout)
        # the tag moved to a commit with another catalog: check refuses the signed one
        git("commit", "-q", "-am", "after the tag")
        git("tag", "-f", "v9.9.9-test")
        p = run("check", self.dir)
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("catalog-2026.11.03.1.toml is not v9.9.9-test's root/catalog/models.toml", p.stderr)
        # this tree has no such tag: the file given is signed, and check says it did not compare
        p = self.run_sr("check", self.dir)
        self.assertIn("not compared with the tagged commit's root/catalog/models.toml: this repository has no such tag", p.stdout)

    def test_a_key_get_sh_does_not_pin_fails_the_check(self):
        self.assertEqual(self.run_sr("sums", "--version", "9.9.9-test", self.dir).returncode, 0)
        p = self.run_sr("sign", "--key", self.k2, "--yes", self.dir)
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("SHA256SUMS.sig does not verify under the key(s) get.sh pins", p.stderr)

    def test_the_next_step_runs_as_printed_from_a_path_with_a_space(self):
        # the release review of v0.5.3: sums printed DIR unquoted, and the main checkout's path holds a space, so the
        # pasted line failed ("one DIR only")
        spaced = os.path.join(self.tmp, "INIT Agent's build", "assets")
        os.makedirs(os.path.dirname(spaced))
        os.rename(self.dir, spaced)
        p = self.run_sr("sums", "--version", "9.9.9-test", spaced)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        line = p.stdout.splitlines()[-1].strip()
        self.assertEqual(line, "scripts/sign-release.sh sign --key <the release key> %s" % shq(os.path.realpath(spaced)))
        line = line.replace("<the release key>", shlex.quote(self.k1)) + " --yes"
        env = {"PATH": "/usr/bin:/bin", "HOME": self.tmp, "LANG": "C", "TMPDIR": self.tmp}
        r = subprocess.run(["/bin/sh", "-c", line], cwd=signing.REPO, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                           text=True, timeout=60)
        self.assertEqual(r.returncode, 0, line + "\n" + r.stdout + r.stderr)
        self.assertTrue(os.path.isfile(os.path.join(spaced, "SHA256SUMS.sig")))

    def test_sums_and_check_refuse_an_uninstaller_the_line_would_not_run(self):
        # v0.6.0 (docs/release-signing.md A13): the uninstall line downloads uninstall.sh from release v<V> and runs it only
        # with the sha256 get.sh pins (a fresh install) or that of the bundle's own copy (install.sh). So the asset must
        # be there, get.sh must pin this release and this file, and every bundle must ship it
        cases = [
            (lambda: os.remove(os.path.join(self.dir, "uninstall.sh")), "uninstall.sh is missing: from v0.6.0 the release's uninstaller is one of its assets"),
            (lambda: signing.get_sh(self.dir, [self.pub1], ("v9.9.8", self.pin[1])), "get.sh's UNINSTALL_TAG is v9.9.8, not v9.9.9-test"),
            (lambda: signing.get_sh(self.dir, [self.pub1], (self.pin[0], "0" * 64)), "get.sh's UNINSTALL_SHA256 is %s, and uninstall.sh's sha256 is %s" % ("0" * 64, self.pin[1])),
            (lambda: self.put_bundle(a_bundle(b"#!/bin/bash -p\necho another\n")), "%s ships another scripts/uninstall.sh" % self.bundle),
            # the §4.3 review (N5): it exited 1 with no message under pipefail
            (lambda: self.put_bundle(tgz("init-v9.9.9-test-macos-arm64", [("VERSION", b"9.9.9-test\n", 0o644)])),
             "%s holds no init-v9.9.9-test-macos-arm64/scripts/uninstall.sh" % self.bundle),
        ]
        for change, says in cases:
            with self.subTest(says=says):
                change()
                p = self.run_sr("sums", "--version", "9.9.9-test", self.dir)
                self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
                self.assertIn(says, p.stderr)
                self.assertFalse(os.path.exists(os.path.join(self.dir, "SHA256SUMS")))
                self.setUp()  # a fresh release directory for the next case
        # check, on assets signed as they are: a bundle that ships another uninstaller, with SHA256SUMS made over it
        self.put_bundle(a_bundle(b"#!/bin/bash -p\necho another\n"))
        signing.publish(self.dir, "9.9.9-test", (datetime.datetime.now(datetime.timezone.utc).date() + datetime.timedelta(days=90)).isoformat(), self.k1)
        p = self.run_sr("check", self.dir)
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("%s ships another scripts/uninstall.sh" % self.bundle, p.stderr)

    def test_sums_refuses_what_a_release_must_not_be(self):
        self.put(self.bundle + ".sha256", f"{'0' * 64}  {self.bundle}\n".encode())
        self.assertIn(".sha256 does not match", self.run_sr("sums", "--version", "9.9.9-test", self.dir).stderr)
        self.assertIn("latest.json names 9.9.9-test, not 9.9.8", self.run_sr("sums", "--version", "9.9.8", self.dir).stderr)
        self.assertIn("--valid-days takes 30 to 366", self.run_sr("sums", "--version", "9.9.9-test", "--valid-days", "999", self.dir).stderr)
        signing.get_sh(self.dir, [])
        self.assertIn("pins no release key", self.run_sr("sums", "--version", "9.9.9-test", self.dir).stderr)
        self.assertFalse(os.path.exists(os.path.join(self.dir, "SHA256SUMS")))


if __name__ == "__main__":
    unittest.main()
