"""Tests that the release workflow publishes the macOS app as the DMG the Homebrew cask installs,
signed with a Developer ID when the secrets are there.

Run with: python3 -m unittest discover -s packaging -p 'test_*.py'
"""

import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github" / "workflows"
RELEASE = WORKFLOWS / "release.yml"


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


def jobs(text):
    """Each job's lines, by name, read from the indentation under `jobs:`."""
    found = {}
    body = text.split("\njobs:\n", 1)[1]
    name = None
    for line in body.splitlines():
        heading = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if heading:
            name = heading.group(1)
            found[name] = []
        elif name and (line.startswith("    ") or not line.strip()):
            found[name].append(line)
        elif line.strip() and not line.startswith(" "):
            break
    return found


def needs(lines):
    for line in lines:
        match = re.match(r"^    needs:\s*\[(.*)\]\s*$", line)
        if match:
            return [need.strip() for need in match.group(1).split(",")]
        match = re.match(r"^    needs:\s*(\S+)\s*$", line)
        if match:
            return [match.group(1)]
    return []


class ReleaseBuild(unittest.TestCase):
    def test_the_build_uses_the_runners_default_shell(self):
        """On Windows the vendored OpenSSL is configured with Perl. Git Bash's Perl lacks
        modules OpenSSL's Configure needs; the default shell, PowerShell, finds Strawberry Perl,
        as the CI test job does."""
        build = step("build", "Build")
        self.assertNotIn("shell:", build)
        self.assertIn(
            "cargo build --release --locked -p rusty-jira-desktop --target ${{ matrix.target }}",
            build,
        )


class DocsWorkflow(unittest.TestCase):
    """docs.yml builds the Antora site on pull requests and deploys it to Pages from main."""

    def test_a_pull_request_builds_but_never_deploys(self):
        docs = (WORKFLOWS / "docs.yml").read_text(encoding="utf-8")
        triggers = docs.split("\njobs:\n", 1)[0]
        self.assertRegex(triggers, r"(?m)^  pull_request:")
        self.assertRegex(triggers, r"(?m)^  push:\n    branches: \[main\]")
        self.assertRegex(triggers, r"(?m)^  workflow_dispatch:")
        self.assertRegex(triggers, r"(?m)^permissions:\n  contents: read$")
        found = jobs(docs)
        build = "\n".join(found["build"])
        self.assertIn("run: ./gradlew antora", build)
        self.assertIn("gradle/actions/wrapper-validation@", build)
        self.assertIn("actions/upload-pages-artifact@", build)
        deploy = "\n".join(found["deploy"])
        self.assertIn("build", needs(found["deploy"]))
        self.assertIn(
            "if: github.event_name != 'pull_request' && github.ref == 'refs/heads/main'", deploy
        )
        self.assertRegex(deploy, r"permissions:\n\s+pages: write\n\s+id-token: write\n")
        self.assertIn("name: github-pages", deploy)
        self.assertIn("actions/deploy-pages@", deploy)

    def test_the_sites_inputs_are_pinned(self):
        gradle = (ROOT / "build.gradle").read_text(encoding="utf-8")
        self.assertNotIn("'latest'", gradle)
        self.assertRegex(gradle, r"(?m)^    version = '\d+\.\d+\.\d+'$", "Antora is pinned")
        self.assertRegex(gradle, r"(?m)^node \{\n    version = '\d+\.\d+\.\d+'$", "Node.js")
        for package in ("@antora/lunr-extension", "@sntke/antora-mermaid-extension"):
            self.assertRegex(gradle, re.escape(f"'{package}': '") + r"\d+\.\d+\.\d+[\w.-]*'")
        playbook = (ROOT / "antora-playbook.yml").read_text(encoding="utf-8")
        self.assertNotIn("snapshot: true", playbook)
        self.assertRegex(
            playbook,
            r"url: https://github\.com/bovinemagnet/snowed-under-antora-ui-bundle/releases/"
            r"download/v\d+\.\d+\.\d+/ui-bundle\.zip\n",
        )
        self.assertRegex(playbook, r"mermaid@\d+\.\d+\.\d+/")

    def test_the_ui_overrides_follow_the_pinned_bundle(self):
        playbook = (ROOT / "antora-playbook.yml").read_text(encoding="utf-8")
        pinned = re.search(r"releases/download/(v\d+\.\d+\.\d+)/ui-bundle\.zip", playbook)
        self.assertIsNotNone(pinned)
        self.assertRegex(playbook, r"\n  supplemental_files: \./src/docs/supplemental-ui\n")
        ui = ROOT / "src" / "docs" / "supplemental-ui"
        for partial in ("header-content.hbs", "head-icons.hbs"):
            text = (ui / "partials" / partial).read_text(encoding="utf-8")
            copied = re.search(r"snowed-under-antora-ui-bundle (v\d+\.\d+\.\d+)", text)
            self.assertIsNotNone(copied, f"{partial} names the bundle release it was copied from")
            self.assertEqual(
                copied.group(1),
                pinned.group(1),
                f"{partial} was copied from {copied.group(1)}; compare it with "
                f"{pinned.group(1)}'s and update the release it names",
            )
            self.assertIn("img/rusty-jira", text, f"{partial} shows the app's icon")
        for image in ("favicon.ico", "rusty-jira-64.png"):
            self.assertTrue((ui / "img" / image).is_file(), image)


class CiWorkflow(unittest.TestCase):
    """ci.yml builds, tests and lints every pull request, so each platform is tested before merge."""

    @staticmethod
    def ci():
        return (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")

    def test_every_pull_request_and_push_to_main_runs_it(self):
        triggers = self.ci().split("\njobs:\n", 1)[0]
        self.assertRegex(triggers, r"(?m)^  pull_request:\s*$")
        self.assertNotIn("paths:", triggers)
        self.assertRegex(triggers, r"(?m)^  push:\n    branches: \[main\]")

    def test_it_builds_and_tests_on_linux_macos_and_windows(self):
        test = "\n".join(jobs(self.ci())["test"])
        runners = re.findall(r"runner: (\S+)", test)
        self.assertEqual(sorted(runners), ["macos-15", "ubuntu-24.04", "windows-2025"])
        self.assertIn("runs-on: ${{ matrix.runner }}", test)
        self.assertIn("fail-fast: false", test)
        self.assertRegex(test, r"(?m)run: cargo test --workspace --locked --no-fail-fast$")

    def test_no_platform_skips_a_crate(self):
        test = "\n".join(jobs(self.ci())["test"])
        self.assertNotIn("--exclude", test)
        self.assertNotIn("skip:", test)

    def test_lints_and_policy_checks_run_once_on_linux(self):
        checks = "\n".join(jobs(self.ci())["checks"])
        self.assertIn("runs-on: ubuntu-24.04", checks)
        for command in (
            "cargo fmt --all -- --check",
            "cargo clippy --workspace --all-targets --locked -- -D warnings",
            # The optional `mcp` feature is compiled too, so it cannot break unnoticed.
            "cargo check --workspace --all-features --locked",
            "python3 -m unittest discover -s packaging -p 'test_*.py'",
        ):
            self.assertIn(command, checks)
        # `cargo deny check` runs through the action, which installs cargo-deny.
        self.assertIn("uses: EmbarkStudios/cargo-deny-action@", checks)
        self.assertRegex(checks, r"command: check\n")

    def test_every_action_is_pinned_to_a_commit(self):
        uses = re.findall(r"(?m)^\s*(?:- )?uses: .*$", self.ci())
        self.assertTrue(uses)
        for line in uses:
            self.assertRegex(line, r"@[0-9a-f]{40} # v", line)

    def test_it_can_only_read_the_repository(self):
        ci = self.ci()
        self.assertRegex(ci, r"(?m)^permissions:\n  contents: read$")
        checkouts = re.findall(r"uses: actions/checkout@", ci)
        self.assertTrue(checkouts)
        self.assertEqual(
            len(re.findall(r"uses: actions/checkout@.*\n\s+with:\n\s+persist-credentials: false", ci)),
            len(checkouts),
            "every checkout sets persist-credentials: false",
        )

    def test_a_newer_push_cancels_the_run_it_supersedes(self):
        self.assertRegex(
            self.ci(),
            r"(?m)^concurrency:\n  group: .*github\.ref.*\n  cancel-in-progress: true$",
        )


class DocsStructure(unittest.TestCase):
    """Every workspace crate is documented, every nav entry resolves, and every Mermaid diagram exists."""

    def test_every_workspace_crate_is_documented(self):
        with open(ROOT / "Cargo.toml", "rb") as manifest:
            members = tomllib.load(manifest)["workspace"]["members"]
        crates_dir = ROOT / "src" / "docs" / "modules" / "crates"
        nav = (crates_dir / "nav.adoc").read_text(encoding="utf-8")
        for member in members:
            crate_dir = ROOT / member
            with open(crate_dir / "Cargo.toml", "rb") as crate_manifest:
                pkg_name = tomllib.load(crate_manifest)["package"]["name"]
            page = crates_dir / "pages" / f"{pkg_name}.adoc"
            self.assertTrue(page.is_file(), f"missing crate doc page: {page.relative_to(ROOT)}")
            self.assertIn(f"xref:crates:{pkg_name}.adoc[", nav)

    def test_every_nav_target_exists(self):
        modules = ROOT / "src" / "docs" / "modules"
        for module in ("ROOT", "developer", "crates"):
            nav_path = modules / module / "nav.adoc"
            self.assertTrue(nav_path.is_file(), f"missing nav: {nav_path.relative_to(ROOT)}")
            nav = nav_path.read_text(encoding="utf-8")
            targets = re.findall(r"xref:(?:([a-zA-Z0-9_-]+):)?([a-zA-Z0-9_./-]+\.adoc)\[", nav)
            self.assertTrue(targets, f"{nav_path.relative_to(ROOT)} has no xref targets")
            for target_mod, target_page in targets:
                resolved_mod = target_mod or module
                page_path = modules / resolved_mod / "pages" / target_page
                self.assertTrue(
                    page_path.is_file(),
                    f"nav target {resolved_mod}:{target_page} missing ({page_path.relative_to(ROOT)})",
                )

    def test_every_included_mermaid_diagram_exists(self):
        modules = ROOT / "src" / "docs" / "modules"
        pages = list(modules.glob("*/pages/*.adoc"))
        self.assertTrue(pages, "no documentation pages found")
        found_diagrams = 0
        for page in pages:
            module = page.parent.parent.name
            text = page.read_text(encoding="utf-8")
            for match in re.finditer(
                r"^include::(?:([a-zA-Z0-9_-]+):)?example\$([a-zA-Z0-9_.-]+\.mmd)\[\]",
                text,
                re.M,
            ):
                found_diagrams += 1
                target_mod = match.group(1) or module
                diagram = modules / target_mod / "examples" / match.group(2)
                self.assertTrue(
                    diagram.is_file(),
                    f"{page.relative_to(ROOT)} includes missing diagram {diagram.relative_to(ROOT)}",
                )
        self.assertGreater(found_diagrams, 0, "site must include Mermaid diagrams")

    def test_documentation_uses_british_english_spelling(self):
        modules = ROOT / "src" / "docs" / "modules"
        us_spelling = re.compile(
            r"\b("
            r"[a-z]+(?:ize|ized|izes|izing|ization|izations)"
            r"|color\w*|behavior\w*|favorite\w*|center(?:ed|ing|s)?|catalog\w*"
            r"|license[ds]?|licensing|defense\w*|offense\w*|artifact\w*|honor\w*"
            r"|flavor\w*|neighbor\w*|canceled|canceling|labeled|labeling"
            r"|modeled|modeling|traveled|traveling|signaled|signaling"
            r"|gray\w*|aging|judgment\w*|fulfill\w*|enroll\w*|skillful\w*|skeptic\w*"
            r"|analyz\w*|paralyz\w*|catalyz\w*|startup"
            r")\b",
            re.I,
        )
        allowed = {
            "size",
            "sized",
            "sizes",
            "sizing",
            "resize",
            "resized",
            "resizes",
            "resizing",
            "oversized",
            "seize",
            "prize",
            "capsize",
        }
        findings = []
        files = sorted(list(modules.glob("*/pages/*.adoc")) + list(modules.glob("*/examples/*.mmd")))
        self.assertTrue(files)
        for path in files:
            in_code = False
            for line_no, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                stripped = line.strip()
                if path.suffix == ".adoc" and stripped.startswith("----"):
                    in_code = not in_code
                    continue
                if in_code or stripped.startswith(("include::", "xref:")):
                    continue
                # Strip inline monospace code spans, proper product name, and SQLite FTS5 command.
                prose = re.sub(r"`[^`]*`", "", line)
                prose = prose.replace("Jira Data Center", "").replace("FTS5 optimize", "")
                for match in us_spelling.finditer(prose):
                    word = match.group(0)
                    if word.lower() in allowed:
                        continue
                    findings.append(f"{path.relative_to(ROOT)}:{line_no}: {word}")
        self.assertEqual(findings, [], "US English spellings found:\n" + "\n".join(findings))


if __name__ == "__main__":
    unittest.main()
