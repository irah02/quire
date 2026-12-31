"""Lists the DLLs a Windows program needs, and fails if one of them is part of
the Visual C++ runtime, which a new Windows doesn't have.

    python packaging/windows_dlls.py target/release/quire.exe
"""

import re
import struct
import sys


def needed(exe):
    """The names in the program's import tables, the ordinary and the delayed."""

    def number(at, form="<I"):
        return struct.unpack_from(form, exe, at)[0]

    header = number(0x3C)
    assert exe[header : header + 4] == b"PE\0\0", "not a Windows program"
    optional = header + 24
    assert number(optional, "<H") == 0x20B, "not a 64-bit program"
    sections = optional + number(header + 20, "<H")

    def offset(address):
        for i in range(number(header + 6, "<H")):
            size, start, stored, data = struct.unpack_from("<4I", exe, sections + 40 * i + 8)
            if start <= address < start + max(size, stored):
                return address - start + data
        raise ValueError(f"no section holds {address:#x}")

    # Directory number, size of an entry, where in it the name is.
    for directory, size, name in ((1, 20, 12), (13, 32, 4)):
        table = number(optional + 112 + 8 * directory)
        if not table:
            continue
        at = offset(table)
        while number(at + name):
            start = offset(number(at + name))
            yield exe[start : exe.index(b"\0", start)].decode()
            at += size


names = sorted(set(needed(open(sys.argv[1], "rb").read())), key=str.lower)
print("\n".join(names))
missing = [n for n in names if re.match(r"(vcruntime|msvcp|concrt|vcomp)\d", n, re.I)]
if not names or missing:
    sys.exit(f"Not on every Windows: {', '.join(missing) or 'no DLLs found at all'}")
