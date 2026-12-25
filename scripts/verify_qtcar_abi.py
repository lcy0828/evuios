#!/usr/bin/env python3
"""
MIT License - EvuiOS Offline ELF64 `.dynsym` Verifier against Tesla INFOZ `2026.26.300.12` RootFS.
Verifies `libEvuiOsHubView.so` exports ONLY `LoadPlugin` + `evuios_qtcar_register_apps_dir`
and 100% of its undefined symbols exist in QtCar's loaded libraries.
"""
import struct
import sys
from pathlib import Path


def parse_dynsym(elf_path: Path):
    data = elf_path.read_bytes()
    if data[:4] != b"\x7fELF" or data[4] != 2:
        raise RuntimeError(f"{elf_path} is not ELF64")
    e_shoff = struct.unpack_from("<Q", data, 40)[0]
    e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHH", data, 58)
    shdrs = [
        struct.unpack_from("<IIQQQQIIQQ", data, e_shoff + i * e_shentsize)
        for i in range(e_shnum)
    ]
    shstr_s = shdrs[e_shstrndx]
    shstr = data[shstr_s[4] : shstr_s[4] + shstr_s[5]]

    dynsym = dynstr = None
    for s in shdrs:
        end = shstr.find(b"\x00", s[0])
        name = shstr[s[0]:end].decode("utf-8", "ignore")
        if name == ".dynsym":
            dynsym = s
        elif name == ".dynstr":
            dynstr = data[s[4] : s[4] + s[5]]

    defined, undef_global = set(), set()
    if dynsym and dynstr:
        off, size, entsize = dynsym[4], dynsym[5], dynsym[9]
        for i in range(size // entsize):
            st_name, st_info, _, st_shndx, _, _ = struct.unpack_from(
                "<IBBHQQ", data, off + i * entsize
            )
            if st_name == 0:
                continue
            end = dynstr.find(b"\x00", st_name)
            sym = dynstr[st_name:end].decode("utf-8", "ignore")
            bind = st_info >> 4
            if st_shndx != 0:
                defined.add(sym)
            elif bind == 1:
                undef_global.add(sym)
    return defined, undef_global


def main() -> int:
    if len(sys.argv) < 3:
        print(f"Usage: {sys.argv[0]} <libEvuiOsHubView.so> <host_so_1> [<host_so_2> ...]", file=sys.stderr)
        return 2

    plugin = Path(sys.argv[1])
    hosts = [Path(p) for p in sys.argv[2:]]
    p_def, p_undef = parse_dynsym(plugin)

    required = {"LoadPlugin", "evuios_qtcar_register_apps_dir"}
    allowed = required | {"_init", "_fini", "_edata", "_end"}
    extra = sorted(s for s in p_def if s not in allowed and not s.startswith("__bss"))
    if extra:
        print(f"FAIL: unexpected exports in {plugin.name}: {extra}", file=sys.stderr)
        return 1
    if not required.issubset(p_def):
        print(f"FAIL: missing required exports in {plugin.name}: {p_def}", file=sys.stderr)
        return 1

    host_exports = set()
    for hp in hosts:
        d, _ = parse_dynsym(hp)
        host_exports |= d

    missing = sorted(s for s in p_undef if s not in host_exports)
    if missing:
        print(f"FAIL: {len(missing)} unresolved symbols against 2026.26.300.12 RootFS: {missing}", file=sys.stderr)
        return 1

    print(
        f"PASS: {plugin.name} exports {sorted(required)} and all {len(p_undef)} required "
        f"C++/Qt4/QtCar/glibc symbols matched Tesla 2026.26.300.12 RootFS 100%."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
