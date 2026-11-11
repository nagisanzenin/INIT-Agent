"""The installer's autonomy line says what is built (v0.6.0, lane U2).

User sessions v0.5.4-new to v0.5.6-new: the settings screen said INIT "starts at L0 and may earn up to L4", while the
Root's status said `"supported_max_level":0` and the README said nothing above L0 is built. The line runs here with the
charter's value stubbed, as install.sh's `val` reads it. Stdlib only.
"""
import os
import subprocess
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
INSTALL = os.path.join(REPO, "scripts", "install.sh")


class AutonomyLine(unittest.TestCase):
    def test_the_line_says_what_is_built(self):
        with open(INSTALL) as f:
            lines = [l for l in f.read().splitlines() if l.startswith('say "  autonomy ')]
        self.assertEqual(len(lines), 1, lines)
        p = subprocess.run(["/bin/bash", "-c", "say() { printf '%s\\n' \"$*\"; }; val() { echo 4; }\n" + lines[0]],
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10, env={"PATH": "/usr/bin:/bin"})
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("autonomy     starts at L0; levels above L0 are not built yet (the charter allows up to L4)", p.stdout)
        self.assertIn("(--max-level N)", p.stdout)
        self.assertNotIn("may earn", p.stdout)


if __name__ == "__main__":
    unittest.main()
