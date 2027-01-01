#!/usr/bin/env bash
# Runs on the car: starts EvuiOS and its keeper, which starts it again after a crash. /opt/games is noexec and nosymfollow, so programs run from /run/evuios.
# A file named EVUIOS_SAFE_MODE on a USB drive keeps EvuiOS from starting.
set -euo pipefail
exec 6>&- 7>&- 8>&- 9>&- 2>/dev/null || true
PATH="$PATH:/usr/sbin:/sbin"

STORE_ROOT="${EVUIOS_STORE_ROOT:-/opt/games/usr/evuios}"
RUN_ROOT="${EVUIOS_RUN_ROOT:-/run/evuios}"
BIND_ADDR="${EVUIOS_BIND_ADDR:-0.0.0.0:49600}"

for usb in /mnt/usb /mnt/media /media /run/media; do
    if [ -e "$usb/EVUIOS_SAFE_MODE" ]; then
        echo "[EvuiOS] Physical USB escape hatch detected ($usb/EVUIOS_SAFE_MODE); skipping startup."
        exit 0
    fi
done

if kill -0 "$(cat "$RUN_ROOT/daemon.pid" 2>/dev/null)" 2>/dev/null; then
    echo "[EvuiOS] It is running already." >&2
    exit 1
fi

# Whoever comes over SSH has 200 MB on the car, together with everybody else who does. Also what they
# copy to /run counts, and what they leave running.
{ echo $$ >/sys/fs/cgroup/memory/cgroup.procs; } 2>/dev/null || true

mkdir -p "$RUN_ROOT/bin" "$RUN_ROOT/inst" "$RUN_ROOT/quarantine" "$RUN_ROOT/apps/EvuiOSHub" "$STORE_ROOT/state"

# Heal legacy `/usr/bin/bt-power-mcu` tmpfs bind-mounts from older builds: Tesla's AppArmor profile
# for `/usr/bin/bt-power` denies executing bind-mounted `/usr/bin/bt-power-mcu`, breaking `bt-power cycle`.
if grep -q ' /usr/bin/bt-power-mcu ' /proc/mounts 2>/dev/null; then
    umount -l /usr/bin/bt-power-mcu 2>/dev/null || true
fi
rm -f /run/evui-tesla/bt-power-mcu-bluez "$RUN_ROOT/bt-power-mcu-bluez" 2>/dev/null || true

# Atomic stage + rename (`mv -f`) unlinks any live mmap'd inode instead of truncating it in place
# (`cp -f` onto a live `libEvuiOsHubView.so` would SIGBUS `QtCar`; onto a running binary hits ETXTBSY).
install_atomic() {
    local src="$1" dst="$2" mode="$3"
    local tmp="${dst}.tmp.$$"
    if ! (umask 077 && cp -f "$src" "$tmp") || ! chmod "$mode" "$tmp" || ! mv -f "$tmp" "$dst"; then
        rm -f "$tmp"
        return 1
    fi
}

install_atomic "$STORE_ROOT/bin/evuios-daemon" "$RUN_ROOT/bin/evuios-daemon" 755

# Recheck after every car firmware update, even with no network. The
# daemon snapshots this marker at startup to disable vehicle writes.
mode=basic
if [ -s "$STORE_ROOT/bin/evuios-carcheck" ]; then
    install_atomic "$STORE_ROOT/bin/evuios-carcheck" "$RUN_ROOT/bin/evuios-carcheck" 700
    mode="$("$RUN_ROOT/bin/evuios-carcheck" --boot 2>"$RUN_ROOT/compatibility.log")" || mode=basic
fi
if [ "$mode" = native ] && [ -f "$STORE_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so" ]; then
    rm -f "$RUN_ROOT/basic-mode"
    install_atomic "$STORE_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so" "$RUN_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so" 755
    install_atomic "$STORE_ROOT/apps/EvuiOSHub/app.conf" "$RUN_ROOT/apps/EvuiOSHub/app.conf" 644
    if [ -f "$STORE_ROOT/apps/EvuiOSHub/icon.png" ]; then
        install_atomic "$STORE_ROOT/apps/EvuiOSHub/icon.png" "$RUN_ROOT/apps/EvuiOSHub/icon.png" 644
    fi
    ln -sf libEvuiOsHubView.so "$RUN_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so.1"
    ln -sf libEvuiOsHubView.so "$RUN_ROOT/apps/EvuiOSHub/libEvuiOsHubView.so.1.0.0"
else
    : >"$RUN_ROOT/basic-mode"
    rm -f "$RUN_ROOT/apps/EvuiOSHub"/libEvuiOsHubView.so* "$RUN_ROOT/apps/EvuiOSHub/app.conf" "$RUN_ROOT/apps/EvuiOSHub/icon.png"
fi

if [ -f "$STORE_ROOT/stealth.flag" ]; then
    # True Zero-Trace Stealth Mode: keep Tesla's app drawer 100% stock even across MCU reboots.
    for WA_ROOT in ${EVUIOS_ICON_ROOTS:-/run/appstore/merged-webapps /usr/tesla/UI/assets/web-apps}; do
        if [ -d "$WA_ROOT" ] && [ -w "$WA_ROOT" ]; then
            rm -rf "$WA_ROOT/evuios.hub"
            for DIR in "$WA_ROOT"/*/; do
                if [ -f "${DIR}evuios" ]; then
                    rm -rf "$DIR"
                fi
            done
        fi
    done
elif [ -d "$STORE_ROOT/apps/evuios.hub" ]; then
    for WA_ROOT in ${EVUIOS_ICON_ROOTS:-/run/appstore/merged-webapps /usr/tesla/UI/assets/web-apps}; do
        if [ -d "$WA_ROOT" ] && [ -w "$WA_ROOT" ]; then
            mkdir -p "$WA_ROOT/evuios.hub/http"
            cp -rf "$STORE_ROOT/apps/evuios.hub/"* "$WA_ROOT/evuios.hub/"
        fi
    done
fi

KEEPER=("$RUN_ROOT/bin/evuios-daemon" --role keeper --bind "$BIND_ADDR" --store-root "$STORE_ROOT" --run-root "$RUN_ROOT")
LOG="$RUN_ROOT/evuios-daemon.log"
rm -f "$RUN_ROOT/daemon.pid"
if command -v runsvdir >/dev/null && command -v runsv >/dev/null; then
    # Locked with Sentry Mode on, or low on power, the car changes its run mode. Its `runmode_helper` then
    # kills everything directly below process 1 except a runsvdir, and every service that the new mode
    # does not have, as long as there are only letters in its name. So EvuiOS has a runsvdir of its own.
    SERVICE="$RUN_ROOT/sv/evuios.keeper"
    mkdir -p "$SERVICE"
    {
        echo '#!/usr/bin/env bash'
        # Whoever wants EvuiOS to end has to tell its runsv, or that starts the next one.
        printf 'echo "$PPID" >%q\n' "$RUN_ROOT/daemon.pid"
        printf 'exec%s </dev/null >>%q 2>&1\n' "$(printf ' %q' "${KEEPER[@]}")" "$LOG"
    } >"$SERVICE/run"
    chmod 755 "$SERVICE/run"
    $(command -v setsid || true) runsvdir "$RUN_ROOT/sv" </dev/null >>"$LOG" 2>&1 &
    for _ in $(seq 1 50); do
        [ ! -s "$RUN_ROOT/daemon.pid" ] || break
        sleep 0.1
    done
    if [ ! -s "$RUN_ROOT/daemon.pid" ]; then
        kill -HUP $! 2>/dev/null || true
        echo "[EvuiOS] The car's runsvdir did not start it." >&2
        exit 1
    fi
else
    nohup "${KEEPER[@]}" </dev/null >>"$LOG" 2>&1 &
    echo $! >"$RUN_ROOT/daemon.pid"
fi

echo "EvuiOS started"
