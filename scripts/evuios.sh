#!/usr/bin/env bash
# Released as a self-contained installer for a root shell on the car.
set -euo pipefail
umask 077
DOWNLOAD="https://dl.evui.cn/system"
PACKAGE="evuios-linux-amd64.tar.gz"
CHECK_SHA256=""
STORE=/opt/games/usr/evuios
MANAGER="$STORE/evuios.sh"
export EVUIOS_STORE_ROOT="$STORE" EVUIOS_RUN_ROOT=/run/evuios

usage() {
    cat <<'HELP'
在车机 root shell 中运行 bash /opt/games/usr/evuios/evuios.sh <命令>
  check       核对系统索引签名、固件和三个原生库，不安装
  install     安装官方版，保留应用和设置
  update      检查并升级到最新版
  status      查看运行状态和固件
  start       启动（已运行时会重启）
  stop        停用，保留数据
  rollback    退回上个版本及当时的数据
  uninstall   卸载，默认保留个人数据，--purge 一并清除
  pair        通过已有的 Tailscale SSH 发起远程设置
  probe       检查车机并在当前目录保存诊断报告
  browser     用 --program 指定车机提示的浏览器路径
check、install 和 update 支持 --file <整机包>，同目录需有 repo.json 和 repo.json.sig.json。
安装、升级、启停、回退与卸载默认会在车机屏幕弹出原厂进度卡片，可加 --no-popup 关闭。
HELP
}

POPUP="${EVUIOS_POPUP:-1}"
POPUP_ON_ERR=0
car_is_moving() {
    if [ -x /usr/local/bin/get-local-dv ] && command -v timeout >/dev/null 2>&1; then
        local raw_g raw_s gear speed
        raw_g="$(timeout 2 /usr/local/bin/get-local-dv VehicleService VAPI_shiftState 2>/dev/null || true)"
        raw_s="$(timeout 2 /usr/local/bin/get-local-dv VehicleService VAPI_vehicleSpeed 2>/dev/null || true)"
        gear="$(printf '%s\n' "$raw_g" | sed -n "s/.*'\([^']*\)'.*/\1/p" | head -n 1)"
        speed="$(printf '%s\n' "$raw_s" | sed -n "s/.*'\([^']*\)'.*/\1/p" | head -n 1)"
        case "$gear" in
            D|R|N|Drive|Reverse|Neutral|*_[DRN]|*DRIVE|*REVERSE|*NEUTRAL) return 0 ;;
        esac
        if [[ "$speed" =~ ^[-+]?[0-9]+([.][0-9]+)?$ ]] && ! awk -v s="$speed" 'BEGIN {exit !(s+0==0)}'; then
            return 0
        fi
    fi
    return 1
}
car_popup() { # <message> [color]
    [ "${POPUP:-1}" = 1 ] || return 0
    [ "${STORE:-/opt/games/usr/evuios}" = "/opt/games/usr/evuios" ] || [ "${EVUIOS_POPUP_FORCE:-0}" = 1 ] || return 0
    local dbus_bin
    dbus_bin="$(command -v dbus-send 2>/dev/null || echo /usr/bin/dbus-send)"
    [ -x "$dbus_bin" ] || return 0
    ! car_is_moving || return 0
    local msg="$1" color="${2:-#e2e8f0}" cache="${EVUIOS_RUN_ROOT:-/run/evuios}/dbus_popup_arity" arity="" err=""
    [ -r "$cache" ] && arity="$(tr -d ' \r\n' <"$cache" 2>/dev/null || true)"
    if [ "$arity" = 2 ]; then
        "$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" >/dev/null 2>&1 && return 0
        if err="$("$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" "string:popup" 2>&1 >/dev/null)"; then
            [ -d "${EVUIOS_RUN_ROOT:-/run/evuios}" ] && printf '3\n' >"$cache" 2>/dev/null || true
            return 0
        fi
    else
        if "$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" "string:popup" >/dev/null 2>&1; then
            [ -d "${EVUIOS_RUN_ROOT:-/run/evuios}" ] && printf '3\n' >"$cache" 2>/dev/null || true
            return 0
        fi
        if err="$("$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" 2>&1 >/dev/null)"; then
            [ -d "${EVUIOS_RUN_ROOT:-/run/evuios}" ] && printf '2\n' >"$cache" 2>/dev/null || true
            return 0
        fi
    fi
    [ -z "$err" ] || echo "[EvuiOS] car_popup dbus-send failed: ${err//$'\n'/ }" >&2
    return 0
}
die() {
    echo "错误：$*" >&2
    [ "${POPUP_ON_ERR:-0}" != 1 ] || car_popup "[错误] EvuiOS：$*" "#ef4444"
    exit 1
}
info() { echo "==> $*"; }
confirm() {
    printf '%s [y/N] ' "$1" >&2
    local answer
    if [ -t 0 ]; then
        read -r answer || { echo "已取消" >&2; exit 1; }
    elif ! read -r answer </dev/tty; then
        die "需要在车机的交互式 root shell 中确认"
    fi
    case "$answer" in y|Y|yes) ;; *) echo "已取消" >&2; exit 1 ;; esac
}

COMMAND="${1:-install}"
[ $# -eq 0 ] || shift
FILE="" PROGRAM="" START=1 PURGE=0 FORCE=0 PARKED=0
case "$COMMAND" in
    help|-h|--help) usage; exit 0 ;;
    check|install|update|start|stop|pair|status|probe|browser|rollback|uninstall) ;;
    *) usage >&2; exit 64 ;;
esac
while [ $# -gt 0 ]; do
    case "$COMMAND:$1" in
        check:--file|install:--file|update:--file) FILE="${2:?请指定整机包路径}"; shift 2 ;;
        install:--parked|update:--parked|start:--parked) PARKED=1; shift ;;
        install:--no-start|update:--no-start) START=0; shift ;;
        install:--no-popup|update:--no-popup|start:--no-popup|stop:--no-popup|rollback:--no-popup|uninstall:--no-popup) POPUP=0; shift ;;
        uninstall:--purge) PURGE=1; shift ;;
        uninstall:--force) FORCE=1; shift ;;
        browser:--program) PROGRAM="${2:?请指定程序路径}"; shift 2 ;;
        *) die "无效选项 $1。请在车机 root shell 直接运行，无需 --host 或 --port" ;;
    esac
done
export EVUIOS_POPUP="$POPUP"
[ "$(id -u)" = 0 ] && [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] ||
    die "请在 AMD 车机的 Linux root shell 中运行"

WORK="$(mktemp -d /run/evui-install.XXXXXXXX)"
STAGE=""
cleanup() {
    rm -rf -- "$WORK"
    [ -z "$STAGE" ] || rm -rf -- "$STAGE"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

CF_WINNER_IP=""
cf_is_public_ipv4() {
    local ip="${1:-}" a b c d
    [[ "$ip" =~ ^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})$ ]] || return 1
    a="${BASH_REMATCH[1]}" b="${BASH_REMATCH[2]}" c="${BASH_REMATCH[3]}" d="${BASH_REMATCH[4]}"
    [ "$a" -le 255 ] && [ "$b" -le 255 ] && [ "$c" -le 255 ] && [ "$d" -le 255 ] || return 1
    [ "$a" -eq 0 ] || [ "$a" -eq 10 ] || [ "$a" -eq 127 ] || [ "$a" -ge 224 ] && return 1
    [ "$a" -eq 169 ] && [ "$b" -eq 254 ] && return 1
    [ "$a" -eq 192 ] && [ "$b" -eq 168 ] && return 1
    [ "$a" -eq 172 ] && [ "$b" -ge 16 ] && [ "$b" -le 31 ] && return 1
    [ "$a" -eq 100 ] && [ "$b" -ge 64 ] && [ "$b" -le 127 ] && return 1
    [ "$a" -eq 198 ] && { [ "$b" -eq 18 ] || [ "$b" -eq 19 ]; } && return 1
    return 0
}

select_cf_ip_for_host() {
    local host="$1" probe_url="$2" rdir ip dom added dup ex best
    [ "${EVUIOS_NO_CF_PREFER:-0}" != 1 ] || return 1
    if [ -n "${EVUIOS_CF_IP:-}" ] && cf_is_public_ipv4 "$EVUIOS_CF_IP"; then
        CF_WINNER_IP="$EVUIOS_CF_IP"
        return 0
    fi
    if [ -n "$CF_WINNER_IP" ]; then
        return 0
    fi
    local -a cands=()
    if command -v getent >/dev/null 2>&1; then
        for dom in cf.090227.xyz cloudflare.182682.xyz freeyx.cloudflare88.eu.org; do
            added=0
            while read -r ip _; do
                if cf_is_public_ipv4 "$ip"; then
                    dup=0
                    for ex in "${cands[@]}"; do [ "$ex" = "$ip" ] && dup=1 && break; done
                    if [ "$dup" -eq 0 ]; then
                        cands+=("$ip")
                        added=$((added + 1))
                        [ "$added" -ge 3 ] && break
                    fi
                fi
            done < <(getent ahostsv4 "$dom" 2>/dev/null | awk '{print $1}' | sort -u || true)
        done
    fi
    [ "${#cands[@]}" -gt 0 ] || return 1
    rdir="$(mktemp -d "$WORK/cfrace.XXXXXX")"
    local idx=0 pids=()
    for ip in "${cands[@]}"; do
        idx=$((idx + 1))
        (
            local meta code ttot ms
            meta="$(curl -q -4 -fsS --proto '=https' --connect-timeout 2 --max-time 3 \
                --resolve "${host}:443:${ip}" -o /dev/null -w '%{http_code}|%{time_total}' \
                "$probe_url" 2>/dev/null || true)"
            code="${meta%%|*}"
            ttot="${meta#*|}"
            if [ "$code" = 200 ]; then
                ms="$(awk -v t="$ttot" 'BEGIN{printf "%06d", int(t*1000+0.5)}' 2>/dev/null || echo 009999)"
                printf '%s|%s\n' "$ms" "$ip" >"$rdir/ok.$idx"
            fi
        ) &
        pids+=("$!")
    done
    for p in "${pids[@]}"; do wait "$p" 2>/dev/null || true; done
    best="$(cat "$rdir"/ok.* 2>/dev/null | sort -n | head -n1 || true)"
    rm -rf "$rdir"
    [ -n "$best" ] || return 1
    CF_WINNER_IP="${best#*|}"
    info "主源直连受限，已自动优选 Cloudflare 节点 ${CF_WINNER_IP}"
    return 0
}

fetch() {
    local url="$1" dst="$2" host
    # 1. Self-hosted primary direct first (fast connect timeout so fallback triggers promptly).
    if curl -q -fsS --proto '=https' --connect-timeout 8 --max-time 300 --retry 1 -o "$dst" "$url"; then
        return 0
    fi
    # 2. Automatic Cloudflare preferred-IP race fallback (preserving real domain TLS SNI).
    host="$(printf '%s' "$url" | sed -E 's#^https://([^/:]+).*#\1#')"
    if [ -n "$host" ] && [ "$host" != "$url" ] && select_cf_ip_for_host "$host" "$url"; then
        if curl -q -4 -fsS --proto '=https' --connect-timeout 8 --max-time 300 --retry 1 \
            --resolve "${host}:443:${CF_WINNER_IP}" -o "$dst" "$url"; then
            return 0
        fi
        CF_WINNER_IP=""
    fi
    # 3. Optional fallback mirror URL if configured.
    if [ -n "${EVUIOS_FALLBACK_DOWNLOAD:-}" ] && [[ "$url" == "$DOWNLOAD"* ]]; then
        local alt="${EVUIOS_FALLBACK_DOWNLOAD}${url#"$DOWNLOAD"}"
        curl -q -fsS --proto '=https' --connect-timeout 10 --max-time 300 --retry 1 -o "$dst" "$alt" && return 0
    fi
    return 1
}

# An unreadable gear is never treated as P. The explicit flag is reserved
# for noninteractive sessions whose owner has just confirmed parking.
check_motion() {
    local gear speed
    if [ -x /usr/local/bin/get-local-dv ] && command -v timeout >/dev/null; then
        gear="$(timeout 2 /usr/local/bin/get-local-dv VehicleService VAPI_shiftState 2>/dev/null | cut -d"'" -f2 || true)"
        speed="$(timeout 2 /usr/local/bin/get-local-dv VehicleService VAPI_vehicleSpeed 2>/dev/null | cut -d"'" -f2 || true)"
        case "$gear" in
            D|R|N|Drive|Reverse|Neutral|*_[DRN]|*DRIVE|*REVERSE|*NEUTRAL) die "当前不在 P 挡" ;;
        esac
        if [[ "$speed" =~ ^[-+]?[0-9]+([.][0-9]+)?$ ]] && ! awk -v s="$speed" 'BEGIN {exit !(s+0==0)}'; then
            die "车速不为零，已取消"
        fi
        if [[ "$gear" = P || "$gear" = Park ]] && [[ "$speed" =~ ^0+([.]0+)?$ ]]; then return 0; fi
    fi
    info "无法自动确认停车状态，请以车内或特斯拉 App 显示为准"
}
parked() {
    check_motion
    [ "$PARKED" = 1 ] || confirm "确认已停稳、挂 P 挡，并在操作结束前不行驶？"
}
save_manager() {
    [ "$0" -ef "$MANAGER" ] && return 0
    STAGE="$(mktemp -d "$STORE/.install.XXXXXXXX")"
    cp "$0" "$STAGE/evuios.sh"
    mv -f "$STAGE/evuios.sh" "$MANAGER"
}

prepare_package() {
    local index version bytes digest have actual mode
    for tool in sha256sum base64 gzip tar; do command -v "$tool" >/dev/null || die "缺少 $tool"; done
    if [ -n "$FILE" ]; then
        [ -f "$FILE" ] || die "没有找到整机包"
        index="$(dirname "$FILE")"
    else
        command -v curl >/dev/null || die "没有 curl，请使用离线安装"
        index="$WORK"
        for name in repo.json repo.json.sig.json; do
            fetch "$DOWNLOAD/$name" "$index/$name" || die "无法下载系统索引或签名，请检查 HTTPS 连接"
        done
    fi
    # /opt/games is noexec. Only the small, embedded verifier is run from RAM.
    [ -n "$CHECK_SHA256" ] || die "请使用下载站提供的车机安装脚本"
    sed -n 's/^#://p' "$0" | base64 -d | gzip -dc >"$WORK/check"
    [ "$(sha256sum "$WORK/check" | cut -d' ' -f1)" = "$CHECK_SHA256" ] || die "检测程序损坏"
    chmod 700 "$WORK/check"
    "$WORK/check" "$index" >"$WORK/release"
    read -r version bytes digest mode <"$WORK/release"
    info "系统索引验签通过，目标版本 $version"
    [ "$COMMAND" != check ] || return 0
    have="$(cat "$STORE/bin/version" 2>/dev/null || true)"
    if [ "$have" = "$version" ] && [ -s "$STORE/bin/evuios-daemon" ] &&
        [ -s "$STORE/scripts/run_evuios_on_car.sh" ] && [ -s "$STORE/bin/evuios-carcheck" ]; then
        save_manager
        if on_car healthy; then
            info "EvuiOS $version 已在运行，无需重启"
            car_popup "✓ EvuiOS v${version} 已在运行中，无需重启" "#34d399"
        elif [ "$START" = 1 ]; then
            info "已安装 $version，直接从本地恢复"
            parked
            POPUP_ON_ERR=1
            car_popup "EvuiOS v${version} · 检测到本地完整，跳过下载直接恢复..." "#60a5fa"
            on_car start
        else
            info "已安装 $version"
            car_popup "✓ 本地已安装 EvuiOS v${version}" "#34d399"
        fi
        return 0
    fi
    if [ -n "$have" ] && [ "$have" != "$version" ]; then
        awk -v old="$have" -v new="$version" 'BEGIN {
            split(old,a,"[.]"); split(new,b,"[.]")
            for(i=1;i<=3;i++) if(a[i]+0!=b[i]+0) exit !(a[i]+0<b[i]+0)
            exit 1
        }' || die "不允许安装旧版本，请使用 rollback"
    fi
    if [ "$mode" = basic ]; then
        info "基础模式首次安装不会自动授权投屏和热点，原有权限保留"
    else
        info "投屏和热点默认以 root 权限运行，可在应用权限中关闭"
    fi
    parked
    POPUP_ON_ERR=1
    car_popup "EvuiOS 正在安装/更新至 v${version}（零根分区修改）..." "#60a5fa"
    car_popup "[1/4] ✓ 官方签名索引校验通过（目标 v${version}）" "#34d399"
    mkdir -p "$STORE"
    [ "$(df -Pk "$STORE" | awk 'NR==2 {print $4}')" -ge 102400 ] || die "至少需要 100 MB 可用空间"
    STAGE="$(mktemp -d "$STORE/.install.XXXXXXXX")"
    if [ -n "$FILE" ]; then
        car_popup "[2/4] 正在校验本地签名整机包 (v${version})..." "#e2e8f0"
        cp "$FILE" "$STAGE/package"
    else
        info "正在下载 EvuiOS $version"
        car_popup "[2/4] 正在拉取官方签名整机包 (v${version})..." "#e2e8f0"
        fetch "$DOWNLOAD/releases/v$version/$PACKAGE" "$STAGE/package" || die "整机包下载失败"
    fi
    [ "$(wc -c <"$STAGE/package")" -eq "$bytes" ] || die "安装包大小不匹配"
    actual="$(sha256sum "$STAGE/package" | cut -d' ' -f1)"
    [ "$actual" = "$digest" ] || die "整机包与签名索引不符"
    info "官方签名和整机包校验通过"
    car_popup "[2/4] ✓ 整机包下载与 Ed25519 签名校验通过" "#34d399"
    check_motion
    cp "$0" "$STAGE/evuios.sh"
    on_car preflight "$bytes"
    mv "$STAGE/package" "$STORE/.incoming/package"
    on_car activate "$START" "$bytes" "$digest"
    mv -f "$STAGE/evuios.sh" "$MANAGER"
    info "安装完成。在车机上运行 bash $MANAGER status 查看状态"
}

# Shared with in-car OTA. build_linux_amd64.sh extracts this exact body.
on_car() {
    bash -s -- "$@" <<'REMOTE'
set -euo pipefail
umask 022
PATH="$PATH:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
STORE="${EVUIOS_STORE_ROOT:-/opt/games/usr/evuios}"
RUN="${EVUIOS_RUN_ROOT:-/run/evuios}"
export EVUIOS_STORE_ROOT="$STORE" EVUIOS_RUN_ROOT="$RUN"
ICON_ROOTS="${EVUIOS_ICON_ROOTS:-/run/appstore/merged-webapps /usr/tesla/UI/assets/web-apps}"
# Directories that belong to the release. Everything else under $STORE is the owner's.
PARTS="bin scripts local-repos apps/evuios.hub apps/EvuiOSHub"
# Same as qtcar-bridge/car_table.json; a test compares them.
PLUGIN_FIRMWARE="2026.26.200.11"
POPUP_ON_ERR=0

car_is_moving() {
    if [ -x /usr/local/bin/get-local-dv ] && command -v timeout >/dev/null 2>&1; then
        local raw_g raw_s gear speed
        raw_g="$(timeout 2 /usr/local/bin/get-local-dv VehicleService VAPI_shiftState 2>/dev/null || true)"
        raw_s="$(timeout 2 /usr/local/bin/get-local-dv VehicleService VAPI_vehicleSpeed 2>/dev/null || true)"
        gear="$(printf '%s\n' "$raw_g" | sed -n "s/.*'\([^']*\)'.*/\1/p" | head -n 1)"
        speed="$(printf '%s\n' "$raw_s" | sed -n "s/.*'\([^']*\)'.*/\1/p" | head -n 1)"
        case "$gear" in
            D|R|N|Drive|Reverse|Neutral|*_[DRN]|*DRIVE|*REVERSE|*NEUTRAL) return 0 ;;
        esac
        if [[ "$speed" =~ ^[-+]?[0-9]+([.][0-9]+)?$ ]] && ! awk -v s="$speed" 'BEGIN {exit !(s+0==0)}'; then
            return 0
        fi
    fi
    return 1
}

car_popup() { # <message> [color]
    [ "${EVUIOS_POPUP:-1}" = 1 ] || return 0
    [ "$STORE" = "/opt/games/usr/evuios" ] || [ "${EVUIOS_POPUP_FORCE:-0}" = 1 ] || return 0
    local dbus_bin
    dbus_bin="$(command -v dbus-send 2>/dev/null || echo /usr/bin/dbus-send)"
    [ -x "$dbus_bin" ] || return 0
    ! car_is_moving || return 0
    local msg="$1" color="${2:-#e2e8f0}" cache="$RUN/dbus_popup_arity" arity="" err=""
    [ -r "$cache" ] && arity="$(tr -d ' \r\n' <"$cache" 2>/dev/null || true)"
    if [ "$arity" = 2 ]; then
        "$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" >/dev/null 2>&1 && return 0
        if err="$("$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" "string:popup" 2>&1 >/dev/null)"; then
            [ -d "$RUN" ] && printf '3\n' >"$cache" 2>/dev/null || true
            return 0
        fi
    else
        if "$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" "string:popup" >/dev/null 2>&1; then
            [ -d "$RUN" ] && printf '3\n' >"$cache" 2>/dev/null || true
            return 0
        fi
        if err="$("$dbus_bin" --system --dest=com.tesla.CenterDisplayDbus --type=method_call \
            --print-reply --reply-timeout=1200 /CenterDisplayDbus \
            com.tesla.CenterDisplayDbus.displayMessage \
            "string:${msg}" "string:${color}" 2>&1 >/dev/null)"; then
            [ -d "$RUN" ] && printf '2\n' >"$cache" 2>/dev/null || true
            return 0
        fi
    fi
    [ -z "$err" ] || echo "[EvuiOS] car_popup dbus-send failed: ${err//$'\n'/ }" >&2
    return 0
}

die() {
    echo "错误：$*" >&2
    [ "${POPUP_ON_ERR:-0}" != 1 ] || car_popup "[错误] EvuiOS：$*" "#ef4444"
    exit 1
}

case "$STORE" in */evuios) ;; *) die "安装目录无效：$STORE" ;; esac

# Whom to tell that EvuiOS has to end: its keeper, or the runsv that would start the next one.
daemon_pid() {
    pid="$(cat "$RUN/daemon.pid" 2>/dev/null || true)"
    [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null || return 0
    # The car may have killed it long ago, and somebody else has the number now.
    [ ! -r "/proc/$pid/comm" ] || grep -qxE 'runsv|evuios-daemon' "/proc/$pid/comm" || return 0
    echo "$pid"
}

stop_daemon() { # [1]: EvuiOS is started again right after this. [seconds]: how long it may take
    pid="$(daemon_pid)"
    if [ -z "$pid" ]; then
        rm -f "$RUN/daemon.pid"
        return 0
    fi
    # Then what apps have changed in the car can stay. Changing it back and forth may make the car's
    # screen begin anew, and with it the window in which the owner follows an update.
    if [ "${1:-0}" = 1 ]; then : >"$RUN/again"; else rm -f "$RUN/again"; fi
    # Above a runsv there is the runsvdir from run_evuios_on_car.sh, which would start that again.
    above="$(sed -n 's/^PPid:[[:space:]]*//p' "/proc/$pid/status" 2>/dev/null || true)"
    case "$(tr '\000' ' ' 2>/dev/null <"/proc/$above/cmdline" || true)" in
    *"runsvdir $RUN/sv "*) kill -TERM "$above" 2>/dev/null || true ;;
    esac
    kill -TERM "$pid" 2>/dev/null || true
    for _ in $(seq 1 $((${2:-30} * 10))); do
        if ! kill -0 "$pid" 2>/dev/null; then
            rm -f "$RUN/daemon.pid"
            return 0
        fi
        sleep 0.1
    done
    rm -f "$RUN/again"
    die "旧进程（${pid}）没有在 ${2:-30} 秒内退出"
}

# What apps have put over files of the car comes out of $RUN/modules. EvuiOS takes it off before it ends,
# but not if it was killed, and clearing that folder would take more with it than what is in it.
uncover() {
    [ -d "$RUN/modules" ] || return 0
    # The place where that folder is mounted, and from there everything that shows something out of it.
    # The last comes first.
    awk -v dir="$(cd "$RUN/modules" && pwd -P)/" '
        {
            device[NR] = $3; source[NR] = $4; place[NR] = $5
            at = $5 == "/" ? "/" : $5 "/"
            if (index(dir, at) == 1 && length(at) >= best) { best = length(at); on = NR }
        }
        END {
            from = (source[on] == "/" ? "/" : source[on] "/") substr(dir, best + 1)
            for (i = NR; i > 0; i--) {
                if (device[i] != device[on] || index(source[i], from) != 1) continue
                gsub(/\\040/, " ", place[i]); gsub(/\\011/, "\t", place[i]); gsub(/\\134/, "\\\\", place[i])
                print place[i]
            }
        }' /proc/self/mountinfo |
        while IFS= read -r place; do umount -l "$place" || exit 1; done && return 0
    echo "应用改过的系统文件没有全部恢复，重启车机后会恢复原样" >&2
    return 1
}

# An icon in the car's own drawer leads nowhere without EvuiOS. Whatever starts next puts up its own.
take_icons_down() {
    for root in $ICON_ROOTS; do
        [ -d "$root" ] || continue
        for dir in "$root"/*/; do
            id="$(basename "$dir")"
            case "$id" in tesla.* | appstore.hub | '*') continue ;; esac
            # Only what EvuiOS itself has made, and marked. Version 1 did not mark it yet.
            if [ "$id" = evuios.hub ] || [ -e "$dir/evuios" ] ||
                { grep -qs "WebApp\.$id\"" "$dir/config" && grep -qs "\"$id\"" "$STORE/state/index.json"; }; then rm -rf "$dir"; fi
        done
    done
}

responds() {
    (exec 3<>/dev/tcp/127.0.0.1/49600 && printf 'GET / HTTP/1.1\r\nHost: 127.0.0.1:49600\r\n\r\n' >&3 &&
        IFS= read -r -t 3 line <&3 && [ "${line#HTTP/1.1 }" != "$line" ]) 2>/dev/null
}

start_daemon() {
    bash "$STORE/scripts/run_evuios_on_car.sh" >/dev/null || return 1
    for _ in $(seq 1 40); do
        if [ -n "$(daemon_pid)" ] && responds; then return 0; fi
        sleep 0.5
    done
    tail -n 15 "$RUN/evuios-daemon.log" >&2 2>/dev/null || true
    return 1
}

check_safe_mode_usb() {
    for usb in /mnt/usb /mnt/media /media /run/media; do
        [ ! -e "$usb/EVUIOS_SAFE_MODE" ] || die "检测到 U 盘里的 EVUIOS_SAFE_MODE 文件，EvuiOS 不会启动。请先拔掉 U 盘"
    done
}

firmware_note() {
    version="$(cat /etc/customer-version 2>/dev/null || true)"
    known="$PLUGIN_FIRMWARE"
    # EvuiOS may have learned more since this script was made.
    [ ! -f "$STORE/car-table" ] || known="$known $(sed -n 's/^firmware //p' "$STORE/car-table" | tr '\n' ' ')"
    case " $known " in *" $version "*) fits=1 ;; *) fits=0 ;; esac
    if [ -n "$version" ] && [ "$fits" = 1 ]; then
        echo "固件：${version}，在适配表中，原生插件加载时还会核对库标识"
    elif [ -n "$version" ]; then
        known="${known% }"
        echo "固件：${version}，未列入适配表。原生库标识不匹配时插件不会加载"
    else
        echo "固件：无法识别版本"
    fi
}

entry_note() {
    local root hub
    for root in $ICON_ROOTS; do
        hub="$root/evuios.hub"
        if [ -s "$hub/config" ] && [ -s "$hub/webapp.json" ] && [ -s "$hub/icon.png" ]; then
            echo "入口：已找到 EvuiOS 图标和配置文件，请在车机应用抽屉里确认是否显示"
            return
        fi
    done
    echo "入口：车机应用目录里缺少 EvuiOS 图标或配置文件"
}

# Changes that must be undone while EvuiOS is still running.
active_changes() {
    for f in vehicle-ledger settings index; do
        [ -f "$STORE/state/$f.json" ] || continue
        flat="$(tr -d ' \n\t' <"$STORE/state/$f.json")"
        case "$f:$flat" in
        "vehicle-ledger:{}" | "vehicle-ledger:null") continue ;;
        vehicle-ledger:*) echo "$f"; continue ;;
        esac
        # The last three are what version 1 wrote.
        for key in oem_extras oem_enhancements vehicle_overrides pending_rollbacks; do
            case "$flat" in
            *"\"$key\":[]"* | *"\"$key\":{}"*) ;;
            *"\"$key\":"*) echo "$key" ;;
            esac
        done
    done
}

# Whether an app that the owner has given every right brings a program that undoes what it has done.
wants_to_undo() {
    grants="$(tr -d ' \n\t' 2>/dev/null <"$STORE/state/grants.json" || true)"
    case "$grants" in
    *'"root":"always"'* | *'"root":"every_time"'*) grep -qs '"cleanup": *"' "$STORE/state/apps.json" ;;
    *) return 1 ;;
    esac
}

do_preflight() {
    [ "$(id -u)" = 0 ] || die "需要 root 用户"
    [ "$(uname -m)" = x86_64 ] || die "只支持 x86_64 车机，当前是 $(uname -m)"
    for tool in tar gzip; do command -v "$tool" >/dev/null 2>&1 || die "车机缺少 $tool"; done
    mkdir -p "$STORE" 2>/dev/null && [ -w "$STORE" ] || die "安装目录不可写：$STORE"
    free_kb="$(df -Pk "$STORE" | awk 'NR == 2 { print $4 }')"
    # Shell installs have already staged the package on this filesystem.
    [ "$((free_kb + ${1:-0} / 1024))" -ge 102400 ] || die "空间不足：至少需要 100 MB，现在剩余 $((free_kb / 1024)) MB"
    check_safe_mode_usb
    firmware_note
    rm -rf "$STORE/.incoming"
    mkdir -p "$STORE/.incoming"
}

# Read once by the next start, which tells the owner.
record() {
    mkdir -p "$STORE/state"
    printf '{"result":"%s","version":"%s"}' "$1" "$2" >"$STORE/state/update.json"
}

put_back() {
    stop_daemon || true
    # An older version may not know about it.
    uncover || true
    take_icons_down
    for part in $PARTS; do
        rm -rf "${STORE:?}/$part"
        [ ! -e "$STORE/.previous/$part" ] || mv "$STORE/.previous/$part" "$STORE/$part"
    done
    # The new version may already have converted settings and data.
    for part in state data; do
        [ -d "$STORE/.previous/$part" ] || continue
        rm -rf "${STORE:?}/$part"
        mv "$STORE/.previous/$part" "$STORE/$part"
    done
    if [ -d "$STORE/.previous/installed" ]; then
        for cur in "$STORE/apps"/*/; do
            [ -d "$cur" ] || continue
            id="$(basename "$cur")"
            case "$id" in
            evuios.hub | EvuiOSHub) continue ;;
            esac
            [ -d "$STORE/.previous/installed/$id" ] || rm -rf "${STORE:?}/apps/$id"
        done
    fi
    for dir in "$STORE/.previous/installed"/*/; do
        id="$(basename "$dir")"
        [ -d "$dir" ] || continue
        # Its versions have to match the list of apps restored above.
        rm -rf "${STORE:?}/apps/$id"
        mv "$dir" "$STORE/apps/$id"
    done
    rm -rf "$STORE/.previous"
}

restore_previous() {
    echo "启动失败，正在恢复安装前的版本" >&2
    car_popup "✗ 新版本启动失败，正在自动回滚至安装前版本..." "#ef4444"
    failed="$(cat "$STORE/bin/version" 2>/dev/null || true)"
    put_back
    [ ! -d "$STORE/bin" ] || record restored "$failed"
    if [ "$1" = 1 ] && start_daemon; then
        car_popup "✓ 已自动恢复并启动安装前版本" "#fbbf24"
        die "安装失败，已恢复并启动原来的版本"
    fi
    die "安装失败，已恢复到安装前的状态"
}

do_roll_back() { # [crashed]: the keeper gave up on this version
    POPUP_ON_ERR=1
    [ -f "$STORE/.previous/version" ] || die "没有保留上一个版本"
    car_popup "EvuiOS 正在退回上一个版本（保留个人数据）..." "#fbbf24"
    left="$(cat "$STORE/bin/version" 2>/dev/null || true)"
    put_back
    record "${1:-rolled_back}" "$left"
    start_daemon || die "已退回上一个版本，但没有启动成功，日志见上"
    ver="$("$RUN/bin/evuios-daemon" --version)"
    echo "已退回，版本 ${ver}"
    car_popup "✓ EvuiOS 已退回至 v${ver} 并启动就绪" "#34d399"
}

do_activate() { # <start: 0|1> <package size in bytes>
    POPUP_ON_ERR=1
    incoming="$STORE/.incoming"
    [ "$(wc -c <"$incoming/package" | tr -d ' ')" = "$2" ] || die "上传不完整，请重试"
    if [ -n "${3:-}" ]; then
        [ "$(sha256sum "$incoming/package" | cut -d' ' -f1)" = "$3" ] || die "暂存的安装包发生变化"
    fi
    car_popup "[3/4] 正在预检新版本二进制 (--self-test)..." "#e2e8f0"
    tar -xzf "$incoming/package" -C "$incoming"
    for part in $PARTS; do [ -d "$incoming/evuios/$part" ] || die "安装包不完整，缺少 $part"; done
    # Pre-switch offline self-test BEFORE touching the currently running daemon (0s downtime on bad archive).
    if [ -s "$incoming/evuios/bin/evuios-daemon" ]; then
        mkdir -p "$RUN"
        cp -f "$incoming/evuios/bin/evuios-daemon" "$RUN/.selftest-daemon"
        chmod 700 "$RUN/.selftest-daemon"
        if ! "$RUN/.selftest-daemon" --self-test --store-root "$STORE" >/dev/null 2>&1; then
            rm -f "$RUN/.selftest-daemon"
            rm -rf "$incoming"
            die "新版本自检（--self-test）未通过，已中止升级并保留当前运行版本"
        fi
        rm -f "$RUN/.selftest-daemon"
    fi
    car_popup "[3/4] ✓ 新版本自检通过，正在写入持久化目录（零根分区修改）..." "#e2e8f0"

    was_running=0
    [ -z "$(daemon_pid)" ] || was_running=1
    stop_daemon "$1"
    rm -rf "$STORE/.previous"
    mkdir -p "$STORE/.previous/apps" "$STORE/apps" "$STORE/state"
    [ ! -d "$STORE/bin" ] || cat "$STORE/bin/version" >"$STORE/.previous/version" 2>/dev/null || echo 0.1.0 >"$STORE/.previous/version"
    cp -a "$STORE/state" "$STORE/.previous/state"
    # App data (SQLite / configs) is mutated in place, so copy it independently when space allows;
    # installed package directories are immutable and safe to hard-link (`cp -al`).
    if [ -d "$STORE/data" ]; then
        data_kb="$(du -sk "$STORE/data" 2>/dev/null | awk '{print $1}')"
        avail_kb="$(df -Pk "$STORE" | awk 'NR == 2 { print $4 }')"
        if [ -n "$data_kb" ] && [ -n "$avail_kb" ] && [ "$((data_kb * 2 + 51200))" -lt "$avail_kb" ]; then
            cp -a "$STORE/data" "$STORE/.previous/data" 2>/dev/null || rm -rf "$STORE/.previous/data"
        fi
    fi
    [ ! -d "$STORE/apps" ] || cp -al "$STORE/apps" "$STORE/.previous/installed" 2>/dev/null || rm -rf "$STORE/.previous/installed"
    rm -rf "$STORE/sdk"
    for part in $PARTS; do
        [ ! -e "$STORE/$part" ] || mv "$STORE/$part" "$STORE/.previous/$part"
        mv "$incoming/evuios/$part" "$STORE/$part"
    done
    rm -rf "$incoming"
    new_ver="$(cat "$STORE/bin/version" 2>/dev/null || true)"
    [ ! -f "$STORE/.previous/version" ] || record done "$new_ver"
    car_popup "[3/4] ✓ 持久化组件部署完成 (v${new_ver})" "#34d399"
    if [ "$1" = 1 ]; then
        car_popup "[4/4] 正在启动新版本并执行 5 秒看门狗健康核验..." "#e2e8f0"
        start_daemon || restore_previous "$was_running"
        # Strict 5-second health watchdog: verify live daemon answers & reports expected new version.
        watchdog_ok=0
        for _tick in $(seq 1 20); do
            if [ -n "$(daemon_pid)" ] && responds && [ "$("$RUN/bin/evuios-daemon" --version 2>/dev/null || true)" = "$new_ver" ]; then
                watchdog_ok=1
                break
            fi
            sleep 0.25
        done
        if [ "$watchdog_ok" -ne 1 ]; then
            car_popup "✗ 5 秒看门狗核验超时，正在自动热回滚至上一版本..." "#ef4444"
            restore_previous "$was_running"
        fi
        # From here on the keeper goes back by itself if the new version keeps crashing.
        [ ! -f "$STORE/.previous/version" ] || touch "$STORE/.previous/ready"
        ver="$("$RUN/bin/evuios-daemon" --version)"
        echo "已启动，版本 ${ver}"
        entry_note
        car_popup "✓ EvuiOS v${ver} 热升级并通过 5 秒看门狗核验！" "#34d399"
    else
        take_icons_down
        car_popup "✓ EvuiOS v${new_ver} 已部署（未启动，可稍后运行 start 启动）" "#34d399"
    fi
    # Kept for going back later; EvuiOS removes it after two weeks. Nothing to keep after a first install.
    if [ ! -f "$STORE/.previous/version" ]; then
        rm -rf "$STORE/.previous"
        [ -f "$STORE/state/privacy.json" ] || echo "第一次使用请先在车内打开“设置”，设置隐私密码"
    fi
}

do_start() {
    POPUP_ON_ERR=1
    [ -f "$STORE/scripts/run_evuios_on_car.sh" ] || die "还没有安装，请先运行 install"
    car_popup "EvuiOS 正在启动守护进程、顶栏与应用抽屉图标..." "#60a5fa"
    check_safe_mode_usb
    stop_daemon 1
    start_daemon || die "启动失败，日志见上"
    ver="$("$RUN/bin/evuios-daemon" --version)"
    echo "已启动，版本 ${ver}"
    entry_note
    car_popup "✓ EvuiOS v${ver} 已启动就绪" "#34d399"
}

do_stop() {
    POPUP_ON_ERR=1
    car_popup "EvuiOS 正在停止服务并卸载内存挂载..." "#fbbf24"
    stop_daemon
    uncover || die "没有清理 ${RUN}"
    take_icons_down
    rm -rf "${RUN:?}"
    echo "已停止。应用和设置都已保留"
    car_popup "✓ EvuiOS 已停止，所有应用与设置均已保留" "#34d399"
}

do_pair() {
    [ "$(id -u)" = 0 ] && [ -S "$RUN/channel-evui.remote/door.sock" ] && responds || die "需要已运行的远程服务和管理员 SSH"
    local client from server to ticket host_url
    read -r client from server to <<<"${SSH_CONNECTION:-}"
    for ip in "$client" "$server"; do
        if [[ "$ip" =~ ^100\.([0-9]+)\.[0-9]+\.[0-9]+$ ]] && (( BASH_REMATCH[1] >= 64 && BASH_REMATCH[1] <= 127 )); then
            continue
        fi
        if [[ "${ip,,}" =~ ^fd7a:115c:a1e0:[0-9a-f:]+$ ]]; then
            continue
        fi
        die "请从自己的电脑通过 Tailscale 地址直接连接车机"
    done
    [ "$client" != "$server" ] || die "请从自己的电脑发起"
    umask 077
    ticket="$(mktemp "$RUN/.pair.XXXXXX")"
    printf '%s %s\n' "$client" "$server" >"$ticket"
    mv -f "$ticket" "$RUN/owner-pair"
    if [[ "$server" == *:* ]]; then
        host_url="[$server]"
    else
        host_url="$server"
    fi
    echo "仅限本次 SSH 所在的电脑，请在 30 分钟内打开 http://$host_url:49601/settings#pair 并验证隐私密码。提交一次后失效。"
}

do_healthy() {
    [ -n "$(daemon_pid)" ] && responds &&
        [ "$("$RUN/bin/evuios-daemon" --version)" = "$(cat "$STORE/bin/version")" ]
}

do_status() {
    local boot
    if [ ! -d "$STORE/bin" ]; then
        echo "状态：未安装"
    elif [ -n "$(daemon_pid)" ] && responds; then
        echo "状态：运行中，版本 $("$RUN/bin/evuios-daemon" --version)"
        entry_note
    else
        echo "状态：已安装，未运行（用 start 启动）"
    fi
    # Only the first group of the Linux boot ID is needed to compare two checks.
    if IFS=- read -r boot _ 2>/dev/null </proc/sys/kernel/random/boot_id; then
        echo "车机本次开机编号：$boot（系统重启后会变）"
    fi
    firmware_note
    if [ -f "$RUN/basic-mode" ]; then
        echo "基础模式：原生插件停用，车辆总线只读"
    elif [ -s "$RUN/apps/EvuiOSHub/libEvuiOsHubView.so" ]; then
        echo "原生插件已准备，实际能力以车辆与系统页为准"
    fi
    [ -d "$STORE/bin" ] || return 0
    [ -z "$(active_changes)" ] || echo "提示：有已生效的车辆设置，卸载前请先在设置里恢复原厂默认"
}

# EvuiOS finds the car's browser by itself; this is for a car that keeps it somewhere else.
do_browser() { # <program>
    [ -d "$STORE/bin" ] || die "还没有安装，请先运行 install"
    path="$(readlink -f "$1" 2>/dev/null || true)"
    [ -n "$path" ] && [ -f "$path" ] && [ -x "$path" ] || die "车机上没有这个程序：$1"
    grep -qsxF "$path" "$STORE/browsers" || echo "$path" >>"$STORE/browsers"
    echo "已记住。请在车机屏幕上重新打开 EvuiOS"
}

# Answers in one go what cannot be answered without a car, and changes nothing: what it tries out
# happens in the car's memory, in the folder of EvuiOS, or where only this script sees it, and is gone
# afterwards. What comes after "=== 资料 ===" is for whoever works on EvuiOS and goes only to the file
# on the computer.
do_probe() {
    set +e +o pipefail
    export LC_ALL=C
    try="$(mktemp -d /run/evuios-probe.XXXXXX 2>/dev/null || mktemp -d)"
    there="$STORE/.probe.$$"
    trap 'rm -rf "$try" "$there"' EXIT
    more="$try/more" tools=/usr/local/bin
    : >"$more"

    has() { command -v "$1" >/dev/null 2>&1 && echo 有 || echo 没有; }
    # The car's own commands may wait for something that never comes, and leave others behind that do.
    # So nobody waits at a pipe for them.
    brief() { # <seconds> <command> …
        if command -v timeout >/dev/null 2>&1; then timeout "$@"; else shift && "$@"; fi >"$try/out" 2>"$try/err"
        code=$?
        cat "$try/out"
        cat "$try/err" >&2
        return $code
    }
    row() {
        line="$(tr '\000\n\t' '   ' | sed 's/  */ /g; s/^ //; s/ $//' | cut -c "1-${1:-400}")"
        echo "${line:-没有}"
    }
    keep() { { echo; echo "## $1"; head -n "${2:-300}"; } >>"$more"; }
    clock() { cut -d' ' -f1 /proc/uptime 2>/dev/null; }
    since() { awk -v from="$1" '{ printf "%.2f", $1 - from }' /proc/uptime 2>/dev/null; }
    veil() { sed -E 's/100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]+\.[0-9]+/<Tailscale 地址>/g'; }
    running() { grep -lx "$1" /proc/[0-9]*/comm 2>/dev/null | cut -d/ -f3; }
    words() { tr '\000' '\n' 2>/dev/null <"/proc/$1/$2"; }
    same() { [ "$(stat -Lc %d:%i "$1" 2>/dev/null)" = "$(stat -Lc %d:%i "$2" 2>/dev/null)" ]; }
    chain() { # <pid>: it, who started it, and so on
        p="$1" up=""
        while [ "${p:-0}" -gt 0 ] 2>/dev/null && [ -r "/proc/$p/comm" ]; do
            up="$up${up:+ ← }$(cat "/proc/$p/comm" 2>/dev/null)"
            p="$(awk '/^PPid:/ { print $2 }' "/proc/$p/status" 2>/dev/null)"
        done
        echo "${up:-读不到}"
    }
    limits() { # <pid>
        [ -r "/proc/$1/cgroup" ] || return 0
        while IFS=: read -r _ kinds at; do
            case ",$kinds," in
            ,,) set -- "/sys/fs/cgroup${at%/}/memory.max" "/sys/fs/cgroup${at%/}/pids.max" ;;
            *,memory,*) set -- "/sys/fs/cgroup/memory${at%/}/memory.limit_in_bytes" ;;
            *,pids,*) set -- "/sys/fs/cgroup/pids${at%/}/pids.max" ;;
            *) continue ;;
            esac
            for f in "$@"; do
                [ -r "$f" ] || continue
                v="$(cat "$f")"
                [ "${#v}" -lt 17 ] && [ "$v" != max ] || v=不限
                printf '%s=%s ' "${f#/sys/fs/cgroup}" "$v"
            done
        done <"/proc/$1/cgroup"
    }
    group_works() {
        for g in /sys/fs/cgroup/memory /sys/fs/cgroup; do
            [ -d "$g" ] && mkdir "$g/evuios-probe" 2>/dev/null || continue
            rmdir "$g/evuios-probe"
            echo "可以（${g}）"
            return
        done
        echo 不可以
    }
    # A copy of the car's own program, but from where EvuiOS keeps its programs.
    runs_here() {
        cp "$(readlink -f "$(command -v sleep)")" "$try/sleep" 2>/dev/null
        "$try/sleep" 0 2>"$try/why" && echo 可以 || echo "不可以（$(tail -n 1 "$try/why" | row 120)）"
    }
    # The same on the drive with the apps, where nothing can be run, but looked at in the way in which a
    # program of an app sees its own files. If this works, nothing has to be copied into memory for it.
    runs_from_drive() {
        [ -d "$STORE" ] || { echo "试不了，还没有装过 EvuiOS"; return; }
        command -v unshare >/dev/null 2>&1 || { echo "试不了，没有 unshare"; return; }
        mkdir "$there" && cp "$(readlink -f "$(command -v sleep)")" "$there/sleep" 2>/dev/null
        "$there/sleep" 0 2>/dev/null && echo "本来就可以" && return
        brief 10 unshare -m sh -c 'mount --make-rprivate / 2>/dev/null
            mount --bind "$1" "$1" && mount -o remount,bind,exec "$1" "$1" && "$1/sleep" 0' sh "$there" 2>"$try/why" &&
            echo 可以 || echo "不可以（$(tail -n 1 "$try/why" | row 160)）"
    }
    # Only for this one command: it has mounts of its own, and nobody else sees what is in them.
    overlay_works() {
        command -v unshare >/dev/null 2>&1 || { echo "试不了，没有 unshare（内核$(grep -qw overlay /proc/filesystems 2>/dev/null && echo 支持 || echo 没有列出)）"; return; }
        low=/etc
        [ ! -d /usr/tesla/UI/assets/web-apps ] || low=/usr/tesla/UI/assets/web-apps
        mkdir -p "$try/up" "$try/work" "$try/on"
        brief 10 unshare -m sh -c 'mount --make-rprivate / 2>/dev/null
            mount -t overlay overlay -o "lowerdir=$1,upperdir=$2/up,workdir=$2/work" "$2/on" && mkdir "$2/on/evuios-probe"' sh "$low" "$try" 2>"$try/why" &&
            echo "可以盖在 $low 上" || echo "不可以（$(tail -n 1 "$try/why" | row 160)）"
    }
    # What an ordinary program of an app is kept in. Ends at once and leaves nothing.
    spaces_work() {
        command -v unshare >/dev/null 2>&1 || { echo "试不了，没有 unshare"; return; }
        brief 10 unshare -m -u -i -n -p -f true 2>"$try/why" && echo 可以 || echo "不可以（$(tail -n 1 "$try/why" | row 160)）"
    }
    # /proc/net/tcp: state 0A waits for connections, 01 is one.
    addresses() { # <port> <state> <2: our end, 3: theirs>
        awk -v port=":$(printf '%04X' "$1")" -v state="$2" -v c="$3" '
            $4 == state && substr($2, length($2) - 4) == port { a = substr($c, 1, length($c) - 5); print substr(a, length(a) - 7) }
        ' /proc/net/tcp /proc/net/tcp6 2>/dev/null | sort -u | while read -r a; do
            printf '%d.%d.%d.%d ' "0x${a:6:2}" "0x${a:4:2}" "0x${a:2:2}" "0x${a:0:2}"
        done | veil
    }

    echo "【系统】"
    firmware_note
    echo "内核 $(uname -r)，用户 $(id -un)，开机 $(awk '{ print int($1 / 3600) }' /proc/uptime 2>/dev/null) 小时"
    echo "系统时间 $(date '+%F %T %Z %z')，/etc/localtime 是 $(readlink -f /etc/localtime 2>/dev/null || echo 没有)，时区资料 $([ -d /usr/share/zoneinfo ] && echo 有 || echo 没有)"
    grep -E ' (/|/opt/games|/opt/games/usr|/run|/tmp|/home) ' /proc/mounts 2>/dev/null | cut -d' ' -f2-4 | cut -c 1-160
    df -h "$(dirname "$STORE")" 2>/dev/null | tail -n 1
    echo "内存：$(awk '/^(MemTotal|MemAvailable|SwapTotal|SwapFree):/ { printf "%s %d MB，", $1, $2 / 1024 }' /proc/meminfo 2>/dev/null)交换区 $(sed 1d /proc/swaps 2>/dev/null | awk '{ print $1, $2 }' | row)"
    echo "内存压力 $(row 160 2>/dev/null </proc/pressure/memory || echo 没有统计)，单个程序的实际占用$([ -r /proc/self/smaps_rollup ] && echo 读得到 || echo 读不到)"
    if [ -f /sys/fs/cgroup/cgroup.controllers ]; then kind="v2（$(row </sys/fs/cgroup/cgroup.controllers)）"; else kind="v1（$(ls /sys/fs/cgroup 2>/dev/null | row)）"; fi
    echo "cgroup ${kind}，建子组$(group_works)，这次登录的限额：$(limits $$ | row)"
    echo "内核防护：$(cat /sys/kernel/security/lsm 2>/dev/null || echo 读不到)，seccomp $([ -e /proc/sys/kernel/seccomp ] && echo 有 || echo 没有)，XPin $(cat /sys/kernel/security/xpin/enforce 2>/dev/null || echo 没有)，不受 XPin 限制的：$(grep -hsE '^inherit' /etc/exceptions.xpin | row)"
    echo "从 ${try%/*} 运行程序：$(runs_here)"
    echo "从 $STORE 运行程序，换一种挂载方式后：$(runs_from_drive)"
    echo "叠加目录：$(overlay_works)"
    echo "给程序单独的进程、文件和网络空间：$(spaces_work)，内核有的：$(ls /proc/self/ns 2>/dev/null | row)"

    echo "【开机与后台】"
    echo "1 号进程 $(row </proc/1/comm)，运行模式 $(readlink -f /run/runit/runsvdir/current 2>/dev/null || echo 没有)，共有：$(ls /etc/sv/run-modes 2>/dev/null | row)"
    echo "这次登录：$(chain $$)"
    for n in sshd tailscaled appstore-daemon evuios-daemon; do
        p="$(running "$n" | head -n 1)"
        [ -z "$p" ] || echo "${n}：$(chain "$p")，限额：$(limits "$p" | row)"
    done
    echo "直接挂在 1 号进程下的：$(for p in $(grep -lE '^PPid:[[:space:]]+1$' /proc/[0-9]*/status 2>/dev/null | cut -d/ -f3); do cat "/proc/$p/comm" 2>/dev/null; done | sort | uniq -c | row 800)"
    helper="$(ls /sbin/runmode_helper /usr/sbin/runmode_helper 2>/dev/null | head -n 1)"
    if [ -n "$helper" ]; then
        echo "切换运行模式时要结束的后台程序：$(sed -n '/^orphaned_pids/,/^}/p' "$helper" | row 600)"
        keep "$helper" 400 <"$helper"
    else
        echo "没有找到 runmode_helper"
    fi
    # Not with "grep -r": it would wait for ever at the pipes of the services.
    brief 20 find /etc/runit /etc/sv /etc/init.d /etc/rc.local /etc/profile.d -type f -exec grep -HnE \
        '(^[[:space:]]*|(^|[^A-Za-z_-])(exec|source|\.|sh|bash|-[efrx]) +)"?/(opt/games/usr|home|var/(etc|lib|opt|spool))/' {} + 2>/dev/null | cut -c 1-240 >"$try/writable"
    echo "开机脚本里用到可写分区的有 $(wc -l <"$try/writable" | tr -d ' ') 处，crond $(has crond)"
    keep "开机脚本里用到可写分区的地方" <"$try/writable"
    # Whether what an app puts over files of the car is seen by everybody.
    spread() { awk '$5 == "/" { for (i = 7; $i != "-" && i <= NF; i++) print $i }' "/proc/$1/mountinfo" 2>/dev/null | row 60; }
    echo "这次登录看到的目录和 1 号进程$([ "$(readlink /proc/self/ns/mnt)" = "$(readlink /proc/1/ns/mnt)" ] && echo 相同 || echo 不同)，挂载会不会传给别的空间：$(spread self)"
    echo "被别的目录盖住的系统位置：$(awk '$5 ~ /^\/(etc|sbin|bin|lib|usr)\// { print $5 }' /proc/self/mountinfo 2>/dev/null | sort -u | row 600)"
    echo "内存不够时先关谁（越大越先）：$(for n in QtCar tesla-chromium sshd tailscaled evuios-daemon; do
        p="$(running "$n" | head -n 1)"
        [ -z "$p" ] || printf '%s %s，' "$n" "$(cat "/proc/$p/oom_score_adj" 2>/dev/null)"
    done)"

    echo "【图标与界面】"
    for r in $ICON_ROOTS; do [ ! -d "$r" ] || echo "图标目录 ${r}：$([ -w "$r" ] && echo 可写 || echo 只读)，$(ls "$r" | wc -l | tr -d ' ') 个图标"; done
    [ ! -d /opt/games/usr/appstore ] || echo "另外装有 PlaidBox $(row 40 2>/dev/null </opt/games/usr/appstore/current_version)"
    echo "图标的名字规则：$(grep -hsE '\^\[a-z' /etc/sandbox/sandbox.bash | row)"
    echo "原车应用的 app.conf：$(brief 30 find /usr /opt -name app.conf 2>/dev/null | head -n 5 | row)"
    for p in $(running QtCar); do
        [ "$(readlink "/proc/$p/ns/mnt")" = "$(readlink /proc/self/ns/mnt)" ] && at=和我们相同 || at="是单独的，图标目录$(same "/proc/$p/root/usr/tesla/UI/assets/web-apps" /usr/tesla/UI/assets/web-apps && echo 相同 || echo 不同)"
        echo "QtCar：$(readlink "/proc/$p/exe")，用户编号 $(awk '/^Uid:/ { print $2 }' "/proc/$p/status")，看到的目录${at}，挂载从哪里传来：$(spread "$p")"
        echo "QtCar 由谁启动：$(chain "$p")，服务状态 $(brief 5 sv status qtcar 2>&1 | row 160)"
        echo "QtCar 里外来的库：$(awk '$6 ~ /^\// && $6 !~ /^\/(usr|lib|lib64|dev|memfd:|SYSV)/ { print $6 }' "/proc/$p/maps" 2>/dev/null | sort -u | row)，加载设置：$(words "$p" environ | grep -E '^(LD_|QT_PLUGIN)' | row)"
    done
    echo "窗口：DISPLAY=${DISPLAY:-未设置}，$(ls /tmp/.X11-unix 2>/dev/null | row)，xprop $(has xprop)，xdotool $(has xdotool)，wmctrl $(has wmctrl)，imlib2_grab $(has imlib2_grab)"
    [ "$(has xprop)" = 没有 ] || echo "窗口管理器：$(DISPLAY="${DISPLAY:-:0}" brief 5 xprop -root _NET_SUPPORTING_WM_CHECK _NET_ACTIVE_WINDOW 2>&1 | row 200)"

    echo "【浏览器】"
    for b in /usr/lib/tesla-chromium/tesla-chromium /usr/tesla/UI/bin/tesla-chromium /usr/bin/tesla-chromium /usr/bin/chromium; do
        [ ! -x "$b" ] || echo "${b}：$(brief 10 "$b" --version 2>/dev/null | head -n 1)"
    done
    echo "单独的网络：$(for n in /run/netns/* /var/run/netns/*; do [ ! -e "$n" ] || echo "${n##*/}"; done | sort -u | row)"
    for p in $(ls -l /proc/[0-9]*/exe 2>/dev/null | sed -n 's|^.* /proc/\([0-9]*\)/exe -> .*chrom.*$|\1|p'); do
        exe="$(readlink "/proc/$p/exe")"
        case "$exe" in *crashpad*) continue ;; esac
        ! words "$p" cmdline | grep -q '^--type=' || continue
        net="$(readlink "/proc/$p/ns/net")" at=和主机共用网络
        if [ "$net" != "$(readlink /proc/self/ns/net)" ]; then
            at=在单独的网络里
            for n in /run/netns/* /var/run/netns/*; do [ "net:[$(stat -Lc %i "$n" 2>/dev/null)]" != "$net" ] || at="在单独的网络 ${n##*/} 里"; done
        fi
        # The same questions that EvuiOS asks before it takes somebody for the car's screen.
        case "$exe" in
        /usr/*) same "/proc/$p/exe" "$exe" && known="EvuiOS 认得" || known="EvuiOS 不认得，和主机上的不是同一个文件" ;;
        *) known="EvuiOS 不认得，不在 /usr 里" ;;
        esac
        echo "正在运行 ${exe}（$(words "$p" cmdline | sed -n 's|^--user-data-dir=.*/||p' | head -n 1)）：用户编号 $(awk '/^Uid:/ { print $2 }' "/proc/$p/status")，${at}，$known"
        # For the microphone, devices on a cable, and Bluetooth.
        echo "它能看到的设备：$(for d in dev/snd dev/video0 dev/bus/usb run/dbus/system_bus_socket; do [ ! -e "/proc/$p/root/$d" ] || printf '/%s ' "$d"; done | row)"
    done
    for f in /etc/sv/chromium*/run /usr/bin/configure-chromium /etc/sandbox.d/vars/chromium*.vars; do
        [ ! -f "$f" ] || grep -nEi 'netns|net=|sandbox|minijail|unshare|profile' "$f" | cut -c 1-300 | keep "$f 里和网络、沙箱有关的行" 80
    done

    echo "【车辆数据】"
    echo "车机自带的命令：$(for c in get-local-dv set-local-dv sdv ldvs lv keep-ice-alive-permissive screenshot; do
        [ ! -x "$tools/$c" ] || printf '%s ' "$c"
        # How they do it is what EvuiOS would have to do itself.
        [ ! -f "$tools/$c" ] || [ "$(head -c 2 "$tools/$c")" != '#!' ] || keep "$tools/$c" 150 <"$tools/$c"
    done | row)"
    : >"$try/all"
    for s in CenterDisplay VehicleService CarServer Media Navigation Connectivity; do
        [ -x "$tools/ldvs" ] || break
        from="$(clock)"
        brief 15 "$tools/ldvs" "$s" 2>/dev/null | sed '1s/^[[:space:]]*true[[:space:]]*//' >"$try/list"
        [ -s "$try/list" ] || continue
        echo "$s 有 $(wc -l <"$try/list" | tr -d ' ') 个信号，读一遍用了 $(since "$from") 秒"
        # Names only, in whatever way they are written. What they say about the car and its owner stays there.
        sed -nE 's/^[^A-Za-z_]*([A-Za-z_][A-Za-z0-9_]*).*/\1/p' "$try/list" | sort -u | keep "$s 的信号名" 20000
        sed "s/^/$s,/" "$try/list" >>"$try/all"
    done
    # The signals of qtcar-bridge/car_table.json, and what else goes by that name.
    for name in VAPI_shiftState VAPI_vehicleSpeed NAV_vehicleSpeedMph VAPI_usableBatteryLevel VAPI_batteryLevel GUI_dayMode CD_displayState \
        GUI_backupCameraShowing GUI_blindspotCameraShowing LOC_estimatedLat LOC_estimatedLon GUI_otaBlocked \
        VAPI_isLocked VAPI_locked VAPI_doorState VAPI_frontTrunkLatch VAPI_chargePortDoor DOOR_rearTrunkLatch DOOR_frontTrunkLatch VAPI_trunkLiftgateState \
        VAPI_chargingState GUI_chargeState VAPI_chargerPower VAPI_chargeLimitSoc VAPI_chargePortType GUI_chargePortType \
        GUI_isRightHandDrive VAPI_isRightHandDrive VAPI_insideTemp GUI_insideTemp VAPI_outsideTemp GUI_outsideTemp \
        VAPI_estBatteryRange VAPI_batteryRange VAPI_idealBatteryRange VAPI_usableBatteryEnergy VAPI_lowVoltageBatteryVoltage VAPI_lowVoltageBatterySoc \
        VAPI_odometer VAPI_isClimateOn VAPI_driverTempSetting VAPI_tpmsPressureFl VAPI_sentryMode VAPI_autopilotState \
        GUI_lockRequest GUI_rearTrunkRequest GUI_frontTrunkRequest GUI_chargePortDoorRequest GUI_windowRequest \
        GUI_timeZoneId GUI_utcOffset; do
        found="$(grep -E "^[^,]*,$name," "$try/all" | cut -d, -f1,3 | tr '\n' ' ')"
        if [ -z "$found" ] && [ -x "$tools/get-local-dv" ]; then
            for s in VehicleService CenterDisplay; do
                v="$(brief 3 "$tools/get-local-dv" "$s" "$name" 2>/dev/null | tr '\n' ' ' | cut -c 1-80)"
                # "(false, '')": there is none.
                case "$v" in "" | "(false,"*) ;; *) found="$found$s,$v " ;; esac
            done
        fi
        case "$name:$found" in
        *:) found=没有 ;;
        *"<redacted>"*) found="有，但原车不给看" ;;
        LOC_*) found="有（不显示内容）" ;;
        esac
        echo "${name}：$found"
    done
    if [ -x "$tools/get-local-dv" ]; then
        from="$(clock)"
        for _ in 1 2 3 4 5; do brief 3 "$tools/get-local-dv" VehicleService VAPI_shiftState >/dev/null 2>&1; done
        echo "单独读一个信号 5 次用了 $(since "$from") 秒"
    fi
    if command -v dbus-send >/dev/null 2>&1; then
        ask() { brief 4 dbus-send --system --print-reply --reply-timeout=2000 --dest="$1" "$2" "$3" ${4:+"$4"} 2>&1; }
        names="$(ask org.freedesktop.DBus / org.freedesktop.DBus.ListNames | sed -n 's/.*string "\(com\.tesla[^"]*\)".*/\1/p' | sort)"
        echo "系统总线上的特斯拉服务：$(echo "$names" | row 900)"
        for n in $names; do
            ask "$n" "/${n##*.}" org.freedesktop.DBus.Introspectable.Introspect | sed -nE 's/.*<(method|signal) name="([^"]*)".*/\1 \2/p' >"$try/methods"
            [ "$n" != com.tesla.Debug ] || echo "其中 com.tesla.Debug 能做：$(row 600 <"$try/methods")"
            keep "$n" <"$try/methods"
        done
        for name in VAPI_shiftState VAPI_vehicleSpeed VAPI_doorState CD_displayState GUI_rearTrunkRequest; do
            echo "从 com.tesla.Debug 读 ${name}：$(ask com.tesla.Debug /Debug com.tesla.Debug.get_data_value "string:$name" | tail -n 2 | row 160)"
        done
    else
        echo "没有 dbus-send"
    fi

    echo "【声音与蓝牙】"
    echo "能录音的：$(grep -hs capture /proc/asound/pcm | cut -d: -f1,2 | row)，声音服务：$(for n in pulseaudio pipewire jackd; do [ -z "$(running "$n")" ] || printf '%s ' "$n"; done | row)"
    echo "蓝牙：$(ls /sys/class/bluetooth 2>/dev/null | row)，bluetoothd $([ -n "$(running bluetoothd)" ] && echo 在运行 || echo 没有运行)"

    echo "【U 盘与记录仪】"
    found=0
    for d in /mnt/*/TeslaCam /media/TeslaCam /media/*/TeslaCam /run/media/*/TeslaCam /opt/*/TeslaCam; do
        [ -d "$d" ] || continue
        found=1
        brief 30 find "$d" -name '*.mp4' -size +0 >"$try/clips" 2>/dev/null
        echo "${d}：$(wc -l <"$try/clips" | tr -d ' ') 个 mp4"
        one="$(head -n 1 "$try/clips")"
        # A normal recording has "ftyp" at byte 4. Anything else is encrypted or damaged.
        [ -z "$one" ] || echo "首个文件：$(dd if="$one" bs=1 skip=4 count=4 2>/dev/null | tr -cd 'a-z' | grep -q ftyp && echo 可以直接播放 || echo 不是普通 mp4，可能已加密)"
    done
    [ "$found" = 1 ] || echo "没有找到 TeslaCam 目录"
    echo "ffmpeg $(has ffmpeg)，gst-launch-1.0 $(has gst-launch-1.0)"

    echo "【网络】"
    ip -4 -o addr show 2>/dev/null | awk '{ print $2, $4 }' | veil
    p="$(running tailscaled | head -n 1)"
    if [ -n "$p" ]; then
        echo "Tailscale 在运行，网卡设为 $(words "$p" cmdline | sed -nE 's/^--?tun=//p' | grep . || echo 默认)，$([ -d /sys/class/net/tailscale0 ] && echo 有 || echo 没有) tailscale0"
    else
        echo "Tailscale 没有运行"
    fi
    for p in 22 4035 9010 49509 49600 49601; do
        a="$(addresses "$p" 0A 2)"
        [ -z "$a" ] || echo "端口 $p 开在 ${a% }，正连着它的：$(addresses "$p" 01 3 | row)"
    done
    if command -v iptables >/dev/null 2>&1; then
        iptables -S 2>/dev/null | veil >"$try/rules"
        echo "防火墙：$(grep -E '^-P' "$try/rules" | row)，共 $(wc -l <"$try/rules" | tr -d ' ') 条，提到 Tailscale 的：$(grep -i tailscale "$try/rules" | row)"
        keep "防火墙规则" <"$try/rules"
    else
        echo "没有 iptables"
    fi

    echo "【EvuiOS】"
    do_status
    [ ! -f "$RUN/evuios-daemon.log" ] || tail -n 80 "$RUN/evuios-daemon.log" | veil | keep "EvuiOS 最近的日志"
    echo "=== 资料 ==="
    cat "$more"
}

do_uninstall() { # <purge: 0|1> <force: 0|1>
    POPUP_ON_ERR=1
    [ -d "$STORE" ] || { echo "没有安装 EvuiOS"; return; }
    car_popup "EvuiOS 正在卸载并还原原厂挂载..." "#fbbf24"
    if [ "$2" = 0 ]; then
        [ -z "$(active_changes)" ] ||
            die "仍有未恢复的车辆设置。请先启动 EvuiOS，在“设置 → 车辆与系统”里点“恢复原厂默认”，再卸载。确定不需要恢复时可以加 --force"
        [ -n "$(daemon_pid)" ] || ! wants_to_undo ||
            die "EvuiOS 没有在运行，改过车机的应用没有机会把改过的地方恢复。请先用 start 启动，再卸载。确定不需要恢复时可以加 --force"
    fi
    if [ -n "$(daemon_pid)" ]; then
        ! wants_to_undo || echo "正在让应用恢复它们改过的地方，最多两分钟"
        echo "$1" >"$RUN/leaving"
        stop_daemon 0 180
        [ ! -s "$RUN/left" ] || { echo "这些应用没有恢复完："; cat "$RUN/left"; }
    fi
    uncover || die "还没有卸载。请重启车机后再试一次"
    take_icons_down
    rm -rf "${RUN:?}"
    rm -f "$STORE/evuios.sh"
    if [ "$1" = 1 ]; then
        rm -rf "${STORE:?}"
        echo "已卸载，所有数据已删除"
        car_popup "✓ EvuiOS 已彻底卸载（含个人数据），系统已恢复原厂状态" "#34d399"
    else
        rm -rf "$STORE/bin" "$STORE/sdk" "$STORE/scripts" "$STORE/local-repos" "$STORE/apps" \
            "$STORE/rollbacks" "$STORE/.incoming" "$STORE/.previous" "$STORE/receiving" "$STORE/car-table"
        echo "已卸载。设置、应用数据和抓拍保留在 ${STORE}，要一并删除请加 --purge"
        car_popup "✓ EvuiOS 已卸载并还原原厂状态（个人设置与数据已保留）" "#34d399"
    fi
}

action="$1"
shift
"do_$action" "$@"
REMOTE
}

case "$COMMAND" in
    install|update|start|stop|uninstall|rollback)
        exec 9>/run/evuios-install.lock
        flock -n 9 || die "另一个安装或管理操作正在进行"
        ;;
esac
case "$COMMAND" in
check|install|update)
    prepare_package
    ;;
start) parked; on_car start ;;
stop | pair | status) on_car "$COMMAND" ;;
probe)
    report="evuios-probe-$(date +%Y%m%d-%H%M).txt"
    whole=1
    # Keep even truncated UTF-8 output in the local report.
    on_car probe | tee "$WORK/probe" | LC_ALL=C sed '/^=== 资料 ===$/,$d' || whole=0
    if [ -s "$WORK/probe" ] && cp "$WORK/probe" "$report" 2>/dev/null; then
        info "详细结果在当前目录的 ${report}。里面没有位置、车架号和密码，但有车机系统文件的片段，请不要公开发布"
    fi
    [ "$whole" = 1 ] || die "没有检查完，可能是和车机断开了"
    ;;
browser)
    case "$PROGRAM" in
    /*) ;;
    *) die "请用 --program 写明程序的完整路径，车机屏幕上的提示里有" ;;
    esac
    case "$PROGRAM" in *[!A-Za-z0-9/._+-]*) die "程序路径无效：$PROGRAM" ;; esac
    confirm "以后 $PROGRAM 打开 EvuiOS 不用密码。只有你在车机屏幕上看到提示写着它，才应该继续。继续？"
    on_car browser "$PROGRAM"
    ;;
rollback)
    check_motion
    confirm "系统设置和已安装应用会回到那次升级之前（若当时空间充足，应用数据也会一并退回）。继续？"
    on_car roll_back
    ;;
uninstall)
    check_motion
    if [ "$PURGE" = 1 ]; then
        confirm "将删除程序、设置、应用数据和所有抓拍，无法找回。继续？"
    else
        confirm "将卸载 EvuiOS，保留设置和数据。继续？"
    fi
    on_car uninstall "$PURGE" "$FORCE"
    ;;
esac

exit 0
