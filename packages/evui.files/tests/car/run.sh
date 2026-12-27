#!/bin/bash
# 假车机：在隔离的 Linux 里运行真正的车机版程序。`evpkg dev --program tests/car/run.sh` 用它代替车。
# 里面的文件是样例，做的事是真的，碰不到这台电脑上的其他文件。
set -euo pipefail
here=$(cd "$(dirname "$0")/../.." && pwd)
image=$("$here/tests/car/image.sh") name=evui-files-car-$PORT
own=/opt/games/usr/evuios
# 样例盘按端口分开，几份同时开着也互不影响。
: "${CAR:=evui-files-$PORT}"
disks=(-v "$CAR-games:/opt/games/usr" -v "$CAR-usb:/mnt/usb" -v "$CAR-log:/var/log" -v "$CAR-home:/home")
docker rm -f "$name" >/dev/null 2>&1 || true
docker run --rm --platform linux/amd64 --network none "${disks[@]}" -v "$here/tests/car:/car:ro" "$image" /car/fill.sh
# 和真车一样：系统只读，临时文件在内存里。
exec docker run --rm --name "$name" --init --platform linux/amd64 --network host --memory 1g --pids-limit 512 \
  --read-only --tmpfs /tmp:exec --tmpfs /run --tmpfs /root "${disks[@]}" \
  -v "${EVUIOS_DATA_DIR:?}:$own/data/evui.files" -v "$here:$own/apps/evui.files:ro" \
  -e PORT -e EVUIOS_PAGE_KEY -e EVUIOS_API \
  -e EVUIOS_DATA_DIR=$own/data/evui.files -e EVUIOS_APP_DIR=$own/apps/evui.files \
  "$image" $own/apps/evui.files/native/files
