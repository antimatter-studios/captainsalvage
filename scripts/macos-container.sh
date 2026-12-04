#!/usr/bin/env bash
# Run a command in the container that builds the macOS app, the same one on every machine and in CI.
#
#   scripts/macos-container.sh image          pull or build the image if needed; print its local tag
#   scripts/macos-container.sh image-ref      print its GHCR tag without Docker
#   scripts/macos-container.sh build-image    build and tag the image for publishing
#   scripts/macos-container.sh sdk            fetch and check the macOS SDK into the cache; print its path
#   scripts/macos-container.sh check          print the image's tool versions; needs no SDK
#   scripts/macos-container.sh run CMD [ARG]  run CMD in the container, from the repository root
#
# The host needs Docker (or Podman, with MACOS_CROSS_ENGINE=podman), git and nothing else. The image
# comes from docker/macos-cross/Dockerfile and is tagged by a hash of that file and rust-toolchain.toml,
# so a machine can pull the published image or build and cache it locally.
#
# The macOS SDK is never in the image. It is fetched once from the private SDK archive, checked against
# a pinned SHA-256 and kept in the cache, then mounted read-only. MACOS_SDK=/path/to/MacOSX14.5.sdk
# mounts one you already have instead. The archive is read with Git's credential helper, or in CI with
# MACOS_SDK_ARCHIVE_USER and MACOS_SDK_ARCHIVE_TOKEN; neither reaches the image or a log.
#
# The cache (MACOS_CROSS_CACHE, default ~/.cache/captainsalvage/macos-container) holds the cargo
# registry, the npm cache, the SDK and the container's home. The repository, its git directory, the
# cache and CARGO_TARGET_DIR are mounted at the same paths they have on the host, and the container
# runs as the invoking user, so what it writes is owned by them and lands where a host build put it.
# MACOS_CROSS_MOUNTS, a colon-separated list of directories, mounts more at their own paths.
set -euo pipefail
shopt -s inherit_errexit

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
engine=${MACOS_CROSS_ENGINE:-docker}
cache=${MACOS_CROSS_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/captainsalvage/macos-container}
sdk_version=14.5
sdk_archive="MacOSX$sdk_version.sdk.tar.xz"
# Also pin the archive digest, so replacing both release assets cannot change the SDK.
sdk_checksum=6e146275d19f027faa2e8354da5e0267513abf013b8f16ad65a231653a2b1c5d
sdk_repo=https://git.antimatter-studios.com/antimatter-studios/macosx-sdks-archive

die() { printf 'macos-container: %s\n' "$*" >&2; exit 1; }
require_engine() {
    command -v "$engine" >/dev/null || die "$engine is not installed; the macOS build needs a container runtime"
}

image_tag() {
    local hash
    hash=$(cat "$root/docker/macos-cross/Dockerfile" "$root/rust-toolchain.toml" | sha256sum | cut -c1-16)
    printf 'captainsalvage-macos-cross:%s\n' "$hash"
}

image_ref() {
    local tag
    tag=$(image_tag)
    printf 'ghcr.io/antimatter-studios/%s\n' "$tag"
}

build_image() {
    require_engine
    local tag=$1 channel
    channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$root/rust-toolchain.toml")
    [[ -n "$channel" ]] || die "no channel in rust-toolchain.toml"
    echo "macos-container: building $tag" >&2
    "$engine" build --build-arg "RUST_TOOLCHAIN=$channel" --tag "$tag" \
        --label org.opencontainers.image.source=https://github.com/antimatter-studios/captainsalvage \
        "$root/docker/macos-cross" >&2
}

ensure_image() {
    require_engine
    local tag
    tag=$(image_tag)
    if ! "$engine" image inspect "$tag" >/dev/null 2>&1; then
        mkdir -p "$cache"
        (
            flock 9
            "$engine" image inspect "$tag" >/dev/null 2>&1 && exit 0
            ref=$(image_ref)
            # GHCR publishes linux/amd64. An arm64 host can still build from the same inputs.
            case "$(uname -m)" in
                x86_64) platform=linux/amd64 ;;
                aarch64|arm64) platform=linux/arm64 ;;
                *) die "the macOS build needs an amd64 or arm64 host" ;;
            esac
            if "$engine" pull --platform "$platform" "$ref" >&2; then
                "$engine" tag "$ref" "$tag"
            else
                build_image "$tag"
            fi
        ) 9>"$cache/.image.lock"
    fi
    printf '%s\n' "$tag"
}

# Prints curl's config for the archive: Git's credential helper locally, the token in CI. The
# credentials go to curl on stdin, never on a command line or into the image.
sdk_credentials() {
    if [[ -n "${MACOS_SDK_ARCHIVE_TOKEN:-}" ]]; then
        printf 'user = "%s:%s"\n' "${MACOS_SDK_ARCHIVE_USER:-token}" "$MACOS_SDK_ARCHIVE_TOKEN"
        return
    fi
    printf 'url=%s.git\n\n' "$sdk_repo" | GIT_TERMINAL_PROMPT=0 git credential fill 2>/dev/null |
        awk -F= '$1 == "username" {u = substr($0, 10)} $1 == "password" {p = substr($0, 10)}
            END {if (u != "" && p != "") printf "user = \"%s:%s\"\n", u, p}'
}

# Shared by the job container and the local Docker/Podman invocation.
download_sdk() (
    local sdk_dir=$1 config scratch expected sdk frameworks header
    config=$(cat)
    fetch() {
        printf "%s\n" "$config" | curl --config - --fail --silent --show-error --location \
            --retry 2 --output "$1" "$SDK_REPO/releases/download/$SDK_VERSION/$1" || {
            echo "SDK download failed. Configure git credentials with read access to $SDK_REPO," >&2
            echo "or set MACOS_SDK_ARCHIVE_TOKEN." >&2
            exit 1
        }
    }
    scratch=$(mktemp -d "$sdk_dir/.fetch.XXXXXX")
    trap 'rm -rf -- "$scratch"' EXIT
    cd "$scratch"
    fetch sha256sum.txt
    expected=$(awk -v name="$SDK_ARCHIVE" '$2 == name {print $1}' sha256sum.txt)
    [[ "$expected" == "$SDK_CHECKSUM" ]] || { echo "Unexpected SDK checksum." >&2; exit 1; }
    fetch "$SDK_ARCHIVE"
    printf "%s  %s\n" "$SDK_CHECKSUM" "$SDK_ARCHIVE" | sha256sum --check >&2
    mkdir out
    tar -xJf "$SDK_ARCHIVE" -C out
    sdk="out/MacOSX$SDK_VERSION.sdk"
    frameworks="$sdk/System/Library/Frameworks"
    for header in "$sdk/usr/include/TargetConditionals.h" \
        "$frameworks/AppKit.framework/Headers/AppKit.h" \
        "$frameworks/Foundation.framework/Headers/Foundation.h" \
        "$frameworks/WebKit.framework/Headers/WebKit.h"; do
        [[ -f "$header" ]] || { echo "The SDK is missing $header." >&2; exit 1; }
    done
    touch "$sdk/.verified"
    rm -rf -- "${sdk_dir:?}/${SDK_VERSION:?}"
    mv -T "$sdk" "$sdk_dir/$SDK_VERSION"
)

ensure_sdk() {
    if [[ -n "${MACOS_SDK:-}" ]]; then
        [[ -f "$MACOS_SDK/usr/include/TargetConditionals.h" ]] || die "MACOS_SDK=$MACOS_SDK is not a macOS SDK"
        printf '%s\n' "$MACOS_SDK"
        return
    fi
    local dir="$cache/sdk/$sdk_version" sdk_dir="$cache/sdk" image
    if [[ ! -f "$dir/.verified" ]]; then
        mkdir -p "$cache/sdk"
        (
            flock 9
            [[ -f "$dir/.verified" ]] && exit 0
            echo "macos-container: fetching macOS SDK $sdk_version" >&2
            export SDK_REPO="$sdk_repo" SDK_VERSION="$sdk_version"
            export SDK_ARCHIVE="$sdk_archive" SDK_CHECKSUM="$sdk_checksum"
            if [[ "${CAPTAINSALVAGE_MACOS_CONTAINER:-}" == 1 ]]; then
                sdk_credentials | download_sdk "$sdk_dir"
            else
                image=$(ensure_image)
                # The host needs neither curl nor xz. Keep credentials on stdin in both paths.
                sdk_credentials | "$engine" run --rm -i --user "$(id -u):$(id -g)" \
                    -v "$sdk_dir:/sdk" -e SDK_REPO -e SDK_VERSION -e SDK_ARCHIVE -e SDK_CHECKSUM \
                    "$image" bash -euo pipefail -c "$(declare -f download_sdk); download_sdk /sdk"
            fi
        ) 9>"$cache/sdk/.lock"
    fi
    printf '%s\n' "$dir"
}

run() {
    [[ $# -gt 0 ]] || die "usage: macos-container.sh run command [args...]"
    local image sdk common target
    image=$(ensure_image)
    sdk=$(ensure_sdk)
    mkdir -p "$cache/cargo" "$cache/npm" "$cache/home"
    local workdir=$PWD
    [[ "$workdir" == "$root" || "$workdir" == "$root"/* ]] || workdir=$root
    local args=( --rm --init --user "$(id -u):$(id -g)" --workdir "$workdir"
        -v "$root:$root" -v "$cache:$cache" -v "$sdk:/opt/MacOSX.sdk:ro"
        -e "HOME=$cache/home" -e "CARGO_HOME=$cache/cargo" -e "npm_config_cache=$cache/npm"
        -e SDKROOT=/opt/MacOSX.sdk -e "CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}" -e CARGO_TERM_COLOR
        -e CI -e GITHUB_ACTIONS -e TERM )
    [[ -t 0 && -t 1 ]] && args+=( -it ) || args+=( -i )
    # A worktree's git directory lives in the main checkout, and the commit hook needs it.
    common=$(git -C "$root" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
    if [[ -n "$common" && "$common" != "$root"/* ]]; then
        args+=( -v "$common:$common" )
    fi
    if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
        mkdir -p "$CARGO_TARGET_DIR"
        target=$(cd "$CARGO_TARGET_DIR" && pwd)
        [[ "$target" == "$root"/* || "$target" == "$cache"/* ]] || args+=( -v "$target:$target" )
        args+=( -e "CARGO_TARGET_DIR=$target" )
    fi
    # Directories a caller names, such as an app to sign that lives elsewhere: MACOS_CROSS_MOUNTS=dir:dir.
    local extra
    IFS=: read -r -a extra <<<"${MACOS_CROSS_MOUNTS:-}"
    for target in "${extra[@]}"; do
        [[ -n "$target" && -d "$target" ]] || continue
        target=$(cd "$target" && pwd)
        [[ "$target" == "$root" || "$target" == "$root"/* || "$target" == "$cache"/* ]] || args+=( -v "$target:$target" )
    done
    # The commit hook commits as you: your git identity, read-only.
    for config in "$HOME/.gitconfig" "${XDG_CONFIG_HOME:-$HOME/.config}/git/config"; do
        if [[ -f "$config" ]]; then
            args+=( -v "$config:/etc/host-gitconfig:ro" -e GIT_CONFIG_GLOBAL=/etc/host-gitconfig )
            break
        fi
    done
    exec "$engine" run "${args[@]}" "$image" "$@"
}

tool_versions() {
    rustc --version
    zig version
    cargo-zigbuild --version
    rcodesign --version
    llvm-lipo --version | sed -n '1p'
    node --version
    rustup target list --installed
}

case "${1:-}" in
    image) ensure_image ;;
    image-ref) image_ref ;;
    build-image) build_image "$(image_ref)" ;;
    check)
        if [[ "${CAPTAINSALVAGE_MACOS_CONTAINER:-}" == 1 ]]; then
            tool_versions
        else
            image=$(ensure_image)
            "$engine" run --rm "$image" bash -euo pipefail -c "$(declare -f tool_versions); tool_versions"
        fi
        ;;
    sdk) ensure_sdk ;;
    run) shift; run "$@" ;;
    *) die "usage: macos-container.sh image | image-ref | build-image | sdk | check | run command [args...]" ;;
esac
