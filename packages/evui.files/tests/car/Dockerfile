# 假车机里的 Linux：终端里常用的命令，和现做样例录像、照片要用的工具。
FROM debian:12-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends e2fsprogs ffmpeg fonts-dejavu-core imagemagick procps \
 && rm -rf /var/lib/apt/lists/*
