#!/usr/bin/env bash
# 与其它应用一样，只把车机程序、页面和许可证装进包。
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p native
./screen/build.sh
cp screen/build/openh264-*/LICENSE native/LICENSE-OpenH264
version=$(python3 -c 'import json; print(json.load(open("evpkg.json"))["version"])')
(
    cd program
    CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -mod=readonly -trimpath -buildvcs=false \
        -ldflags="-s -w -X main.version=$version" -o ../native/.remote.new .
)
mv -f native/.remote.new native/remote
