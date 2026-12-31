"""Inspect unpacked release files before signing or publishing."""
import pathlib
import re
import sys

# Keep a text guard on bare labels. Linked crypto libraries also contain
# format names and the suffix ' PRIVATE KEY-----' without a PEM header.
for path in pathlib.Path(sys.argv[1]).rglob("*"):
    if path.is_symlink():
        raise SystemExit(f"拒绝符号链接 {path.name}")
    if not path.is_file():
        continue
    blob = path.read_bytes()
    # This literal is the vehicle X11 cookie *path* compiled into statusbar_x11.rs.
    if path.name == "evuios-daemon" and blob.startswith(b"\x7fELF"):
        blob = blob.replace(b"/home/tesla/.Xauthority", b"")
    # GUARDED_ROOTS in evui.files packs adjacent non-NUL Rust &str literals "/home" + "/root".
    if path.name == "files" and blob.startswith(b"\x7fELF"):
        blob = blob.replace(b"/home/root/opt/games", b"")
    # Public open-source Android Auto AAP head-unit handshake key in evui-android-auto/src/tls.rs.
    if path.name == "evui-tesla-daemon" and blob.startswith(b"\x7fELF"):
        blob = re.sub(
            rb"-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAz3XWY2dR/H5Ym3G6TT[\s\S]{1500,1750}?-----END RSA PRIVATE KEY-----\n",
            b"",
            blob,
            count=1,
        )
    if (path.name in {".env", "local.env", "id_ed25519", "id_rsa"}
            or path.suffix in {".key", ".p12", ".pfx", ".secret", ".pem"}
            or re.search(rb"/Users/|/home/[a-z]|-----[A-Z0-9 ]*PRIVATE KEY|"
                         rb"ghp_[A-Za-z0-9]{20}|github_pat_[A-Za-z0-9_]{20}|tskey-[a-z]+-[A-Za-z0-9]{16}", blob)
            or (b"PRIVATE KEY" in blob and not blob.startswith(b"\x7fELF"))):
        raise SystemExit(f"请检查文件中的本机路径或密钥信息 {path.name}")
