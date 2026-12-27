#!/bin/sh
# 和页面一起装到车上的程序：随 EvuiOS 启动，退出后会自动再启动。写到标准输出的内容会显示在 evpkg dev 里。
# 换成编译好的程序时，要用 x86-64 Linux 的静态链接，例如 Rust 的 x86_64-unknown-linux-musl。
trap 'exit 0' TERM
seconds=0
while :; do
  # 页面用 (await evuios.native.status()).status 读到这些。先写在旁边再改名，页面就不会读到写了一半的。
  echo "{\"seconds\": $seconds, \"system\": \"$(uname -sr)\"}" >"$EVUIOS_RUNTIME_DIR/status.new"
  mv "$EVUIOS_RUNTIME_DIR/status.new" "$EVUIOS_RUNTIME_DIR/status.json"
  sleep 1
  seconds=$((seconds + 1))
done
