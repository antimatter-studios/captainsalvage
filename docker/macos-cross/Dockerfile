# The container that builds the macOS app on Linux: scripts/macos-container.sh builds it from this
# file and tags it by a hash of its inputs, so a change to any pin here or in rust-toolchain.toml
# gives a new image. It holds no macOS SDK: the SDK's licence keeps it out of any image that could be
# pushed, so it is mounted at run time from a cache the same script fills and checks.
#
# Every download is pinned to a version and checked against a SHA-256.

# Node 24 on Debian 13, by the digest of its multi-architecture index.
FROM node:24-trixie-slim@sha256:83079001d4ca6bf276035aa1c7b819b9542fc87a858a4fdc52ccc014bbf92143

# rust-toolchain.toml's channel, passed by scripts/macos-container.sh.
ARG RUST_TOOLCHAIN
ARG TARGETARCH

ARG RUSTUP_VERSION=1.28.2
ARG ZIG_VERSION=0.15.2
ARG ZIGBUILD_VERSION=0.24.1
ARG CODESIGN_VERSION=0.29.0

# A native C toolchain for build scripts that run on the host, Python for the bundler, git for the
# commit hook, and llvm-lipo for the universal app.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates curl xz-utils git python3 build-essential pkg-config llvm-19 \
    && ln -s /usr/bin/llvm-lipo-19 /usr/local/bin/llvm-lipo \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/usr/local/rustup \
    PATH=/usr/local/cargo/bin:/opt/macos-cross/bin:$PATH

RUN set -eu; \
    test -n "$RUST_TOOLCHAIN"; \
    case "$TARGETARCH" in \
        amd64) host=x86_64; \
            rustup_checksum=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c; \
            zig_checksum=02aa270f183da276e5b5920b1dac44a63f1a49e55050ebde3aecc9eb82f93239; \
            zigbuild_checksum=32581c8e13f27a807bb244aaaac870522f5b51263c766cf77b1a99771ce9fa5c; \
            codesign_checksum=dbe85cedd8ee4217b64e9a0e4c2aef92ab8bcaaa41f20bde99781ff02e600002 ;; \
        arm64) host=aarch64; \
            rustup_checksum=e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c; \
            zig_checksum=958ed7d1e00d0ea76590d27666efbf7a932281b3d7ba0c6b01b0ff26498f667f; \
            zigbuild_checksum=70bb4c9cc71a6d16211b9079996e3cd588671053312adeff4d043499ed887601; \
            codesign_checksum=4af92c87ddf52f5f2d1258a3b4e56c7dcb8f1b2468df744976c5f139e031961f ;; \
        *) echo "Supported architectures are amd64 and arm64." >&2; exit 1 ;; \
    esac; \
    work=$(mktemp -d); cd "$work"; \
    download() { curl --fail --silent --show-error --location --retry 2 --output "$2" "$1"; }; \
    zig="zig-$host-linux-$ZIG_VERSION"; \
    zigbuild="cargo-zigbuild-$host-unknown-linux-gnu"; \
    codesign="apple-codesign-$CODESIGN_VERSION-$host-unknown-linux-musl"; \
    download "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/$host-unknown-linux-gnu/rustup-init" rustup-init; \
    download "https://ziglang.org/download/$ZIG_VERSION/$zig.tar.xz" "$zig.tar.xz"; \
    download "https://github.com/rust-cross/cargo-zigbuild/releases/download/v$ZIGBUILD_VERSION/$zigbuild.tar.xz" "$zigbuild.tar.xz"; \
    download "https://github.com/indygreg/apple-platform-rs/releases/download/apple-codesign/$CODESIGN_VERSION/$codesign.tar.gz" "$codesign.tar.gz"; \
    printf '%s  %s\n' "$rustup_checksum" rustup-init "$zig_checksum" "$zig.tar.xz" \
        "$zigbuild_checksum" "$zigbuild.tar.xz" "$codesign_checksum" "$codesign.tar.gz" | sha256sum --check; \
    chmod +x rustup-init; \
    CARGO_HOME=/usr/local/cargo ./rustup-init -y --no-modify-path --profile minimal \
        --default-toolchain "$RUST_TOOLCHAIN" --component clippy,rustfmt \
        --target aarch64-apple-darwin,x86_64-apple-darwin; \
    mkdir -p /opt/macos-cross/bin; \
    tar -xJf "$zig.tar.xz" -C /opt/macos-cross; \
    ln -s "../$zig/zig" /opt/macos-cross/bin/zig; \
    tar -xJf "$zigbuild.tar.xz"; tar -xzf "$codesign.tar.gz"; \
    install "$zigbuild/cargo-zigbuild" "$codesign/rcodesign" /opt/macos-cross/bin/; \
    cd /; rm -rf "$work" /usr/local/cargo/registry; \
    chmod -R a+rX /usr/local/rustup /usr/local/cargo /opt/macos-cross; \
    rustc --version; zig version; cargo-zigbuild --version; rcodesign --version; llvm-lipo --version | head -1

# Cargo's registry and git checkouts live on a mounted volume, not in the image or the container layer.
ENV CARGO_HOME=/usr/local/cargo \
    CARGO_ZIGBUILD_ZIG_PATH=/opt/macos-cross/bin/zig \
    MACOSX_DEPLOYMENT_TARGET=12.0 \
    CAPTAINSALVAGE_MACOS_CONTAINER=1
