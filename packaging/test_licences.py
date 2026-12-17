"""Tests that THIRD-PARTY-LICENSES.txt covers what the release builds ship, and that every
release carries it (test_bundle.py checks the macOS app).

The file is generated with cargo-about (see packaging/about.toml); these tests fail when a
dependency change leaves it stale. Run with: python3 -m unittest discover -s packaging -p 'test_*.py'
"""

import json
import re
import subprocess
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
NOTICES = ROOT / "THIRD-PARTY-LICENSES.txt"
RELEASE = ROOT / ".github" / "workflows" / "release.yml"

# The targets release.yml builds.
TARGETS = ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-pc-windows-msvc"]


# Licence files the packaging must carry, by crate and path in the crate's source.
BUNDLED_TEXTS = [
    ("sqlcipher-src", "sqlcipher/LICENSE-sqlcipher"),
    ("sqlcipher-src", "sqlcipher/LICENSE-libtomcrypt"),
    ("openssl-src", "openssl/LICENSE.txt"),
    ("gpui-kit-assets", "LICENSE-LUCIDE"),
    ("webpki-roots", "LICENSE"),
]


def crate_dir(name):
    """The source directory of the locked package called `name`."""
    metadata = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--locked"],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    (package,) = [p for p in metadata["packages"] if p["name"] == name]
    return Path(package["manifest_path"]).parent


def shipped_packages(target):
    """`name version` of every package the release binary is built from on `target`: the
    desktop crate's normal and build dependencies, transitively, with the features the build
    resolves, without dev-dependencies or the workspace's own crates."""
    tree = subprocess.run(
        ["cargo", "tree", "--locked", "-p", "rusty-jira-desktop", "-e", "normal,build",
         "--target", target, "--prefix", "none", "--format", "{p}"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    packages = set()
    for line in tree.splitlines():
        name, version = line.split()[:2]
        if not name.startswith("rusty-jira"):
            packages.add(f"{name} {version.removeprefix('v')}")
    return packages


class Notices(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.text = NOTICES.read_text(encoding="utf-8")
        cls.listed = set(re.findall(r"^  - (\S+ \S+)$", cls.text, re.MULTILINE))

    def test_every_shipped_package_is_listed(self):
        for target in TARGETS:
            with self.subTest(target=target):
                missing = sorted(shipped_packages(target) - self.listed)
                self.assertEqual(
                    missing,
                    [],
                    "THIRD-PARTY-LICENSES.txt is stale: regenerate it as packaging/about.toml says",
                )

    def test_bundled_c_code_and_assets_carry_their_own_licences(self):
        """The texts that crate metadata does not point to, each under a section that names
        its crate: SQLCipher and libtomcrypt inside sqlcipher-src, OpenSSL inside openssl-src,
        the Lucide icons and the root certificate data."""
        sections = self.text.split("-" * 80 + "\n")[1:]
        for crate, path in BUNDLED_TEXTS:
            with self.subTest(crate=crate, path=path):
                wanted = " ".join((crate_dir(crate) / path).read_text(encoding="utf-8").split())
                self.assertTrue(
                    any(
                        re.search(rf"^  - {re.escape(crate)} ", s, re.MULTILINE)
                        and wanted in " ".join(s.split())
                        for s in sections
                    ),
                    f"{crate}'s {path} is not in the notices under {crate}",
                )


class Releases(unittest.TestCase):
    def test_the_linux_and_windows_archives_carry_the_notices(self):
        workflow = RELEASE.read_text(encoding="utf-8")
        self.assertTrue("cp LICENSE THIRD-PARTY-LICENSES.txt " in workflow)
        self.assertTrue("Copy-Item LICENSE, THIRD-PARTY-LICENSES.txt, " in workflow)


if __name__ == "__main__":
    unittest.main()
