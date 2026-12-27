#!/usr/bin/env python3
"""Build the offline car compatibility checker and the self-contained shell."""
import argparse
import base64
import gzip
import hashlib
import os
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
KEYS = Path(os.environ.get("EVUIOS_SIGNING_KEY_DIR", "~/.config/evuios/keys")).expanduser()


def build(dest):
    key = KEYS / "official/publisher.pub"
    pin = key.read_text().strip() if key.is_file() else ""
    if pin and not re.fullmatch("[0-9a-f]{64}", pin):
        raise ValueError("系统签名公钥格式错误")
    table = base64.b64encode((ROOT / "qtcar-bridge/car_table.json").read_bytes()).decode()
    env = dict(os.environ, GOOS="linux", GOARCH="amd64", GOAMD64="v1", CGO_ENABLED="0")
    subprocess.run(["go", "build", "-trimpath", "-buildvcs=false",
                    "-ldflags", f"-s -w -X main.publisher={pin} -X main.builtin={table}",
                    "-o", dest.resolve(), "scripts/carcheck/main.go"], cwd=ROOT, env=env, check=True)


def assemble(binary, dest):
    data = binary.read_bytes()
    sha = hashlib.sha256(data).hexdigest()
    text = (ROOT / "scripts/evuios.sh").read_text().replace('CHECK_SHA256=""', f'CHECK_SHA256="{sha}"')
    encoded = base64.b64encode(gzip.compress(data, mtime=0)).decode()
    text += "".join("#:" + encoded[i:i+256] + "\n" for i in range(0, len(encoded), 256))
    dest.write_text(text)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("checker", type=Path)
    parser.add_argument("--shell", type=Path)
    args = parser.parse_args()
    if args.shell:
        assemble(args.checker, args.shell)
    else:
        build(args.checker)
