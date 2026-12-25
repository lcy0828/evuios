#!/usr/bin/env bash
# Deploy `dist/evuios-linux-amd64.tar.gz` to Tesla INFOZ `/opt/games/evuios` over Tailscale SSH.
# Usage:
#   ./scripts/deploy_to_car.sh           # Upload & run non-intrusive readiness probe
#   ./scripts/deploy_to_car.sh --start   # Upload, probe, and start EvuiOS daemon + Kiosk host (0 QtCar restarts)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
TARBALL="$ROOT_DIR/dist/evuios-linux-amd64.tar.gz"
# Owner-specific values (car address, SSH helper, RootFS path) live in the untracked `scripts/local.env`.
if [ -f "$SCRIPT_DIR/local.env" ]; then
    . "$SCRIPT_DIR/local.env"
fi
SSH_HELPER="${TESLA_SSH_HELPER:-}"
CAR_HOST="${TESLA_CAR_HOST:?set TESLA_CAR_HOST in the environment or scripts/local.env}"
CAR_PORT="${TESLA_CAR_PORT:-2222}"
REMOTE_DIR="/opt/games/usr/evuios"

if [ ! -f "$TARBALL" ]; then
    echo "Release bundle not found at $TARBALL; building first..."
    "$SCRIPT_DIR/build_linux_amd64.sh"
fi

if ! nc -z -G 8 "$CAR_HOST" "$CAR_PORT" 2>/dev/null; then
    echo "ERROR: tesla-car ($CAR_HOST:$CAR_PORT) is currently asleep or unreachable over Tailscale."
    echo "Wake the vehicle via the Tesla app or cabin door, then re-run: $0 $*"
    exit 2
fi

run_ssh() {
    if [ -n "$SSH_HELPER" ] && [ -x "$SSH_HELPER" ]; then
        "$SSH_HELPER" "$@"
    else
        ssh -p "$CAR_PORT" "root@$CAR_HOST" "$@"
    fi
}

echo "[1/3] Uploading $(basename "$TARBALL") -> tesla-car:$REMOTE_DIR (zero-symlink nosymfollow-safe)..."
REMOTE_PARENT="$(dirname "$REMOTE_DIR")"
run_ssh "mkdir -p '$REMOTE_DIR'"
run_ssh "tar -xzof - -C '$REMOTE_PARENT'" < "$TARBALL"

if [ -n "${EVUIOS_SOFTAP_PASSPHRASE:-}" ]; then
    printf '%s\n' "$EVUIOS_SOFTAP_PASSPHRASE" |
        run_ssh "umask 077; mkdir -p '$REMOTE_DIR/state'; cat > '$REMOTE_DIR/state/softap-passphrase'"
fi

echo "[2/3] Running non-intrusive EvuiOS readiness & Build ID probe..."
run_ssh "bash '$REMOTE_DIR/scripts/probe_evuios_car.sh'"

if [ "${1:-}" = "--start" ]; then
    echo "[3/3] Starting EvuiOS Overlay Supervisor & App Center (zero QtCar restart)..."
    run_ssh "bash '$REMOTE_DIR/scripts/run_evuios_on_car.sh'"
else
    echo "[3/3] Deployment verified. Run '$0 --start' (or '$REMOTE_DIR/scripts/run_evuios_on_car.sh' on car) to launch."
fi
