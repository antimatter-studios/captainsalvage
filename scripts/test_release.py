#!/usr/bin/env python3
"""Tests for release.py. Needs no git history and no network."""

import argparse
import contextlib
import fnmatch
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release  # noqa: E402


class Subjects(unittest.TestCase):
    def test_a_squashed_pull_request_is_read(self):
        pull = release.parse_subject("feat: play more formats through ffmpeg (#31)")
        self.assertEqual(pull, {"number": 31, "section": "Added", "title": "Play more formats through ffmpeg"})

    def test_each_type_lands_in_its_section(self):
        self.assertEqual(release.parse_subject("fix: a thing (#2)")["section"], "Fixed")
        self.assertEqual(release.parse_subject("docs: a thing (#3)")["section"], "Documentation")
        for kind in ("ci", "test", "chore", "refactor"):
            self.assertEqual(release.parse_subject(f"{kind}: a thing (#4)")["section"], "Maintenance")
        self.assertEqual(release.parse_subject("no prefix at all (#5)")["section"], "Maintenance")

    def test_a_commit_without_a_pull_request_is_left_out(self):
        self.assertIsNone(release.parse_subject("docs: add the README"))

    def test_the_release_commit_itself_is_left_out(self):
        self.assertIsNone(release.parse_subject("chore(release): v0.2.0 (#40)"))


class Notes(unittest.TestCase):
    def test_only_the_pull_requests_given_appear(self):
        pulls = [release.parse_subject("feat: one (#1)"), release.parse_subject("fix: two (#2)")]
        text = release.render_notes(pulls, repo="o/r")
        self.assertIn("### Added\n\n- One ([#1](https://github.com/o/r/pull/1))", text)
        self.assertIn("### Fixed\n\n- Two ([#2](https://github.com/o/r/pull/2))", text)
        self.assertNotIn("### Maintenance", text)
        self.assertNotIn("Full Changelog", text)

    def test_an_empty_range_says_so(self):
        self.assertEqual(release.render_notes([]), release.NO_CHANGES + "\n")


class Versions(unittest.TestCase):
    def test_a_feature_raises_the_minor_and_resets_the_patch(self):
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", ["feat: a thing (#1)"]), ("0.3.0", True))

    def test_a_fix_raises_the_patch(self):
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", ["fix: a thing (#1)"]), ("0.2.4", True))

    def test_several_merges_take_the_largest_change_once(self):
        subjects = ["fix: one (#1)", "feat: two (#2)", "feat: three (#3)", "fix: four (#4)"]
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", subjects), ("0.3.0", True))

    def test_every_other_merged_pull_request_raises_the_patch(self):
        for subject in ("docs: a (#1)", "chore: b (#2)", "test: c (#3)", "ci: d (#4)", "refactor: e (#5)", "no prefix (#6)"):
            self.assertEqual(release.next_version("0.1.0", "v0.2.3", [subject]), ("0.2.4", True), subject)

    def test_a_feature_or_a_fix_beats_the_types_that_only_raise_the_patch(self):
        subjects = ["docs: a (#1)", "test: b (#2)", "feat: c (#3)", "chore: d (#4)"]
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", subjects), ("0.3.0", True))
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", ["ci: a (#1)", "fix: b (#2)"]), ("0.2.4", True))

    def test_the_release_commit_itself_releases_nothing(self):
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", ["chore(release): v0.2.3 (#9)"]), ("0.2.3", False))

    def test_a_breaking_change_of_any_type_is_still_a_minor_before_one(self):
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", ["refactor!: a (#1)"]), ("0.3.0", True))

    def test_the_same_code_keeps_the_same_number(self):
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", []), ("0.2.3", False))

    def test_a_commit_from_no_pull_request_counts_for_nothing(self):
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", ["feat: pushed directly"]), ("0.2.3", False))

    def test_the_first_release_uses_the_number_it_has(self):
        self.assertEqual(release.next_version("0.1.0", None, []), ("0.1.0", True))

    def test_a_named_version_above_the_last_tag_is_released_as_it_is(self):
        self.assertEqual(release.next_version("1.0.0", "v0.9.2", ["chore(release): v1.0.0 (#9)"]), ("1.0.0", True))

    def test_a_version_named_earlier_does_not_hold_later_ones_back(self):
        self.assertEqual(release.next_version("1.0.0", "v1.0.0", ["feat: a thing (#1)"]), ("1.1.0", True))

    def test_a_breaking_change_is_a_minor_before_one_and_a_major_after(self):
        self.assertEqual(release.next_version("0.1.0", "v0.2.3", ["feat!: a thing (#1)"]), ("0.3.0", True))
        self.assertEqual(release.next_version("1.0.0", "v1.2.3", ["fix!: a thing (#1)"]), ("2.0.0", True))


class Files(unittest.TestCase):
    SECTIONS = [(f"[0.{n}.0] — 2026-01-01", "### Added\n\n- A thing") for n in range(12, 0, -1)]

    def test_the_changelog_survives_a_round_trip(self):
        text = release.join_changelog(self.SECTIONS)
        self.assertEqual(release.split_sections(text), self.SECTIONS)

    def test_the_readme_keeps_ten_versions_and_links_to_the_rest(self):
        block = release.readme_block(self.SECTIONS)
        self.assertEqual(block.count("\n### "), 10)
        self.assertIn("### v0.12.0 — 2026-01-01", block)
        self.assertNotIn("### v0.2.0", block)
        self.assertIn("CHANGELOG.md", block)
        self.assertIn("**Added**", block)

    def test_unreleased_does_not_push_out_a_version(self):
        block = release.readme_block([(release.UNRELEASED, "Nothing yet."), *self.SECTIONS])
        self.assertIn("### Unreleased", block)
        self.assertEqual(block.count("\n### v"), 10)
        self.assertIn("### v0.3.0", block)
        self.assertNotIn("### v0.2.0", block)

    def test_the_changelog_keeps_every_version(self):
        sections = [(release.UNRELEASED, "Nothing yet."), *self.SECTIONS]
        self.assertEqual(release.split_sections(release.join_changelog(sections)), sections)

    def test_a_versions_screenshots_follow_its_notes(self):
        with tempfile.TemporaryDirectory() as folder:
            shots = Path(folder) / "v0.12.0"
            shots.mkdir()
            (shots / release.SCREENSHOT_TABLE).write_text("| a | b |\n")
            block = release.readme_block(self.SECTIONS, screenshots=Path(folder))
        self.assertEqual(block.count("**Screenshots**"), 1)
        self.assertLess(block.index("### v0.12.0"), block.index("| a | b |"))
        self.assertLess(block.index("| a | b |"), block.index("### v0.11.0"))

    def test_unreleased_has_no_version_mark(self):
        block = release.readme_block([("[Unreleased]", "Nothing yet.")])
        self.assertIn("### Unreleased", block)

    def test_the_readme_changes_only_between_its_markers(self):
        old = f"before\n{release.README_START}\nold\n{release.README_END}\nafter\n"
        new = release.replace_readme_block(old, f"{release.README_START}\nnew\n{release.README_END}")
        self.assertEqual(new, f"before\n{release.README_START}\nnew\n{release.README_END}\nafter\n")

    def test_the_version_file_must_hold_one_plain_version(self):
        with tempfile.TemporaryDirectory() as folder:
            original = release.ROOT
            release.ROOT = Path(folder)
            try:
                (Path(folder) / release.VERSION_FILE).write_text("0.2\n")
                with self.assertRaises(SystemExit):
                    release.source_version()
                (Path(folder) / release.VERSION_FILE).write_text("0.2.0\n")
                self.assertEqual(release.source_version(), "0.2.0")
            finally:
                release.ROOT = original

    def test_every_version_number_moves_and_nothing_else(self):
        files = {
            "x/Cargo.toml": '[package]\nversion = "0.1.0"\n\n[dependencies]\nserde = { version = "1.0.0" }\nother = "1"\n',
            "package.json": '{\n  "name": "a",\n  "version": "0.1.0",\n  "dep": { "version": "9" }\n}\n',
            "Cargo.lock": 'name = "captainsalvage"\nversion = "0.1.0"\n\nname = "serde"\nversion = "1.0.0"\n',
            "package-lock.json": '{"version": "0.1.0", "packages": {"": {"version": "0.1.0"}, "a": {"version": "9"}}}',
        }
        new = release.set_versions(files, "0.2.0")
        self.assertIn('[package]\nversion = "0.2.0"', new["x/Cargo.toml"])
        self.assertIn('serde = { version = "1.0.0" }', new["x/Cargo.toml"])
        self.assertIn('"dep": { "version": "9" }', new["package.json"])
        self.assertIn('name = "captainsalvage"\nversion = "0.2.0"', new["Cargo.lock"])
        self.assertIn('name = "serde"\nversion = "1.0.0"', new["Cargo.lock"])
        self.assertEqual(new["package-lock.json"].count('"0.2.0"'), 2)
        self.assertIn('"a": {"version": "9"}', new["package-lock.json"])


class Candidates(unittest.TestCase):
    """A release candidate, 0.4.0-rc1, is a release's content under a version that is not released."""

    def test_a_candidate_parses_as_the_release_it_belongs_to(self):
        self.assertEqual(release.parse_version("v0.4.0-rc2"), (0, 4, 0))
        self.assertEqual(release.parse_version("0.4.0-rc12"), (0, 4, 0))
        self.assertEqual(release.parse_version("v0.4.0"), (0, 4, 0))

    def test_the_base_version_drops_the_candidate(self):
        self.assertEqual(release.base_version("v0.4.0-rc1"), "0.4.0")
        self.assertEqual(release.base_version("0.4.0"), "0.4.0")
        self.assertTrue(release.is_candidate("v0.4.0-rc1"))
        self.assertFalse(release.is_candidate("v0.4.0"))

    def test_the_first_candidate_is_one(self):
        self.assertEqual(release.next_candidate("0.4.0", ["v0.3.0"]), "0.4.0-rc1")

    def test_each_candidate_is_one_past_the_last(self):
        self.assertEqual(release.next_candidate("0.4.0", ["v0.4.0-rc1"]), "0.4.0-rc2")
        self.assertEqual(release.next_candidate("0.4.0", ["v0.4.0-rc1", "v0.4.0-rc2"]), "0.4.0-rc3")

    def test_a_gap_is_not_filled(self):
        self.assertEqual(release.next_candidate("0.4.0", ["v0.4.0-rc1", "v0.4.0-rc4"]), "0.4.0-rc5")

    def test_ten_comes_after_nine(self):
        tags = [f"v0.4.0-rc{n}" for n in range(1, 10)] + ["v0.4.0-rc10"]
        self.assertEqual(release.next_candidate("0.4.0", tags), "0.4.0-rc11")

    def test_only_this_releases_candidates_count(self):
        tags = ["v0.4.0-rc1", "v0.4.1-rc7", "v0.40.0-rc9", "v0.4.0", "v0.4.0-beta3", "v0.4.0-rcx", "v0.4.0-rc01", "v0.4.0-RC9"]
        self.assertEqual(release.next_candidate("0.4.0", tags), "0.4.0-rc2")
        self.assertEqual(release.next_candidate("0.4.1", tags), "0.4.1-rc8")

    def test_a_candidate_manifest_does_not_confuse_the_next_version(self):
        self.assertEqual(release.next_version("0.4.0-rc1", "v0.3.0", ["docs: a (#1)"]), ("0.4.0-rc1", True))
        self.assertEqual(release.next_version("0.3.0-rc1", "v0.3.0", ["feat: a (#1)"]), ("0.4.0", True))

    def test_every_manifest_takes_a_candidate_version(self):
        files = {
            "x/Cargo.toml": '[package]\nversion = "0.4.0"\n\n[dependencies]\nserde = { version = "1.0.0" }\n',
            "package.json": '{\n  "name": "a",\n  "version": "0.4.0",\n  "dep": { "version": "9" }\n}\n',
            "src-tauri/tauri.conf.json": '{\n  "version": "0.4.0",\n  "identifier": "a.b"\n}\n',
            "Cargo.lock": 'name = "captainsalvage"\nversion = "0.4.0"\n\nname = "captain-salvage"\nversion = "0.4.0"\n\nname = "serde"\nversion = "1.0.0"\n',
            "package-lock.json": '{"version": "0.4.0", "packages": {"": {"version": "0.4.0"}, "a": {"version": "9"}}}',
        }
        new = release.set_versions(files, "0.4.0-rc2")
        self.assertIn('[package]\nversion = "0.4.0-rc2"', new["x/Cargo.toml"])
        self.assertIn('serde = { version = "1.0.0" }', new["x/Cargo.toml"])
        self.assertIn('"version": "0.4.0-rc2"', new["package.json"])
        self.assertIn('"dep": { "version": "9" }', new["package.json"])
        self.assertIn('"version": "0.4.0-rc2"', new["src-tauri/tauri.conf.json"])
        self.assertEqual(new["Cargo.lock"].count('version = "0.4.0-rc2"'), 2)
        self.assertIn('name = "serde"\nversion = "1.0.0"', new["Cargo.lock"])
        self.assertEqual(new["package-lock.json"].count('"0.4.0-rc2"'), 2)
        self.assertIn('"a": {"version": "9"}', new["package-lock.json"])
        # And back to the plain number, as a later release will.
        again = release.set_versions(new, "0.4.0")
        self.assertEqual(again["Cargo.lock"].count('version = "0.4.0"'), 2)
        self.assertNotIn("rc", again["package-lock.json"])


class Project(unittest.TestCase):
    """The tool run against a small project in a throwaway git repository."""

    CHANGELOG = "# Changelog\n\n## [0.4.0] — 2026-02-01\n\n- New.\n\n## [0.3.0] — 2026-01-01\n\n- Old.\n"
    README = "Top\n\n" + release.README_START + "\n\n### v0.4.0 — 2026-02-01\n\n" + release.README_END + "\n"

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.original = release.ROOT
        self.root = Path(self.temp.name)
        release.ROOT = self.root
        release.CHANGELOG = self.root / "CHANGELOG.md"
        release.README = self.root / "README.md"
        (self.root / "crates/captainsalvage").mkdir(parents=True)
        (self.root / "src-tauri").mkdir()
        self.write_all("0.4.0")
        release.CHANGELOG.write_text(self.CHANGELOG)
        release.README.write_text(self.README)
        for command in (["init", "-q", "-b", "main"], ["config", "user.email", "t@example.com"], ["config", "user.name", "t"]):
            self.git(*command)

    def tearDown(self):
        release.ROOT = self.original
        release.CHANGELOG = self.original / "CHANGELOG.md"
        release.README = self.original / "README.md"
        self.temp.cleanup()

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True, text=True).stdout.strip()

    def write_all(self, version):
        (self.root / "VERSION").write_text(version + "\n")
        (self.root / "crates/captainsalvage/Cargo.toml").write_text(f'[package]\nversion = "{version}"\n')
        (self.root / "src-tauri/Cargo.toml").write_text(f'[package]\nversion = "{version}"\n')
        (self.root / "src-tauri/tauri.conf.json").write_text(f'{{\n  "version": "{version}"\n}}\n')
        (self.root / "package.json").write_text(f'{{\n  "version": "{version}"\n}}\n')
        (self.root / "Cargo.lock").write_text(
            f'name = "captainsalvage"\nversion = "{version}"\n\nname = "captain-salvage"\nversion = "{version}"\n'
        )
        (self.root / "package-lock.json").write_text(
            f'{{\n  "version": "{version}",\n  "packages": {{ "": {{ "version": "{version}" }} }}\n}}\n'
        )

    def commit(self, subject):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", subject)

    def check(self, tag=None):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            release.command_check(argparse.Namespace(tag=tag))
        return out.getvalue()

    def refused(self, call, *args):
        with self.assertRaises(SystemExit) as raised:
            call(*args)
        return str(raised.exception)

    def test_the_version_file_may_hold_a_candidate(self):
        (self.root / "VERSION").write_text("0.4.0-rc1\n")
        self.assertEqual(release.source_version(), "0.4.0-rc1")

    def test_the_version_file_refuses_anything_else_that_is_not_a_candidate(self):
        for text in ("0.4.0-beta1", "0.4.0-rc", "0.4.0-rc0", "0.4.0-rc01", "0.4.0-RC1", "0.4.0-rc.1", "0.4.0-hotfix", "0.4.0+rc1", "0.4", "v0.4.0"):
            (self.root / "VERSION").write_text(text + "\n")
            with self.assertRaises(SystemExit, msg=text):
                release.source_version()

    def test_check_passes_for_a_release(self):
        self.assertIn("0.4.0", self.check("v0.4.0"))

    def test_check_passes_for_a_candidate_whose_files_carry_it(self):
        self.write_all("0.4.0-rc1")
        self.assertIn("0.4.0-rc1", self.check("v0.4.0-rc1"))

    def test_a_candidate_needs_the_base_versions_changelog_and_readme(self):
        self.write_all("0.5.0-rc1")
        message = self.refused(self.check, "v0.5.0-rc1")
        self.assertIn("CHANGELOG.md has no section for 0.5.0", message)
        self.assertIn("README.md has no section for 0.5.0", message)

    def test_a_candidate_is_not_documented_by_a_section_of_its_own(self):
        self.write_all("0.4.0-rc1")
        release.CHANGELOG.write_text(self.CHANGELOG.replace("[0.4.0]", "[0.4.0-rc1]"))
        self.assertIn("CHANGELOG.md has no section for 0.4.0", self.refused(self.check, "v0.4.0-rc1"))

    def test_a_candidate_tag_with_plain_files_is_refused(self):
        message = self.refused(self.check, "v0.4.0-rc1")
        self.assertIn("the tag is 0.4.0-rc1, but VERSION says 0.4.0", message)

    def test_a_release_tag_with_candidate_files_is_refused(self):
        self.write_all("0.4.0-rc1")
        message = self.refused(self.check, "v0.4.0")
        self.assertIn("the tag is 0.4.0, but VERSION says 0.4.0-rc1", message)

    def test_a_different_candidate_is_refused(self):
        self.write_all("0.4.0-rc1")
        self.assertIn("the tag is 0.4.0-rc2", self.refused(self.check, "v0.4.0-rc2"))

    def test_a_file_left_on_the_plain_version_is_refused_when_the_rest_are_a_candidate(self):
        self.write_all("0.4.0-rc1")
        (self.root / "package.json").write_text('{\n  "version": "0.4.0"\n}\n')
        self.assertIn("package.json says 0.4.0", self.refused(self.check, "v0.4.0-rc1"))

    def test_a_tag_that_is_not_a_version_is_refused(self):
        for tag, why in (("v0.4.0-beta1", "unrecognised suffix"), ("v0.4.0-RC1", "must be lowercase"),
                         ("v0.4.0-rc", "needs a number"), ("v0.4.0-rc0", "no leading zeros"),
                         ("v0.4.0-hotfix", "unrecognised suffix"), ("v0.4.0-rc.1", "number straight after")):
            message = self.refused(self.check, tag)
            self.assertIn("is not a release tag", message, tag)
            self.assertIn(why, message, tag)

    def test_the_latest_tag_ignores_candidates(self):
        self.commit("first")
        self.git("tag", "-a", "v0.3.0", "-m", "x")
        self.commit("second")
        self.git("tag", "-a", "v0.4.0-rc1", "-m", "x")
        self.assertEqual(release.latest_tag(), "v0.3.0")

    def test_a_candidate_on_the_commit_does_not_make_that_commit_a_release(self):
        self.commit("first")
        self.git("tag", "-a", "v0.3.0", "-m", "x")
        self.commit("second")
        self.git("tag", "-a", "v0.4.0-rc1", "-m", "x")
        self.assertEqual(release.previous_tag("HEAD"), "v0.3.0")
        self.assertEqual(release.version_at("HEAD")[0:2], ("0.4.0", True))

    def test_the_next_candidate_counts_the_tags_there_are(self):
        self.commit("first")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            release.command_next_rc(None)
        self.assertEqual(out.getvalue().strip(), "0.4.0-rc1")
        self.git("tag", "-a", "v0.4.0-rc1", "-m", "x")
        self.git("tag", "-a", "v0.4.0-rc2", "-m", "x")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            release.command_next_rc(None)
        self.assertEqual(out.getvalue().strip(), "0.4.0-rc3")

    def test_a_candidate_is_not_cut_from_a_candidate(self):
        self.write_all("0.4.0-rc1")
        self.assertIn("already a candidate", self.refused(release.command_next_rc, None))

    def test_stamping_writes_the_candidate_everywhere_and_touches_no_notes(self):
        self.commit("first")
        with contextlib.redirect_stdout(io.StringIO()):
            release.command_stamp_rc(argparse.Namespace(version="0.4.0-rc2"))
        self.assertEqual(release.source_version(), "0.4.0-rc2")
        self.assertTrue(all(found == "0.4.0-rc2" for _, found in release.manifest_versions()))
        self.assertEqual(sorted(self.git("diff", "--name-only").splitlines()), sorted([
            "Cargo.lock", "VERSION", "crates/captainsalvage/Cargo.toml", "package-lock.json",
            "package.json", "src-tauri/Cargo.toml", "src-tauri/tauri.conf.json",
        ]))
        self.assertIn("0.4.0-rc2", self.check("v0.4.0-rc2"))

    def test_stamping_is_not_a_way_to_set_another_number(self):
        for wanted in ("0.5.0", "0.4.0", "0.4.0-beta1", "0.4.0-rc0", "0.4.0-RC1"):
            message = self.refused(release.command_stamp_rc, argparse.Namespace(version=wanted))
            self.assertIn("not a release candidate", message, wanted)
        message = self.refused(release.command_stamp_rc, argparse.Namespace(version="0.5.0-rc1"))
        self.assertIn("is a candidate of 0.5.0, but VERSION says 0.4.0", message)
        self.assertEqual(release.source_version(), "0.4.0")


class Workflow(unittest.TestCase):
    """release.yml starts for a release and for nothing else, as scripts/tag-kind says."""

    WORKFLOW = release.ROOT / ".github/workflows/release.yml"

    def test_publish_installs_gh_only_when_missing(self):
        text = self.WORKFLOW.read_text()
        step = text.split("- name: install GitHub CLI when missing\n", 1)[1].split("      - name:", 1)[0]
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            env = {**os.environ, "PATH": directory}
            stubs = 'sudo() { echo "sudo $*" >&2; if [ "$1" = tee ]; then while IFS= read -r line; do echo "$line" >&2; done; fi; }; curl() { echo key; }; dpkg() { echo amd64; }\n'
            missing = subprocess.run(["/bin/bash", "-e", "-o", "pipefail", "-c", stubs + script], env=env, capture_output=True, text=True)
            self.assertEqual(missing.returncode, 0, missing.stderr)
            self.assertIn("sudo apt-get install -y gh", missing.stderr)
            self.assertIn("signed-by=/etc/apt/keyrings/githubcli-archive-keyring.gpg", missing.stderr)
            gh = path / "gh"
            gh.write_text("#!/bin/sh\nexit 0\n")
            gh.chmod(0o755)
            present = subprocess.run(["/bin/bash", "-e", "-o", "pipefail", "-c", stubs + script], env=env, capture_output=True, text=True)
            self.assertEqual(present.returncode, 0, present.stderr)
            self.assertEqual(present.stderr, "")

    @classmethod
    def patterns(cls):
        text = cls.WORKFLOW.read_text()
        block = text.split("    tags:\n", 1)[1].split("  workflow_dispatch", 1)[0]
        return [line.strip()[2:].strip('"') for line in block.splitlines() if line.strip().startswith("- ")]

    def starts(self, tag):
        """GitHub's rule: some pattern matches, and no later "!" pattern that matches takes it back."""
        runs = False
        for pattern in self.patterns():
            if pattern.startswith("!"):
                runs = runs and not fnmatch.fnmatchcase(tag, pattern[1:])
            elif fnmatch.fnmatchcase(tag, pattern):
                runs = True
        return runs

    def test_a_release_starts_it(self):
        for tag in ("v0.4.0", "v1.0.0", "v10.20.30"):
            self.assertEqual(release.tag_kind(tag), "final")
            self.assertTrue(self.starts(tag), tag)

    def test_a_candidate_does_not(self):
        for tag in ("v0.4.0-rc1", "v0.4.0-rc2", "v0.4.0-rc10", "v1.0.0-rc123"):
            self.assertEqual(release.tag_kind(tag), "candidate")
            self.assertFalse(self.starts(tag), tag)

    def test_a_name_only_like_a_candidate_starts_it_to_be_refused_by_name(self):
        for tag in ("v0.4.0-RC1", "v0.4.0-rc", "v0.4.0-rc0", "v0.4.0-hotfix", "v0.4.0-beta1", "v0.4.0-rc.1"):
            with self.assertRaises(ValueError, msg=tag):
                release.tag_kind(tag)
            self.assertTrue(self.starts(tag), tag)

    def test_the_first_step_asks_tag_kind(self):
        text = self.WORKFLOW.read_text()
        step = text.split("- name: check the tag", 1)[1].split("- uses:", 1)[0]
        self.assertIn('scripts/tag-kind "$GITHUB_REF_NAME"', step)
        self.assertIn("is not on main", step)

    def test_a_tag_with_a_dash_is_never_the_last_release(self):
        # `git describe --exclude` is how the last release is found, and it relies on this.
        for tag in ("v0.4.0", "v0.4.0-rc1", "v10.0.0", "v10.0.0-rc9"):
            self.assertEqual(release.tag_kind(tag) == "final", not fnmatch.fnmatchcase(tag, release.NOT_A_RELEASE), tag)


class Install(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.source = self.root / "build" / release.APP_NAME
        self.write(self.source, "new")
        self.folder = self.root / "Applications"

    def tearDown(self):
        self.temp.cleanup()

    def write(self, app, text):
        (app / "Contents/MacOS").mkdir(parents=True, exist_ok=True)
        (app / "Contents/Info.plist").write_text("<plist/>")
        (app / "Contents/MacOS/captain-salvage").write_text(text)

    def binary(self, app):
        return (app / "Contents/MacOS/captain-salvage").read_text()

    def test_a_first_install_makes_the_folder_and_copies_the_app(self):
        target = release.install_app(self.source, self.folder, [])
        self.assertEqual(target, self.folder / release.APP_NAME)
        self.assertEqual(self.binary(target), "new")

    def test_an_install_replaces_the_old_copy_whole(self):
        old = self.folder / release.APP_NAME
        self.write(old, "old")
        (old / "Contents/stale").write_text("left over")
        release.install_app(self.source, self.folder, [])
        self.assertEqual(self.binary(old), "new")
        self.assertFalse((old / "Contents/stale").exists())
        self.assertEqual(sorted(path.name for path in self.folder.iterdir()), [release.APP_NAME])

    def test_a_running_copy_is_left_alone(self):
        old = self.folder / release.APP_NAME
        self.write(old, "old")
        running = [str(old / "Contents/MacOS/captain-salvage")]
        with self.assertRaises(SystemExit):
            release.install_app(self.source, self.folder, running)
        self.assertEqual(self.binary(old), "old")

    def test_a_copy_running_from_the_build_does_not_stop_an_install(self):
        running = [str(self.source / "Contents/MacOS/captain-salvage")]
        self.assertEqual(self.binary(release.install_app(self.source, self.folder, running)), "new")

    def test_there_must_be_a_build(self):
        with self.assertRaises(SystemExit) as raised:
            release.install_app(self.root / "missing" / release.APP_NAME, self.folder, [])
        self.assertIn("npm run app", str(raised.exception))

    def test_a_failed_copy_keeps_the_old_one(self):
        old = self.folder / release.APP_NAME
        self.write(old, "old")
        failing = subprocess.CalledProcessError(1, "ditto")
        real = subprocess.run
        subprocess.run = lambda *a, **k: (_ for _ in ()).throw(failing)
        try:
            with self.assertRaises(subprocess.CalledProcessError):
                release.install_app(self.source, self.folder, [])
        finally:
            subprocess.run = real
        self.assertEqual(self.binary(old), "old")


class Vocabulary(unittest.TestCase):
    """Words the product has retired may only be named under Removed."""

    def words(self, text):
        return [(number, word) for _, number, word, _, _ in release.vocabulary_findings(text, "x")]

    def test_each_retired_word_is_found_with_its_line(self):
        text = "### Added\n\n- A canvas.\n- The basket fills.\n- Press Inspect raw.\n- The Rebuild Tree grows.\n- Not part of this change.\n"
        self.assertEqual(self.words(text), [(3, "canvas"), (4, "basket"), (5, "Inspect raw"), (6, "Rebuild Tree"), (7, "not part of this change")])

    def test_case_and_endings_do_not_hide_a_word(self):
        text = "### Fixed\n\n- CANVASES, baskets, basket_add and inspect RAW.\n"
        self.assertEqual({word for _, word in self.words(text)}, {"canvas", "basket", "Inspect raw"})

    def test_a_word_inside_another_word_is_not_one(self):
        self.assertEqual(self.words("### Added\n\n- A scanvassed text, a rebasketed one, an inspection of raw bytes, rebuild treeish.\n"), [])

    def test_removed_may_name_what_is_gone_and_only_removed(self):
        text = "### Removed\n\n- The canvas and the basket.\n\n### Changed\n\n- A canvas again.\n"
        self.assertEqual(self.words(text), [(7, "canvas")])

    def test_a_rename_may_name_the_old_word(self):
        for phrase in ("is now called", "are now called", "was renamed", "renamed to", "Is Now Called", "RENAMED TO"):
            self.assertEqual(self.words(f"### Changed\n\n- **The canvas {phrase} a Disk Rebuild.** Same thing.\n"), [], phrase)

    def test_a_rename_covers_its_own_item_including_wrapped_lines(self):
        text = "### Changed\n\n- **A thing.** The basket\n  is now called the treasure list, and a canvas too.\n- **Another.** A canvas.\n"
        self.assertEqual(self.words(text), [(5, "canvas")])

    def test_a_rename_does_not_excuse_the_next_item_or_a_paragraph(self):
        text = "### Changed\n\n- **X is now called Y.** No old word here.\n- **Z.** The basket is back.\n\nA canvas paragraph.\n"
        self.assertEqual(self.words(text), [(4, "basket"), (6, "canvas")])

    def test_a_retired_word_outside_removed_or_a_rename_is_a_violation(self):
        self.assertEqual(self.words("### Added\n\n- **A canvas.** It is called renamed-ish.\n"), [(3, "canvas")])

    def test_a_version_heading_ends_the_exemption(self):
        text = "### Removed\n\n- The canvas.\n\n## [0.3.0] — 2026-01-01\n\n- A basket.\n"
        self.assertEqual(self.words(text), [(7, "basket")])

    def test_a_notes_line_number_counts_from_where_it_starts(self):
        found = release.vocabulary_findings("### Added\n\n- A canvas.\n", "CHANGELOG.md", first_line=40)
        self.assertEqual([number for _, number, _, _, _ in found], [42])


class NotesCheck(Project):
    """`notes-check` reads the fragments, and the changelog section of a release that is not tagged yet."""

    setUp = Project.setUp

    def fragment(self, name, text):
        folder = self.root / "changelog.d"
        folder.mkdir(exist_ok=True)
        (folder / name).write_text(text)

    def run_check(self, **options):
        args = argparse.Namespace(version=None, fragments=None, strict=False, **options)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                release.command_notes_check(args)
                code = 0
            except SystemExit as stop:
                code = stop.code
        return code, out.getvalue() + err.getvalue()

    def test_clean_notes_pass(self):
        self.fragment("a.md", "### Added\n\n- **A thing.** It works.\n")
        code, said = self.run_check()
        self.assertEqual(code, 0)
        self.assertIn("none of the retired words", said)

    def test_it_only_reports_unless_strict(self):
        self.fragment("a.md", "### Added\n\n- **A canvas.** It works.\n")
        code, said = self.run_check()
        self.assertEqual(code, 0)
        self.assertIn('changelog.d/a.md:3: "canvas" outside Removed', said)

    def test_strict_fails_on_a_finding_and_not_on_clean_notes(self):
        self.fragment("a.md", "### Added\n\n- **A canvas.** It works.\n")
        self.assertEqual(self.run_check_strict()[0], 1)
        self.fragment("a.md", "### Removed\n\n- **The canvas.** It is gone.\n")
        self.assertEqual(self.run_check_strict()[0], 0)

    def run_check_strict(self):
        args = argparse.Namespace(version=None, fragments=None, strict=True)
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            try:
                release.command_notes_check(args)
                return 0, out.getvalue()
            except SystemExit as stop:
                return stop.code, out.getvalue()

    def test_the_section_of_a_release_not_yet_tagged_is_read(self):
        release.CHANGELOG.write_text(self.CHANGELOG.replace("- New.", "### Added\n\n- A basket."))
        code, said = self.run_check()
        self.assertIn('CHANGELOG.md:7: "basket" outside Removed', said)

    def test_a_release_already_tagged_has_said_what_it_said(self):
        release.CHANGELOG.write_text(self.CHANGELOG.replace("- New.", "### Added\n\n- A basket."))
        self.commit("first")
        self.git("tag", "-a", "v0.4.0", "-m", "x")
        self.assertIn("none of the retired words", self.run_check()[1])
        self.assertIn("basket", self.run_with_version("0.4.0"))

    def run_with_version(self, version):
        args = argparse.Namespace(version=version, fragments=None, strict=False)
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            release.command_notes_check(args)
        return out.getvalue()

    def test_fragments_can_be_read_at_a_ref_and_nothing_else_is(self):
        release.CHANGELOG.write_text(self.CHANGELOG.replace("- New.", "### Added\n\n- A basket."))
        self.fragment("a.md", "### Added\n\n- **A canvas.** It works.\n")
        self.commit("first")
        self.fragment("a.md", "### Added\n\n- **Fine.** It works.\n")
        args = argparse.Namespace(version=None, fragments="HEAD", strict=False)
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            release.command_notes_check(args)
        self.assertIn('changelog.d/a.md:3: "canvas"', out.getvalue())
        self.assertNotIn("CHANGELOG.md", out.getvalue())

    def test_the_readme_of_fragments_is_not_notes(self):
        self.fragment("README.md", "A canvas, in the folder's own notes.\n")
        self.assertIn("none of the retired words", self.run_check()[1])


class Prepare(Project):
    """`prepare` writes the license list after the version, and `--append` adds to a section that exists."""

    setUp = Project.setUp
    LICENSE_STAND_IN = (
        "import sys\nfrom pathlib import Path\n"
        "root = Path(__file__).resolve().parent.parent\n"
        "if (root / 'licenses.fail').exists():\n    sys.exit('licenses: told to fail')\n"
        "(root / 'THIRD-PARTY-LICENSES.md').write_text('captainsalvage ' + (root / 'VERSION').read_text())\n"
    )
    APPENDING = (
        "# Changelog\n\n## [Unreleased]\n\n## [0.4.0] — 2026-02-01\n\n### Added\n\n- **One.** First.\n\n"
        "### Fixed\n\n- **Two.** Second.\n\n## [0.3.0] — 2026-01-01\n\n- Old.\n\n"
        "[Unreleased]: https://example.com/compare/v0.4.0...HEAD\n[0.4.0]: https://example.com/compare/v0.3.0...v0.4.0\n"
    )

    def setUp(self):
        Project.setUp(self)
        # GitHub is not asked here: Thanks below gives `prepare` a stand-in for it.
        os.environ["CHANGELOG_CONTRIBUTORS"] = "skip"
        self.addCleanup(os.environ.pop, "CHANGELOG_CONTRIBUTORS", None)
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("changelog-gather.sh", "changelog-check.sh"):
            shutil.copy(Path(__file__).resolve().parent / name, scripts / name)
        (scripts / "licenses.py").write_text(self.LICENSE_STAND_IN)
        (self.root / "node_modules").mkdir()
        (self.root / "changelog.d").mkdir()
        (self.root / "changelog.d/README.md").write_text("notes\n")
        self.commit("start")

    def fragment(self, name, text):
        (self.root / "changelog.d" / name).write_text(text)

    def prepare(self, version=None, append=False):
        with contextlib.redirect_stdout(io.StringIO()):
            release.command_prepare(argparse.Namespace(version=version, append=append))

    def tag_release(self):
        self.git("tag", "-a", "v0.4.0", "-m", "release")

    def test_a_release_of_only_tests_says_so_under_maintenance_and_raises_the_patch(self):
        self.tag_release()
        self.commit("test: an oracle for the thing (#7)")
        self.commit("chore: a tool changes (#8)")
        self.assertEqual(release.current_version()[:2], ("0.4.1", True))
        self.prepare()
        text = release.CHANGELOG.read_text()
        self.assertIn("## [0.4.1]", text)
        section = text[text.index("## [0.4.1]"):text.index("## [0.4.0]")]
        self.assertIn("### Maintenance", section)
        self.assertIn("- An oracle for the thing ([#7](https://github.com/antimatter-studios/captainsalvage/pull/7))", section)
        self.assertIn("- A tool changes ([#8](https://github.com/antimatter-studios/captainsalvage/pull/8))", section)
        self.assertNotIn("### Added", section)
        self.assertEqual((self.root / "VERSION").read_text(), "0.4.1\n")
        self.assertEqual(sorted(path.name for path in (self.root / "changelog.d").iterdir()), ["README.md"])

    def test_documentation_pull_requests_are_listed_under_documentation(self):
        self.tag_release()
        self.commit("docs: say how it works (#9)")
        self.prepare()
        section = release.CHANGELOG.read_text()
        self.assertIn("### Documentation\n\n- Say how it works", section)
        self.assertNotIn("### Maintenance", section.split("## [0.4.0]")[0])

    def test_maintenance_goes_beside_the_fragments_of_a_feature(self):
        self.tag_release()
        self.commit("feat: a thing (#10)")
        self.fragment("a-thing.md", "### Added\n\n- **A thing.** Yes.\n")
        self.commit("test: its tests (#11)")
        self.assertEqual(release.current_version()[:2], ("0.5.0", True))
        self.prepare("0.5.0")
        section = release.CHANGELOG.read_text().split("## [0.4.0]")[0]
        self.assertIn("### Added\n\n- **A thing.** Yes.", section)
        self.assertIn("### Maintenance\n\n- Its tests ([#11]", section)
        self.assertNotIn("a feature's own pull request (#10)", section)

    def test_the_release_commit_is_not_listed_as_maintenance(self):
        self.tag_release()
        self.commit("chore(release): v0.3.0 (#6)")
        self.commit("ci: a workflow (#12)")
        self.assertEqual(release.maintenance_fragment(release.subjects_since("v0.4.0")).count("- "), 1)

    def test_with_no_pull_request_and_no_fragment_there_is_still_nothing_to_release(self):
        self.tag_release()
        self.commit("pushed straight to main")
        self.assertEqual(release.current_version()[:2], ("0.4.0", False))
        self.assertEqual(release.maintenance_fragment(release.subjects_since("v0.4.0")), "")
        self.assertIn("Nothing to release", self.refused(release.command_prepare, argparse.Namespace(version=None, append=False)))

    def credited(self, *pulls):
        """GitHub says these pull requests are by outsiders; `prepare` asks it from here on."""
        os.environ.pop("CHANGELOG_CONTRIBUTORS", None)
        gh = FakeGitHub().start(self)
        for number, login in pulls:
            gh.pull(number, login, commits=((login, f"{login}@example.com", "work"),))
        return gh

    def test_the_section_ends_with_the_thanks_to_outside_contributors(self):
        gh = self.credited((20, "christhomas"), (18, "helper"))
        gh.put(f"{PULLS}/20", {"user": {"login": "christhomas"}, "body": "Continues #18 by @helper.", "commits": 1})
        self.tag_release()
        self.fragment("fix-it.md", "### Fixed\n\n- **It works.** Now.\n")
        self.commit("fix: it works (#20)")
        self.prepare("0.4.1")
        section = release.CHANGELOG.read_text().split("## [0.4.0]")[0]
        self.assertIn("### Fixed\n\n- **It works.** Now.", section)
        self.assertIn("### Thanks to outside contributors\n\n", section)
        self.assertIn("- @helper: #20 (continuing #18)", section)
        self.assertLess(section.index("### Fixed"), section.index("### Thanks"))
        self.assertEqual(sorted(path.name for path in (self.root / "changelog.d").iterdir()), ["README.md"])

    def test_append_renders_the_thanks_once_for_the_whole_release(self):
        self.credited((13, "helper"), (14, "helper"))
        release.CHANGELOG.write_text(self.APPENDING)
        self.tag_release()
        self.commit("test: a check (#13)")
        self.prepare(append=True)
        self.commit("test: another check (#14)")
        self.prepare(append=True)
        self.fragment("fix-x.md", "### Fixed\n\n- **Three.** Third.\n")
        self.commit("fix: nothing new from outside")
        self.prepare(append=True)
        section = release.CHANGELOG.read_text().split("## [0.3.0]")[0]
        self.assertEqual(section.count("### Thanks to outside contributors"), 1)
        self.assertEqual(section.count("Thank you to the people outside the project"), 1)
        self.assertEqual([line for line in section.splitlines() if line.startswith("- @")], ["- @helper: #13, #14"])
        self.assertIn("- Another check ([#14]", section)
        self.assertIn("- **Three.** Third.", section)

    def test_append_with_the_thanks_skipped_keeps_new_entries_out_of_them(self):
        self.credited((13, "helper"))
        release.CHANGELOG.write_text(self.APPENDING)
        self.tag_release()
        self.commit("test: a check (#13)")
        self.prepare(append=True)
        os.environ["CHANGELOG_CONTRIBUTORS"] = "skip"
        self.commit("test: another check (#14)")
        self.prepare(append=True)
        section = release.CHANGELOG.read_text().split("## [0.3.0]")[0]
        self.assertIn("- Another check ([#14]", section)
        self.assertIn("- @helper: #13\n", section)
        self.assertLess(section.index("Another check"), section.index(release.THANKS_START))

    def test_a_failed_append_leaves_the_changelog_as_it_was(self):
        self.credited((13, "helper"))
        release.CHANGELOG.write_text(self.APPENDING)
        self.tag_release()
        self.commit("test: a check (#13)")
        self.prepare(append=True)
        before = release.CHANGELOG.read_text()
        self.fragment("broken.md", "No heading at all.\n")
        self.commit("test: another check (#14)")
        with contextlib.redirect_stderr(io.StringIO()):
            self.refused(self.prepare, None, True)
        self.assertEqual(release.CHANGELOG.read_text(), before)

    def test_append_with_the_thanks_skipped_keeps_the_ones_written(self):
        self.credited((13, "helper"))
        release.CHANGELOG.write_text(self.APPENDING)
        self.tag_release()
        self.commit("test: a check (#13)")
        self.prepare(append=True)
        os.environ["CHANGELOG_CONTRIBUTORS"] = "skip"
        self.fragment("fix-x.md", "### Fixed\n\n- **Three.** Third.\n")
        self.commit("fix: more (#99)")
        self.prepare(append=True)
        self.assertIn("- @helper: #13\n", release.CHANGELOG.read_text())

    def test_a_failed_gather_leaves_a_fragment_called_thanks_as_it_was(self):
        self.credited((20, "helper"))
        self.tag_release()
        self.fragment("thanks.md", "### Added\n\n- **Thanks.** A page that says thank you.\n")
        self.fragment("broken.md", "No heading at all.\n")
        self.commit("feat: a thanks page (#20)")
        with contextlib.redirect_stderr(io.StringIO()):
            self.refused(self.prepare, "0.5.0")
        self.assertEqual((self.root / "changelog.d/thanks.md").read_text(),
                         "### Added\n\n- **Thanks.** A page that says thank you.\n")

    def test_append_keeps_thanks_written_by_hand(self):
        self.credited((13, "christhomas"))
        by_hand = "### Thanks to outside contributors\n\n- **Jo** drew the logo.\n"
        release.CHANGELOG.write_text(self.APPENDING.replace("### Fixed\n\n- **Two.** Second.\n",
                                                            "### Fixed\n\n- **Two.** Second.\n\n" + by_hand))
        self.tag_release()
        self.commit("test: a check (#13)")
        self.prepare(append=True)
        self.assertIn("- **Jo** drew the logo.", release.CHANGELOG.read_text())

    def test_append_finds_a_heading_with_a_tab_as_the_gathering_does(self):
        self.credited((13, "helper"))
        release.CHANGELOG.write_text(self.APPENDING.replace("## [0.4.0]", "##\t[0.4.0]"))
        self.tag_release()
        self.fragment("fix-x.md", "### Fixed\n\n- **Three.** Third.\n")
        self.commit("test: a check (#13)")
        self.prepare(append=True)
        section = release.CHANGELOG.read_text().split("## [0.3.0]")[0]
        self.assertIn("- **Three.** Third.", section)
        self.assertIn("- @helper: #13", section)

    def test_a_failed_gather_leaves_a_maintenance_fragment_written_by_hand(self):
        self.tag_release()
        self.fragment("maintenance.md", "### Maintenance\n\n- **By hand.** Kept.\n")
        self.fragment("broken.md", "No heading at all.\n")
        self.commit("test: a check (#13)")
        with contextlib.redirect_stderr(io.StringIO()):
            self.refused(self.prepare, "0.4.1")
        self.assertEqual((self.root / "changelog.d/maintenance.md").read_text(), "### Maintenance\n\n- **By hand.** Kept.\n")
        (self.root / "changelog.d/broken.md").unlink()
        self.prepare("0.4.1")
        section = release.CHANGELOG.read_text().split("## [0.4.0]")[0]
        self.assertIn("- **By hand.** Kept.", section)
        self.assertIn("- A check ([#13]", section)

    def test_a_fragment_git_would_not_delete_stops_the_gathering_before_it_writes(self):
        release.CHANGELOG.write_text(self.APPENDING)
        self.fragment("a-first.md", "### Fixed\n\n- **First.** One.\n")
        self.fragment("z-dirty.md", "### Fixed\n\n- **Dirty.** Two.\n")
        self.commit("start the release")
        self.tag_release()
        self.fragment("z-dirty.md", "### Fixed\n\n- **Dirty.** Edited, not committed.\n")
        changelog = release.CHANGELOG.read_text()
        with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
            self.refused(self.prepare, None, True)
        self.assertEqual(release.CHANGELOG.read_text(), changelog)
        self.assertTrue((self.root / "changelog.d/a-first.md").exists())
        self.assertEqual(self.git("status", "--porcelain", "--", "changelog.d"), "M changelog.d/z-dirty.md")
        self.assertEqual((self.root / "changelog.d/z-dirty.md").read_text(), "### Fixed\n\n- **Dirty.** Edited, not committed.\n")

    def test_a_section_with_a_tab_in_its_heading_is_printed(self):
        release.CHANGELOG.write_text(self.APPENDING.replace("## [0.4.0]", "##\t[0.4.0]"))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            release.command_section(argparse.Namespace(version="v0.4.0"))
        self.assertIn("- **One.** First.", out.getvalue())
        self.assertNotIn("Old.", out.getvalue())

    def test_an_unpaired_thanks_marker_is_refused_before_anything_changes(self):
        self.credited((13, "helper"))
        changelog = self.APPENDING.replace("### Fixed\n\n- **Two.** Second.\n",
                                           "### Fixed\n\n- **Two.** Second.\n\n" + release.THANKS_START +
                                           "\n### Maintenance\n\n- **Kept.** By hand.\n")
        release.CHANGELOG.write_text(changelog)
        self.tag_release()
        self.commit("test: a check (#13)")
        with contextlib.redirect_stderr(io.StringIO()):
            self.refused(self.prepare, None, True)
        self.assertEqual(release.CHANGELOG.read_text(), changelog)
        self.assertEqual(sorted(path.name for path in (self.root / "changelog.d").iterdir()), ["README.md"])

    def test_a_fragment_carrying_a_thanks_marker_is_refused_before_gathering(self):
        self.credited((13, "helper"))
        release.CHANGELOG.write_text(self.APPENDING)
        self.fragment("fix-x.md", "### Fixed\n\n- **Three.** Third.\n<!-- thanks:end -->\n")
        self.commit("test: a check (#13)")
        self.tag_release()
        changelog = release.CHANGELOG.read_bytes()
        with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
            message = self.refused(self.prepare, None, True)
        self.assertIn("fix-x.md", message)
        self.assertEqual(release.CHANGELOG.read_bytes(), changelog)
        self.assertTrue((self.root / "changelog.d/fix-x.md").exists())
        self.assertEqual(self.git("status", "--porcelain", "--", "changelog.d"), "")

    def test_a_marker_written_a_little_differently_is_still_a_marker(self):
        self.credited((13, "helper"))
        changelog = self.APPENDING.replace("### Fixed\n\n- **Two.** Second.\n",
                                           "### Fixed\n\n- **Two.** Second.\n\n" + release.THANKS_START +
                                           " \n### Maintenance\n\n- **Kept.** By hand.\n")
        release.CHANGELOG.write_text(changelog)
        self.fragment("fix-x.md", "### Fixed\n\n- **Three.** Third.\n")
        self.tag_release()
        self.commit("test: a check (#13)")
        with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
            self.refused(self.prepare, None, True)
        self.assertEqual(release.CHANGELOG.read_text(), changelog)
        self.assertTrue((self.root / "changelog.d/fix-x.md").exists())

    def test_a_failed_gather_leaves_a_crlf_changelog_byte_for_byte(self):
        release.CHANGELOG.write_bytes(self.APPENDING.replace("\n", "\r\n").encode())
        self.fragment("broken.md", "No heading at all.\n")
        self.tag_release()
        self.commit("test: a check (#13)")
        changelog = release.CHANGELOG.read_bytes()
        with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
            self.refused(self.prepare, None, True)
        self.assertEqual(release.CHANGELOG.read_bytes(), changelog)

    def test_section_and_readme_end_a_section_in_the_same_place(self):
        release.CHANGELOG.write_text(self.APPENDING.replace(
            "### Fixed\n\n- **Two.** Second.\n",
            "### Fixed\n\n- **Two.** Second.\n\n[guide]: https://example.com/guide\n\n- **Follow-up.** More.\n"))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            release.command_section(argparse.Namespace(version="0.4.0"))
        readme = dict(release.read_sections())["[0.4.0] — 2026-02-01"]
        self.assertIn("- **Follow-up.** More.", out.getvalue())
        self.assertEqual(out.getvalue().strip(), readme)
        self.assertNotIn("[0.4.0]: https://example.com", readme)
        self.assertNotIn("[0.4.0]: https://example.com", dict(release.read_sections())["[0.3.0] — 2026-01-01"])

    def test_an_approved_thanks_file_is_written_without_asking_github_again(self):
        gh = self.credited((20, "someone-else"))
        gh.fail("orgs/antimatter-studios/members")
        approved = self.root.parent / "approved-thanks.md"
        approved.write_text("### Thanks to outside contributors\n\nThank you:\n\n- @outside-helper: #20\n")
        self.addCleanup(approved.unlink, True)
        self.tag_release()
        self.fragment("feat-x.md", "### Added\n\n- **X.** Y.\n")
        self.commit("feat: x (#20)")
        with contextlib.redirect_stdout(io.StringIO()):
            release.command_prepare(argparse.Namespace(version="0.5.0", append=False, thanks_file=str(approved)))
        section = release.CHANGELOG.read_text().split("## [0.4.0]")[0]
        self.assertIn("- @outside-helper: #20", section)
        self.assertNotIn("someone-else", section)

    def test_a_thanks_file_that_is_not_a_thanks_block_is_refused_before_anything_changes(self):
        self.credited((20, "helper"))
        self.tag_release()
        self.fragment("feat-x.md", "### Added\n\n- **X.** Y.\n")
        self.commit("feat: x (#20)")
        changelog = release.CHANGELOG.read_bytes()
        wrong = self.root.parent / "wrong-thanks.md"
        self.addCleanup(wrong.unlink, True)
        for text in ("", "# A README\n\nSome words.\n", "### Thanks to outside contributors\n\nNo one listed.\n",
                     "### Thanks to outside contributors\n\n- @a: #1\n\n### Added\n\n- **Smuggled.** In.\n",
                     "### Thanks to outside contributors\n\n- @a: #1\n<!-- thanks:end -->\n"):
            wrong.write_text(text)
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.refused(release.command_prepare,
                             argparse.Namespace(version="0.5.0", append=False, thanks_file=str(wrong)))
            self.assertEqual(release.CHANGELOG.read_bytes(), changelog, text)
            self.assertTrue((self.root / "changelog.d/feat-x.md").exists(), text)

    def test_no_thanks_means_the_approved_list_thanked_no_one(self):
        gh = self.credited((20, "helper"))
        gh.fail("orgs/antimatter-studios/members")
        self.tag_release()
        self.fragment("feat-x.md", "### Added\n\n- **X.** Y.\n")
        self.commit("feat: x (#20)")
        with contextlib.redirect_stdout(io.StringIO()):
            release.command_prepare(argparse.Namespace(version="0.5.0", append=False, thanks_file=None, no_thanks=True))
        section = release.CHANGELOG.read_text().split("## [0.4.0]")[0]
        self.assertIn("- **X.** Y.", section)
        self.assertNotIn("Thanks to outside contributors", section)

    def test_append_does_not_list_a_maintenance_entry_twice(self):
        release.CHANGELOG.write_text(self.APPENDING)
        self.tag_release()
        self.commit("test: a check (#13)")
        self.prepare(append=True)
        self.commit("test: another check (#14)")
        self.prepare(append=True)
        self.commit("test: a third check (#15)")
        self.prepare(append=True)
        text = release.CHANGELOG.read_text()
        for number in (13, 14, 15):
            self.assertEqual(text.count(f"/pull/{number})"), 1, number)

    def test_the_license_list_is_written_after_the_version_is_set(self):
        self.fragment("a.md", "### Added\n\n- **A thing.** Yes.\n")
        self.prepare("0.5.0")
        self.assertEqual(release.source_version(), "0.5.0")
        self.assertEqual((self.root / "THIRD-PARTY-LICENSES.md").read_text(), "captainsalvage 0.5.0\n")

    def test_without_the_npm_packages_it_stops_before_changing_anything(self):
        self.fragment("a.md", "### Added\n\n- **A thing.** Yes.\n")
        (self.root / "node_modules").rmdir()
        before = release.CHANGELOG.read_text()
        self.assertIn("npm ci", self.refused(self.prepare, "0.5.0"))
        self.assertEqual(release.CHANGELOG.read_text(), before)
        self.assertEqual(release.source_version(), "0.4.0")
        self.assertTrue((self.root / "changelog.d/a.md").exists())

    def test_a_license_list_that_cannot_be_written_is_an_error(self):
        self.fragment("a.md", "### Added\n\n- **A thing.** Yes.\n")
        (self.root / "licenses.fail").write_text("")
        self.assertIn("licenses.py write failed", self.refused(self.prepare, "0.5.0"))

    def test_a_section_that_exists_is_refused_and_append_is_named(self):
        self.fragment("a.md", "### Added\n\n- **A thing.** Yes.\n")
        before = release.CHANGELOG.read_text()
        with self.assertRaises(SystemExit):
            self.prepare("0.4.0")
        self.assertEqual(release.CHANGELOG.read_text(), before)
        self.assertTrue((self.root / "changelog.d/a.md").exists())

    def section(self, version="0.4.0"):
        return next(body for heading, body in release.read_sections() if heading.startswith(f"[{version}]"))

    def test_append_adds_to_the_section_in_place_and_keeps_the_rest(self):
        release.CHANGELOG.write_text(self.APPENDING)
        self.fragment("a.md", "### Added\n\n- **Three.** Third.\n\n### Changed\n\n- **Four.** Fourth.\n")
        self.fragment("b.md", "### Fixed\n\n- **Five.** Fifth,\n  and it goes on.\n\n### Added\n\n- **Six.** Sixth.\n")
        self.prepare(append=True)
        self.assertEqual(self.section(), "\n".join([
            "### Added", "", "- **One.** First.", "", "- **Three.** Third.", "", "- **Six.** Sixth.", "",
            "### Changed", "", "- **Four.** Fourth.", "",
            "### Fixed", "", "- **Two.** Second.", "", "- **Five.** Fifth,", "  and it goes on.",
        ]))
        text = release.CHANGELOG.read_text()
        self.assertIn("## [0.4.0] — 2026-02-01", text)
        self.assertIn("## [0.3.0] — 2026-01-01\n\n- Old.", text)
        self.assertTrue(text.endswith("[Unreleased]: https://example.com/compare/v0.4.0...HEAD\n[0.4.0]: https://example.com/compare/v0.3.0...v0.4.0\n"))
        self.assertEqual(text.count("## [0.4.0]"), 1)
        self.assertEqual(sorted(path.name for path in (self.root / "changelog.d").iterdir()), ["README.md"])
        self.assertIn("### v0.4.0", release.README.read_text())
        self.assertEqual((self.root / "THIRD-PARTY-LICENSES.md").read_text(), "captainsalvage 0.4.0\n")

    def test_append_does_not_write_an_entry_the_section_already_has(self):
        release.CHANGELOG.write_text(self.APPENDING)
        # What a merge brings back: a fragment whose entry was gathered already, beside a new one.
        self.fragment("a.md", "### Added\n\n- **One.** First.\n\n- **Three.** Third.\n\n### Fixed\n\n- **Two.** Second.\n")
        self.prepare(append=True)
        text = release.CHANGELOG.read_text()
        self.assertEqual(text.count("- **One.** First."), 1)
        self.assertEqual(text.count("- **Two.** Second."), 1)
        self.assertEqual(text.count("- **Three.** Third."), 1)
        self.assertFalse((self.root / "changelog.d/a.md").exists())

    def test_append_keeps_crlf_and_skips_an_entry_from_an_lf_fragment(self):
        before = self.APPENDING.replace("\n", "\r\n").encode()
        release.CHANGELOG.write_bytes(before)
        self.fragment("a.md", "### Fixed\n\n- **Two.** Second.\n\n- **Three.** Third.\n")

        self.prepare(append=True)

        self.assertEqual(release.CHANGELOG.read_bytes(), before.replace(
            b"- **Two.** Second.\r\n", b"- **Two.** Second.\r\n\r\n- **Three.** Third.\r\n"))
        self.assertFalse((self.root / "changelog.d/a.md").exists())

    def test_append_merges_fixed_after_an_in_section_link_and_before_the_footer(self):
        before = self.APPENDING.replace("## [0.3.0] — 2026-01-01\n\n- Old.\n\n", "").replace(
            "### Fixed", "[guide]: https://example.com/guide\n\n### Fixed")
        release.CHANGELOG.write_text(before)
        self.fragment("a.md", "### Fixed\n\n- **Three.** Third.\n")

        self.prepare(append=True)

        self.assertEqual(release.CHANGELOG.read_text(), before.replace(
            "- **Two.** Second.\n", "- **Two.** Second.\n\n- **Three.** Third.\n"))
        self.assertFalse((self.root / "changelog.d/a.md").exists())

    def test_a_fragment_that_only_repeats_the_section_adds_nothing_and_no_empty_heading(self):
        release.CHANGELOG.write_text(self.APPENDING)
        self.fragment("a.md", "### Security\n\n- **One.** First.\n\n### Added\n\n- **One.** First.\n")
        self.prepare(append=True)
        self.assertNotIn("### Security", release.CHANGELOG.read_text())
        self.assertEqual(release.CHANGELOG.read_text().count("- **One.** First."), 1)

    def test_a_new_heading_lands_in_keep_a_changelog_order(self):
        release.CHANGELOG.write_text(self.APPENDING)
        self.fragment("a.md", "### Security\n\n- **S.** Safer.\n\n### Removed\n\n- **R.** Gone.\n\n### Tidying\n\n- **T.** Tidier.\n")
        self.prepare(append=True)
        headings = [line for line in self.section().splitlines() if line.startswith("### ")]
        self.assertEqual(headings, ["### Added", "### Removed", "### Fixed", "### Security", "### Tidying"])

    def test_append_twice_does_not_repeat_anything(self):
        release.CHANGELOG.write_text(self.APPENDING)
        self.fragment("a.md", "### Added\n\n- **Three.** Third.\n")
        self.prepare(append=True)
        once = release.CHANGELOG.read_text()
        with self.assertRaises(SystemExit):
            self.prepare(append=True)
        self.assertEqual(release.CHANGELOG.read_text(), once)
        self.fragment("a.md", "### Added\n\n- **Three.** Third.\n")
        self.prepare(append=True)
        self.assertEqual(release.CHANGELOG.read_text(), once)

    def test_append_needs_a_section_to_add_to(self):
        self.fragment("a.md", "### Added\n\n- **A thing.** Yes.\n")
        (self.root / "VERSION").write_text("0.9.0\n")
        before = release.CHANGELOG.read_text()
        with self.assertRaises(SystemExit):
            self.prepare(append=True)
        self.assertEqual(release.CHANGELOG.read_text(), before)
        self.assertTrue((self.root / "changelog.d/a.md").exists())

    def test_append_takes_the_release_the_version_file_names(self):
        release.CHANGELOG.write_text(self.APPENDING)
        (self.root / "VERSION").write_text("0.4.0\n")
        self.fragment("a.md", "### Added\n\n- **Three.** Third.\n")
        self.prepare(append=True)
        self.assertIn("**Three.**", self.section("0.4.0"))
        self.assertEqual(release.source_version(), "0.4.0")




FAKE_GH = """#!/usr/bin/env bash
# `gh api [--paginate] PATH[?QUERY]` prints $FAKE_API/PATH.json, / as _. No file is GitHub's 404; a .fail file, a 502.
[ "$1" = api ] || exit 2
shift
[ "$1" = --paginate ] && shift
f="$FAKE_API/$(printf '%s' "${1%%\\?*}" | tr / _)"
[ -f "$f.fail" ] && { echo "gh: Bad Gateway (HTTP 502)" >&2; exit 1; }
[ -f "$f.json" ] || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
cat "$f.json"
"""
PULLS = "repos/antimatter-studios/captainsalvage/pulls"


class FakeGitHub:
    """GitHub as files, answered by a stand-in `gh` on PATH, so release.gh_api itself is what is tested."""

    def start(self, case):
        folder = Path(tempfile.mkdtemp())
        case.addCleanup(shutil.rmtree, folder)
        self.api = folder / "api"
        self.api.mkdir()
        (folder / "gh").write_text(FAKE_GH)
        (folder / "gh").chmod(0o755)
        for name, value in (("PATH", f"{folder}:{os.environ['PATH']}"), ("FAKE_API", str(self.api))):
            case.addCleanup(os.environ.__setitem__, name, os.environ[name]) if name in os.environ else \
                case.addCleanup(os.environ.pop, name, None)
            os.environ[name] = value
        self.put("orgs/antimatter-studios/members", [{"login": "christhomas"}, {"login": "Member2"}])
        return self

    def file(self, path):
        return self.api / path.replace("/", "_")

    def put(self, path, value):
        Path(f"{self.file(path)}.json").write_text(json.dumps(value))

    def drop(self, path):
        Path(f"{self.file(path)}.json").unlink(missing_ok=True)

    def fail(self, path):
        Path(f"{self.file(path)}.fail").write_text("")

    def pull(self, number, author, body="", commits=(("christhomas", "c@example.com", "work"),)):
        self.put(f"{PULLS}/{number}", {"user": {"login": author}, "body": body, "commits": len(commits),
                                       "base": {"sha": f"b{number}"}, "head": {"sha": f"h{number}"}})
        self.put(f"{PULLS}/{number}/commits", [
            {"author": {"login": login} if login else None, "commit": {"author": {"email": email}, "message": message}}
            for login, email, message in commits
        ])


class Thanks(unittest.TestCase):
    """Outside contributors are thanked with the pull requests they worked on; members and bots are not."""

    def setUp(self):
        gh = self.gh = FakeGitHub().start(self)
        gh.pull(10, "christhomas")
        gh.pull(11, "outsider1", commits=(("outsider1", "o1@example.com", "theirs"),))
        gh.pull(12, "christhomas")
        gh.pull(13, "christhomas", "Continues #9 by @outsider3, rebased onto main.",
                (("outsider3", "o3@example.com", "carried over"),))
        gh.pull(9, "outsider3")
        gh.pull(14, "dependabot[bot]", commits=(("dependabot[bot]", "bot@example.com", "bump"),))
        gh.pull(15, "christhomas")
        gh.pull(16, "christhomas", commits=(("christhomas", "c@example.com", "work\n\nCo-authored-by: Five <o5@example.com>"),))
        gh.pull(17, "outsider5", commits=(("outsider5", "o5@example.com", "theirs"),))
        gh.put("repos/antimatter-studios/captainsalvage/issues/451", {"number": 451})

    def thanks(self, commits):
        return release.thanks_fragment(release.outside_contributors(commits))

    def quiet(self, commits):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            text = self.thanks(commits)
        return text, stderr.getvalue()

    def test_authors_co_authors_and_a_takeovers_original_author_are_thanked(self):
        commits = [
            ("feat: inside (#10)", ""),
            ("feat: from outside (#11)", ""),
            ("fix: helped (#12)", "Co-authored-by: Two <123+Outsider2@users.noreply.github.com>"),
            ("perf: carried over (#13)", ""),
            ("chore: bump (#14)", ""),
            ("fix: with a member (#15)", "Co-authored-by: M <7+member2@users.noreply.github.com>\n"
                                         "Co-authored-by: A Tool <noreply@example.com>"),
            ("feat: in a commit (#16)", ""),
            ("feat: their own (#17)", ""),
        ]
        text, warned = self.quiet(commits)
        self.assertEqual(text, textwrap.dedent("""\
            ### Thanks to outside contributors

            Thank you to the people outside the project for their work on these pull requests:

            - @outsider1: #11
            - @Outsider2: #12
            - @outsider3: #13 (continuing #9)
            - @outsider5: #16, #17
            """))
        self.assertEqual(warned, "")

    def test_members_and_bots_are_not_thanked(self):
        text = self.thanks([("feat: inside (#10)", ""), ("chore: bump (#14)", ""),
                            ("fix: m (#15)", "Co-authored-by: M <7+member2@users.noreply.github.com>")])
        self.assertEqual(text, "")

    def test_a_release_with_no_pull_request_asks_nothing(self):
        self.gh.fail("orgs/antimatter-studios/members")
        self.assertEqual(self.thanks([("pushed straight to main", "")]), "")

    def test_a_co_author_with_no_login_is_reported_and_not_credited(self):
        text, warned = self.quiet([("fix: helped (#12)", "Co-authored-by: Someone <who@example.com>")])
        self.assertEqual(text, "")
        self.assertIn("who@example.com", warned)

    def test_an_issue_credits_no_one_not_even_through_its_trailers(self):
        self.gh.pull(21, "christhomas", "Part of #451. Continues #451's design.")
        text, warned = self.quiet([
            ("fix: a part (#21)", ""),
            ("fix: pushed for an issue (#451)", "Co-authored-by: Six <6+outsider6@users.noreply.github.com>"),
        ])
        self.assertEqual(text, "")
        self.assertIn("#451 is an issue", warned)

    def test_a_number_that_is_neither_a_pull_request_nor_an_issue_stops_the_release(self):
        with self.assertRaises(SystemExit):
            self.quiet([("fix: gone (#98)", "Co-authored-by: Six <6+outsider6@users.noreply.github.com>")])

    def test_github_not_answering_stops_the_release(self):
        self.gh.fail(f"{PULLS}/11")
        with self.assertRaises(SystemExit):
            self.thanks([("feat: from outside (#11)", "")])

    def test_a_missing_member_list_stops_the_release(self):
        self.gh.drop("orgs/antimatter-studios/members")
        with self.assertRaises(SystemExit):
            self.thanks([("feat: inside (#10)", "")])

    def test_missing_commits_stop_the_release(self):
        self.gh.drop(f"{PULLS}/11/commits")
        with self.assertRaises(SystemExit):
            self.thanks([("feat: from outside (#11)", "")])

    def test_every_takeover_a_body_names_counts_past_an_issue_named_first(self):
        self.gh.pull(22, "christhomas", "Continues #10. Supersedes #11.")
        self.gh.pull(23, "christhomas", "Part of #451: continues #451, and takes over #9.")
        text, _ = self.quiet([("feat: two at once (#22)", ""), ("feat: after an issue (#23)", "")])
        self.assertIn("- @outsider1: #22 (continuing #10, #11)\n", text)
        self.assertIn("- @outsider3: #23 (continuing #9)\n", text)

    def test_one_person_spelt_two_ways_is_one_row_in_githubs_spelling(self):
        self.gh.pull(24, "Same", commits=(("Same", "s@example.com", "mine"),))
        text, _ = self.quiet([
            ("feat: mine (#24)", "Co-authored-by: S <8+same@users.noreply.github.com>"),
            ("fix: helped again (#12)", "Co-authored-by: S <8+SAME@users.noreply.github.com>"),
        ])
        rows = [line for line in text.splitlines() if line.lower().startswith("- @same:")]
        self.assertEqual(rows, ["- @Same: #12, #24"])

    def test_a_pull_request_of_more_than_250_commits_is_read_whole(self):
        def mine(n):
            return {"sha": f"c{n}", "author": {"login": "christhomas"},
                    "commit": {"author": {"email": "c@example.com"}, "message": "work"}}
        late = {"sha": "c250", "author": {"login": "outsider7"},
                "commit": {"author": {"email": "o7@example.com"}, "message": "late"}}
        listed = [mine(n) for n in range(250)]
        self.gh.pull(25, "christhomas")
        self.gh.put(f"{PULLS}/25", {"user": {"login": "christhomas"}, "body": "", "commits": 251,
                                    "base": {"sha": "b25"}, "head": {"sha": "c250"}})
        self.gh.put(f"{PULLS}/25/commits", listed)
        compare = "repos/antimatter-studios/captainsalvage/compare/b25...c250"
        self.gh.put(compare, {"total_commits": 251, "commits": listed + [late]})
        self.assertIn("- @outsider7: #25", self.thanks([("feat: a long one (#25)", "")]))
        wrong = {
            "short of its total": {"total_commits": 400, "commits": [mine(n) for n in range(300)]},
            "one unrelated commit": {"total_commits": 1, "commits": [late]},
            "other first commits": {"total_commits": 251, "commits": [dict(c, sha="x" + c["sha"]) for c in listed] + [late]},
            "more than the pull request": {"total_commits": 252, "commits": listed + [late, dict(late, sha="c251")]},
        }
        for name, answer in wrong.items():
            self.gh.put(compare, answer)
            with self.assertRaises(SystemExit, msg=name):
                self.quiet([("feat: a long one (#25)", "")])

    def test_a_list_shorter_than_the_reported_count_stops_the_release(self):
        self.gh.pull(27, "christhomas")
        work = {"sha": "c", "author": {"login": "christhomas"}, "commit": {"author": {"email": "c@example.com"}, "message": "w"}}
        self.gh.put(f"{PULLS}/27", {"user": {"login": "christhomas"}, "body": "", "commits": 251,
                                    "base": {"sha": "b27"}, "head": {"sha": "c250"}})
        self.gh.put(f"{PULLS}/27/commits", [dict(work, sha=f"c{n}") for n in range(249)])
        with self.assertRaises(SystemExit):
            self.quiet([("feat: changing (#27)", "")])

    def test_a_takeover_phrase_may_break_between_its_words(self):
        self.gh.pull(28, "christhomas", "This one takes\n  over #11, and carries\ton #9.")
        text, _ = self.quiet([("feat: phrases (#28)", "")])
        self.assertIn("- @outsider1: #28 (continuing #11, #9)\n", text)

    def test_skip_leaves_the_thanks_out_without_asking(self):
        os.environ["CHANGELOG_CONTRIBUTORS"] = "skip"
        self.addCleanup(os.environ.pop, "CHANGELOG_CONTRIBUTORS", None)
        self.gh.fail("orgs/antimatter-studios/members")
        self.assertIsNone(release.release_thanks(None))

    def test_a_handle_in_a_credit_row_is_not_retired_vocabulary(self):
        text = "### Thanks to outside contributors\n\nThank you:\n\n- @canvas-friend: #12\n"
        self.assertEqual(release.vocabulary_findings(text, "x"), [])
        self.assertEqual(len(release.vocabulary_findings("### Added\n\n- @canvas-friend made a canvas.\n", "x")), 1)


if __name__ == "__main__":
    unittest.main()
