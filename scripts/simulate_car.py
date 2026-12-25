#!/usr/bin/env python3
"""Fake `libEvuiOsHubView.so` for local development.

Connects to the daemon's vehicle socket, reports telemetry once per second and acknowledges signal
writes. Type a command and press Enter to change the car's state:

    p / r / n / d        select a gear          speed 60      set speed (km/h)
    soc 45               battery percentage     day / night   day or night mode
    quit
"""
import json
import os
import select
import socket
import sys
import time

GEARS = {"p": "park", "r": "reverse", "n": "neutral", "d": "drive"}

state = {
    "type": "telemetry", "gear": "park", "speed_kph": 0, "battery_soc_percent": 72,
    "day_mode": False, "display_on": True, "display_off_seconds": 0,
    "vin": "", "lat_e6": 0, "lon_e6": 0,
}
signals = {}


def handle_command(line):
    words = line.split()
    if not words:
        return
    cmd = words[0].lower()
    if cmd in GEARS:
        state["gear"] = GEARS[cmd]
        if cmd == "p":
            state["speed_kph"] = 0
    elif cmd == "speed" and len(words) == 2:
        state["speed_kph"] = int(words[1])
    elif cmd == "soc" and len(words) == 2:
        state["battery_soc_percent"] = int(words[1])
    elif cmd in ("day", "night"):
        state["day_mode"] = cmd == "day"
    elif cmd == "quit":
        sys.exit(0)
    else:
        print(__doc__)
        return
    print(f"gear={state['gear']} speed={state['speed_kph']} soc={state['battery_soc_percent']}")


def handle_message(sock, line):
    msg = json.loads(line)
    print("<-", msg)
    key = msg.get("key")
    if key is None or "value" not in msg:
        return
    prev = signals.get(key, "false")
    signals[key] = msg["value"]
    ack = {"type": "dv_ack", "ok": True, "key": key, "prev": prev, "prev_known": True}
    sock.sendall((json.dumps(ack) + "\n").encode())


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else "target/preview/run/vehicle.sock"
    sock = socket.socket(socket.AF_UNIX)
    sock.connect(path)
    watch = [sock, sys.stdin]
    buf = b""
    typed = b""
    next_send = 0.0
    while True:
        if time.monotonic() >= next_send:
            sock.sendall((json.dumps(state) + "\n").encode())
            next_send = time.monotonic() + 1
        ready, _, _ = select.select(watch, [], [], 0.2)
        if sys.stdin in ready:
            chunk = os.read(sys.stdin.fileno(), 4096)
            if not chunk:
                watch.remove(sys.stdin)
            typed += chunk
            while b"\n" in typed:
                line, typed = typed.split(b"\n", 1)
                handle_command(line.decode(errors="replace"))
        if sock in ready:
            chunk = sock.recv(4096)
            if not chunk:
                sys.exit("daemon closed the connection")
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                handle_message(sock, line)


if __name__ == "__main__":
    main()
