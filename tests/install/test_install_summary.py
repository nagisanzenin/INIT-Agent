"""What an install says at the end: one total with its parts, and where to find the uninstall line again (v0.5.4;
user session A of the v0.5.4 candidate).

One install printed three times that read as the same thing: install.sh's "installed in 24 s" (the init-root install
step), its "INIT v0.5.4 is installed (0 min 30 s)" (install.sh's whole run), and get.sh's "installed in 36 s (after the
download)" (all of get.sh, the download included). Each is now named for what it measures, and get.sh's last line is
the total with its parts. The uninstall line was only in the installer's scrollback: the guide's first screen has it
(the same line get.sh prints, in a code block), README's first screen links there, and install.sh's closing line
points there. README carried the line itself from v0.5.4 to v0.6.0; the owner had it taken out as a wall of text on
the project's front page (2026-11-11), so README must now link to the guide and hold no copy. Stdlib only.
"""
import hashlib
import json
import os
import re
import subprocess
import tempfile
import unittest

from test_printed_commands import functions
from test_upgrade_trust import bundle, TARGET

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
GET = os.path.join(REPO, "scripts", "get.sh")
INSTALL = os.path.join(REPO, "scripts", "install.sh")
README = os.path.join(REPO, "README.md")
GUIDE = os.path.join(REPO, "docs", "guide.md")


def read(p):
    with open(p) as f:
        return f.read()


UNI_TAG = re.search(r"^UNINSTALL_TAG=(\S+)$", read(GET), re.M).group(1)  # v0.6.0: the uninstaller get.sh pins
UNI_SHA = re.search(r"^UNINSTALL_SHA256=([0-9a-f]{64})$", read(GET), re.M).group(1)
UNINSTALL_LINE = ('/bin/bash -p -c \'s="$(/usr/bin/curl -q -fsSL https://github.com/nagisanzenin/INIT-Agent/releases/download/%s/uninstall.sh)"'
                  ' && printf "%%s\\n" "$s" | /usr/bin/python3 -Ic "import hashlib,sys;sys.exit(hashlib.sha256(sys.stdin.buffer.read()).hexdigest()'
                  '!=sys.argv[1] and sys.argv[2])" %s "the download is not the uninstall.sh of INIT %s: nothing ran" && /bin/bash -p -c'
                  ' "$s" uninstall.sh\'' % (UNI_TAG, UNI_SHA, UNI_TAG))  # the guide's line (v0.6.0)
GET_LINE = "\n".join(l for l in read(GET).splitlines() if re.match(r"UNINSTALL_(TAG|SHA256)=", l))  # get.sh's pins


def guide_line():
    """The uninstall line as the guide prints it: its first fenced block that names uninstall.sh."""
    m = re.search(r"^```sh\n(/bin/bash -p -c [^\n]*uninstall\.sh[^\n]*)\n```$", read(GUIDE), re.M)
    assert m, "the guide has no uninstall line in a code block"
    return m.group(1)
CARGO = os.path.join(REPO, "root", "Cargo.toml")

class Summary(unittest.TestCase):
    def test_get_sh_ends_with_one_total_and_its_parts(self):
        t = tempfile.mkdtemp(prefix="i5-sum-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/sh", "-c", 'chmod -R u+w "$1"; rm -rf -- "$1"', "sh", t], check=False)
        tgz = os.path.join(t, "init-v9.9.9-test-%s.tar.gz" % TARGET)
        with open(tgz, "wb") as f:
            f.write(bundle("9.9.9-test", os.path.join(t, "report.txt")))
        with open(tgz, "rb") as f:
            sha = hashlib.sha256(f.read()).hexdigest()
        h = os.path.join(t, "h")
        os.makedirs(h)
        p = subprocess.run(["/bin/sh", GET, "--from", tgz, "--sha256", sha, "--no-rust", "--no-modify-path", "--", "--no-service"],
                           env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": h, "LANG": "C", "INIT_ROOT_HOME": os.path.join(t, "r"),
                                "INIT_APP_DIR": os.path.join(t, "app")}, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                           timeout=120)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertRegex(p.stdout, r"\n  download, checks and unpack: \d+ s\n")
        m = re.search(r"\nINIT 9\.9\.9-test installed in (\d+) s in all: download, checks and unpack (\d+) s · Rust install skipped \(--no-rust\) "
                      r"· install\.sh (\d+) s\.\n", p.stdout)
        self.assertIsNotNone(m, p.stdout)
        total, got, inst = (int(x) for x in m.groups())
        self.assertLessEqual(got + inst, total + 1)  # whole seconds, each rounded down
        for old in ("so far", "(after the download)"):
            self.assertNotIn(old, p.stdout)

    def test_get_sh_upgrade_ends_with_its_total(self):
        # v0.5.4 (review 6): an upgrade printed install.sh's time only; get.sh now ends with the whole run's, in parts
        t = tempfile.mkdtemp(prefix="i5-sum-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/sh", "-c", 'chmod -R u+w "$1"; rm -rf -- "$1"', "sh", t], check=False)
        rh = os.path.join(t, "r")
        os.makedirs(os.path.join(rh, "cache"))
        os.makedirs(os.path.join(rh, "bin"))
        with open(os.path.join(rh, "install.json"), "w") as f:
            f.write("{}\n")
        with open(os.path.join(rh, "bin", "init-root"), "w") as f:
            f.write('#!/bin/sh\n[ "$1" = --version ] && echo "init-root 0.5.4"\n')
        os.chmod(os.path.join(rh, "bin", "init-root"), 0o755)
        tgz = os.path.join(t, "init-v9.9.9-test-%s.tar.gz" % TARGET)
        with open(tgz, "wb") as f:
            f.write(bundle("9.9.9-test", os.path.join(t, "report.txt")))
        with open(tgz, "rb") as f:
            sha = hashlib.sha256(f.read()).hexdigest()
        p = subprocess.run(["/bin/bash", "-p", GET, "--upgrade", "--from", tgz, "--sha256", sha],
                           env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": t, "LANG": "C", "INIT_ROOT_HOME": rh},
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        m = re.search(r"\nThis upgrade took (\d+) s in all: download, checks and unpack (\d+) s · install\.sh (\d+) s\.\n$", p.stdout)
        self.assertIsNotNone(m, p.stdout)
        total, got, inst = (int(x) for x in m.groups())
        self.assertLessEqual(got + inst, total + 1)

    def test_install_sh_names_each_interval(self):
        text = read(INSTALL)
        self.assertIn('say "  the Root\'s install step took $(( $(date +%s) - T0 )) s; lowest free space $LOWEST MB"', text)
        self.assertNotIn('say "  installed in ', text)
        m = re.search(r"^ELAPSED=.*?^fi$", text, re.S | re.M)
        helpers = functions(INSTALL, "shq", "rh_env", "rcmd", "tilde", "agent", "path_add", "path_line", "uninstall_line")
        p = subprocess.run(["/bin/bash", "-c", helpers + "\n" + m.group(0)], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                           timeout=30, env={"PATH": "/usr/bin:/bin", "LANG": "C", "VERSION": "9.9.9", "T_START": "0", "REPO": "/r",
                                            "IH": "/ih", "ACCESS_EFF": "full", "SHELL": "/bin/zsh", "OS": "Darwin", "HOME": "/h",
                                            "PW_HOME": "/h", "RH": "/h/.init-root", "BIN_DIR": "/h/.local/bin",
                                            "UNI_TAG": UNI_TAG, "UNI_SHA": UNI_SHA})
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertRegex(p.stdout, r"\nINIT v9\.9\.9 is installed \(install\.sh took \d+ min \d+ s\)\.\n")
        # v0.5.4 (round 4 triage): spending is pointed at /usage, not at a command that prints raw µUSD JSON
        self.assertIn("Spending is tracked, not capped: /usage in the chat shows it", p.stdout)
        self.assertNotIn("egress stats;", p.stdout)
        # v0.5.5 (review B of lane J): the download line, run from memory, never this release's own copy (/r/scripts/…),
        # which a full-access agent can change in a fresh install's release folder; v0.6.0: this release's, pinned
        self.assertIn("Uninstall:   %s\n             (moves both homes to the Trash; it downloads the uninstaller of INIT %s from "
                      "its release page and runs it\n             from memory, only when its SHA-256 is the one in the line, which "
                      "that release signed; it needs no working INIT)\n" % (UNINSTALL_LINE, UNI_TAG), p.stdout)
        self.assertNotIn("/r/scripts/uninstall.sh", p.stdout)
        # v0.5.4 (review 6): the README's line finds a custom ROOT_HOME only with INIT_ROOT_HOME= in front; it said
        # "works from anywhere"
        self.assertNotIn("works from anywhere", p.stdout)
        p = subprocess.run(["/bin/bash", "-c", helpers + "\n" + m.group(0)], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                           timeout=30, env={"PATH": "/usr/bin:/bin", "LANG": "C", "VERSION": "9.9.9", "T_START": "0", "REPO": "/r",
                                            "IH": "/ih", "ACCESS_EFF": "full", "SHELL": "/bin/zsh", "OS": "Darwin", "HOME": "/h",
                                            "PW_HOME": "/h", "RH": "/h/my init", "BIN_DIR": "/h/.local/bin",
                                            "UNI_TAG": UNI_TAG, "UNI_SHA": UNI_SHA})
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("Uninstall:   INIT_ROOT_HOME='/h/my init' %s\n" % UNINSTALL_LINE, p.stdout)

    def test_the_uninstall_line_runs_under_bash_p(self):
        # v0.5.4 (review 6): macOS /bin/sh is bash 3.2 as sh, which honours SHELLOPTS=xtrace with a PS4 that runs commands;
        # one swapped "$f" between the download and its run. bash -p ignores SHELLOPTS (and BASH_ENV, exported functions)
        line = guide_line()
        self.assertTrue(line.startswith("/bin/bash -p -c 's=\"$(/usr/bin/curl -q -fsSL "), line)
        # one single-quoted word, so fish reads it the same: its single quotes decode only `\\` and `\'`, and the one `\`
        # (printf's "%s\n", the §4.3 review B1) is followed by neither
        self.assertRegex(line, r"^/bin/bash -p -c '(?:[^'\\]|\\[^'\\])*'$")
        self.assertTrue(line.endswith(': nothing ran" && /bin/bash -p -c "$s" uninstall.sh\''), line)

    def test_install_sh_prints_the_line_get_sh_prints(self):
        # v0.5.5 (review B of lane J): install.sh's uninstall_line is get.sh's UNINSTALL, for the default home and another
        get = "\n".join([functions(GET, "shq", "rh_env", "uninstall_line"), GET_LINE,
                         next(l for l in read(GET).splitlines() if l.startswith("UNINSTALL=")), 'printf "%s" "$UNINSTALL"'])
        inst = functions(INSTALL, "shq", "rh_env", "uninstall_line") + "\nuninstall_line"
        pw = subprocess.run(["/usr/bin/python3", "-I", "-c", "import os,pwd;print(pwd.getpwuid(os.getuid()).pw_dir)"],
                            capture_output=True, text=True).stdout.strip()
        for rh in (pw + "/.init-root", "/x/my init's"):
            env = {"PATH": "/usr/bin:/bin", "HOME": pw, "RH": rh, "PW_HOME": pw, "UNI_TAG": UNI_TAG, "UNI_SHA": UNI_SHA}
            a, b = (subprocess.run(["/bin/sh" if src is get else "/bin/bash", "-c", src], env=env, stdin=subprocess.DEVNULL,
                                   capture_output=True, text=True, timeout=30).stdout for src in (get, inst))
            self.assertEqual(a, b)
            self.assertTrue(a.endswith(UNINSTALL_LINE), a)

    def test_the_guides_uninstall_line_is_the_one_get_sh_prints(self):
        line = guide_line()
        src = "\n".join([functions(GET, "shq", "rh_env", "uninstall_line"), 'RH="$HOME/.init-root"', GET_LINE,
                         next(l for l in read(GET).splitlines() if l.startswith("UNINSTALL=")), 'printf "%s" "$UNINSTALL"'])
        pw = subprocess.run(["/usr/bin/python3", "-I", "-c", "import os,pwd;print(pwd.getpwuid(os.getuid()).pw_dir)"],
                            capture_output=True, text=True).stdout.strip()
        p = subprocess.run(["/bin/sh", "-c", src], env={"PATH": "/usr/bin:/bin", "HOME": pw}, stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=30)  # reads nothing in that home: the default home's line
        self.assertEqual(line, p.stdout)
        # v0.5.4 (review 6): with a custom ROOT_HOME the line fails closed ("nothing to uninstall"); the guide says what
        # to add, on the same screen as the line
        guide = read(GUIDE)
        at = guide.index(line)
        self.assertIn("put the same `INIT_ROOT_HOME=<that directory>` before `/bin/bash`", guide[at:at + 3000])

    def test_readme_links_to_the_guides_line_and_holds_no_copy(self):
        # 2026-11-11: the line (about 600 characters) left README; a copy there could also go stale against get.sh's pins
        readme = read(README)
        self.assertIn("uninstall", readme)
        self.assertIn("(docs/guide.md#install-upgrade-uninstall)", readme)
        self.assertNotIn("uninstall.sh", readme)
        self.assertNotIn("/bin/bash -p -c", readme)
        self.assertRegex(read(GUIDE), r"(?m)^## Install, upgrade, uninstall$")


class Pins(unittest.TestCase):
    """v0.6.0 (REL-056 N2; docs/release-signing.md A13): the uninstall line downloads the release's uninstall.sh asset,
    not main's file, and runs it only when its sha256 is the pinned one. get.sh pins the tag and sha256 of its own
    release; install.sh pins those of the bundle it runs from. Every printed copy, README's and the guide's included,
    must be the same line, and the pins must be this tree's uninstall.sh and version, so a change to either changes
    them (sign-release.sh refuses a release where they differ)."""

    def test_get_sh_pins_this_trees_uninstaller_and_version(self):
        with open(os.path.join(REPO, "scripts", "uninstall.sh"), "rb") as f:
            self.assertEqual(UNI_SHA, hashlib.sha256(f.read()).hexdigest(), "set UNINSTALL_SHA256 in scripts/get.sh")
        version = re.search(r'^version = "([^"]+)"$', read(CARGO), re.M).group(1)
        self.assertRegex(UNI_TAG, r"^v%s(-[0-9A-Za-z.]+)?$" % re.escape(version), "set UNINSTALL_TAG in scripts/get.sh")
        self.assertNotIn("raw.githubusercontent.com", read(GET) + read(INSTALL) + read(README))

    def test_every_printed_copy_is_the_same_line(self):
        guide = read(os.path.join(REPO, "docs", "guide.md"))
        self.assertEqual(guide.count("```sh\n%s\n```" % UNINSTALL_LINE), 2, "below the guide's first table, and its Uninstall section")
        self.assertEqual(guide.count(UNINSTALL_LINE), 2, "no other copy in the guide")
        self.assertNotIn(UNINSTALL_LINE, read(README))  # README links to the guide's copy (the test above)

    def test_no_copy_of_the_line_sits_in_a_table_row(self):
        # REV-D-EDGE D1: the line holds a `|`, which ends a GFM table cell even inside a code span, so a copy in a table
        # row is cut in the middle of the command. And no table row of README or the guide has more cells than its header.
        for path in (README, os.path.join(REPO, "docs", "guide.md")):
            header = None
            for n, line in enumerate(read(path).splitlines(), 1):
                if not line.startswith("|"):
                    header = None
                    continue
                self.assertNotIn(UNINSTALL_LINE, line, "%s:%d: the uninstall line in a table row" % (path, n))
                cells = len(re.split(r"(?<!\\)\|", line.strip().strip("|")))
                if header is None:
                    header = cells
                self.assertLessEqual(cells, header, "%s:%d: an unescaped | splits a cell" % (path, n))

    def test_install_sh_pins_its_own_bundle_else_its_get_sh(self):
        # a bundle: UNI_TAG from VERSION (the tag less its v), UNI_SHA its own scripts/uninstall.sh's; a source checkout (or
        # a bundle without those): what its scripts/get.sh pins. Never a copy by its path, which an agent can change
        text = read(INSTALL)
        block = re.search(r"^if \[ \$BUNDLE = 1 \]; then # an unpacked release bundle.*?^fi\nif \[ -z \"\$UNI_TAG\" \].*?^fi$", text,
                          re.S | re.M).group(0)
        t = tempfile.mkdtemp(prefix="i6-pin-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/rm", "-rf", "--", t], check=False)
        os.makedirs(os.path.join(t, "scripts"))
        os.makedirs(os.path.join(t, "root"))
        with open(os.path.join(t, "MANIFEST.json"), "w") as f:
            f.write('{\n "version": "9.9.9",\n "v": 1\n}\n')
        with open(os.path.join(t, "root", "Cargo.toml"), "w") as f:
            f.write('[package]\nversion = "9.9.8"\n')
        with open(os.path.join(t, "scripts", "get.sh"), "w") as f:
            f.write("UNINSTALL_TAG=v1.2.3-x\nUNINSTALL_SHA256=%s\n" % ("a" * 64))
        script = b"#!/bin/bash -p\necho a release's uninstaller\n"
        own, pinned = "v9.9.9-test|" + hashlib.sha256(script).hexdigest(), "v1.2.3-x|" + "a" * 64
        uni = os.path.join(t, "scripts", "uninstall.sh")
        for bundle, version, has_script, want in (("1", "9.9.9-test\n", True, "9.9.9|" + own), ("1", "9.9.9 x\n", True, "9.9.9|" + pinned),
                                                  ("1", None, True, "9.9.9|" + pinned), ("1", "9.9.9-test\n", False, "9.9.9|" + pinned),
                                                  ("0", "9.9.9-test\n", True, "9.9.8|" + pinned)):
            if version is None:
                os.remove(os.path.join(t, "VERSION"))
            else:
                with open(os.path.join(t, "VERSION"), "w") as f:
                    f.write(version)
            if has_script:
                with open(uni, "wb") as f:
                    f.write(script)
            elif os.path.exists(uni):
                os.remove(uni)
            p = subprocess.run(["/bin/bash", "-c", 'UNI_TAG=""; UNI_SHA=""; BUNDLE=%s\n' % bundle + block + '\nprintf "%s|%s|%s" "$VERSION" "$UNI_TAG" "$UNI_SHA"'],
                               env={"PATH": "/usr/bin:/bin", "REPO": t}, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(p.stdout, want, (bundle, version, has_script, p.stderr))

    def test_the_uninstaller_is_what_the_line_hashes(self):
        # the line hashes `printf "%s\n" "$s"`, s="$(curl …)": the file's bytes when it ends with one newline and holds no
        # NUL. The §4.3 review (B1): also with POSIXLY_CORRECT set, under which macOS's bash -p decodes escapes in echo
        with open(os.path.join(REPO, "scripts", "uninstall.sh"), "rb") as f:
            data = f.read()
        self.assertTrue(data.startswith(b"#!") and data.endswith(b"\n") and not data.endswith(b"\n\n") and b"\0" not in data)
        self.assertIn(b"\\", data, "the case B1 needs: a file with backslashes")
        for env in ({}, {"POSIXLY_CORRECT": "1"}):
            p = subprocess.run(["/bin/bash", "-p", "-c", 's="$(/bin/cat "$1")" && printf "%s\\n" "$s"', "bash",
                                os.path.join(REPO, "scripts", "uninstall.sh")],
                               env=dict(env, PATH="/usr/bin:/bin"), stdin=subprocess.DEVNULL, capture_output=True, timeout=30)
            self.assertEqual(p.stdout, data, env)


class BackgroundBuild(unittest.TestCase):
    """GATEWAIT (user session v0.6.0-new: the first self-change waited 31 min before G0 for the dependency cache that
    v0.6.0 builds in the background, and nothing had said so): with a toolchain recorded, the summary says once that the
    build runs, how long it takes in minutes a person reads, that a self-change asked for while it runs waits for it, and
    what happens before it starts. With none (--no-rust and no rustup Rust on PATH: T0, the kernel builds nothing) it says
    nothing. REV-I I-S5: an upgrade (`TC=kept`) says it when install.json records a toolchain, and not otherwise."""

    # REV-I I2-N3: conditional ("if"), and the kernel's own first-run band for the platform
    LINE = ("Self-changes: if INIT needs to build its dependency cache (on a fresh install, and after an upgrade from v0.5.6 or "
            "older), it does so in the background about 2 min after the Root starts (2 compiler jobs, %s, a rough estimate). "
            "A self-change asked for while that build runs waits for it, and the checks panel says so; one asked for before it "
            "starts builds the dependencies itself.")

    def test_the_summary_says_a_self_change_waits_for_the_build(self):
        block = re.search(r'^bg_build_line\(\) \{$.*?^esac$', read(INSTALL), re.S | re.M).group(0)
        rh = tempfile.mkdtemp(prefix="gw-rh-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/rm", "-rf", "--", rh], check=False)
        for os_name, band in (("Darwin", "about 15-33 min on a Mac"), ("Linux", "about 21-46 min on Linux")):
          for tc, record, says in (("/x/.rustup/toolchains/1.97.1-aarch64-apple-darwin", None, True), ("none", None, False),
                                 ("kept", "/x/.rustup/toolchains/1.97.1-aarch64-apple-darwin", True), ("kept", None, False), ("kept", "missing", False)):
            path = os.path.join(rh, "install.json")
            if record == "missing":
                if os.path.exists(path):
                    os.remove(path)
            else:
                with open(path, "w") as f:
                    json.dump({"v": 1, "toolchain": record}, f)
            p = subprocess.run(["/bin/bash", "-c", "TC=%s\nRH=%s\nOS=%s\n%s" % (tc, rh, os_name, block)], env={"PATH": "/usr/bin:/bin"},
                               stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(p.returncode, 0, p.stderr)  # install.sh runs under `set -e`: never a failing status
            if says:
                self.assertEqual(" ".join(p.stdout.split()), self.LINE % band, (tc, record, os_name))
                self.assertTrue(all(len(l) <= 120 for l in p.stdout.splitlines()), p.stdout)
                self.assertNotIn("CPU-minutes", p.stdout)
            else:
                self.assertEqual(p.stdout, "", (tc, record))

if __name__ == "__main__":
    unittest.main()
