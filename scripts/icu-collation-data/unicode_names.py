#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Export the extended character names accepted by ICU collation UnicodeSets."""

import argparse
import ctypes
import ctypes.util
import re
import struct
from pathlib import Path

from locale_names import symbol
from unicode_sets import INTEGER, POINTER, STATUS, dictionary, sections


def export(library):
    callback_type = ctypes.CFUNCTYPE(ctypes.c_int8, POINTER, INTEGER, INTEGER, POINTER, INTEGER)
    enumerate_names = symbol(library, "u_enumCharNames", None, INTEGER, INTEGER,
                             callback_type, POINTER, INTEGER, STATUS)
    names = {}
    prefixes = {}
    ranges = []
    # ICU emits both algorithmic ideograph names and angle-bracketed extended names with a
    # hexadecimal code point. Store their real contiguous ranges instead of one string per point.
    hex_suffix = re.compile(rb"(.+-)([0-9A-Fa-f]+)(>?)\Z")

    def collect(_context, code, _choice, name_bytes, length):
        name = ctypes.string_at(name_bytes, length).upper()
        match = hex_suffix.fullmatch(name)
        if match and int(match[2], 16) == code:
            prefix = match[1].decode("ascii")
            index = prefixes.setdefault(prefix, len(prefixes))
            if index == len(ranges):
                ranges.append([])
            group = ranges[index]
            width = len(match[2])
            if group and group[-1][1] + 1 == code and group[-1][2] == width:
                group[-1][1] = code
            else:
                group.append([code, code, width])
        else:
            names[name.decode("ascii")] = code
        return 1

    status = INTEGER()
    extended_char_name = 2  # UCharNameChoice::U_EXTENDED_CHAR_NAME in unicode/uchar.h.
    enumerate_names(0, 0x110000, callback_type(collect), None, extended_char_name,
                    ctypes.byref(status))
    if status.value:
        raise ValueError(f"ICU character name enumeration failed with {status.value}")
    intervals = [b"".join(struct.pack("<IIB", *row) for row in group) for group in ranges]
    return sections([dictionary(names), dictionary(prefixes), sections(intervals)])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    library = ctypes.CDLL(ctypes.util.find_library("icuuc"))
    version = (ctypes.c_uint8 * 4)()
    symbol(library, "u_getVersion", None, POINTER)(version)
    if tuple(version[:2]) != (76, 1):
        raise ValueError("expected ICU 76.1")
    args.output.write_bytes(export(library))


if __name__ == "__main__":
    main()
