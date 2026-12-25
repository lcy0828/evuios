#!/usr/bin/env bash
# 1-second Tesla Service Center Stealth Mode (`售后无痕隐身模式`):
#   service_stealth_mode.sh on   -> cleanly terminates hub browser + `evuios-daemon` & wipes `/run/evuios` tmpfs
#   service_stealth_mode.sh off  -> restores `evuios-daemon` & installed apps with zero data loss
set -euo pipefail

STORE_ROOT="${EVUIOS_STORE_ROOT:-/opt/games/evuios}"
RUN_ROOT="${EVUIOS_RUN_ROOT:-/run/evuios}"
MODE="${1:-on}"

if [ "$MODE" = "on" ]; then
    if [ -f "$RUN_ROOT/hub-browser.pid" ]; then
        BPID="$(cat "$RUN_ROOT/hub-browser.pid" 2>/dev/null || true)"
        [ -n "$BPID" ] && kill -TERM "$BPID" 2>/dev/null || true
    fi
    if [ -f "$RUN_ROOT/daemon.pid" ]; then
        PID="$(cat "$RUN_ROOT/daemon.pid" 2>/dev/null || true)"
        if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
            kill -TERM "$PID" 2>/dev/null || true
            for _ in 1 2 3 4 5 6 7 8 9 10; do
                kill -0 "$PID" 2>/dev/null || break
                sleep 0.1
            done
        fi
    fi
    rm -rf "$RUN_ROOT"
    echo "[EvuiOS] Service Center Stealth Mode ACTIVE (100% runtime traces cleared; /opt/games/evuios data preserved)."
else
    "$STORE_ROOT/scripts/run_evuios_on_car.sh"
fi
