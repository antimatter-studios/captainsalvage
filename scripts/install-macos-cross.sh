#!/usr/bin/env bash
# Install the pinned macOS cross toolchain into a per-user cache.
set -euo pipefail

cd "$(dirname "$0")/.."
[[ $(uname -s) == Linux ]] || { echo "This toolchain is for Linux hosts." >&2; exit 1; }
case $(uname -m) in
    x86_64|aarch64) host=$(uname -m) ;;
    *) echo "Supported Linux hosts are x86_64 and aarch64." >&2; exit 1 ;;
esac

sdk_version=14.5
zig_version=0.15.2
zigbuild_version=0.24.1
codesign_version=0.29.0
sdk_archive="MacOSX$sdk_version.sdk.tar.xz"
sdk_repo=https://git.antimatter-studios.com/antimatter-studios/macosx-sdks-archive
cache="${XDG_CACHE_HOME:-$HOME/.cache}/captainsalvage/macos-cross"
toolchain="$cache/$host-sdk$sdk_version-zig$zig_version-zigbuild$zigbuild_version-codesign$codesign_version"

# Stdout is reserved for the toolchain path so the build can reuse it directly.
install_toolchain() (
    mkdir -p "$cache"
    flock 9
    if [[ -f "$toolchain/.installed" ]]; then
        exit
    fi
    scratch=$(mktemp -d "$cache/.install.XXXXXX")
    trap 'rm -rf -- "$scratch"' EXIT
    mkdir "$scratch/tools" "$scratch/tools/bin"
    cd "$scratch"

    # The mirror is private. Reuse Git's credential helper without putting credentials
    # in the command line, download URLs, logs, or the installed toolchain.
    sdk_download() {
        if ! { printf 'url=%s.git\n\n' "$sdk_repo" |
            GIT_TERMINAL_PROMPT=0 git credential fill 2>/dev/null || true; } |
            python3 -c 'import json, sys
fields = dict(line.rstrip("\n").split("=", 1) for line in sys.stdin if "=" in line)
if fields.get("username") and fields.get("password"):
    print("user = " + json.dumps(fields["username"] + ":" + fields["password"]))' |
            curl --config - --fail --silent --show-error --location --retry 2 \
                --output "$1" "$sdk_repo/releases/download/$sdk_version/$1"; then
            echo "SDK download failed. Configure git credentials with read access to $sdk_repo." >&2
            return 1
        fi
    }

    download() {
        curl --fail --silent --show-error --location --retry 2 --output "$2" "$1"
    }

    echo "Installing macOS SDK $sdk_version and Zig $zig_version"
    sdk_download sha256sum.txt
    # Also pin the archive digest, so replacing both release assets cannot change the SDK.
    sdk_checksum=6e146275d19f027faa2e8354da5e0267513abf013b8f16ad65a231653a2b1c5d
    expected=$(awk -v name="$sdk_archive" '$2 == name {print $1}' sha256sum.txt)
    [[ "$expected" == "$sdk_checksum" ]] || { echo "Unexpected SDK checksum." >&2; exit 1; }
    sdk_download "$sdk_archive"
    printf '%s  %s\n' "$expected" "$sdk_archive" | sha256sum --check
    tar -xJf "$sdk_archive" -C tools
    sdk="tools/MacOSX$sdk_version.sdk"
    frameworks="$sdk/System/Library/Frameworks"
    for header in "$sdk/usr/include/TargetConditionals.h" \
        "$frameworks/AppKit.framework/Headers/AppKit.h" \
        "$frameworks/Foundation.framework/Headers/Foundation.h" \
        "$frameworks/WebKit.framework/Headers/WebKit.h"; do
        [[ -f "$header" ]] || { echo "The SDK is missing $header." >&2; exit 1; }
    done

    case "$host" in
        x86_64)
            zig_checksum=02aa270f183da276e5b5920b1dac44a63f1a49e55050ebde3aecc9eb82f93239
            zigbuild_checksum=32581c8e13f27a807bb244aaaac870522f5b51263c766cf77b1a99771ce9fa5c
            codesign_checksum=dbe85cedd8ee4217b64e9a0e4c2aef92ab8bcaaa41f20bde99781ff02e600002
            ;;
        aarch64)
            zig_checksum=958ed7d1e00d0ea76590d27666efbf7a932281b3d7ba0c6b01b0ff26498f667f
            zigbuild_checksum=70bb4c9cc71a6d16211b9079996e3cd588671053312adeff4d043499ed887601
            codesign_checksum=4af92c87ddf52f5f2d1258a3b4e56c7dcb8f1b2468df744976c5f139e031961f
            ;;
    esac
    zig="zig-$host-linux-$zig_version"
    zigbuild="cargo-zigbuild-$host-unknown-linux-gnu"
    codesign="apple-codesign-$codesign_version-$host-unknown-linux-musl"
    download "https://ziglang.org/download/$zig_version/$zig.tar.xz" "$zig.tar.xz"
    download "https://github.com/rust-cross/cargo-zigbuild/releases/download/v$zigbuild_version/$zigbuild.tar.xz" "$zigbuild.tar.xz"
    download "https://github.com/indygreg/apple-platform-rs/releases/download/apple-codesign/$codesign_version/$codesign.tar.gz" "$codesign.tar.gz"
    printf '%s  %s\n' "$zig_checksum" "$zig.tar.xz" "$zigbuild_checksum" "$zigbuild.tar.xz" \
        "$codesign_checksum" "$codesign.tar.gz" | sha256sum --check
    tar -xJf "$zig.tar.xz" -C tools
    tar -xJf "$zigbuild.tar.xz"
    tar -xzf "$codesign.tar.gz"
    ln -s "../$zig/zig" tools/bin/zig
    install "$zigbuild/cargo-zigbuild" "$codesign/rcodesign" tools/bin/
    tools/bin/zig version
    tools/bin/cargo-zigbuild --version
    tools/bin/rcodesign --version
    touch tools/.installed
    mv -T tools "$toolchain"
) 9>"$cache.lock" >&2

mkdir -p "$(dirname "$cache")"
install_toolchain
rustup target add aarch64-apple-darwin x86_64-apple-darwin >&2
printf '%s\n' "$toolchain"
