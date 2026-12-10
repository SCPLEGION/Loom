#!/usr/bin/env bash
# Builds the aarch64 (arm64) Linux release tarball, the same way release.yml
# does in CI: the binary is compiled inside a fedora:rawhide container
# (--platform linux/arm64), then packaged with README, LICENSE, the .desktop
# file, the icon and install.sh.
#
#   scripts/build-arm64.sh              auto: on an aarch64 host build natively
#                                     right away; otherwise ask whether to
#                                     build in an emulated container
#   scripts/build-arm64.sh --native     force a native build (aarch64 host only)
#   scripts/build-arm64.sh --container  force a container build, no question
#
# Output: dist/loom-<version>-aarch64-linux.tar.gz
#
# Override the container engine with CONTAINER_ENGINE=docker|podman.
# On an x86_64 host this needs QEMU user-mode emulation registered with
# binfmt_misc, e.g. on Arch: `sudo pacman -S qemu-user-static
# qemu-user-static-binfmt`, or with docker:
# `docker run --privileged --rm tonistiigi/binfmt --install arm64`.
# Emulated builds are slow (expect tens of minutes).
set -euo pipefail

arch="aarch64"
platform="linux/arm64"
image="fedora:rawhide"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dist="$repo/dist"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/Cargo.toml" | head -n1)"
app_id="io.github.scplegion.Loom"

die() {
    echo "error: $*" >&2
    exit 1
}

package() {
    local binary="$1"
    local stage_name="loom-${version}-${arch}-linux"
    local stage="$dist/$stage_name"
    rm -rf "$stage"
    mkdir -p "$stage"
    install -m755 "$binary" "$stage/loom"
    cp "$repo/README.md" "$repo/LICENSE" "$stage/"
    cp "$repo/data/$app_id.desktop" "$stage/"
    cp "$repo/data/icons/$app_id.svg" "$stage/"
    cp "$repo/scripts/install.sh" "$stage/"
    tar -C "$dist" -czf "$dist/$stage_name.tar.gz" "$stage_name"
    rm -rf "$stage"
    echo "==> $dist/$stage_name.tar.gz"
}

build_native() {
    [[ "$(uname -m)" == "$arch" ]] || die "--native needs an $arch host (this one is $(uname -m))"
    echo "==> Building loom $version for $arch natively"
    cargo build --release --locked --manifest-path "$repo/Cargo.toml"
    package "$repo/target/release/loom"
}

build_in_container() {
    local engine
    if [[ -n "${CONTAINER_ENGINE:-}" ]]; then
        engine="$CONTAINER_ENGINE"
    elif command -v docker >/dev/null; then
        engine=docker
    elif command -v podman >/dev/null; then
        engine=podman
    else
        die "neither docker nor podman is installed (or use --native on an $arch host)"
    fi
    command -v "$engine" >/dev/null || die "container engine '$engine' not found"

    if [[ "$(uname -m)" != "$arch" && ! -e "/proc/sys/fs/binfmt_misc/qemu-$arch" ]]; then
        die "building $arch on $(uname -m) needs QEMU binfmt emulation (qemu-$arch is not registered)"
    fi

    local out="$dist/.bin-$arch"
    mkdir -p "$out"

    echo "==> Building loom $version for $arch in $image ($engine)"
    # The named volume keeps the cargo registry between runs so a rebuild
    # doesn't re-download every crate.
    "$engine" run --rm --pull=always --platform "$platform" \
        -v "$repo:/src:ro" -w /src \
        -v "$out:/out" \
        -v "loom-cargo-registry-$arch:/root/.cargo/registry" \
        -e ARCH="$arch" -e HOST_UID="$(id -u)" -e HOST_GID="$(id -g)" \
        "$image" bash -eu -c '
            test "$(uname -m)" = "$ARCH"
            dnf install -y cargo rust gcc gcc-c++ make cmake perl git pkgconf-pkg-config gtk4-devel libadwaita-devel binutils
            cargo build --release --locked --target-dir /tmp/loom-target
            readelf -h /tmp/loom-target/release/loom | grep -Eq "Machine: +AArch64"
            install -m755 -o "$HOST_UID" -g "$HOST_GID" /tmp/loom-target/release/loom /out/loom
        '

    package "$out/loom"
    rm -rf "$out"
}

[[ -n "$version" ]] || die "could not read version from Cargo.toml"
mkdir -p "$dist"

auto() {
    if [[ "$(uname -m)" == "$arch" ]]; then
        build_native
        return
    fi
    if [[ ! -t 0 ]]; then
        die "host is $(uname -m), not $arch; pass --container to build in an emulated container"
    fi
    local answer
    read -r -p "Host is $(uname -m), not $arch. Build in an emulated $image container? [y/N] " answer
    case "$answer" in
        [yYtT]*) build_in_container ;;
        *) echo "Aborted." ;;
    esac
}

case "${1:-}" in
    "") auto ;;
    --container) build_in_container ;;
    --native) build_native ;;
    -h | --help) sed -n '2,/^set -euo/p' "${BASH_SOURCE[0]}" | sed '$d; s/^# \{0,1\}//' ;;
    *) die "unknown option '$1' (see --help)" ;;
esac
