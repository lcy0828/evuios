#!/usr/bin/env bash
# Run the whole app center on this computer, without a car.
#   ./scripts/preview_local.sh          then open http://127.0.0.1:49600/
#   ./scripts/simulate_car.py           (second terminal) report a fake gear, speed and day/night mode
# Everything lives in target/preview; delete that directory to start over.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
PREVIEW="$ROOT_DIR/target/preview"
PORT="${EVUIOS_PREVIEW_PORT:-49600}"
STORE="$PREVIEW/store"

cd "$ROOT_DIR"
cargo build --quiet -p evuios-daemon -p evpkg-cli
EVPKG="$ROOT_DIR/target/debug/evpkg"

rm -rf "$STORE/local-repos"
mkdir -p "$STORE/local-repos" "$PREVIEW/run"
for owner in official community; do
    [ -f "$PREVIEW/keys/$owner/publisher.secret" ] || "$EVPKG" keygen "$PREVIEW/keys/$owner" >/dev/null
done
cp "$PREVIEW/keys/official/publisher.pub" "$STORE/local-repos/official.pub"

pack() {
    "$EVPKG" pack "$1" "$STORE/local-repos" --key "$PREVIEW/keys/$2/publisher.secret" >/dev/null
}
for dir in packages/evui.*; do pack "$dir" official; done
for dir in evuios-sdk/examples/*; do pack "$dir" community; done
"$EVPKG" repo-build "$STORE/local-repos" "$STORE/local-repos" "." \
    --repo-id evui.official --repo-name "本地预览源" >/dev/null

echo "EvuiOS preview: http://127.0.0.1:$PORT/"
exec "$ROOT_DIR/target/debug/evuios-daemon" \
    --bind "127.0.0.1:$PORT" --store-root "$STORE" --run-root "$PREVIEW/run"
