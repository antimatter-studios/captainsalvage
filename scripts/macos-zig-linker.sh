#!/usr/bin/env bash
# Cargo's linker setting takes an executable path, so keep the target arguments here.
set -euo pipefail
exec cargo-zigbuild zig cc -- -target "aarch64-macos.$MACOSX_DEPLOYMENT_TARGET" "$@"
