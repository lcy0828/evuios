# 编译屏幕程序用的环境。这里的 glibc 比车上的旧，编出来的程序车上能直接运行。
FROM ubuntu:24.04
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends g++ make nasm libx11-dev libxext-dev \
 && rm -rf /var/lib/apt/lists/*
