"""Run with python3 -m unittest discover -s tests/release."""
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

CHECK = Path(__file__).resolve().with_name("check.py")
DATED = "## [1.2.3] - 2028-02-29"


class Release(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        (self.root / "Cargo.toml").write_text("""
[workspace]
members = ["server", "engine", "bench"]
[workspace.package]
version = "1.2.3"
""")
        self.member("server", "version.workspace = true")
        self.member("engine", 'version = "1.2.3"')
        self.member("bench", 'publish = false\nversion = "0.0.0"')

    def member(self, name, settings):
        folder = self.root / name
        folder.mkdir(exist_ok=True)
        (folder / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n{settings}\n')

    def check(self, tag="v1.2.3", changelog=DATED, errors=()):
        (self.root / "CHANGELOG.md").write_text(changelog + "\n")
        result = subprocess.run(
            [sys.executable, CHECK, tag], cwd=self.root, text=True, capture_output=True, timeout=10
        )
        self.assertEqual(result.returncode, 1 if errors else 0, result.stderr)
        self.assertEqual(len(result.stderr.splitlines()), len(errors), result.stderr)
        for error in errors:
            self.assertIn(error, result.stderr)

    def test_matching_release(self):
        self.check(changelog=f"## Unreleased\n\n{DATED}\n\n## [1.2.2] - 2027-01-01")

    def test_wrong_tag(self):
        for tag in ("v1.2.4", "1.2.3", "v1.2.3-rc1", "v1x2x3"):
            with self.subTest(tag=tag):
                self.check(tag=tag, errors=("v1.2.3",))

    def test_no_dated_entry(self):
        for entry in (
            "## [1.2.30] - 2028-02-29",
            "## [1.2.3]",
            "## Unreleased",
            "## [1.2.3] - 2027-02-29",
            f"See {DATED}",
        ):
            with self.subTest(entry=entry):
                self.check(changelog=entry, errors=("CHANGELOG.md",))

    def test_wrong_member_version(self):
        self.member("engine", 'version = "1.2.4"')
        self.check(errors=("engine",))

    def test_invalid_member_list(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace('"engine"', '42'))
        self.check(errors=("Cargo.toml",))

    def test_broken_manifest_does_not_hide_other_failures(self):
        self.member("engine", "version =")
        self.check(changelog="", errors=("engine/Cargo.toml", "CHANGELOG.md"))

    def test_each_failure_is_reported(self):
        self.member("engine", 'version = "1.2.4"')
        self.member("server", 'version = "0.0.0"')
        self.check(tag="v9.9.9", changelog="", errors=("v1.2.3", "server", "engine", "CHANGELOG.md"))
