#!/usr/bin/env bash
# Download (if missing) the 4 legal SIL OFL 1.1 CJK TrueType fonts and pack/sign
# them into dist/store-fonts/*.evpkg for publication to evuios-store / dl.evui.cn.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="${1:-$ROOT_DIR/dist/store-fonts}"
KEY_DIR="${EVUIOS_SIGNING_KEY_DIR:-$HOME/.config/evuios/keys}/official"
EVPKG="$ROOT_DIR/target/release/evpkg"

mkdir -p "$OUT_DIR"
[ -x "$EVPKG" ] || (cd "$ROOT_DIR" && cargo build --release -p evpkg-cli)

download_if_missing() {
    local pkg="$1" file="$2" url="$3"
    local dst="$ROOT_DIR/store-packages/$pkg/assets/$file"
    if [ ! -s "$dst" ]; then
        mkdir -p "$(dirname "$dst")"
        echo "Downloading $file ..."
        curl -fsSL -L "$url" -o "$dst.tmp"
        mv "$dst.tmp" "$dst"
    fi
}

download_if_missing "evui.font-wenkai"  "LXGWWenKaiLite-Medium.ttf"     "https://github.com/lxgw/LxgwWenKai-Lite/releases/latest/download/LXGWWenKaiLite-Medium.ttf"
download_if_missing "evui.font-xihei"   "LXGWNeoXiHei.ttf"              "https://github.com/lxgw/LxgwNeoXiHei/releases/latest/download/LXGWNeoXiHei.ttf"
download_if_missing "evui.font-zhisong" "LXGWNeoZhiSong.ttf"            "https://github.com/lxgw/LxgwNeoZhiSong/releases/latest/download/LXGWNeoZhiSong.ttf"
download_if_missing "evui.font-mono"    "LXGWWenKaiMonoLite-Medium.ttf" "https://github.com/lxgw/LxgwWenKai-Lite/releases/latest/download/LXGWWenKaiMonoLite-Medium.ttf"

for dir in "$ROOT_DIR"/store-packages/evui.font-*; do
    "$EVPKG" pack "$dir" --out "$OUT_DIR" --key "$KEY_DIR/publisher.secret"
done
ls -lh "$OUT_DIR"/*.evpkg
