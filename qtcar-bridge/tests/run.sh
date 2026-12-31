#!/usr/bin/env bash
# run.sh [seconds]: with a number, be the car for that long, for a daemon that is already running.
# Loads the plugin into a stand-in for the car's interface and checks what it does. Needs Linux, root and g++,
# because the paths are the ones on the car. Anywhere else:
#   docker run --rm --platform linux/amd64 -v "$PWD:/work:ro" -w /work local/evui-tesla-builder:noble qtcar-bridge/tests/run.sh
set -euo pipefail
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "需要 root，在容器里运行最简单" >&2; exit 1; }
[ ! -e /usr/tesla ] || { echo "不要在车机上运行" >&2; exit 1; }
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
CXX="g++ -std=c++20 -O1 -g -fPIC -Wall -Wextra"
read -r _ GUI FRAMEWORK QT _ < <(grep '^car ' ../car_table.gen.hpp)
$CXX -shared -DLIB=1 fake_qtcar.cpp -Wl,--build-id=0x"$QT" -Wl,-soname,libQtCore.so.4 -o "$OUT/libQtCore.so.4"
$CXX -shared -DLIB=2 fake_qtcar.cpp -Wl,--build-id=0x"$FRAMEWORK" -Wl,-soname,libQtCarUIFramework.so -o "$OUT/libQtCarUIFramework.so"
$CXX -shared -DLIB=3 fake_qtcar.cpp -Wl,-z,relro,-z,now -Wl,--build-id=0x"$GUI" -Wl,-soname,libQtCarGUI.so -o "$OUT/libQtCarGUI.so"
$CXX fake_qtcar.cpp -rdynamic -Wl,-rpath,"$OUT" "$OUT"/lib* -ldl -o "$OUT/fake_qtcar"
$CXX -O2 -fno-exceptions -fvisibility=hidden -fvisibility-inlines-hidden -shared ../evuios_hub_view.cpp -Wl,--allow-shlib-undefined -Wl,--exclude-libs,ALL -ldl -o "$OUT/libEvuiOsHubView.so"
# A newer libc here must not become a requirement on the car: it would compile and then not load.
NEWEST="$(objdump -T "$OUT/libEvuiOsHubView.so" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)"
[ "$(printf '%s\nGLIBC_2.34\n' "$NEWEST" | sort -V | tail -1)" = GLIBC_2.34 ] || { echo "插件需要 $NEWEST，车机上最多用到 GLIBC_2.34" >&2; exit 1; }
"$OUT/fake_qtcar" "$OUT/libEvuiOsHubView.so" "$@"
