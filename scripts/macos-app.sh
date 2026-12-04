#!/usr/bin/env bash
# Sign, verify and install a built Captain Salvage.app, so nobody has to remember the commands.
#
#   scripts/macos-app.sh sign    [APP|ARCHIVE]   ad-hoc sign (or with $MACOS_SIGN_IDENTITY on a Mac)
#   scripts/macos-app.sh verify  [APP|ARCHIVE]   check the signature
#   scripts/macos-app.sh install user|system [APP|ARCHIVE] [--open]
#
# APP is a "Captain Salvage.app" directory; ARCHIVE is a .tar.gz holding one. With neither, the
# newest build under target/macos-cross is used: arm64 on Apple Silicon, universal otherwise.
# sign and verify run on macOS (codesign) or Linux (rcodesign, in the build container).
# install runs on macOS only: user installs to ~/Applications, system to /Applications (asks for sudo).
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
app_name="Captain Salvage.app"

die() { printf 'macos-app: %s\n' "$*" >&2; exit 1; }
on_macos() { [[ "$(uname -s)" == Darwin ]]; }

# On Linux, rcodesign comes from the build container: the script starts itself there.
linux_tools() {
    command -v rcodesign >/dev/null || die "rcodesign is missing; run this through scripts/macos-container.sh"
}

default_source() {
    local arch=universal
    if on_macos && [[ "$(uname -m)" == arm64 ]]; then arch=arm64; fi
    local dir="$root/target/macos-cross"
    if [[ -d "$dir/$arch/$app_name" ]]; then printf '%s\n' "$dir/$arch/$app_name"; return; fi
    if [[ -f "$dir/Captain-Salvage-$arch.tar.gz" ]]; then printf '%s\n' "$dir/Captain-Salvage-$arch.tar.gz"; return; fi
    die "no $arch build in $dir: run 'chore macos:build' (or macos:universal), or name an app or archive"
}

workdir=""
cleanup() { [[ -n "$workdir" ]] && rm -rf -- "$workdir"; return 0; }
trap cleanup EXIT

# Set $app to the .app directory the argument names, unpacking an archive into a temporary
# directory that is removed on exit. It sets a global rather than printing, so the temporary
# directory belongs to this shell (a command substitution would run it in a subshell).
app=""
resolve_app() {
    local source="${1:-}"
    [[ -n "$source" ]] || source=$(default_source)
    [[ -e "$source" ]] || die "not found: $source"
    if [[ -d "$source" ]]; then
        [[ "$source" == *.app || "$source" == *.app/ ]] || die "not an .app bundle: $source"
        app="${source%/}"
        return
    fi
    case "$source" in
        *.tar.gz|*.tgz) ;;
        *) die "expected an .app directory or a .tar.gz archive: $source" ;;
    esac
    workdir=$(mktemp -d "${TMPDIR:-/tmp}/captain-salvage-app.XXXXXX")
    tar -xzf "$source" -C "$workdir"
    [[ -d "$workdir/$app_name" ]] || die "$source does not contain $app_name"
    app="$workdir/$app_name"
}

do_sign() {
    local app=$1
    if on_macos; then
        local identity="${MACOS_SIGN_IDENTITY:--}"
        codesign --force --deep --timestamp=none --sign "$identity" "$app"
        printf 'Signed %s (%s)\n' "$app" "$([[ "$identity" == - ]] && echo ad-hoc || echo "$identity")"
    else
        linux_tools
        rcodesign sign "$app"
        printf 'Signed %s (ad-hoc)\n' "$app"
    fi
}

do_verify() {
    local app=$1
    if on_macos; then
        codesign --verify --deep --strict --verbose=2 "$app"
    else
        linux_tools
        # rcodesign verifies Mach-O files, not bundles: check the main executable's signature and
        # that the bundle's resource seal exists. It reports an empty CMS for ad-hoc signatures.
        local exe
        exe="$app/Contents/MacOS/$(/usr/bin/env python3 -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1],"rb"))["CFBundleExecutable"])' "$app/Contents/Info.plist")"
        [[ -f "$exe" ]] || die "no executable in $app"
        rcodesign verify "$exe" 2>&1 | grep -v -i -E 'empty CMS|CMS error|problems reported during verification' || true
        rcodesign print-signature-info "$exe" | grep -i 'code_directory' >/dev/null || die "no code signature on $exe"
        [[ -f "$app/Contents/_CodeSignature/CodeResources" ]] || die "no resource seal in $app"
    fi
    printf 'Verified %s\n' "$app"
}

do_install() {
    local scope=${1:-} ; shift || true
    local open=0 source=""
    for arg in "$@"; do
        case "$arg" in
            --open) open=1 ;;
            *) [[ -z "$source" ]] || die "more than one source given"; source=$arg ;;
        esac
    done
    on_macos || die "install runs on macOS only; copy the app or its archive to the Mac and run it there"
    local dest
    case "$scope" in
        user) dest="$HOME/Applications" ;;
        system) dest="/Applications" ;;
        *) die "install needs 'user' or 'system'" ;;
    esac
    # Runs a command, through sudo for a system install. (No empty arrays: macOS bash 3.2 with
    # set -u treats an empty "${array[@]}" as unbound.)
    as_dest() { if [[ "$scope" == system ]]; then sudo "$@"; else "$@"; fi; }

    resolve_app "$source"
    # A copy from a network share or a download is quarantined, and Gatekeeper refuses an
    # ad-hoc signature; clearing it is what makes the app open.
    xattr -dr com.apple.quarantine "$app" 2>/dev/null || true
    do_verify "$app"

    as_dest mkdir -p "$dest"
    local target="$dest/$app_name" staging="$dest/.$app_name.installing"
    as_dest rm -rf -- "$staging"
    as_dest ditto "$app" "$staging"
    as_dest rm -rf -- "$target"
    as_dest mv -- "$staging" "$target"
    as_dest xattr -dr com.apple.quarantine "$target" 2>/dev/null || true
    printf 'Installed %s\n' "$target"
    if (( open )); then open "$target"; fi
}

command=${1:-}
if ! on_macos && [[ "${CAPTAINSALVAGE_MACOS_CONTAINER:-}" != 1 && "$command" != install ]]; then
    # An app or archive named by path is mounted into the container where it is.
    if [[ -n "${2:-}" && -e "$2" ]]; then
        MACOS_CROSS_MOUNTS="$(cd "$(dirname "$2")" && pwd)${MACOS_CROSS_MOUNTS:+:$MACOS_CROSS_MOUNTS}"
        export MACOS_CROSS_MOUNTS
    fi
    exec "$root/scripts/macos-container.sh" run "$root/scripts/macos-app.sh" "$@"
fi
[[ -n "$command" ]] || die "usage: macos-app.sh sign|verify [APP|ARCHIVE] | install user|system [APP|ARCHIVE] [--open]"
shift
case "$command" in
    sign)
        resolve_app "${1:-}"
        [[ -z "$workdir" ]] || die "sign an .app directory, not an archive (the signature would be lost with the temporary copy)"
        do_sign "$app"; do_verify "$app" ;;
    verify) resolve_app "${1:-}"; do_verify "$app" ;;
    install) do_install "$@" ;;
    *) die "unknown command '$command'" ;;
esac
