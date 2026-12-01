#!/usr/bin/env python3
"""Put a built Captain Salvage.app in private storage, never on GitHub.

    upload-build.py package --app APP --out DIR --commit SHA (--tag TAG | --pr NUMBER)
    upload-build.py upload DIR

`package` writes the app's zip, SHA256SUMS and manifest.json into DIR. It needs no credentials.

`upload` copies those three to <bucket>/<prefix>/, where the prefix is <tag>/<commit> or
pr/<number>/<commit>. It reads S3_ACCESS_KEY_ID, S3_SECRET_ACCESS_KEY and S3_ENDPOINT, and
S3_BUCKET and S3_REGION when they differ from the defaults. With neither key set it uploads
nothing, says so, and succeeds. It uses the AWS command line tool.
"""
import argparse
import datetime
import hashlib
import json
import os
import plistlib
import shutil
import struct
import subprocess
import sys
from pathlib import Path

import release

BUCKET = "captainsalvage-builds"
REGION = "garage"
SUMS = "SHA256SUMS"
MANIFEST = "manifest.json"
CPUS = {0x01000007: "x86_64", 0x0100000C: "arm64"}


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for block in iter(lambda: file.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def architecture(executable):
    """arm64, x86_64 or universal, from the executable's Mach-O header."""
    with open(executable, "rb") as file:
        header = file.read(8)
    if len(header) == 8:
        if header[:4] == bytes.fromhex("cafebabe"):
            return "universal"
        if header[:4] == bytes.fromhex("cffaedfe"):
            cpu = struct.unpack("<I", header[4:])[0]
            if cpu in CPUS:
                return CPUS[cpu]
    raise SystemExit(f"upload-build: {executable} is not a macOS executable for arm64 or x86_64")


def said(*command, required=True):
    """The first line a tool prints about itself."""
    try:
        lines = subprocess.run(command, check=True, capture_output=True, text=True).stdout.splitlines()
    except (OSError, subprocess.CalledProcessError) as error:
        if required:
            raise SystemExit(f"upload-build: `{' '.join(command)}` failed: {error}")
        return None
    return lines[0].strip() if lines else None


def prefix_for(tag, pull_request, commit):
    if len(commit) != 40 or any(c not in "0123456789abcdef" for c in commit):
        raise SystemExit(f"upload-build: {commit!r} is not a full commit hash")
    if pull_request is not None:
        if pull_request < 1:
            raise SystemExit(f"upload-build: {pull_request} is not a pull request number")
        return f"pr/{pull_request}/{commit}"
    try:
        release.tag_kind(tag)
    except ValueError as error:
        raise SystemExit(f"upload-build: {error}")
    return f"{tag}/{commit}"


def package(args):
    app = Path(args.app)
    prefix = prefix_for(args.tag, args.pr, args.commit)
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    arch = architecture(app / "Contents/MacOS" / info["CFBundleExecutable"])
    out = Path(args.out)
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    archive = out / f"{app.stem}-{arch}.app.zip"
    # ditto keeps the links, permissions and signature a Mac needs to open what comes out.
    subprocess.run(["ditto", "-c", "-k", "--keepParent", str(app), str(archive)], check=True)
    digest = sha256(archive)
    (out / SUMS).write_text(f"{digest}  {archive.name}\n")
    manifest = {
        "commit": args.commit,
        "tag": args.tag,
        "pull_request": args.pr,
        "version": info["CFBundleShortVersionString"],
        "arch": arch,
        "built_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "toolchain": {
            "rustc": said("rustc", "--version"),
            "cargo": said("cargo", "--version"),
            "node": said("node", "--version"),
            # Absent with the command line tools alone, which can still build the app.
            "xcode": said("xcodebuild", "-version", required=False),
        },
        "sdk_version": said("xcrun", "--sdk", "macosx", "--show-sdk-version"),
        "prefix": prefix,
        "files": [{"name": archive.name, "size": archive.stat().st_size, "sha256": digest}],
    }
    (out / MANIFEST).write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"Packaged {archive} for {prefix}")


def report(line):
    print(line)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as file:
            file.write(line.removeprefix("::notice title=Build not uploaded::") + "\n")


def upload(args):
    env = os.environ
    key, secret = env.get("S3_ACCESS_KEY_ID", ""), env.get("S3_SECRET_ACCESS_KEY", "")
    if not key and not secret:
        report("::notice title=Build not uploaded::The secrets S3_ACCESS_KEY_ID and S3_SECRET_ACCESS_KEY "
               "are not set, so this build was not uploaded to private storage.")
        return
    endpoint = env.get("S3_ENDPOINT", "")
    missing = [name for name, value in (("S3_ACCESS_KEY_ID", key), ("S3_SECRET_ACCESS_KEY", secret),
                                        ("S3_ENDPOINT", endpoint)) if not value]
    if missing:
        raise SystemExit(f"upload-build: private storage is only partly set up: {', '.join(missing)} missing")
    if not shutil.which("aws"):
        raise SystemExit("upload-build: the AWS command line tool, `aws`, is not installed")
    directory = Path(args.directory)
    manifest = json.loads((directory / MANIFEST).read_text())
    for file in manifest["files"]:
        if sha256(directory / file["name"]) != file["sha256"]:
            raise SystemExit(f"upload-build: {file['name']} changed after it was packaged")
    child = {name: value for name, value in env.items() if not name.startswith("AWS_")}
    child.update(
        AWS_ACCESS_KEY_ID=key,
        AWS_SECRET_ACCESS_KEY=secret,
        AWS_DEFAULT_REGION=env.get("S3_REGION") or REGION,
        AWS_EC2_METADATA_DISABLED="true",
        # Newer AWS tools add checksums that S3-compatible stores may refuse.
        AWS_REQUEST_CHECKSUM_CALCULATION="when_required",
        AWS_RESPONSE_CHECKSUM_VALIDATION="when_required",
    )
    bucket = env.get("S3_BUCKET") or BUCKET
    # The manifest goes last: a folder that holds one holds the whole build.
    for name in [file["name"] for file in manifest["files"]] + [SUMS, MANIFEST]:
        target = f"s3://{bucket}/{manifest['prefix']}/{name}"
        subprocess.run(["aws", "s3", "cp", str(directory / name), target, "--endpoint-url", endpoint,
                        "--only-show-errors"], env=child, check=True)
        print(f"Uploaded {target}")
    report(f"Uploaded the build to private storage under `{manifest['prefix']}/`.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    packaging = commands.add_parser("package")
    packaging.add_argument("--app", required=True)
    packaging.add_argument("--out", required=True)
    packaging.add_argument("--commit", required=True)
    which = packaging.add_mutually_exclusive_group(required=True)
    which.add_argument("--tag")
    which.add_argument("--pr", type=int)
    packaging.set_defaults(run=package)
    uploading = commands.add_parser("upload")
    uploading.add_argument("directory")
    uploading.set_defaults(run=upload)
    args = parser.parse_args(argv)
    args.run(args)


if __name__ == "__main__":
    sys.exit(main())
