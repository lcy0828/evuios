#!/usr/bin/env bash
# A small home in Docker: a lamp that announces itself and signs its own certificate, and a car that
# has to find it, remember its key, and notice when it is somewhere else. The lamp's first certificate
# is one of version 1, and the car has no curl: nothing of its system is needed to talk to anybody.
# As in the car, the daemon is root and may keep the programs of its apps apart.
#   crates/evuios-daemon/tests/home/run.sh <evuios-daemon built for Linux on this machine>
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
daemon="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
image=python:3.12-slim
net="evuios-home-$$"
trap 'docker rm -f "$net-lamp" "$net-car" >/dev/null 2>&1; docker network rm "$net" >/dev/null 2>&1' EXIT
docker network create --subnet 192.168.77.0/24 "$net" >/dev/null
docker run -d --name "$net-lamp" --network "$net" --ip 192.168.77.20 -v "$here:/t:ro" "$image" \
    sh -c 'openssl req -newkey rsa:2048 -nodes -subj /CN=lamp -keyout /tmp/k -out /tmp/r 2>/dev/null && openssl x509 -req -in /tmp/r -signkey /tmp/k -days 30 -out /tmp/c 2>/dev/null && exec python3 /t/lamp.py' >/dev/null
docker run --name "$net-car" --network "$net" --ip 192.168.77.30 --cap-add NET_ADMIN --cap-add SYS_ADMIN --cap-add SYS_PTRACE \
    --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
    -v "$here:/t:ro" -v "$daemon:/evuios-daemon:ro" "$image" \
    sh -c 'apt-get update -qq && apt-get install -y -qq iproute2 >/dev/null 2>&1; exec python3 /t/car.py'
