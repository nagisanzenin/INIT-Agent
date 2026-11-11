"""Every file a bundle ships from the repository is the release commit's, never the working tree's (v0.6.0; REL-056).

v0.5.6's bundle.sh copied README.md (and scripts/) from the working tree when it packed, after a build of half an hour
or more in a checkout other lanes commit to: the published bundle's README.md was a later docs commit's, and an edit
not yet committed would have shipped too. release.sh took the kernel source bundle, the seed bundle and docs/kernel/
from a later HEAD, or the working tree, in the same way. Now bundle.sh's ship_files exports README.md and the four
scripts from COMMIT (the commit MANIFEST.json and latest.json name), and release.sh exports everything from COMMIT.
The case: ship_files on a scratch repository whose README.md and get.sh are edited and not committed, then committed
again, with the first commit asked for. Plus a static check of the two scripts' calls. Stdlib only.
"""
import os
import re
import stat
import subprocess
import tempfile
import unittest

from test_printed_commands import functions

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BUNDLE = os.path.join(REPO, "scripts", "bundle.sh")
RELEASE = os.path.join(REPO, "scripts", "release.sh")
SHIPPED = ["README.md", "scripts/install.sh", "scripts/init-agent", "scripts/uninstall.sh", "scripts/get.sh"]


def read(p):
    with open(p) as f:
        return f.read()


class ShipFiles(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.mkdtemp(prefix="i6-bs-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/rm", "-rf", "--", self.t], check=False)
        self.repo = os.path.join(self.t, "repo")
        self.env = {"PATH": "/usr/bin:/bin", "HOME": self.t, "LANG": "C", "GIT_CONFIG_NOSYSTEM": "1"}
        os.makedirs(os.path.join(self.repo, "scripts"))
        for rel in SHIPPED:
            self.write(rel, "%s as committed\n" % rel)
            if rel.startswith("scripts/"):
                os.chmod(os.path.join(self.repo, rel), 0o755)
        self.git("init", "-q")
        self.first = self.commit("the release commit")

    def write(self, rel, text):
        with open(os.path.join(self.repo, rel), "w") as f:
            f.write(text)

    def git(self, *args):
        return subprocess.run(["/usr/bin/git", "-C", self.repo, "-c", "user.name=t", "-c", "user.email=t@t.invalid",
                               "-c", "commit.gpgsign=false", *args], env=self.env, check=True, capture_output=True,
                              text=True).stdout.strip()

    def commit(self, msg):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", msg)
        return self.git("rev-parse", "HEAD")

    def ship(self, commit):
        dest = os.path.join(self.t, "d-" + commit[:8])
        os.makedirs(os.path.join(dest, "scripts"))
        src = next(l for l in read(BUNDLE).splitlines() if l.startswith("SHIPPED=(")) + "\n" + functions(BUNDLE, "ship_files")
        p = subprocess.run(["/bin/bash", "-c", src + '\nship_files "$1" "$2"', "bash", commit, dest], env=dict(self.env, REPO=self.repo),
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        self.assertEqual(p.returncode, 0, p.stderr)
        return dest

    def test_a_dirty_or_later_readme_never_reaches_the_bundle(self):
        # REL-056: a docs commit after the release's, then an edit not yet committed, both while the build ran
        self.write("README.md", "a later docs commit\n")
        self.commit("docs")
        self.write("README.md", "an edit not yet committed\n")
        self.write("scripts/get.sh", "an edit not yet committed\n")
        d = self.ship(self.first)
        for rel in SHIPPED:
            self.assertEqual(read(os.path.join(d, rel)), "%s as committed\n" % rel, rel)
        for rel in SHIPPED[1:]:
            self.assertEqual(stat.S_IMODE(os.stat(os.path.join(d, rel)).st_mode), 0o755, rel)
        self.assertEqual(sorted(os.listdir(os.path.join(d, "scripts"))), sorted(r[8:] for r in SHIPPED[1:]))

    def test_bundle_sh_ships_through_it_and_release_sh_exports_its_commit(self):
        text = read(BUNDLE)
        self.assertEqual(next(l for l in text.splitlines() if l.startswith("SHIPPED=(")), "SHIPPED=(%s)" % " ".join(SHIPPED))
        self.assertIn('ship_files "$COMMIT" "$D" ||', text)
        self.assertNotRegex(text, r'cp "\$REPO/(README\.md|scripts/)', "a file copied from the working tree")
        # --reuse-release: HEAD's newer README.md or scripts would not reach the bundle, so it stops instead
        self.assertIn('git -C "$REPO" diff --quiet "$RCOMMIT" HEAD -- "${SHIPPED[@]}"', text)
        rel = read(RELEASE)
        self.assertNotRegex(rel, r"git -C \"\$REPO\" archive HEAD|--rev HEAD", "an export of HEAD as it is now")
        self.assertEqual(len(re.findall(r'git -C "\$REPO" archive "\$COMMIT" ', rel)), 2)
        self.assertIn('--kind repo --rev "$COMMIT"', rel)
        self.assertIn("docs/kernel | /usr/bin/tar -x -C \"$SRC\"", rel)
        self.assertIn('cp "$SRC"/docs/kernel/*.md "$N/docs/"', rel)
        self.assertNotIn('cp "$REPO"/docs/', rel)


if __name__ == "__main__":
    unittest.main()
