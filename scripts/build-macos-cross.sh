#!/usr/bin/env bash
# Build a macOS app on Linux, or run a command with the commit hook's cross environment.
#
# It runs inside the build container (docker/macos-cross, through scripts/macos-container.sh), which
# holds the pinned Rust, Zig, cargo-zigbuild, rcodesign and llvm-lipo, with the SDK mounted. Called
# on the host, it starts itself there; the host needs only a container runtime and git.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
arguments=( "$@" )
mode=${1:-arm64}
case "$mode" in
    arm64|universal)
        [[ $# -le 1 ]] || { echo "Usage: $0 [arm64|universal]" >&2; exit 2; }
        ;;
    exec)
        shift
        [[ $# -gt 0 ]] || { echo "Usage: $0 exec command [args...]" >&2; exit 2; }
        ;;
    *) echo "Usage: $0 [arm64|universal|exec command [args...]]" >&2; exit 2 ;;
esac

if [[ "${CAPTAINSALVAGE_MACOS_CONTAINER:-}" != 1 ]]; then
    # The agents that word a changelog fragment are the committer's own tools and stay on the host:
    # write the fragment here, and the hook in the container finds it and leaves it alone.
    if [[ "$mode" == exec && "${1:-}" == git && "${2:-}" == commit ]]; then
        fragment_hook="$(git rev-parse --git-path hooks)/pre-commit.d/zz-changelog-fragment.sh"
        if [[ -x "$fragment_hook" ]]; then
            "$fragment_hook"
        fi
    fi
    exec "$root/scripts/macos-container.sh" run "$root/scripts/build-macos-cross.sh" "${arguments[@]}"
fi
[[ -n "${SDKROOT:-}" && -d "$SDKROOT" ]] || { echo "No macOS SDK at SDKROOT." >&2; exit 1; }
export MACOSX_DEPLOYMENT_TARGET=12.0
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

arm=aarch64-apple-darwin
intel=x86_64-apple-darwin

if [[ "$mode" == exec ]]; then
    # The installed hook calls plain Cargo. Use the Zig driver that cargo-zigbuild
    # uses for release builds, without changing the compiler for host build scripts.
    export CARGO_BUILD_TARGET="$arm"
    export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="$root/scripts/macos-zig-linker.sh"
    export CC_aarch64_apple_darwin="$CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER"
    export CXX_aarch64_apple_darwin="cargo-zigbuild zig c++ -- -target aarch64-macos.$MACOSX_DEPLOYMENT_TARGET"
    export AR_aarch64_apple_darwin="zig ar"
    exec "$@"
fi

if [[ "$mode" == universal ]]; then
    lipo=$(command -v llvm-lipo) || { echo "The build container has no llvm-lipo." >&2; exit 1; }
fi

# Both variants share the frontend and per-architecture Cargo output.
mkdir -p target
exec 9>target/.macos-cross.lock
flock 9
npm ci
npm run build

targets=( --target "$arm" )
if [[ "$mode" == universal ]]; then
    targets+=( --target "$intel" )
fi

# Use the embedded frontend, as the native Tauri CLI does. Set Tauri's minimum
# too, because its build script passes that setting to rustc for the app crate.
export TAURI_CONFIG="{\"bundle\":{\"macOS\":{\"minimumSystemVersion\":\"$MACOSX_DEPLOYMENT_TARGET\"}}}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"
cargo zigbuild --locked --release -p captain-salvage --features tauri/custom-protocol "${targets[@]}"

output="$CARGO_TARGET_DIR/macos-cross/$mode"
mkdir -p "$output"
stage=$(mktemp -d "$output/.bundle.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT

binary=captain-salvage
app=$(python3 scripts/bundle-macos-cross.py "$stage" "$binary" "$MACOSX_DEPLOYMENT_TARGET")
executable="$app/Contents/MacOS/$binary"
if [[ "$mode" == universal ]]; then
    "$lipo" -create "$CARGO_TARGET_DIR/$arm/release/$binary" \
        "$CARGO_TARGET_DIR/$intel/release/$binary" -output "$executable"
    "$lipo" "$executable" -verify_arch arm64 x86_64
else
    cp -- "$CARGO_TARGET_DIR/$arm/release/$binary" "$executable"
fi
chmod 755 "$executable"
rcodesign sign "$app"
test -f "$app/Contents/_CodeSignature/CodeResources"

destination="$output/$(basename "$app")"
rm -rf -- "$destination"
mv -T -- "$app" "$destination"
printf 'Built %s\n' "$destination"
