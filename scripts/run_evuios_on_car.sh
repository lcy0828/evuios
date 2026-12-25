#!/usr/bin/env bash
# Start `evuios-daemon` + stage `libEvuiOsHubView.so` Dock container on Tesla INFOZ (`x86_64`).
# Respects `/opt/games` `noexec,nosymfollow` by staging executables & `.so` aliases into `/run/evuios` tmpfs,
# and checks physical USB escape hatch (`EVUIOS_SAFE_MODE`) before startup.
set -euo pipefail
exec 6>&- 7>&- 8>&- 9>&- 2>/dev/null || true

STORE_ROOT="${EVUIOS_STORE_ROOT:-/opt/games/usr/evuios}"
RUN_ROOT="${EVUIOS_RUN_ROOT:-/run/evuios}"
BIND_ADDR="${EVUIOS_BIND_ADDR:-0.0.0.0:49600}"
LOCAL_HUB_URL="http://127.0.0.1:${BIND_ADDR##*:}/"

for usb in /mnt/usb /mnt/media /media /run/media; do
    if [ -e "$usb/EVUIOS_SAFE_MODE" ]; then
        echo "[EvuiOS] Physical USB escape hatch detected ($usb/EVUIOS_SAFE_MODE); skipping startup."
        exit 0
    fi
done

mkdir -p "$RUN_ROOT/bin" "$RUN_ROOT/inst" "$RUN_ROOT/quarantine" "$RUN_ROOT/apps/EvuiOSHub" "$STORE_ROOT/state"

cp -f "$STORE_ROOT/bin/evuios-daemon" "$RUN_ROOT/bin/evuios-daemon"
chmod 755 "$RUN_ROOT/bin/evuios-daemon"

if [ -f "$STORE_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so" ]; then
    cp -f "$STORE_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so" "$RUN_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so"
    cp -f "$STORE_ROOT/apps/EvuiOSHub/app.conf" "$RUN_ROOT/apps/EvuiOSHub/app.conf"
    chmod 755 "$RUN_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so"
    ln -sf libEvuiOsHubView.so "$RUN_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so.1"
    ln -sf libEvuiOsHubView.so "$RUN_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so.1.0.0"
fi

if [ -d "$STORE_ROOT/apps/evuios.hub" ]; then
    for WA_ROOT in /run/appstore/merged-webapps /usr/tesla/UI/assets/web-apps; do
        if [ -d "$WA_ROOT" ] && [ -w "$WA_ROOT" ]; then
            mkdir -p "$WA_ROOT/evuios.hub/http"
            cp -rf "$STORE_ROOT/apps/evuios.hub/"* "$WA_ROOT/evuios.hub/"
        fi
    done
fi

if [ -f "$RUN_ROOT/hub-browser.pid" ]; then
    OLD_BPID="$(cat "$RUN_ROOT/hub-browser.pid" 2>/dev/null || true)"
    if [ -n "$OLD_BPID" ] && kill -0 "$OLD_BPID" 2>/dev/null; then
        kill -TERM "$OLD_BPID" 2>/dev/null || true
    fi
fi

if [ -f "$RUN_ROOT/daemon.pid" ]; then
    OLD_PID="$(cat "$RUN_ROOT/daemon.pid" 2>/dev/null || true)"
    if [ -n "$OLD_PID" ] && kill -0 "$OLD_PID" 2>/dev/null; then
        kill -TERM "$OLD_PID" 2>/dev/null || true
        for _ in 1 2 3 4 5 6 7 8 9 10; do
            kill -0 "$OLD_PID" 2>/dev/null || break
            sleep 0.1
        done
    fi
fi

nohup "$RUN_ROOT/bin/evuios-daemon" \
    --bind "$BIND_ADDR" \
    --store-root "$STORE_ROOT" \
    --run-root "$RUN_ROOT" \
    </dev/null >>"$RUN_ROOT/evuios-daemon.log" 2>&1 &
echo $! >"$RUN_ROOT/daemon.pid"

# Optional standalone X11 kiosk host window (only when EVUIOS_SPAWN_RAW_KIOSK=1 is explicitly requested)
if [ "${EVUIOS_SPAWN_RAW_KIOSK:-0}" = "1" ] && { [ -n "${DISPLAY:-}" ] || [ -S /tmp/.X11-unix/X0 ]; }; then
    for CHROMIUM_BIN in /usr/lib/tesla-chromium/tesla-chromium /usr/tesla/UI/bin/tesla-chromium /usr/bin/tesla-chromium /usr/bin/chromium; do
        if [ -x "$CHROMIUM_BIN" ]; then
            DISPLAY="${DISPLAY:-:0}" nohup "$CHROMIUM_BIN" \
                --app="$LOCAL_HUB_URL" \
                --window-position=0,60 \
                --window-size=1920,1040 \
                --no-first-run \
                --disable-infobars \
                --disable-session-crashed-bubble \
                --user-data-dir="$RUN_ROOT/hub-browser-profile" \
                </dev/null >>"$RUN_ROOT/hub-browser.log" 2>&1 &
            echo $! >"$RUN_ROOT/hub-browser.pid"
            break
        fi
    done
fi

echo "EvuiOS started (pid=$(cat "$RUN_ROOT/daemon.pid"), car_browser=http://192.168.93.141:${BIND_ADDR##*:}/ , local=http://127.0.0.1:${BIND_ADDR##*:}/)"
