"""Inspect unpacked release files before signing or publishing."""
import pathlib
import re
import sys

# Keep a text guard on bare labels. Linked crypto libraries also contain
# bare format names in their read-only data, without any key material.
for path in pathlib.Path(sys.argv[1]).rglob("*"):
    if path.is_symlink():
        raise SystemExit(f"拒绝符号链接 {path.name}")
    if not path.is_file():
        continue
    blob = path.read_bytes()
    if (path.name in {".env", "local.env", "id_ed25519", "id_rsa"}
            or path.suffix in {".key", ".p12", ".pfx", ".secret", ".pem"}
            or re.search(rb"/Users/|/home/[a-z]|-----[A-Z ]*PRIVATE KEY|PRIVATE KEY-----|"
                         rb"ghp_[A-Za-z0-9]{20}|github_pat_[A-Za-z0-9_]{20}|tskey-[a-z]+-[A-Za-z0-9]{16}", blob)
            or (b"PRIVATE KEY" in blob and not blob.startswith(b"\x7fELF"))):
        raise SystemExit(f"请检查文件中的本机路径或密钥信息 {path.name}")
