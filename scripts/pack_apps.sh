#!/usr/bin/env bash
# Sign the public apps in packages/ without building or publishing the platform.
# No community submissions or proprietary projects run in this step.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
OUT="${1:-$ROOT/dist/store-apps}"
KEYS="${EVUIOS_SIGNING_KEY_DIR:-$HOME/.config/evuios/keys}/official"
EVPKG="$ROOT/target/release/evpkg"
mkdir -p "$OUT"
if compgen -G "$OUT/*.evpkg" >/dev/null; then
    echo "输出目录已有应用包，请指定一个新目录，防止混入旧版" >&2
    exit 1
fi
cargo build --quiet --locked --release -p evpkg-cli
if [ ! -f "$KEYS/publisher.secret" ] && [ ! -f "$KEYS/publisher.pub" ]; then
    (umask 077 && mkdir -p "$KEYS")
    "$EVPKG" keygen "$KEYS"
    echo "已生成应用签名密钥，请备份。已发布过应用时务必沿用原密钥。" >&2
fi
test -s "$KEYS/publisher.secret" && test -s "$KEYS/publisher.pub" || { echo '应用签名密钥不完整' >&2; exit 1; }
cp "$KEYS/publisher.pub" "$OUT/official.pub"
for dir in "$ROOT"/packages/evui.*; do
    [ ! -x "$dir/build.sh" ] || "$dir/build.sh"
    "$EVPKG" pack "$dir" --out "$OUT" --key "$KEYS/publisher.secret"
done
