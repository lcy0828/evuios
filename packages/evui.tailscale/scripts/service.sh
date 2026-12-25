#!/bin/sh
# EvuiOS Sandboxed Tailscale Companion Service (`slot.mesh_vpn`)
# Runs inside 256MB kernel sandbox; responds to SIGSTOP/SIGCONT on vehicle sleep/wake.
set -eu

STATE_DIR="${EVUIOS_DATA_DIR:-/tmp}/tailscale-state"
mkdir -p "$STATE_DIR"
echo "running" > "${EVUIOS_DATA_DIR:-/tmp}/service.state"

if command -v tailscaled >/dev/null 2>&1; then
  tailscaled \
    --tun=tun-evui \
    --statedir="$STATE_DIR" \
    --socket="$STATE_DIR/tailscaled.sock" &
  TS_PID=$!
  trap 'kill -TERM "$TS_PID" 2>/dev/null || true; exit 0' TERM INT
fi

while true; do
  date +%s > "${EVUIOS_DATA_DIR:-/tmp}/heartbeat.epoch"
  sleep 15
done
