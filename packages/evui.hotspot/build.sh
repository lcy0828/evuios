#!/bin/bash
# 编译车机可直接运行的静态 musl 热点守护进程，输出至 native/hotspot。
set -euo pipefail
cd "$(dirname "$0")/program"
target=x86_64-unknown-linux-musl
linker=$(find "$(rustc --print sysroot)" -name rust-lld -type f | head -1)
mkdir -p target
ln -sf "$linker" target/ld.lld
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$PWD/target/ld.lld"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-cpu=x86-64 --remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=hotspot"
cargo "${1:-build}" --release --target "$target" "${@:2}"
if [ "${1:-build}" = build ]; then
  mkdir -p ../native
  cp "target/$target/release/evui-hotspot" ../native/.hotspot.new
  chmod 755 ../native/.hotspot.new
  mv -f ../native/.hotspot.new ../native/hotspot
  ls -lh ../native/hotspot
fi
