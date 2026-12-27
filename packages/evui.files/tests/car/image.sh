#!/bin/bash
# 说出假车机用的镜像。还没有就现做一个，要下载一些工具，只有第一次慢。
set -euo pipefail
image=${CAR_IMAGE:-evui-files-car:1}
docker image inspect "$image" >/dev/null 2>&1 || docker build --platform linux/amd64 -t "$image" "$(dirname "$0")" >&2
echo "$image"
