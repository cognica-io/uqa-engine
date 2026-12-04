#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Extract the conjoining Jamo mappings omitted from genrb's exported Unicode trie."""

import argparse
import ctypes
import ctypes.util
from pathlib import Path
import struct
import zipfile

from locale_names import E, I, P, S, symbol


def jamo_entries(data):
    order = ">" if data[8] else "<"
    header, = struct.unpack_from(order + "H", data)
    if data[12:16] != b"UCol":
        raise ValueError("expected ICU collation data")
    count, = struct.unpack_from(order + "i", data, header)
    if count <= 8:
        return None
    start, end = struct.unpack_from(order + "ii", data, header + 7 * 4)
    if end - start < 16:
        return None
    trie = memoryview(data)[header + start:header + end]
    signature, options, index_length = struct.unpack_from(order + "IHH", trie)
    if signature != 0x54726932 or options != 1:
        raise ValueError("expected the 32-bit ICU Trie2 format")
    values = 16 + 2 * index_length
    entries = []
    for block in range(0x1100 >> 5, 0x1200 >> 5):
        offset, = struct.unpack_from(order + "H", trie, 16 + 2 * block)
        entries.extend(struct.unpack_from(order + "32I", trie, values + 4 * (offset << 2)))
    return struct.pack("<256I", *entries) if any(ce != 0xc0 for ce in entries) else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="official ICU 76.1 export")
    parser.add_argument("bundles", type=Path, help="paired .res and TOML files from genrb -X with the Unihan root")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    package = bytes(args.bundles.resolve())
    lib = ctypes.CDLL(ctypes.util.find_library("icuuc"))
    direct = symbol(lib, "ures_openDirect", P, S, S, E)
    by_key = symbol(lib, "ures_getByKey", P, P, S, P, E)
    binary = symbol(lib, "ures_getBinary", P, P, E, E)
    close = symbol(lib, "ures_close", None, P)
    to_tag = symbol(lib, "uloc_toLanguageTag", I, S, P, I, ctypes.c_uint8, E)
    to_type = symbol(lib, "uloc_toUnicodeLocaleType", S, S, S)
    tables = {}
    with zipfile.ZipFile(args.archive) as archive:
        for path in archive.namelist():
            if not path.startswith("collation/unihan/") or not path.endswith("_data.toml"):
                continue
            filename = Path(path).name
            locale, kind = filename.removesuffix("_data.toml").rsplit("_", 1)
            if (locale, kind) == ("root", "standard"):
                continue  # The root already has its own exported Jamo table.
            status = I()
            resources = [direct(package, locale.encode(), ctypes.byref(status))]
            for key in (b"collations", kind.encode(), b"%%CollationBin"):
                resources.append(by_key(resources[-1], key, None, ctypes.byref(status)))
            length = I()
            ptr = binary(resources[-1], ctypes.byref(length), ctypes.byref(status))
            if status.value > 0 or not ptr:
                raise ValueError((locale, kind, status.value))
            table = jamo_entries(ctypes.string_at(ptr, length.value))
            for resource in reversed(resources):
                close(resource)
            if table is not None:
                if archive.read(path) != (args.bundles / filename).read_bytes():
                    raise ValueError(f"{filename} differs from the ICU 76.1 export")
                tag = ctypes.create_string_buffer(256)
                to_tag(locale.encode(), tag, len(tag), 1, ctypes.byref(status))
                if status.value > 0:
                    raise ValueError((locale, status.value))
                name = tag.value if kind == "standard" else tag.value + b"-u-co-" + to_type(b"co", kind.encode())
                tables[name] = table
    with args.output.open("wb") as output:
        for tag, table in sorted(tables.items()):
            output.write(bytes([len(tag)]) + tag + table)


if __name__ == "__main__":
    main()
