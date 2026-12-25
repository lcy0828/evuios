#!/usr/bin/env bash
# Build complete EvuiOS release (`dist/evuios-linux-amd64.tar.gz`):
# 1) Workspace Rust unit & security tests
# 2) 100% static `x86_64-unknown-linux-musl` `evuios-daemon` & `evpkg`
# 3) Native `QtCar` Dock plugin `libEvuiOsHubView.so` (`linux/amd64` C++20) + offline 2026.26.300.12 ABI verification
# 4) 5-Gate audit, Ed25519 signing & `repo.json` index generation for all 7 official & community `.evpkg` apps
# 5) Zero-symlink (`nosymfollow`-safe) release tarball packaging.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DIST_DIR="$ROOT_DIR/dist/evuios"
# Owner-specific values (car address, SSH helper, RootFS path) live in the untracked `scripts/local.env`.
if [ -f "$SCRIPT_DIR/local.env" ]; then
    . "$SCRIPT_DIR/local.env"
fi
ROOTFS_REF="${EVUIOS_TESLA_ROOTFS_REF:-}"

rm -rf "$DIST_DIR"
mkdir -p "$DIST_DIR/bin" "$DIST_DIR/scripts" "$DIST_DIR/local-repos" "$DIST_DIR/apps/EvuiOSHub" "$DIST_DIR/sdk"

echo "[1/5] Running EvuiOS workspace unit & security tests..."
(cd "$ROOT_DIR" && cargo test --workspace)

echo "[2/5] Cross-compiling static Linux x86_64 binaries (evuios-daemon & evpkg)..."
RUST_LLD="$(find "${RUSTUP_HOME:-$HOME/.rustup}" -name "rust-lld" 2>/dev/null | head -n 1 || true)"
if [ -n "$RUST_LLD" ] && [ "$(uname -s)" = "Darwin" ]; then
    mkdir -p "$ROOT_DIR/target/toolchain"
    ln -sf "$RUST_LLD" "$ROOT_DIR/target/toolchain/ld.lld"
    (
        cd "$ROOT_DIR"
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$ROOT_DIR/target/toolchain/ld.lld" \
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-cpu=x86-64" \
        cargo build --release --target x86_64-unknown-linux-musl -p evuios-daemon -p evpkg-cli
    )
else
    (
        cd "$ROOT_DIR"
        RUSTFLAGS="-C target-cpu=x86-64" \
        cargo build --release --target x86_64-unknown-linux-musl -p evuios-daemon -p evpkg-cli
    )
fi

cp -f "$ROOT_DIR/target/x86_64-unknown-linux-musl/release/evuios-daemon" "$DIST_DIR/bin/evuios-daemon"
cp -f "$ROOT_DIR/target/x86_64-unknown-linux-musl/release/evpkg" "$DIST_DIR/bin/evpkg"
chmod 755 "$DIST_DIR/bin/evuios-daemon" "$DIST_DIR/bin/evpkg"

echo "[3/5] Compiling native QtCar Dock & Vehicle Bridge plugin (libEvuiOsHubView.so)..."
docker run --rm --platform linux/amd64 \
    -v "$ROOT_DIR:/work" \
    -w /work \
    local/evui-tesla-builder:noble \
    bash -lc '
        set -euo pipefail
        g++ -std=c++20 -O2 -march=x86-64 -mtune=generic -fPIC -shared \
            -fvisibility=hidden -fvisibility-inlines-hidden -fno-exceptions \
            qtcar-bridge/evuios_hub_view.cpp \
            -Wl,--allow-shlib-undefined -Wl,--exclude-libs,ALL -ldl \
            -o dist/evuios/apps/EvuiOSHub/libEvuiOsHubView.so
        strip --strip-unneeded dist/evuios/apps/EvuiOSHub/libEvuiOsHubView.so
    '
cp -f "$ROOT_DIR/apps/EvuiOSHub/app.conf" "$DIST_DIR/apps/EvuiOSHub/app.conf"
mkdir -p "$DIST_DIR/apps/evuios.hub/http"
cp -rf "$ROOT_DIR/apps/evuios.hub/"* "$DIST_DIR/apps/evuios.hub/"

if [ -n "$ROOTFS_REF" ] && [ -d "$ROOTFS_REF" ]; then
    python3 "$SCRIPT_DIR/verify_qtcar_abi.py" "$DIST_DIR/apps/EvuiOSHub/libEvuiOsHubView.so" "$ROOTFS_REF"/*.so*
else
    echo "WARNING: EVUIOS_TESLA_ROOTFS_REF is unset or missing; QtCar ABI verification SKIPPED." >&2
fi

echo "[4/5] Auditing, packing & Ed25519-signing all official & community .evpkg apps & themes..."
KEY_TMP="$(mktemp -d)"
trap 'rm -rf "$KEY_TMP"' EXIT
mkdir -p "$KEY_TMP/official" "$KEY_TMP/community"
(
    cd "$ROOT_DIR"
    cargo run --quiet -p evpkg-cli -- keygen "$KEY_TMP/official"
    cargo run --quiet -p evpkg-cli -- keygen "$KEY_TMP/community"
    cp -f "$KEY_TMP/official/publisher.pub" "$DIST_DIR/local-repos/official.pub"

    for pkg_dir in "$ROOT_DIR"/packages/evui.*; do
        if [ -f "$pkg_dir/evpkg.json" ]; then
            cargo run --quiet -p evpkg-cli -- lint "$pkg_dir"
            cargo run --quiet -p evpkg-cli -- pack "$pkg_dir" "$DIST_DIR/local-repos" --key "$KEY_TMP/official/publisher.secret"
        fi
    done

    for comm_dir in "$ROOT_DIR"/evuios-sdk/examples/*; do
        if [ -f "$comm_dir/evpkg.json" ]; then
            cargo run --quiet -p evpkg-cli -- lint "$comm_dir"
            cargo run --quiet -p evpkg-cli -- pack "$comm_dir" "$DIST_DIR/local-repos" --key "$KEY_TMP/community/publisher.secret"
        fi
    done

    cargo run --quiet -p evpkg-cli -- repo-build \
        "$DIST_DIR/local-repos" \
        "$DIST_DIR/local-repos" \
        "." \
        --repo-id "evui.official" \
        --repo-name "EvuiOS 官方与精选车载源"
)

echo "[5/5] Packaging zero-symlink EvuiOS release archive (nosymfollow-safe)..."
cp -f "$SCRIPT_DIR/run_evuios_on_car.sh" "$DIST_DIR/scripts/"
cp -f "$SCRIPT_DIR/probe_evuios_car.sh" "$DIST_DIR/scripts/"
cp -f "$SCRIPT_DIR/service_stealth_mode.sh" "$DIST_DIR/scripts/"
cp -f "$ROOT_DIR/evuios-sdk/DEVELOPER_GUIDE_ZH.md" "$DIST_DIR/sdk/"
cp -f "$ROOT_DIR/evuios-sdk/styles/tesla-v12-oem.css" "$DIST_DIR/sdk/"
cp -f "$ROOT_DIR/evuios-sdk/bridge/evuios-bridge.js" "$DIST_DIR/sdk/"
chmod 755 "$DIST_DIR/scripts/"*.sh

TARBALL="$ROOT_DIR/dist/evuios-linux-amd64.tar.gz"
if [ "$(uname -s)" = "Darwin" ]; then
    COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -czf "$TARBALL" -C "$ROOT_DIR/dist" evuios
else
    tar -czf "$TARBALL" -C "$ROOT_DIR/dist" evuios
fi

if tar -tvzf "$TARBALL" | grep -q '^l'; then
    echo "FATAL: symlink detected in $TARBALL (violates Tesla /opt/games nosymfollow)" >&2
    exit 1
fi

ls -lh "$DIST_DIR/bin" "$DIST_DIR/apps/EvuiOSHub" "$DIST_DIR/local-repos" "$TARBALL"
