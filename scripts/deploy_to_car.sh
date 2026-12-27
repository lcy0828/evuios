#!/usr/bin/env bash
# Developer shortcut: install the local build on the car configured in `scripts/local.env`.
#   ./scripts/deploy_to_car.sh           # install without starting
#   ./scripts/deploy_to_car.sh --start   # install and start
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARBALL="$(dirname "$SCRIPT_DIR")/dist/evuios-linux-amd64.tar.gz"
if [ -f "$SCRIPT_DIR/local.env" ]; then
    . "$SCRIPT_DIR/local.env"
fi
export TESLA_CAR_HOST="${TESLA_CAR_HOST:?set TESLA_CAR_HOST in the environment or scripts/local.env}"
export TESLA_CAR_PORT="${TESLA_CAR_PORT:-2222}"
export TESLA_SSH_HELPER="${TESLA_SSH_HELPER:-}"

[ -f "$TARBALL" ] || "$SCRIPT_DIR/build_linux_amd64.sh"

if [ "${1:-}" = "--start" ]; then
    exec "$SCRIPT_DIR/evuios.sh" install --file "$TARBALL"
fi
exec "$SCRIPT_DIR/evuios.sh" install --file "$TARBALL" --no-start
