"""The install puts the init-agent command's directory on PATH itself, and the uninstaller takes it off (v0.5.4).

install.sh's path_step (step 6) adds a marked block to the startup file of the owner's shell ($SHELL: zsh
${ZDOTDIR:-~}/.zshrc, bash ~/.bashrc on Linux or ~/.bash_profile on macOS, fish ~/.config/fish/conf.d/init-agent.fish,
another ~/.profile), only when BIN_DIR is not on PATH, never with --no-modify-path, and never twice. uninstall.sh removes
exactly that block and leaves every other line, and every file without the block, as it was. Every case runs in a scratch
HOME: no owner file is read or written. get.sh passes --no-modify-path on to install.sh. Stdlib only.
"""
import hashlib
import json
import os
import platform
import re
import subprocess
import tempfile
import unittest

from test_printed_commands import functions
from test_upgrade_trust import bundle, TARGET

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
INSTALL = os.path.join(REPO, "scripts", "install.sh")
UNINSTALL = os.path.join(REPO, "scripts", "uninstall.sh")
GET = os.path.join(REPO, "scripts", "get.sh")
BEGIN = "# >>> INIT: the init-agent command on PATH (scripts/uninstall.sh removes this block) >>>"
END = "# <<< INIT: the init-agent command on PATH <<<"


def read(p):
    with open(p) as f:
        return f.read()


class PathBlock(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.mkdtemp(prefix="i5-pb-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/rm", "-rf", "--", self.t], check=False)
        self.home = os.path.join(self.t, "home")
        os.makedirs(self.home)

    def step(self, shell, bin_dir=None, os_name="Linux", path="/usr/bin:/bin", no_modify=0, then=""):
        bin_dir = bin_dir or os.path.join(self.home, ".local", "bin")
        grab = lambda n: next(l for l in read(INSTALL).splitlines() if l.startswith(n + "="))
        src = "\n".join([grab("PATH_BEGIN"), grab("PATH_END"), 'PATH_ADDED=""', 'PATH_OLD=""', 'say() { printf "%s\\n" "$*"; }',
                         functions(INSTALL, "shq", "tilde", "path_add", "path_file", "path_line", "path_old", "path_old_warn", "path_into",
                                   "path_login_first", "path_step"), "path_step", then])
        env = {"PATH": path, "HOME": self.home, "SHELL": "/bin/" + shell, "OS": os_name, "BIN_DIR": bin_dir,
               "RH": os.path.join(self.home, ".init-root"), "IH": os.path.join(self.home, ".init"), "PW_HOME": self.home,
               "NO_MODIFY_PATH": str(no_modify), "LANG": "C"}
        # stdin from /dev/null: bash reads ~/.bashrc even under -c when its stdin is a socket (its remote-shell check),
        # which the test runner's stdin can be; a block sourced that way put BIN_DIR on PATH, so path_step wrote nothing
        p = subprocess.run(["/bin/bash", "-c", 'PATH="$PATH"; ' + src], env=env, stdin=subprocess.DEVNULL, capture_output=True,
                           text=True, timeout=30)
        self.assertEqual(p.returncode, 0, p.stderr)
        return p.stdout

    def path_in(self, shell, rc):
        """PATH after a new terminal of `shell` reads `rc`."""
        p = subprocess.run([shell, "-c", '. "$1"; printf %s "$PATH"', "sh", rc], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
                           env={"PATH": "/usr/bin:/bin", "HOME": self.home})
        self.assertEqual(p.returncode, 0, p.stderr)
        return p.stdout

    def test_zsh_bash_and_others_get_a_block_in_their_file_once(self):
        b = os.path.join(self.home, ".local", "bin")
        for shell, os_name, rel in (("zsh", "Darwin", ".zshrc"), ("bash", "Linux", ".bashrc"), ("bash", "Darwin", ".bash_profile"),
                                    ("dash", "Linux", ".profile")):
            rc = os.path.join(self.home, rel)
            with open(rc, "w") as f:
                f.write("alias ll='ls -l'")  # the owner's line, without a final newline
            out = self.step(shell, os_name=os_name)
            self.assertIn("added ~/.local/bin to PATH in ~/%s; open a new terminal, or run ~/.local/bin/init-agent now" % rel, out)
            self.assertEqual(read(rc), "alias ll='ls -l'\n%s\nexport PATH=\"$PATH:$HOME/.local/bin\"\n%s\n" % (BEGIN, END))
            sh = "/bin/zsh" if shell == "zsh" else "/bin/bash" if shell == "bash" else "/bin/sh"
            if os.path.exists(sh):
                # v0.5.5: last on PATH, after the system's folders
                self.assertEqual(self.path_in(sh, rc), "/usr/bin:/bin:" + b, (shell, os_name, read(rc)))
            self.assertIn("already puts", self.step(shell, os_name=os_name))  # a re-install or an upgrade: no second block
            self.assertEqual(read(rc).count(BEGIN), 1)
            # v0.6.0 (user session us-new2): the closing hint then names the file, never "not on your PATH"
            self.assertEqual(self.step(shell, os_name=os_name, then='printf "added:%s\\n" "$PATH_ADDED"').splitlines()[-1], "added:" + rc)
            os.remove(rc)

    def test_fish_gets_a_file_of_its_own(self):
        out = self.step("fish")
        f = os.path.join(self.home, ".config", "fish", "conf.d", "init-agent.fish")
        self.assertIn("in ~/.config/fish/conf.d/init-agent.fish;", out)
        q = "'%s'" % os.path.join(self.home, ".local", "bin")
        self.assertEqual(read(f), "%s\ncontains -- %s $PATH; or set -gx PATH $PATH %s\n%s\n" % (BEGIN, q, q, END))

    def test_a_custom_bin_dir_is_quoted_for_each_shell(self):
        b = os.path.join(self.t, "my $bin's \"dir\"")  # outside HOME: the absolute path
        self.step("zsh", bin_dir=b)
        self.assertEqual(self.path_in("/bin/zsh" if os.path.exists("/bin/zsh") else "/bin/sh", os.path.join(self.home, ".zshrc")),
                         "/usr/bin:/bin:" + b)
        self.step("fish", bin_dir=b)
        self.assertIn("set -gx PATH $PATH '%s'" % b.replace("'", "\\'"),
                      read(os.path.join(self.home, ".config", "fish", "conf.d", "init-agent.fish")))

    def test_on_path_already_or_no_modify_path_writes_nothing(self):
        b = os.path.join(self.home, ".local", "bin")
        self.assertEqual(self.step("zsh", path="/usr/bin:/bin:" + b), "")
        # the §4.3 review (S8): first on PATH through another line, as the stock ~/.profile of Ubuntu and Debian puts it
        # whenever the folder exists: no block, and the doctor's warning (the install said nothing)
        out = self.step("bash", path=b + ":/usr/bin:/bin")
        self.assertEqual(out, "  WARNING: ~/.local/bin comes before /usr/bin on this terminal's PATH. INIT's block adds it after the system's "
                              "folders, so something else put it first (the stock ~/.profile of Ubuntu and Debian does whenever ~/.local/bin "
                              "exists, and so do the installers of pipx and uv): look in your shell's startup files. "
                              "~/.local/bin/init-agent doctor shows it again\n")
        out = self.step("zsh", no_modify=1)
        self.assertIn("--no-modify-path: left as it is", out)
        self.assertEqual(os.listdir(self.home), [], "a file was written")

    def test_a_login_file_that_puts_it_first_from_the_next_login_is_warned(self):
        # REV-D-EDGE D8: a new Ubuntu or Debian account. ~/.local/bin does not exist, so it is not on PATH at install; the
        # stock ~/.profile puts it first `if [ -d … ]`, so from the next login it is before /usr/bin. Step 6 says so.
        stock = ('# set PATH so it includes user\'s private bin if it exists\nif [ -d "$HOME/.local/bin" ] ; then\n'
                 '    PATH="$HOME/.local/bin:$PATH"\nfi\n')
        profile = os.path.join(self.home, ".profile")
        with open(profile, "w") as f:
            f.write(stock)
        self.assertFalse(os.path.exists(os.path.join(self.home, ".local", "bin")))
        warning = ("  WARNING: ~/.local/bin comes before /usr/bin on your PATH from your next login: ~/.profile puts it first once the "
                   "folder exists (the stock ~/.profile of Ubuntu and Debian does), and this install creates it. INIT's block adds it "
                   "after the system's folders, so look in ~/.profile. ~/.local/bin/init-agent doctor shows it again\n")
        out = self.step("bash", path="/usr/bin:/bin")
        self.assertTrue(out.startswith(warning), out)
        self.assertIn("added ~/.local/bin to PATH in ~/.bashrc", out)
        os.remove(os.path.join(self.home, ".bashrc"))
        # the same with --no-modify-path, and in the other forms a login file writes it
        self.assertTrue(self.step("dash", no_modify=1).startswith(warning))
        for line in ('export PATH=$HOME/.local/bin:$PATH', 'PATH="${HOME}/.local/bin:${PATH}"', "  export PATH='%s/.local/bin:'$PATH" % self.home):
            with open(profile, "w") as f:
                f.write(line + "\n")
            self.assertTrue(self.step("zsh", no_modify=1).startswith("  WARNING: ~/.local/bin comes before /usr/bin on your PATH from your next login"), line)
        # ~/.bash_profile, which a login bash reads before ~/.profile
        os.remove(profile)
        with open(os.path.join(self.home, ".bash_profile"), "w") as f:
            f.write(stock)
        self.assertIn("~/.bash_profile puts it first", self.step("bash", no_modify=1))
        os.remove(os.path.join(self.home, ".bash_profile"))
        # not a warning: after $PATH, a comment, another folder, macOS (no such stock file), or on PATH already after /usr/bin
        for line in ('PATH="$PATH:$HOME/.local/bin"', '# PATH="$HOME/.local/bin:$PATH"', 'PATH="$HOME/.local/binx:$PATH"',
                     'PATH="$HOME/bin:$PATH"', 'PATH="$HOME/.local/bin:$PATHS"'):
            with open(profile, "w") as f:
                f.write(line + "\n")
            self.assertNotIn("WARNING", self.step("bash", no_modify=1), line)
        with open(profile, "w") as f:
            f.write(stock)
        self.assertNotIn("WARNING", self.step("bash", os_name="Darwin", no_modify=1))
        self.assertEqual(self.step("bash", path="/usr/bin:/bin:" + os.path.join(self.home, ".local", "bin")), "")

    def test_uninstall_removes_only_the_block(self):
        rh, ih, b = (os.path.join(self.home, n) for n in (".init-root", ".init", ".local/bin"))
        os.makedirs(os.path.join(rh, "keys"))
        os.makedirs(ih)
        with open(os.path.join(rh, "install.json"), "w") as f:
            json.dump({"init_home": ih, "bin_dir": b, "v": 1}, f)
        zshrc, bashrc = os.path.join(self.home, ".zshrc"), os.path.join(self.home, ".bashrc")
        mine = "export EDITOR=vi\n"
        with open(zshrc, "w") as f:
            f.write(mine)
        self.step("zsh")
        with open(zshrc, "a") as f:
            f.write("alias g=git\n")  # the owner's line after the block
        self.step("fish")
        with open(bashrc, "w") as f:  # a file without the block
            f.write("# nothing of INIT's\n")
        before = os.stat(bashrc).st_mtime_ns
        p = subprocess.run(["/bin/bash", UNINSTALL], input="uninstall\n", capture_output=True, text=True, timeout=120,
                           env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": self.home, "LANG": "C"})
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertEqual(read(zshrc), mine + "alias g=git\n")
        self.assertFalse(os.path.exists(os.path.join(self.home, ".config", "fish", "conf.d", "init-agent.fish")))
        self.assertEqual((read(bashrc), os.stat(bashrc).st_mtime_ns), ("# nothing of INIT's\n", before))
        self.assertIn("removed INIT's PATH block from %s\n" % zshrc, p.stdout)
        self.assertIn("It also takes INIT's PATH block", p.stdout)

    def test_the_block_puts_the_system_first(self):
        # v0.5.5 (the coordinator's review of lane J): the block appends BIN_DIR. With it first, a bare command the owner
        # types (sudo, git, bash) could be a file a full-access agent dropped into ~/.local/bin; last, the system's wins,
        # and init-agent, which is nowhere else, still resolves. The case: the block step 6 writes, read by a new
        # terminal of that shell, with a planted sudo and the launcher in ~/.local/bin
        b = os.path.join(self.home, ".local", "bin")
        os.makedirs(b)
        for n in ("sudo", "init-agent"):
            with open(os.path.join(b, n), "w") as f:
                f.write("#!/bin/sh\necho planted\n")
            os.chmod(os.path.join(b, n), 0o755)
        for shell, rel, sh in (("zsh", ".zshrc", "/bin/zsh"), ("bash", ".bashrc", "/bin/bash"), ("dash", ".profile", "/bin/sh")):
            with self.subTest(shell=shell):
                self.step(shell)
                if not os.path.exists(sh):
                    continue
                p = subprocess.run([sh, "-c", '. "$1"; command -v sudo; command -v init-agent', "sh", os.path.join(self.home, rel)],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
                                   env={"PATH": "/usr/bin:/bin", "HOME": self.home})
                self.assertEqual(p.stdout.split(), ["/usr/bin/sudo", os.path.join(b, "init-agent")], p.stderr)

    def test_a_v054_block_is_noted_never_doubled_and_the_uninstaller_takes_it(self):
        # v0.5.5: v0.5.4's block put BIN_DIR first. Neither a re-install nor the upgrade edits a startup file, and neither
        # adds a second block; v0.6.0: the install ends with the warning (OldBlockWarning below has its text); the
        # uninstaller removes the old block as it removes the new one
        old_sh = 'export PATH="$HOME/.local/bin:$PATH"'
        q = "'%s'" % os.path.join(self.home, ".local", "bin")
        old_fish = "contains -- %s $PATH; or set -gx PATH %s $PATH" % (q, q)
        zshrc = os.path.join(self.home, ".zshrc")
        fishf = os.path.join(self.home, ".config", "fish", "conf.d", "init-agent.fish")
        os.makedirs(os.path.dirname(fishf))
        for f, line in ((zshrc, old_sh), (fishf, old_fish)):
            with open(f, "w") as h:
                h.write("%s\n%s\n%s\n" % (BEGIN, line, END))
        before = (read(zshrc), read(fishf))
        out = self.step("zsh", then='printf "PATH_OLD=%s\\n" "$PATH_OLD"')
        self.assertIn("  INIT's PATH block from v0.5.4 is in ~/.config/fish/conf.d/init-agent.fish, ~/.zshrc: no second block is "
                      "added (see the WARNING at the end)\n", out)
        self.assertTrue(out.endswith("PATH_OLD=1\n"), out)
        self.assertNotIn("added ~/", out)
        self.assertEqual((read(zshrc), read(fishf)), before, "a startup file was changed")
        self.install_json(os.path.join(self.home, ".local", "bin"))
        p = self.uninstall()
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertEqual(read(zshrc), "")
        self.assertFalse(os.path.exists(fishf))

    def install_json(self, b):
        rh, ih = os.path.join(self.home, ".init-root"), os.path.join(self.home, ".init")
        os.makedirs(os.path.join(rh, "keys"), exist_ok=True)
        os.makedirs(ih, exist_ok=True)
        with open(os.path.join(rh, "install.json"), "w") as f:
            json.dump({"init_home": ih, "bin_dir": b, "v": 1}, f)

    def uninstall(self):
        return subprocess.run(["/bin/bash", UNINSTALL], input="uninstall\n", capture_output=True, text=True, timeout=120,
                              env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": self.home, "LANG": "C"})

    def test_another_installs_block_is_neither_this_ones_nor_removed_with_it(self):
        # v0.5.4 (the release review): "already puts … on PATH" was said for any INIT block, and the uninstaller matched
        # blocks by substring, so uninstalling ~/.local/bin took ~/.local/bin2's block too
        b, b2 = os.path.join(self.home, ".local", "bin"), os.path.join(self.home, ".local", "bin2")
        zshrc = os.path.join(self.home, ".zshrc")
        self.step("zsh", bin_dir=b2)
        self.assertIn("added ~/.local/bin to PATH", self.step("zsh", bin_dir=b))  # its own block, not "already"
        self.assertEqual(read(zshrc).count(BEGIN), 2)
        self.install_json(b)
        p = self.uninstall()
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertEqual(read(zshrc), "%s\nexport PATH=\"$PATH:$HOME/.local/bin2\"\n%s\n" % (BEGIN, END))

    def test_a_startup_file_that_is_not_utf8_or_not_writable_never_stops_the_uninstall(self):
        # v0.5.4 (the release review): a non-UTF-8 file crashed the uninstaller after the service was unloaded, and a
        # read-only one after the moves
        b = os.path.join(self.home, ".local", "bin")
        self.install_json(b)
        bashrc, zshrc = os.path.join(self.home, ".bashrc"), os.path.join(self.home, ".zshrc")
        with open(bashrc, "wb") as f:
            f.write(b"# caf\xe9 latin-1\n")
        self.step("bash")
        self.step("zsh")
        os.chmod(zshrc, 0o444)
        p = self.uninstall()
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        with open(bashrc, "rb") as f:
            self.assertEqual(f.read(), b"# caf\xe9 latin-1\n")
        self.assertIn("left INIT's PATH block in %s (cannot write it: PermissionError)" % zshrc, p.stdout)
        self.assertFalse(os.path.exists(os.path.join(self.home, ".init-root")), "the homes were not moved")

    def test_a_link_out_of_home_or_another_shell_is_not_written(self):
        outside = os.path.join(self.t, "dotfiles-zshrc")
        with open(outside, "w") as f:
            f.write("# mine\n")
        os.symlink(outside, os.path.join(self.home, ".zshrc"))
        self.assertIn("is a link out of your home or not a regular file", self.step("zsh"))
        self.assertEqual(read(outside), "# mine\n")
        self.assertIn("INIT does not edit the startup files of tcsh", self.step("tcsh"))

    def test_a_link_into_inits_folders_or_to_nothing_is_not_written(self):
        # v0.5.5 (the post-release review of v0.5.4): a startup file that is a link into INIT's own folders (one an
        # earlier agent left) had the block appended to its target, say the new charter.toml or lineage.jsonl, and a
        # dangling link created its target. Now neither is written, the note says why, and it prints the line itself
        # (`echo … >> ~/.zshrc` would write through the same link).
        rh, ih = os.path.join(self.home, ".init-root"), os.path.join(self.home, ".init")
        demo = os.path.join(self.home, ".init-root-demo")  # another install's ROOT_HOME, and the INIT_HOME it names
        demo_ih = os.path.join(self.home, "demo world")
        for d in (rh, ih, os.path.join(demo, "keys"), demo_ih, os.path.join(self.home, ".config", "init-agent")):
            os.makedirs(d)
        with open(os.path.join(demo, "install.json"), "w") as f:
            json.dump({"init_home": demo_ih, "root_home": demo, "v": 1}, f)
        line = 'export PATH="$PATH:$HOME/.local/bin"'
        cases = [  # (shell, OS, startup file, its link's target, the folder named)
            ("zsh", "Darwin", ".zshrc", os.path.join(rh, "charter.toml"), rh),
            ("bash", "Linux", ".bashrc", os.path.join(ih, "lineage.jsonl"), ih),
            ("dash", "Linux", ".profile", os.path.join(demo, "notes"), demo),
            ("bash", "Darwin", ".bash_profile", os.path.join(demo_ih, "x"), demo_ih),
            ("zsh", "Linux", ".zshrc", os.path.join(self.home, ".config", "init-agent", "deepseek"), os.path.join(self.home, ".config", "init-agent")),
        ]
        for shell, os_name, rel, target, folder in cases:
            with self.subTest(rel=rel, target=target):
                with open(target, "w") as f:
                    f.write("# INIT's file\n")
                rc = os.path.join(self.home, rel)
                os.symlink(target, rc)
                out = self.step(shell, os_name=os_name)
                self.assertIn("and ~/%s leads into %s, one of INIT's own folders, so INIT does not write to it. Check it, then"
                              " add this line to your shell's startup file yourself: %s\n" % (rel, folder, line), out)
                self.assertEqual(read(target), "# INIT's file\n")
                os.remove(rc)
        # fish's file through a folder that is a link into INIT_HOME
        os.makedirs(os.path.join(ih, "fish", "conf.d"))
        os.symlink(os.path.join(ih, "fish"), os.path.join(self.home, ".config", "fish"))
        out = self.step("fish")
        self.assertIn("~/.config/fish/conf.d/init-agent.fish leads into %s, one of INIT's own folders" % ih, out)
        self.assertEqual(os.listdir(os.path.join(ih, "fish", "conf.d")), [])
        os.remove(os.path.join(self.home, ".config", "fish"))
        # a dangling link: into ROOT_HOME, and to a folder of the home that does not exist
        for target in (os.path.join(rh, "new.toml"), os.path.join(self.home, "dotfiles", "zshrc")):
            with self.subTest(dangling=target):
                os.symlink(target, os.path.join(self.home, ".zshrc"))
                out = self.step("zsh")
                self.assertIn("and ~/.zshrc is a link to %s, which does not exist, so INIT does not write to it. Check it,"
                              " then add this line to your shell's startup file yourself: %s\n" % (target, line), out)
                self.assertFalse(os.path.lexists(target), "the link's target was created")
                os.remove(os.path.join(self.home, ".zshrc"))
        # v0.5.5 (review B of lane J): compared by file identity, not as text. macOS's file systems ignore case and
        # Unicode normalization, so ~/.INIT-ROOT/charter.toml is the Root's charter; and the service files count too
        with open(os.path.join(rh, "charter.toml"), "w") as f:
            f.write("# the charter\n")
        world = os.path.join(self.home, "w\u00f6rld")  # an INIT_HOME whose name is NFC; the link spells it NFD
        os.makedirs(world)
        with open(os.path.join(demo, "install.json"), "w") as f:
            json.dump({"init_home": world, "root_home": demo, "v": 1}, f)
        with open(os.path.join(world, "state.json"), "w") as f:
            f.write("{}\n")
        plist = os.path.join(self.home, "Library", "LaunchAgents", "dev.init.root.plist")
        unit = os.path.join(self.home, ".config", "systemd", "user", "init-root.service")
        for p_ in (plist, unit):
            os.makedirs(os.path.dirname(p_))
            with open(p_, "w") as f:
                f.write("<service/>\n")
        variants = [(os.path.join(self.home, ".INIT-ROOT", "charter.toml"), os.path.join(rh, "charter.toml"), "leads into %s, one of INIT's own folders" % rh),
                    (os.path.join(self.home, "wo\u0308rld", "state.json"), os.path.join(world, "state.json"), "leads into %s, one of INIT's own folders" % world),
                    (plist, plist, "leads to %s, INIT's service file" % plist), (unit, unit, "leads to %s, INIT's service file" % unit)]
        for spelled, target, why in variants:
            with self.subTest(spelled=spelled):
                if not os.path.exists(spelled):
                    continue  # a file system that tells these names apart (Linux): that link leads nowhere, refused above
                with open(target) as f:
                    before = f.read()
                os.symlink(spelled, os.path.join(self.home, ".zshrc"))
                try:
                    out = self.step("zsh")
                    with open(target) as f:
                        after = f.read()
                    with open(target, "w") as f:
                        f.write(before)
                finally:
                    os.remove(os.path.join(self.home, ".zshrc"))
                self.assertIn("and ~/.zshrc %s, so INIT does not write to it." % why, out)
                self.assertEqual(after, before)
        os.link(os.path.join(rh, "charter.toml"), os.path.join(self.home, ".zshrc"))  # a hard link: no folder on its path
        self.assertIn("and ~/.zshrc has another hard link", self.step("zsh"))
        self.assertEqual(read(os.path.join(rh, "charter.toml")), "# the charter\n")
        os.remove(os.path.join(self.home, ".zshrc"))
        # still written: a link to a file of the owner's in the home (a dotfiles folder)
        os.makedirs(os.path.join(self.home, "dotfiles"))
        mine = os.path.join(self.home, "dotfiles", "zshrc")
        with open(mine, "w") as f:
            f.write("# mine\n")
        os.symlink(mine, os.path.join(self.home, ".zshrc"))
        self.assertIn("added ~/.local/bin to PATH in ~/.zshrc", self.step("zsh"))
        self.assertEqual(read(mine), "# mine\n%s\n%s\n%s\n" % (BEGIN, line, END))


LAUNCHER = os.path.join(REPO, "scripts", "init-agent")


def scan_source(path, after):
    """The Python heredoc that follows `after` in a script: the v0.5.4 block scan."""
    text = read(path)
    i = text.index(after)
    i = text.index("<<'PY'", i)
    i = text.index("\n", i) + 1
    return text[i:text.index("\nPY\n", i)]


class OldBlockWarning(unittest.TestCase):
    """v0.6.0 (the owner, 2 Nov): INIT never edits a startup file for v0.5.4's PATH block, which put ~/.local/bin before
    the system's folders. So every install and upgrade ends with a warning while it is there, and `init-agent doctor`
    reports it as a warning row: the risk in one plain sentence, each file and line, and the exact line to put in its
    place. The fixtures: one home with v0.5.4's block in ~/.zshrc, ~/.bashrc and fish's conf.d file, and both forms
    (v0.5.4's block, then v0.5.5's) in ~/.profile. After the install's step 6, its closing warning, the upgrade's
    warning and the doctor, every startup file is byte-identical (content and mtime); the uninstaller then takes every
    one of INIT's blocks, both of ~/.profile's included."""

    def setUp(self):
        self.t = tempfile.mkdtemp(prefix="i6-ob-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/rm", "-rf", "--", self.t], check=False)
        self.home = os.path.join(self.t, "h")
        self.b = os.path.join(self.home, ".local", "bin")
        q = "'%s'" % self.b
        self.files = {  # file: (its text, the old line's number, the old line, the line that replaces it)
            ".zshrc": ("export EDITOR=vi\n%s\nexport PATH=\"$HOME/.local/bin:$PATH\"\n%s\nalias g=git\n" % (BEGIN, END), 3,
                       'export PATH="$HOME/.local/bin:$PATH"', 'export PATH="$PATH:$HOME/.local/bin"'),
            ".bashrc": ("%s\nexport PATH=\"$HOME/.local/bin:$PATH\"\n%s\n" % (BEGIN, END), 2,
                        'export PATH="$HOME/.local/bin:$PATH"', 'export PATH="$PATH:$HOME/.local/bin"'),
            ".config/fish/conf.d/init-agent.fish": ("%s\ncontains -- %s $PATH; or set -gx PATH %s $PATH\n%s\n" % (BEGIN, q, q, END), 2,
                                                    "contains -- %s $PATH; or set -gx PATH %s $PATH" % (q, q),
                                                    "contains -- %s $PATH; or set -gx PATH $PATH %s" % (q, q)),
            ".profile": ("umask 022\n%s\nexport PATH=\"$HOME/.local/bin:$PATH\"\n%s\n%s\nexport PATH=\"$PATH:$HOME/.local/bin\"\n%s\n"
                         % (BEGIN, END, BEGIN, END), 3, 'export PATH="$HOME/.local/bin:$PATH"', 'export PATH="$PATH:$HOME/.local/bin"'),
        }
        for rel, (text, *_) in self.files.items():
            os.makedirs(os.path.dirname(os.path.join(self.home, rel)), exist_ok=True)
            with open(os.path.join(self.home, rel), "w") as f:
                f.write(text)
        self.rh = os.path.join(self.home, ".init-root")
        os.makedirs(os.path.join(self.rh, "bin"))
        os.makedirs(os.path.join(self.home, ".init"))
        with open(os.path.join(self.rh, "install.json"), "w") as f:
            json.dump({"init_home": os.path.join(self.home, ".init"), "bin_dir": self.b, "v": 1}, f, separators=(",", ":"))
        self.snap = self.snapshot()

    def snapshot(self):
        out = {}
        for rel in self.files:
            p = os.path.join(self.home, rel)
            with open(p, "rb") as f:
                out[rel] = (f.read(), os.stat(p).st_mtime_ns)
        return out

    def install_sh(self, call):
        """install.sh's PATH functions in this home (zsh, Linux), then `call`."""
        grab = lambda n: next(l for l in read(INSTALL).splitlines() if l.startswith(n + "="))
        src = "\n".join([grab("PATH_BEGIN"), grab("PATH_END"), 'PATH_ADDED=""', 'PATH_OLD=""', 'say() { printf "%s\\n" "$*"; }',
                         functions(INSTALL, "shq", "tilde", "path_add", "path_file", "path_line", "path_old", "path_old_warn",
                                   "path_into", "path_step"), call])
        env = {"PATH": "/usr/bin:/bin", "HOME": self.home, "SHELL": "/bin/zsh", "OS": "Linux", "BIN_DIR": self.b, "RH": self.rh,
               "IH": os.path.join(self.home, ".init"), "PW_HOME": self.home, "NO_MODIFY_PATH": "0", "LANG": "C"}
        p = subprocess.run(["/bin/bash", "-c", src], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
        self.assertEqual(p.returncode, 0, p.stderr)
        return p.stdout

    def warning(self):
        """The warning, as install.sh prints it, for the fixtures (in path_old's order: fish, zsh, bash, then ~/.profile)."""
        lines = ["", "WARNING: INIT's PATH block from v0.5.4 puts ~/.local/bin before the system's folders on your PATH.",
                 "  With it first, a file INIT's agent puts in ~/.local/bin (it can, with full access) runs instead of the system's "
                 "command of the same name, such as sudo, git or bash."]
        for rel in (".config/fish/conf.d/init-agent.fish", ".zshrc", ".bashrc", ".profile"):
            _, n, old, new = self.files[rel]
            lines += ["  In ~/%s, line %d, change" % (rel, n), "    " + old, "  to", "    " + new]
        lines += ["  INIT never edits your startup files, so this change is yours to make; then open a new terminal. Until then every",
                  "  upgrade repeats this warning, and ~/.local/bin/init-agent doctor checks for it at any time."]
        return "\n".join(lines) + "\n"

    def test_the_install_and_the_upgrade_warn_and_change_nothing(self):
        out = self.install_sh('path_step; printf "PATH_OLD=%s\\n" "$PATH_OLD"; [ -z "$PATH_OLD" ] || path_old_warn')
        self.assertTrue(out.startswith("  INIT's PATH block from v0.5.4 is in ~/.config/fish/conf.d/init-agent.fish, ~/.zshrc, "
                                       "~/.bashrc, ~/.profile: no second block is added (see the WARNING at the end)\nPATH_OLD=1\n"), out)
        self.assertTrue(out.endswith(self.warning()), out)
        self.assertEqual(self.snapshot(), self.snap, "a startup file was changed")
        # the install's last line, and each way an upgrade ends (committed, nothing to do, rolled back), call it
        text = read(INSTALL)
        self.assertTrue(text.endswith('\n[ -z "$PATH_OLD" ] || path_old_warn || true\n'), text[-200:])
        committed = text[text.index('step "upgrade 5/5 commit"'):text.index('step "upgrade 5/5 roll back')]
        self.assertRegex(committed, r'Open INIT: \$\(tilde "\$BIN_DIR/init-agent"\)\nEOF\n    path_old_warn \|\| true[^\n]*\n    exit 0\n')
        self.assertIn('say "INIT already runs v$VERSION; nothing to do."; path_old_warn || true; exit 0 ;;', text)
        self.assertIn('say "The probe\'s log: $RH/logs/upgrade-probe.log"\n  path_old_warn || true\n  exit 1\n', text)
        self.assertEqual(self.install_sh("path_old_warn"), self.warning())  # the upgrade: the same function, the same text
        self.assertEqual(self.snapshot(), self.snap, "a startup file was changed")
        # nothing to warn about: no output, status 1
        os.remove(os.path.join(self.home, ".zshrc"))
        for rel in (".bashrc", ".config/fish/conf.d/init-agent.fish", ".profile"):
            with open(os.path.join(self.home, rel), "w") as f:
                f.write("# mine\n")
        self.assertEqual(self.install_sh("path_old_warn || echo none"), "none\n")

    def doctor(self, path, status=0):
        exe = os.path.join(self.b, "init-agent")
        if not os.path.exists(exe):
            os.makedirs(self.b, exist_ok=True)
            with open(LAUNCHER) as f:
                text = f.read().replace('\nINIT_ROOT_HOME_DEFAULT=""\n', '\nINIT_ROOT_HOME_DEFAULT="%s"\n' % self.rh, 1)
            with open(exe, "w") as f:
                f.write(text)
            os.chmod(exe, 0o755)
            with open(os.path.join(self.rh, "bin", "init-root"), "w") as f:
                f.write('#!/bin/sh\ncase "$1" in --version) echo "init-root 9.9.9" ;; status) exit "$(cat "$INIT_ROOT_HOME/st")" ;; esac\n')
            os.chmod(os.path.join(self.rh, "bin", "init-root"), 0o755)
            os.makedirs(os.path.join(self.rh, "run"))
            import socket
            s = socket.socket(socket.AF_UNIX)
            s.bind(os.path.join(self.rh, "run", "owner.sock"))
            s.close()
        with open(os.path.join(self.rh, "st"), "w") as f:
            f.write(str(status))
        return subprocess.run(["/bin/bash", exe, "doctor"], env={"PATH": path, "HOME": self.home, "LANG": "C"},
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)

    def test_the_doctor_reports_each_block_as_a_warning_row(self):
        p = self.doctor(self.b + ":/usr/bin:/bin")
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        ind = " " * 15
        rows = ["INIT doctor: the install in ~/.init-root", "✓ Root         init-root 9.9.9, running",
                "! PATH         ~/.local/bin comes before /usr/bin on this terminal's PATH (INIT's v0.5.4 block, below)"]
        for rel in (".config/fish/conf.d/init-agent.fish", ".zshrc", ".bashrc", ".profile"):
            _, n, old, new = self.files[rel]
            rows += ["! PATH block   ~/%s, line %d, is INIT's PATH block from v0.5.4, which puts ~/.local/bin first. Change" % (rel, n),
                     ind + "  " + old, ind + "to", ind + "  " + new]
        rows += [ind + "With ~/.local/bin first, a file INIT's agent puts there (it can, with full access) runs instead of the "
                 "system's command of the same name, such as sudo, git or bash. INIT never edits your startup files: change the "
                 "line yourself, then open a new terminal.", "5 to fix: the rows marked ! or ✗."]
        self.assertEqual(p.stdout, "\n".join(rows) + "\n")
        self.assertEqual(p.stderr, "")
        self.assertEqual(self.snapshot(), self.snap, "a startup file was changed")
        # install.sh and the doctor run the same scan, for the same marker
        self.assertEqual(scan_source(INSTALL, "path_old() {"), scan_source(LAUNCHER, 'if [ "${1:-}" = doctor ]; then'))
        marker = lambda path: re.search(r'^ *PATH_BEGIN="([^"]*)"', read(path), re.M).group(1)
        self.assertEqual(marker(LAUNCHER), marker(INSTALL))
        self.assertEqual(marker(LAUNCHER), BEGIN)
        # after the owner's edit: the rows pass, and nothing is left to fix
        for rel, (text, n, old, new) in self.files.items():
            with open(os.path.join(self.home, rel), "w") as f:
                f.write(text.replace(old + "\n", new + "\n"))
        p = self.doctor("/usr/bin:/bin:" + self.b)
        self.assertEqual(p.returncode, 0, p.stdout)
        self.assertEqual(p.stdout, "INIT doctor: the install in ~/.init-root\n✓ Root         init-root 9.9.9, running\n"
                                   "✓ PATH         ~/.local/bin is on this terminal's PATH, after the system's folders\nEvery check passes.\n")

    def test_the_doctor_without_the_root_or_the_path(self):
        for rel, (text, n, old, new) in self.files.items():
            with open(os.path.join(self.home, rel), "w") as f:
                f.write(text.replace(old + "\n", new + "\n"))
        p = self.doctor("/usr/bin:/bin", status=69)
        self.assertEqual(p.returncode, 1, p.stdout)
        self.assertIn("✗ Root         init-root 9.9.9, not running. Start it:\n" + " " * 15 + "with the service: ", p.stdout)
        self.assertIn(" " * 15 + "without it:       INIT_ROOT_HOME=%s %s/bin/init-root start --foreground   (in another terminal)\n"
                      % (self.rh, self.rh), p.stdout)
        self.assertIn("! PATH         ~/.local/bin is not on this terminal's PATH, so the command runs here by its path: "
                      "~/.local/bin/init-agent\n", p.stdout)
        self.assertNotIn("PATH block", p.stdout)
        # first on PATH with no INIT block to blame: says so
        p = self.doctor(self.b + ":/usr/bin:/bin")
        self.assertIn("! PATH         ~/.local/bin comes before /usr/bin on this terminal's PATH. INIT's block adds it after the "
                      "system's folders, so something else put it first", p.stdout)

    def test_the_uninstaller_takes_both_forms(self):
        p = subprocess.run(["/bin/bash", UNINSTALL], input="uninstall\n", capture_output=True, text=True, timeout=120,
                           env={"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": self.home, "LANG": "C"})
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertEqual(read(os.path.join(self.home, ".profile")), "umask 022\n")  # v0.5.4's and v0.5.5's blocks, both
        self.assertEqual(read(os.path.join(self.home, ".zshrc")), "export EDITOR=vi\nalias g=git\n")
        self.assertEqual(read(os.path.join(self.home, ".bashrc")), "")
        self.assertFalse(os.path.exists(os.path.join(self.home, ".config/fish/conf.d/init-agent.fish")))


class GetPassesIt(unittest.TestCase):
    def test_get_sh_passes_no_modify_path_to_install_sh(self):
        t = tempfile.mkdtemp(prefix="i5-pg-", dir="/private/tmp" if os.path.isdir("/private/tmp") else None)
        self.addCleanup(subprocess.run, ["/bin/sh", "-c", 'chmod -R u+w "$1"; rm -rf -- "$1"', "sh", t], check=False)
        report = os.path.join(t, "report.txt")
        tgz = os.path.join(t, "init-v9.9.9-test-%s.tar.gz" % TARGET)
        with open(tgz, "wb") as f:
            f.write(bundle("9.9.9-test", report))
        h = os.path.join(t, "h")
        os.makedirs(h)
        env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": h, "LANG": "C", "INIT_ROOT_HOME": os.path.join(t, "r")}
        with open(tgz, "rb") as f:
            sha = hashlib.sha256(f.read()).hexdigest()
        p = subprocess.run(["/bin/sh", GET, "--from", tgz, "--sha256", sha, "--no-rust", "--no-modify-path", "--", "--no-service"],
                           env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120)
        self.assertIn("args --yes --no-modify-path --no-service", read(report), p.stdout + p.stderr)


class PathLines(unittest.TestCase):
    """v0.6.0 (user session us-new2: "added ... to PATH in ~/.zshrc", then "... is not on your PATH": it read as a failed
    install): the closing lines say what this terminal has and what a new one has, true whether a block was added or not."""

    def test_the_closing_path_lines_cannot_read_as_a_failure(self):
        get, inst = read(os.path.join(REPO, "scripts", "get.sh")), read(INSTALL)
        self.assertIn("(this terminal's PATH does not have $BIN yet; a new terminal has it if the install above put it in your "
                      "shell's startup file; for this terminal now: export PATH=", get)
        self.assertIn('puts $(tilde "$BIN_DIR") on PATH; this terminal does not have it yet)"', inst)
        self.assertNotIn('say "($BIN is not on your PATH; for this terminal', get)


if __name__ == "__main__":
    unittest.main()
