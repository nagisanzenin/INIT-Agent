"""scripts/install-matrix.sh's "printed commands exist" check reads a printed line as a shell reads it (v0.6.0).

v0.6.0's get.sh prints, for an install older than 0.4.1, the pinned-uninstaller line: one `/bin/bash -p -c '…'` whose
payload holds a `;` inside a quoted `python3 -c` program. The check split every line on `;`, `|` and `&&` before
reading quotes, so it took `'sys.exit(…` for a command and failed rows 0.3.1-0.4.0 of the C4 matrix (11 Nov) on a
line that runs. The split is now quote-aware, and the check is stricter: the commands inside a `bash -c` / `sh -c`
payload and inside every `$(…)` must exist too. The check runs here as the matrix runs it (the Python program
printed_commands_exist() feeds to python3, taken from the script), on messages written to a temporary file; the one
URL in them is the unpublished uninstaller's, which the check skips, so nothing goes to the network. MX_CHECK_SCRIPT
points the test at another copy of the script (the mutation check: the 0.5.6 regex split must fail the first test).
Stdlib only.
"""
import os
import re
import subprocess
import sys
import tempfile
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SCRIPT = os.environ.get("MX_CHECK_SCRIPT") or os.path.join(REPO, "scripts", "install-matrix.sh")
PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
UNI_URL = "https://github.com/nagisanzenin/INIT-Agent/releases/download/v0.6.0-preview/uninstall.sh"
SHA = "c15f5331ea922d7c39418ba09c97585a309b804f6f921f2964f52743c7bcfaea"
# the line v0.6.0's get.sh printed for 0.3.1 in the C4 matrix (o031/get-plain.log), the test home's path shortened
V060 = (
    "  INIT_ROOT_HOME=/tmp/mx/o031/r /bin/bash -p -c 's=\"$(/usr/bin/curl -q -fsSL " + UNI_URL + ")\" && printf \"%s\\n\" "
    "\"$s\" | /usr/bin/python3 -Ic \"import hashlib,sys;sys.exit(hashlib.sha256(sys.stdin.buffer.read()).hexdigest()"
    "!=sys.argv[1] and sys.argv[2])\" " + SHA + " \"the download is not the uninstall.sh of INIT v0.6.0-preview: "
    "nothing ran\" && /bin/bash -p -c \"$s\" uninstall.sh'"
)
HEAD = "get.sh: INIT 0.3.1 is installed in /tmp/mx/o031/r. An upgrade from a release before 0.4.1 is not supported:\n"


def program():
    text = open(SCRIPT).read()
    m = re.search(r"^printed_commands_exist\(\) \{.*?<<'PY'\n(.*?)\nPY\n", text, re.S | re.M)
    assert m, f"no printed_commands_exist() heredoc in {SCRIPT}"
    return m.group(1)


class PrintedCheck(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="mxcheck.")
        cls.prog = os.path.join(cls.tmp, "check.py")
        with open(cls.prog, "w") as f:
            f.write(program())

    @classmethod
    def tearDownClass(cls):
        for n in os.listdir(cls.tmp):
            os.unlink(os.path.join(cls.tmp, n))
        os.rmdir(cls.tmp)

    def check(self, message):
        log = os.path.join(self.tmp, "get.log")
        with open(log, "w") as f:
            f.write(message)
        r = subprocess.run([sys.executable, "-I", self.prog, log, PATH, self.tmp, UNI_URL],
                           capture_output=True, text=True, timeout=60)
        return r.returncode, r.stdout.strip() + r.stderr.strip()

    def test_v060_uninstall_line_passes(self):
        rc, out = self.check(HEAD + V060 + "\n")
        self.assertEqual(rc, 0, out)
        # bash, curl inside $(…), printf, python3 and the inner bash: all five were looked up
        self.assertIn("1 command line(s), 5 commands", out)

    def test_missing_tool_in_command_substitution_fails(self):
        rc, out = self.check(HEAD + V060.replace("/usr/bin/curl", "/usr/bin/no-such-curl") + "\n")
        self.assertEqual(rc, 1, out)
        self.assertIn("'/usr/bin/no-such-curl'", out)

    def test_missing_tool_in_bash_c_payload_fails(self):
        rc, out = self.check(HEAD + V060.replace("/usr/bin/python3", "/usr/bin/no-such-python3") + "\n")
        self.assertEqual(rc, 1, out)
        self.assertIn("'/usr/bin/no-such-python3'", out)
        rc, out = self.check("  /bin/sh -c 'no-such-tool-mx --version'\n")
        self.assertEqual(rc, 1, out)
        self.assertIn("'no-such-tool-mx'", out)

    def test_unquoted_separators_still_split(self):
        rc, out = self.check("  /usr/bin/true; /usr/bin/no-such-tool-mx && /usr/bin/true\n")
        self.assertEqual(rc, 1, out)
        self.assertIn("'/usr/bin/no-such-tool-mx'", out)
        rc, out = self.check("  /usr/bin/true; /usr/bin/false || /usr/bin/printf x | /usr/bin/wc -c\n")
        self.assertEqual(rc, 0, out)
        self.assertIn("4 commands", out)

    def test_quoted_separator_is_not_a_split(self):
        rc, out = self.check("  /usr/bin/printf '%s;%s|%s\\n' a b c\n")
        self.assertEqual(rc, 0, out)


if __name__ == "__main__":
    unittest.main()
