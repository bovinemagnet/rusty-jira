"""Tests that packaging/macos/bundle.sh makes the app bundle and DMG the Homebrew cask installs.

Run with: python3 -m unittest discover -s packaging -p 'test_*.py'
"""

import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BUNDLE = HERE / "macos" / "bundle.sh"


@unittest.skipUnless(sys.platform == "darwin", "the bundle is built with macOS tools")
class Bundle(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.work = Path(tempfile.mkdtemp())
        # Any executable stands in for the release binary: the bundle only copies it.
        cls.binary = cls.work / "rusty-jira"
        shutil.copy("/usr/bin/true", cls.binary)
        cls.out = cls.work / "out"
        # Without the Developer ID variables the bundle is signed ad hoc, as on a fork's run.
        env = {k: v for k, v in os.environ.items() if not k.startswith("APPLE_")}
        cls.result = subprocess.run(
            [str(BUNDLE), str(cls.binary), "1.2.3", str(cls.out)],
            env=env,
            capture_output=True,
            text=True,
        )
        cls.app = cls.out / "Rusty Jira.app"
        cls.dmg = cls.out / "rusty-jira-1.2.3-macos-aarch64.dmg"

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.work, ignore_errors=True)

    def info(self):
        with open(self.app / "Contents" / "Info.plist", "rb") as plist:
            return plistlib.load(plist)

    def test_the_script_succeeds_and_names_the_dmg_last(self):
        self.assertEqual(self.result.returncode, 0, self.result.stderr)
        self.assertEqual(self.result.stdout.strip().splitlines()[-1], str(self.dmg))

    def test_the_app_runs_the_binary_from_its_bundle(self):
        """The cask installs `Rusty Jira.app`; macOS shows notifications only for an app run
        from its bundle, which the app recognises by this path."""
        executable = self.app / "Contents" / "MacOS" / "rusty-jira"
        self.assertTrue(executable.is_file())
        self.assertTrue(os.access(executable, os.X_OK))
        self.assertEqual(self.info()["CFBundleExecutable"], "rusty-jira")

    def test_the_app_carries_the_licence_notices(self):
        resources = self.app / "Contents" / "Resources"
        self.assertTrue((resources / "LICENSE").is_file())
        self.assertTrue((resources / "THIRD-PARTY-LICENSES.txt").is_file())

    def test_the_property_list_carries_the_version(self):
        info = self.info()
        self.assertEqual(info["CFBundleShortVersionString"], "1.2.3")
        self.assertEqual(info["CFBundleVersion"], "1.2.3")

    def test_the_icon_is_where_the_property_list_says(self):
        icon = self.info()["CFBundleIconFile"]
        self.assertTrue((self.app / "Contents" / "Resources" / f"{icon}.icns").is_file())

    def test_an_unsigned_build_is_signed_ad_hoc(self):
        """Apple silicon runs nothing unsigned, so a build without a Developer ID is signed ad
        hoc."""
        verify = subprocess.run(
            ["codesign", "--verify", "--strict", "--deep", str(self.app)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(verify.returncode, 0, verify.stderr)

    def test_the_dmg_holds_the_app_at_its_root(self):
        """The cask's `app "Rusty Jira.app"` stanza looks for the app at the volume's root."""
        mount = self.work / "mount"
        mount.mkdir()
        attach = subprocess.run(
            ["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", str(mount), str(self.dmg)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(attach.returncode, 0, attach.stderr)
        try:
            app = mount / "Rusty Jira.app"
            self.assertTrue((app / "Contents" / "MacOS" / "rusty-jira").is_file())
        finally:
            subprocess.run(["hdiutil", "detach", str(mount)], capture_output=True)


if __name__ == "__main__":
    unittest.main()
