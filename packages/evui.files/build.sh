#!/bin/bash
# 把后台程序编译成车机能直接运行的静态程序，放进 native/files。
set -euo pipefail
cd "$(dirname "$0")/program"
target=x86_64-unknown-linux-musl
linker=$(find "$(rustc --print sysroot)" -name rust-lld -type f | head -1)
mkdir -p target
ln -sf "$linker" target/ld.lld
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$PWD/target/ld.lld"
# 程序里不留下这台电脑的用户目录。
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-cpu=x86-64 --remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=files"
cargo "${1:-build}" --release --target $target "${@:2}"
if [ "${1:-build}" = build ]; then
  mkdir -p ../native
  # 先写到旁边再改名：正在运行的那一份不受影响。
  cp "target/$target/release/evui-files" ../native/.files.new
  chmod 755 ../native/.files.new
  mv -f ../native/.files.new ../native/files
  ls -l ../native/files
fi
