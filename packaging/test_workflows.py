"""Tests that the release workflow publishes the macOS app as the DMG the Homebrew cask installs,
signed with a Developer ID when the secrets are there.

Run with: python3 -m unittest discover -s packaging -p 'test_*.py'
"""

import re
import unittest
from pathlib import Path

RELEASE = Path(__file__).resolve().parent.parent / ".github" / "workflows" / "release.yml"


def steps(job):
    """Each step of the named job, as its text, read from the indentation under `jobs:`."""
    text = RELEASE.read_text(encoding="utf-8")
    body = text.split("\njobs:\n", 1)[1]
    lines, inside = [], False
    for line in body.splitlines():
        if re.match(r"^  [A-Za-z0-9_-]+:\s*$", line):
            inside = line.strip() == f"{job}:"
        elif inside:
            lines.append(line)
    found, current = [], None
    for line in lines:
        if line.startswith("      - "):
            current = [line]
            found.append(current)
        elif current is not None and (line.startswith("        ") or not line.strip()):
            current.append(line)
        else:
            current = None
    return ["\n".join(step) for step in found]


def step(job, name):
    matches = [s for s in steps(job) if re.search(rf"name: {re.escape(name)}\s*$", s, re.M)]
    if len(matches) != 1:
        raise AssertionError(f"{job} has {len(matches)} steps named {name!r}")
    return matches[0]


class MacosRelease(unittest.TestCase):
    def test_the_macos_package_is_the_bundles_dmg(self):
        package = step("build", "Package (macOS)")
        self.assertIn("runner.os == 'macOS'", package)
        self.assertIn("packaging/macos/bundle.sh", package)
        self.assertIn(".dmg", package)
        self.assertNotIn("tar -czf", package)

    def test_the_bundle_script_is_tested_before_it_packages(self):
        names = [re.search(r"name: (.*)$", s, re.M) for s in steps("build")]
        names = [n.group(1).strip() for n in names if n]
        tests = names.index("Packaging tests (macOS)")
        self.assertLess(tests, names.index("Package (macOS)"))
        self.assertIn("unittest discover -s packaging", step("build", "Packaging tests (macOS)"))

    def test_signing_secrets_go_only_where_the_certificate_was_imported(self):
        """bundle.sh signs with whatever identity it is given, and an identity without its
        certificate fails the build, so each secret is passed only alongside the certificate."""
        package = step("build", "Package (macOS)")
        for secret in ("APPLE_SIGNING_IDENTITY", "APPLE_ID", "APPLE_TEAM_ID", "APPLE_APP_PASSWORD"):
            self.assertRegex(
                package,
                rf"{secret}: \$\{{\{{ secrets\.APPLE_CERTIFICATE != '' && secrets\.{secret} \|\| '' \}}\}}",
            )
        imported = step("build", "Import the Developer ID certificate")
        self.assertIn("env.SIGNED == 'true'", imported)

    def test_the_signing_keychain_is_always_removed(self):
        remove = step("build", "Remove the signing keychain")
        self.assertIn("always()", remove)
        self.assertIn("security delete-keychain", remove)

    def test_a_signed_build_is_checked_as_gatekeeper_would(self):
        check = step("build", "Check the signatures")
        self.assertIn("env.SIGNED == 'true'", check)
        self.assertIn("spctl --assess", check)
        self.assertIn("stapler validate", check)


if __name__ == "__main__":
    unittest.main()
