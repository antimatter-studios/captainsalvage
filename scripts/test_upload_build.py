#!/usr/bin/env python3
"""Tests for upload-build.py and the workflows that run it. Needs no network: the Mac's tools and
`aws` are stand-ins."""

import contextlib
import importlib.util
import io
import json
import os
import re
import struct
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location("upload_build", SCRIPTS / "upload-build.py")
upload_build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(upload_build)

COMMIT = "0123456789abcdef0123456789abcdef01234567"
ARM64 = bytes.fromhex("cffaedfe") + struct.pack("<I", 0x0100000C)
INTEL = bytes.fromhex("cffaedfe") + struct.pack("<I", 0x01000007)
UNIVERSAL = bytes.fromhex("cafebabe") + struct.pack(">I", 2)


class Sandbox(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.tool("ditto", 'cp "$4/Contents/MacOS/captain-salvage" "$5"')
        self.tool("rustc", "echo rustc 1.95.0")
        self.tool("cargo", "echo cargo 1.95.0")
        self.tool("node", "echo v22.0.0")
        self.tool("xcodebuild", "echo Xcode 26.0")
        self.tool("xcrun", "echo 26.0")
        # Records what it was asked, and the credentials it was given.
        self.tool("aws", f'echo "$*" >> "{self.root}/calls"; env | grep "^AWS_" | sort > "{self.root}/aws-env"')
        self.environment = {"PATH": f"{self.bin}:/usr/bin:/bin", "HOME": str(self.root)}

    def tool(self, name, script):
        path = self.bin / name
        path.write_text(f"#!/bin/sh\n{script}\n")
        path.chmod(0o755)

    def app(self, header=ARM64):
        app = self.root / "Captain Salvage.app"
        (app / "Contents/MacOS").mkdir(parents=True, exist_ok=True)
        (app / "Contents/MacOS/captain-salvage").write_bytes(header + b"program")
        (app / "Contents/Info.plist").write_text(textwrap.dedent("""\
            <?xml version="1.0" encoding="UTF-8"?>
            <plist version="1.0"><dict>
            <key>CFBundleExecutable</key><string>captain-salvage</string>
            <key>CFBundleShortVersionString</key><string>0.4.0-rc1</string>
            </dict></plist>
            """))
        return app

    def run_tool(self, *argv, **extra):
        output = io.StringIO()
        with mock.patch.dict(os.environ, {**self.environment, **extra}, clear=True), contextlib.redirect_stdout(output):
            upload_build.main([str(a) for a in argv])
        return output.getvalue()

    def packaged(self, *which, header=ARM64):
        which = which or ("--tag", "v0.4.0-rc1")
        self.run_tool("package", "--app", self.app(header), "--out", self.root / "out", "--commit", COMMIT, *which)
        return self.root / "out"

    def calls(self):
        path = self.root / "calls"
        return path.read_text().splitlines() if path.exists() else []


class Package(Sandbox):
    def test_a_tagged_build_has_its_zip_checksum_and_manifest(self):
        out = self.packaged()
        name = "Captain Salvage-arm64.app.zip"
        self.assertEqual(sorted(p.name for p in out.iterdir()), [name, "SHA256SUMS", "manifest.json"])
        checked = subprocess.run(["sha256sum", "-c", "SHA256SUMS"] if sys.platform != "darwin" else
                                 ["shasum", "-a", "256", "-c", "SHA256SUMS"], cwd=out, capture_output=True, text=True)
        self.assertEqual(checked.returncode, 0, checked.stdout + checked.stderr)
        manifest = json.loads((out / "manifest.json").read_text())
        self.assertEqual(manifest["commit"], COMMIT)
        self.assertEqual(manifest["tag"], "v0.4.0-rc1")
        self.assertIsNone(manifest["pull_request"])
        self.assertEqual(manifest["version"], "0.4.0-rc1")
        self.assertEqual(manifest["prefix"], f"v0.4.0-rc1/{COMMIT}")
        self.assertEqual(manifest["sdk_version"], "26.0")
        self.assertEqual(manifest["toolchain"]["rustc"], "rustc 1.95.0")
        self.assertRegex(manifest["built_at"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertEqual(manifest["files"][0]["name"], name)

    def test_a_pull_request_build_goes_under_pr(self):
        manifest = json.loads((self.packaged("--pr", "12") / "manifest.json").read_text())
        self.assertEqual(manifest["prefix"], f"pr/12/{COMMIT}")
        self.assertIsNone(manifest["tag"])

    def test_the_zip_is_named_for_the_architecture(self):
        for header, arch in ((INTEL, "x86_64"), (UNIVERSAL, "universal")):
            out = self.packaged(header=header)
            self.assertTrue((out / f"Captain Salvage-{arch}.app.zip").is_file(), arch)

    def test_something_that_is_not_a_mac_program_is_refused(self):
        with self.assertRaisesRegex(SystemExit, "not a macOS executable"):
            self.packaged(header=b"\x7fELF\x02\x01\x01\x00")

    def test_a_name_that_is_no_release_tag_is_refused(self):
        with self.assertRaisesRegex(SystemExit, "not a release tag"):
            self.packaged("--tag", "v0.4.0-RC1")

    def test_a_short_commit_is_refused(self):
        with self.assertRaisesRegex(SystemExit, "not a full commit hash"):
            self.run_tool("package", "--app", self.app(), "--out", self.root / "out", "--commit", "abc123", "--pr", "1")

    def test_xcode_may_be_missing_but_the_sdk_may_not(self):
        self.tool("xcodebuild", "exit 1")
        self.assertIsNone(json.loads((self.packaged() / "manifest.json").read_text())["toolchain"]["xcode"])
        self.tool("xcrun", "exit 1")
        with self.assertRaisesRegex(SystemExit, "xcrun"):
            self.packaged()


class Upload(Sandbox):
    KEYS = {"S3_ACCESS_KEY_ID": "id-for-the-test", "S3_SECRET_ACCESS_KEY": "secret-for-the-test",
            "S3_ENDPOINT": "https://storage.invalid"}

    def test_without_the_secrets_nothing_is_uploaded_and_it_says_so(self):
        summary = self.root / "summary"
        said = self.run_tool("upload", self.packaged(), S3_ACCESS_KEY_ID="", S3_SECRET_ACCESS_KEY="",
                             GITHUB_STEP_SUMMARY=str(summary))
        self.assertIn("::notice title=Build not uploaded::", said)
        self.assertIn("S3_ACCESS_KEY_ID", summary.read_text())
        self.assertEqual(self.calls(), [])

    def test_a_partly_set_up_storage_fails(self):
        out = self.packaged()
        for gone in self.KEYS:
            with self.assertRaisesRegex(SystemExit, gone):
                self.run_tool("upload", out, **{**self.KEYS, gone: ""})
        self.assertEqual(self.calls(), [])

    def test_the_three_files_go_under_the_prefix_manifest_last(self):
        out = self.packaged()
        said = self.run_tool("upload", out, **self.KEYS)
        folder = f"s3://captainsalvage-builds/v0.4.0-rc1/{COMMIT}"
        self.assertEqual(self.calls(), [
            f"s3 cp {out}/{name} {folder}/{name} --endpoint-url https://storage.invalid --only-show-errors"
            for name in ("Captain Salvage-arm64.app.zip", "SHA256SUMS", "manifest.json")])
        self.assertNotIn("secret-for-the-test", said)
        self.assertNotIn("id-for-the-test", said)

    def test_the_tool_gets_only_this_key(self):
        self.run_tool("upload", self.packaged(), **self.KEYS, AWS_PROFILE="someone-else", AWS_SESSION_TOKEN="stale")
        given = (self.root / "aws-env").read_text()
        self.assertIn("AWS_ACCESS_KEY_ID=id-for-the-test\n", given)
        self.assertIn("AWS_DEFAULT_REGION=garage\n", given)
        self.assertNotIn("AWS_PROFILE", given)
        self.assertNotIn("AWS_SESSION_TOKEN", given)

    def test_the_bucket_and_region_can_be_changed(self):
        self.run_tool("upload", self.packaged(), **self.KEYS, S3_BUCKET="elsewhere", S3_REGION="north")
        self.assertIn("s3://elsewhere/", self.calls()[0])
        self.assertIn("AWS_DEFAULT_REGION=north\n", (self.root / "aws-env").read_text())

    def test_a_zip_that_changed_after_packaging_is_not_uploaded(self):
        out = self.packaged()
        (out / "Captain Salvage-arm64.app.zip").write_bytes(b"something else")
        with self.assertRaisesRegex(SystemExit, "changed after it was packaged"):
            self.run_tool("upload", out, **self.KEYS)
        self.assertEqual(self.calls(), [])

    def test_a_refused_upload_fails_and_leaves_no_manifest_behind(self):
        out = self.packaged()
        self.tool("aws", f'echo "$*" >> "{self.root}/calls"; exit 1')
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_tool("upload", out, **self.KEYS)
        self.assertEqual(len(self.calls()), 1)


class Workflows(unittest.TestCase):
    """Builds stay private: only the upload steps hold the key, and nothing puts a build on GitHub."""

    DIRECTORY = SCRIPTS.parent / ".github/workflows"

    def text(self, name):
        return (self.DIRECTORY / name).read_text()

    @staticmethod
    def steps(text):
        return re.split(r"(?m)^      - ", text)[1:]

    def test_only_the_upload_steps_hold_the_key(self):
        holders = []
        for path in sorted(self.DIRECTORY.glob("*.yml")):
            text = path.read_text()
            steps = [step for step in self.steps(text) if "secrets.S3_" in step]
            self.assertEqual(sum(s.count("secrets.S3_") for s in steps), text.count("secrets.S3_"), path.name)
            for step in steps:
                self.assertIn("python3 scripts/upload-build.py upload", step)
                holders.append(path.name)
        self.assertEqual(holders, ["build.yml", "release.yml"])

    def test_no_workflow_puts_a_build_on_github(self):
        for path in self.DIRECTORY.glob("*.yml"):
            text = "\n".join(line for line in path.read_text().splitlines() if not line.lstrip().startswith("#"))
            self.assertNotIn("pull_request_target", text, path.name)
            self.assertNotIn("gh release upload", text, path.name)
            if path.name in ("build.yml", "release.yml"):
                self.assertNotIn("upload-artifact", text, path.name)
        publish = self.text("release.yml").split('gh release create "$GITHUB_REF_NAME"', 1)[1]
        self.assertNotIn(".zip", publish)

    def test_candidates_start_the_build_and_releases_do_not(self):
        text = self.text("build.yml")
        self.assertIn('    tags:\n      - "v*.*.*-rc[1-9]*"\n', text)
        self.assertIn("scripts/tag-kind \"$GITHUB_REF_NAME\"", text)

    def test_pull_requests_build_only_when_labelled_and_from_this_repository(self):
        text = self.text("build.yml")
        conditions = re.findall(r"(?ms)^    if: >-\n(.*?)^    [a-z-]+:", text)
        self.assertEqual(len(conditions), 2, "the gate and the build")
        self.assertEqual(conditions[0], conditions[1])
        self.assertIn("contains(github.event.pull_request.labels.*.name, 'build')", conditions[0])
        self.assertIn("github.event.pull_request.head.repo.full_name == github.repository", conditions[0])

    def test_releases_upload_only_for_a_pushed_tag(self):
        step = next(s for s in self.steps(self.text("release.yml")) if "upload-build.py upload" in s)
        self.assertIn("if: github.event_name == 'push'", step)


if __name__ == "__main__":
    unittest.main()
