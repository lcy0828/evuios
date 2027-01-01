#!/usr/bin/env bash
# Build dist/evuios-linux-amd64.tar.gz, the package that evuios.sh puts on the car:
# 1) tests  2) the static x86_64 program  3) the QtCar plugin  4) signed apps and their source  5) archive
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DIST_DIR="$ROOT_DIR/dist/evuios"
# Owner-specific values (car address, SSH helper, RootFS path) live in the untracked `scripts/local.env`.
if [ -f "$SCRIPT_DIR/local.env" ]; then
    . "$SCRIPT_DIR/local.env"
fi
ROOTFS_REF="${EVUIOS_TESLA_ROOTFS_REF:-}"
# Installed apps are pinned to their publisher key, so releases must keep using the same one.
KEY_DIR="${EVUIOS_SIGNING_KEY_DIR:-$HOME/.config/evuios/keys}"
BUILDER_IMAGE="${EVUIOS_BUILDER_IMAGE:-local/evui-tesla-builder:noble}"
# Keep the builder's home directory out of the shipped binaries.
REMAP="--remap-path-prefix=$ROOT_DIR=/evuios --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"

rm -rf "$DIST_DIR"
mkdir -p "$DIST_DIR/bin" "$DIST_DIR/scripts" "$DIST_DIR/local-repos" "$DIST_DIR/apps/EvuiOSHub"

echo "[1/5] Running EvuiOS workspace unit & security tests..."
(cd "$ROOT_DIR/sdk/web" && { [ -d node_modules ] || npm ci --no-audit --no-fund; } && npm run --silent build)
# EVUIOS_SKIP_TESTS=1 is for repeated local builds; release.sh never sets it.
[ "${EVUIOS_SKIP_TESTS:-0}" = 1 ] || (cd "$ROOT_DIR" && env -u EVUIOS_OFFICIAL_SOURCE cargo test ${EVUIOS_CARGO_TEST_FLAGS:---release} --quiet --workspace)

echo "[2/5] Cross-compiling the static Linux x86_64 program..."
RUST_LLD="$(find "${RUSTUP_HOME:-$HOME/.rustup}" -name "rust-lld" 2>/dev/null | head -n 1 || true)"
if [ -n "$RUST_LLD" ] && [ "$(uname -s)" = "Darwin" ]; then
    mkdir -p "$ROOT_DIR/target/toolchain"
    ln -sf "$RUST_LLD" "$ROOT_DIR/target/toolchain/ld.lld"
    (
        cd "$ROOT_DIR"
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$ROOT_DIR/target/toolchain/ld.lld" \
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-cpu=x86-64 $REMAP" \
        cargo build --release --target x86_64-unknown-linux-musl -p evuios-daemon
    )
else
    (
        cd "$ROOT_DIR"
        RUSTFLAGS="-C target-cpu=x86-64 $REMAP" \
        cargo build --release --target x86_64-unknown-linux-musl -p evuios-daemon
    )
fi

cp -f "$ROOT_DIR/target/x86_64-unknown-linux-musl/release/evuios-daemon" "$DIST_DIR/bin/evuios-daemon"
chmod 755 "$DIST_DIR/bin/evuios-daemon"
python3 "$SCRIPT_DIR/build_installer.py" "$DIST_DIR/bin/evuios-carcheck"

echo "[3/5] Compiling native QtCar Dock & Vehicle Bridge plugin (libEvuiOsHubView.so)..."
if ! docker image inspect "$BUILDER_IMAGE" >/dev/null 2>&1; then
    docker build --platform linux/amd64 -t "$BUILDER_IMAGE" "$ROOT_DIR/qtcar-bridge"
fi
docker run --rm --platform linux/amd64 \
    -v "$ROOT_DIR:/work" \
    -w /work \
    "$BUILDER_IMAGE" \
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
if [ -f "$ROOT_DIR/apps/EvuiOSHub/icon.png" ]; then
    cp -f "$ROOT_DIR/apps/EvuiOSHub/icon.png" "$DIST_DIR/apps/EvuiOSHub/icon.png"
fi
mkdir -p "$DIST_DIR/apps/evuios.hub/http"
cp -rf "$ROOT_DIR/apps/evuios.hub/"* "$DIST_DIR/apps/evuios.hub/"

if [ -n "$ROOTFS_REF" ] && [ -d "$ROOTFS_REF" ]; then
    python3 "$SCRIPT_DIR/verify_qtcar_abi.py" "$DIST_DIR/apps/EvuiOSHub/libEvuiOsHubView.so" "$ROOTFS_REF"/*.so*
else
    echo "WARNING: EVUIOS_TESLA_ROOTFS_REF is unset or missing; QtCar ABI verification SKIPPED." >&2
fi

echo "[4/5] Checking, packing & signing apps..."
REPO_DIR="$DIST_DIR/local-repos"
EVUIOS_SIGNING_KEY_DIR="$KEY_DIR" "$SCRIPT_DIR/pack_apps.sh" "$REPO_DIR"
EVPKG="$ROOT_DIR/target/release/evpkg"
# Include only the public pin. A checkout without it remains usable offline.
STORE_PUB="$KEY_DIR/store/publisher.pub"
if [ -f "$STORE_PUB" ]; then
    [ "$(wc -c <"$STORE_PUB")" -le 65 ] && grep -Eq '^[a-fA-F0-9]{64}$' "$STORE_PUB" &&
        ! grep -Fxiq "$(cat "$REPO_DIR/official.pub")" "$STORE_PUB" ||
        { echo '商店索引需要独立的 Ed25519 公钥' >&2; exit 1; }
    cp "$STORE_PUB" "$REPO_DIR/store.pub"
fi
# Built in its own project. EvuiOS can be built without it, but release.sh insists on it.
if [ -n "${EVUIOS_CONNECT_DIR:-}" ]; then
    "$EVPKG" pack "$EVUIOS_CONNECT_DIR" --out "$REPO_DIR" --key "$KEY_DIR/official/publisher.secret"
else
    echo "NOTE: EVUIOS_CONNECT_DIR is not set; evui.connect is not part of this build." >&2
fi
# What is on every car from the start, as far as it is part of this build: "built_in" cannot be removed
# and may run as root without being asked about, "in_settings" cannot either and is found in the settings,
# "once" can and then stays away. Everything else is only offered in the store.
cat >"$REPO_DIR/preinstalled.json" <<'JSON'
{"built_in": ["evui.connect", "evui.hotspot", "evui.remote"],
 "upgrade_channels": ["evui.remote"],
 "in_settings": ["evui.hotspot", "evui.remote"],
 "hidden": ["evui.automation", "evui.trips"],
 "once": [
   "evui.store", "evui.sentry-viewer", "evui.automation", "evui.trips",
   "evui.theme-cyber", "evui.theme-ultra", "evui.theme-aurora", "evui.theme-sakura", "evui.theme-tactical",
   "evui.wrap-anime-cyber", "evui.wrap-anime-sakura", "evui.wrap-anime-mecha", "evui.wrap-anime-starlight", "evui.wrap-anime-street",
   "evui.wrap-cute-puppy", "evui.wrap-cute-capybara", "evui.wrap-cute-loopy", "evui.wrap-cute-shiba",
   "evui.wrap-cute-kuromi", "evui.wrap-cute-pochacco", "evui.wrap-cute-thunder", "evui.wrap-cute-ocean", "evui.wrap-cute-lamb", "evui.wrap-cute-boy",
   "evui.wrap-martini", "evui.wrap-carbon"
 ],
 "retired": ["evui.workshop"]}
JSON
"$EVPKG" repo "$REPO_DIR" --key "$KEY_DIR/official/publisher.secret" --id evui.official --name "EvuiOS 自带应用"

echo "[5/5] Packaging zero-symlink release archive (nosymfollow-safe)..."
cp -f "$ROOT_DIR/LICENSE" "$DIST_DIR/"
cp -f "$SCRIPT_DIR/run_evuios_on_car.sh" "$DIST_DIR/scripts/"
# EvuiOS updates itself with the same code as the local shell installer.
sed -n "/<<'REMOTE'\$/,/^REMOTE\$/p" "$SCRIPT_DIR/evuios.sh" | sed '1d;$d' >"$DIST_DIR/scripts/on_car.sh"
grep -q '^do_activate()' "$DIST_DIR/scripts/on_car.sh" || { echo "FATAL: on_car.sh is incomplete" >&2; exit 1; }
sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -1 >"$DIST_DIR/bin/version"
chmod 755 "$DIST_DIR/scripts/"*.sh

TARBALL="$ROOT_DIR/dist/evuios-linux-amd64.tar.gz"
if [ "$(uname -s)" = "Darwin" ]; then
    COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata --uid 0 --gid 0 --uname root --gname root -czf "$TARBALL" -C "$ROOT_DIR/dist" evuios
else
    tar --owner=root:0 --group=root:0 -czf "$TARBALL" -C "$ROOT_DIR/dist" evuios
fi

if tar -tvzf "$TARBALL" | grep -q '^l'; then
    echo "FATAL: symlink detected in $TARBALL (violates Tesla /opt/games nosymfollow)" >&2
    exit 1
fi

ls -lh "$DIST_DIR/bin" "$DIST_DIR/apps/EvuiOSHub" "$DIST_DIR/local-repos" "$TARBALL"
