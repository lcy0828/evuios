#!/usr/bin/env bash
# Maintainer transport for the four signed-release files. The car's root
# shell still runs the same installer and verifies the official index.
set -euo pipefail
umask 077
here="$(cd "$(dirname "$0")" && pwd)"
[ ! -f "$here/local.env" ] || . "$here/local.env"
arg=--no-start
case "$#:${1:-}" in
    0:) ;;
    1:--start) arg= ;;
    *) echo '用法：scripts/deploy_to_car.sh [--start]' >&2; exit 64 ;;
esac
export TESLA_CAR_HOST="${TESLA_CAR_HOST:?请在 scripts/local.env 指定车机地址}"
export TESLA_CAR_PORT="${TESLA_CAR_PORT:-2222}"
key="${EVUIOS_SIGNING_KEY_DIR:-$HOME/.config/evuios/keys}/release/id_ed25519.pub"
folder="$here/../dist/release"
if [ ! -f "$key" ] || [ ! -d "$folder" ]; then
    echo '请先用 scripts/release.sh 准备已签名的整机包。' >&2
    exit 1
fi
cd "$folder"
tmp="$(mktemp -d)"
trap 'rm -rf -- "$tmp"' EXIT
awk '{print "evuios-release", $1, $2}' "$key" >"$tmp/signers"
ssh-keygen -Y verify -f "$tmp/signers" -I evuios-release -n evuios-release \
    -s SHA256SUMS.sig <SHA256SUMS
digest="$(awk '$2 == "evuios.sh" {print $1}' SHA256SUMS)"
[[ "$digest" =~ ^[a-f0-9]{64}$ ]] || exit 1
for f in evuios.sh evuios-linux-amd64.tar.gz repo.json repo.json.sig.json; do
    [ -f "$f" ] && [ ! -L "$f" ] || { echo "发布文件无效 $f" >&2; exit 1; }
done
printf '确认 %s 已停稳挂 P 挡，安装完成前不会行驶？[y/N] ' "$TESLA_CAR_HOST"
read -r answer </dev/tty
case "$answer" in y|Y|yes) ;; *) exit 1 ;; esac

send_release() {
    if [ -n "${TESLA_SSH_HELPER:-}" ]; then
        "$TESLA_SSH_HELPER" "$1"
    else
        ssh -T -o StrictHostKeyChecking=yes -o ConnectTimeout=10 -p "$TESLA_CAR_PORT" "root@$TESLA_CAR_HOST" "$1"
    fi
}
remote=$(cat <<'REMOTE'
set -eu
umask 077
work=$(mktemp -d /run/evui-transfer.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
tar -xf -
echo "$digest  evuios.sh" | sha256sum -c -
bash evuios.sh install --file evuios-linux-amd64.tar.gz --parked ${arg:+"$arg"}
REMOTE
)
COPYFILE_DISABLE=1 tar -cf - evuios.sh evuios-linux-amd64.tar.gz repo.json repo.json.sig.json |
    send_release "digest=$digest; arg=$arg; $remote"
