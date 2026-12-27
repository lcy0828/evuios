#!/bin/bash
# 把屏幕程序编译成车机能直接运行的样子，放进 ../native/screen。要有 Docker。
# OpenH264 的源码（BSD 许可证）按版本和校验值下载到 ~/.cache/evuios/sources，不进仓库。
set -euo pipefail
cd "$(dirname "$0")"

version=2.7.0
sha256=5178775c8b440073e70920e97d195efff721c0e56d0a78cc82c919e95d54924d
image=local/evuios-screen-builder:1
kept="${EVUIOS_SOURCES_DIR:-$HOME/.cache/evuios/sources}/openh264-$version"
archive="$kept/openh264-$version.tar.gz"

sum() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }

if [ ! -f "$archive" ]; then
  mkdir -p "$kept"
  curl -fL --retry 3 -o "$archive.part" "https://github.com/cisco/openh264/archive/refs/tags/v$version.tar.gz"
  mv "$archive.part" "$archive"
fi
[ "$(sum "$archive")" = "$sha256" ] || { echo "OpenH264 的源码和记下的校验值对不上，请删掉再下一次：$archive" >&2; exit 1; }

docker image inspect "$image" >/dev/null 2>&1 || docker build --platform linux/amd64 -t "$image" - <Dockerfile

mkdir -p build ../native
docker run --rm -i --platform linux/amd64 --user "$(id -u):$(id -g)" -e VERSION="$version" -e LIBRARY_ONLY="${LIBRARY_ONLY:-}" \
  -v "$PWD:/screen:ro" -v "$PWD/build:/build" -v "$archive:/openh264.tar.gz:ro" "$image" bash -s <<'IN_CONTAINER'
set -euo pipefail
lib="/build/openh264-$VERSION"
if [ ! -f "$lib/libopenh264.a" ]; then
  src=$(mktemp -d)
  tar -xzf /openh264.tar.gz -C "$src" --strip-components 1
  make -C "$src" -j"$(nproc)" OS=linux ARCH=x86_64 V=No libopenh264.a >"$src/log" 2>&1 || { tail -n 30 "$src/log" >&2; exit 1; }
  mkdir -p "$lib/include"
  cp "$src"/codec/api/wels/*.h "$lib/include/"
  cp "$src/LICENSE" "$lib/"
  cp "$src/libopenh264.a" "$lib/libopenh264.a.new"
  mv "$lib/libopenh264.a.new" "$lib/libopenh264.a"
fi
[ -z "$LIBRARY_ONLY" ] || exit 0
g++ -std=c++20 -O2 -march=x86-64 -mtune=generic -Wall -Wextra -ffunction-sections -fdata-sections \
  -isystem "$lib/include" /screen/src/*.cpp "$lib/libopenh264.a" -o /build/screen \
  -static-libstdc++ -static-libgcc -Wl,--gc-sections -Wl,--as-needed -s -lXext -lX11 -ldl -lpthread
# 车上只保证有这几个库。
needed=$(readelf -d /build/screen | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | sort | paste -sd ' ')
for n in $needed; do
  case "$n" in
  libX11.so.6 | libXext.so.6 | libc.so.6 | libm.so.6 | ld-linux-x86-64.so.2) ;;
  *) echo "多依赖了一个库：$n" >&2; exit 1 ;;
  esac
done
oldest=$(readelf -V /build/screen | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n 1)
echo "要用车上的 $needed；glibc 不能比 ${oldest#GLIBC_} 旧"
IN_CONTAINER
[ -z "${LIBRARY_ONLY:-}" ] || exit 0

# 先写到旁边再改名：正在运行的那一份不受影响。
cp build/screen ../native/.screen.new
chmod 755 ../native/.screen.new
mv -f ../native/.screen.new ../native/screen
ls -l ../native/screen
