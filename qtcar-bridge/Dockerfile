# Toolchain for `libEvuiOsHubView.so`. The plugin needs no Qt headers: symbols are resolved at load time.
FROM ubuntu:24.04
RUN apt-get update \
    && apt-get install -y --no-install-recommends g++ binutils \
    && rm -rf /var/lib/apt/lists/*
