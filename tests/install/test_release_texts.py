"""The public texts against the tree (REV-D-EDGE D3, D4, D7, N2, N3; release protocol class 7, "a stale label").

- D3: the catalog's counts ("N models from M providers (E enabled, D disabled") in the newest release notes, the
  CHANGELOG's newest entry and docs/providers-v2.md are root/catalog/models.toml's, and the CHANGELOG's catalog version
  is the file's.
- D4, N7: README.md and docs/guide.md point at no private record (`build/status/lanes-…`, `PLAN-0…`): the public tree
  does not carry them.
- D7: the consent question the guide quotes is the Root's own (`auth::oauth::QUESTION`, read from its source), and no
  public text tells the owner to type `yes` for it.
- N2: README's "INIT <major>.<minor> is a research preview" is this tree's version. N3: the guide's sign-out names the
  provider (`/logout` alone signs nobody out).
- N4: release-protocol.md §6 and release-signing.md §9 sign the catalog before `sums`, use one release's directory,
  and publish the release before the mirror's main is pushed.
Reads files only. Stdlib only (tomllib when this Python has it; otherwise the catalog's table headers are counted).
"""
import os
import re
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))


def read(*p):
    with open(os.path.join(REPO, *p), encoding="utf-8") as f:
        return f.read()


def visible(md):
    """Markdown without its HTML comments (the notes' source comments are not shown)."""
    return re.sub(r"<!--.*?-->", "", md, flags=re.S)


def catalog():
    """(version, models, providers, enabled, disabled) of root/catalog/models.toml."""
    text = read("root", "catalog", "models.toml")
    try:
        import tomllib
    except ImportError:
        tomllib = None
    if tomllib:
        d = tomllib.loads(text)
        ms = d["models"]
        enabled = sum(1 for m in ms.values() if m.get("enabled", True))
        return d["version"], len(ms), len(d["providers"]), enabled, len(ms) - enabled
    version = re.search(r'^version = "([^"]+)"$', text, re.M).group(1)
    models = re.findall(r'^\[models\."[^"]+"\]$', text, re.M)
    providers = re.findall(r"^\[providers\.[A-Za-z0-9_-]+\]$", text, re.M)
    disabled = len(re.findall(r"^enabled = false$", text, re.M))
    return version, len(models), len(providers), len(models) - disabled, disabled


def newest_changelog():
    """The CHANGELOG's newest entry's version and text."""
    text = read("CHANGELOG.md")
    heads = list(re.finditer(r"^## v(\S+) ", text, re.M))
    return heads[0].group(1), text[heads[0].start():heads[1].start()]


class Catalog(unittest.TestCase):
    def test_the_counts_are_the_catalogs(self):
        version, models, providers, enabled, disabled = catalog()
        sentence = "%d models from %d providers (%d enabled, %d disabled" % (models, providers, enabled, disabled)
        tag, entry = newest_changelog()
        notes = read("docs", "release-notes", "v%s.md" % tag)
        for name, text in (("the notes", visible(notes)), ("the CHANGELOG's entry", visible(entry))):
            flat = re.sub(r"\s+", " ", text)
            self.assertIn(sentence, flat, name)
            for m in re.finditer(r"(\d+) models from (\d+) providers", flat):
                self.assertEqual(m.group(0), "%d models from %d providers" % (models, providers), name)
        flat = re.sub(r"\s+", " ", visible(entry))
        for v in re.findall(r"models\.toml` \(version ([0-9.]+)\)", flat):
            self.assertEqual(v, version, "the CHANGELOG's catalog version")
        self.assertIn("%d models, %d providers, %d enabled and %d disabled" % (models, providers, enabled, disabled),
                      read("docs", "providers-v2.md"))


class Pointers(unittest.TestCase):
    def test_readme_and_the_guide_point_at_no_private_record(self):
        for p in (("README.md",), ("docs", "guide.md")):
            for n, line in enumerate(visible(read(*p)).splitlines(), 1):
                self.assertNotRegex(line, r"build/status/lanes-|build/status/PLAN-|lanes-0\d\d/", "%s:%d" % (os.path.join(*p), n))


class Labels(unittest.TestCase):
    def test_the_guide_quotes_the_roots_consent_question(self):
        src = read("root", "crates", "init-root", "src", "auth", "oauth.rs")
        m = re.search(r'^pub const QUESTION: &str = "((?:[^"\\]|\\.)*)";', src, re.M | re.S)
        question = re.sub(r"\\\n\s*", "", m.group(1))
        phrase = re.search(r'^pub const PHRASE: &str = "([^"]+)";', src, re.M).group(1)
        self.assertIn("Type `%s` to allow" % phrase, question)
        guide = read("docs", "guide.md")
        self.assertIn("\n> %s\n" % question, guide)
        tag, entry = newest_changelog()
        for name, text in (("guide", guide), ("notes", read("docs", "release-notes", "v%s.md" % tag)), ("root.md", read("docs", "root", "root.md")),
                           ("tui.md", read("docs", "tui.md"))):
            flat = re.sub(r"\s+", " ", visible(text))
            self.assertNotRegex(flat, r"(?i)type yes|typed `yes`|only a `yes`|types `yes`|\"phrase\": \"yes\"", name)

    def test_readme_names_this_versions_line_and_the_guide_the_logout_provider(self):
        version = re.search(r'^version = "(\d+)\.(\d+)\.', read("root", "Cargo.toml"), re.M)
        self.assertIn("INIT %s.%s is a research preview." % version.groups(), read("README.md"))
        self.assertNotIn("or `/logout` in init-agent", read("docs", "guide.md"))


class Protocol(unittest.TestCase):
    """REV-D-EDGE N4: the signing steps in the order that gives every asset (the catalog before `sums`, which refuses to
    be followed by it), one release's directory throughout, and the release published before the mirror's main."""

    def section(self, path, head, nxt):
        text = read(*path)
        return text[text.index(head):text.index(nxt, text.index(head))]

    def test_catalog_before_sums_and_the_release_before_main(self):
        six = self.section(("docs", "release-protocol.md"), "## 6 · Tag and publish", "## 7 ")
        self.assertLess(six.index("sign-release.sh catalog"), six.index("sign-release.sh sums"))
        self.assertIn("the release first, then the mirror's `main`", six)
        nine = self.section(("docs", "release-signing.md"), "## 9. Signing a release", "## 10.")
        self.assertLess(nine.index("sign-release.sh catalog"), nine.index("sign-release.sh sums"))
        self.assertEqual(len(set(re.findall(r"upload-v[0-9.]+", nine))), 1, "one release's directory in every step")
        self.assertLess(nine.index("Publish the release before"), len(nine))


if __name__ == "__main__":
    unittest.main()
