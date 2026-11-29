#!/usr/bin/env python3
"""Write the macOS bundle metadata and resources described by the Tauri config."""
import json
import plistlib
import shutil
import sys
from pathlib import Path


def prepare_bundle(stage, executable, minimum_version):
    tauri = Path("src-tauri")
    config = json.loads((tauri / "tauri.conf.json").read_text())
    app = stage / f"{config['productName']}.app"
    contents = app / "Contents"
    resources = contents / "Resources"
    (contents / "MacOS").mkdir(parents=True)
    resources.mkdir()
    icon = tauri / next(path for path in config["bundle"]["icon"] if path.endswith(".icns"))
    shutil.copyfile(icon, resources / icon.name)
    for source, destination in config["bundle"]["resources"].items():
        target = resources / destination
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(tauri / source, target)

    info = plistlib.loads((tauri / "Info.plist").read_bytes())
    info.update(
        CFBundleDevelopmentRegion="en",
        CFBundleDisplayName=config["productName"],
        CFBundleExecutable=executable,
        CFBundleIconFile=icon.name,
        CFBundleIdentifier=config["identifier"],
        CFBundleInfoDictionaryVersion="6.0",
        CFBundleName=config["productName"],
        CFBundlePackageType="APPL",
        CFBundleShortVersionString=config["version"],
        CFBundleVersion=config["version"],
        LSMinimumSystemVersion=minimum_version,
        NSHighResolutionCapable=True,
    )
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    return app


if __name__ == "__main__":
    print(prepare_bundle(Path(sys.argv[1]), sys.argv[2], sys.argv[3]))
