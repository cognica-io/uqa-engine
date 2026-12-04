#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Export the Unicode properties accepted by ICU 76.1 collation rule sets."""

import argparse
import collections
import ctypes
import ctypes.util
import hashlib
from pathlib import Path
import struct

from locale_names import symbol


PPUCD_SHA256 = "0a0a5f3018478d765c630fcdce3bc9ed7e9426d15e3a5d0b2413ff1c628cda02"
INTEGER = ctypes.c_int32
POINTER = ctypes.c_void_p
STATUS = ctypes.POINTER(INTEGER)


def sections(parts):
    """Encode variable-sized sections with a leading little-endian offset directory."""
    offsets = [(len(parts) + 1) * 4]
    for part in parts:
        offsets.append(offsets[-1] + len(part))
    return struct.pack(f"<{len(offsets)}I", *offsets) + b"".join(parts)


def dictionary(entries):
    """Index sorted ASCII keys and their unsigned values without duplicating the keys."""
    ordered = sorted(entries.items())
    keys = sections([key.encode("ascii") for key, _ in ordered])
    values = b"".join(struct.pack("<I", value) for _, value in ordered)
    return sections([keys, values])


def loose(name):
    return name.translate(str.maketrans("", "", "_- \t\n\v\f\r")).lower()


class Properties:
    def __init__(self, library):
        self.open = symbol(library, "uset_openEmpty", POINTER)
        self.close = symbol(library, "uset_close", None, POINTER)
        self.apply = symbol(library, "uset_applyPropertyAlias", None, POINTER, POINTER,
                            INTEGER, POINTER, INTEGER, STATUS)
        self.range_count = symbol(library, "uset_getRangeCount", INTEGER, POINTER)
        self.item = symbol(library, "uset_getItem", INTEGER, POINTER, INTEGER, STATUS, STATUS,
                           POINTER, INTEGER, STATUS)
        self.property_id = symbol(library, "u_getPropertyEnum", INTEGER, ctypes.c_char_p)
        self.value_name = symbol(library, "u_getPropertyValueName", ctypes.c_char_p,
                                 INTEGER, INTEGER, INTEGER)
        self.numeric = symbol(library, "u_getNumericValue", ctypes.c_double, INTEGER)
        self.range_ids = {}

    def ranges(self, name, value=""):
        prop = name.encode("utf-16le")
        arg = value.encode("utf-16le")
        status = INTEGER()
        handle = self.open()
        try:
            self.apply(handle, prop, len(prop) // 2, arg, len(arg) // 2, ctypes.byref(status))
            if status.value > 0:
                return None
            result = bytearray()
            for i in range(self.range_count(handle)):
                start, end = INTEGER(), INTEGER()
                count = self.item(handle, i, ctypes.byref(start), ctypes.byref(end),
                                  None, 0, ctypes.byref(status))
                if count or status.value:
                    raise ValueError((name, value, i, status.value))
                result.extend(struct.pack("<II", start.value, end.value))
            return self.range_ids.setdefault(bytes(result), len(self.range_ids))
        finally:
            self.close(handle)

    def binary_aliases(self, name, value):
        property_id = self.property_id(name.encode("ascii"))
        aliases = []
        choice = 0
        while alias := self.value_name(property_id, value, choice):
            aliases.append(alias.decode("ascii"))
            choice += 1
        return aliases


def export(library, ucd):
    properties = Properties(library)
    declarations = {}
    values = collections.defaultdict(list)
    for row in ucd.splitlines():
        tag, *fields = row.split(";")
        if tag == "property":
            kind, *names = fields
            names = [name for name in names if name]
            declarations[names[0]] = kind, names
        elif tag == "value":
            values[fields[0]].append([name for name in fields[1:] if name])

    aliases = {}
    def add(key, index):
        if index is not None and aliases.setdefault(loose(key), index) != index:
            raise ValueError(f"inconsistent property alias {key!r}")

    # Property and value names come from the UCD. ICU additionally accepts POSIX binary
    # properties, General_Category and Script values without a property, and three special sets.
    for short, (kind, names) in declarations.items():
        groups = values.get("sc" if short == "scx" else short, ())
        if kind == "Binary":
            groups = [properties.binary_aliases(short, v) for v in (0, 1)]
        for name in names:
            add(name, properties.ranges(name))
        for group in filter(None, groups):
            if short == "age":
                # The ICU version parser reads each literal independently of UCD alias groups.
                for value in group:
                    index = properties.ranges(short, value)
                    for name in names:
                        add(name + "=" + value, index)
                continue
            index = properties.ranges(short, group[0])
            for value in group:
                for name in names:
                    add(name + "=" + value, index)
                if short in ("gc", "sc"):
                    add(value, properties.ranges(value))
    for name in ("ASCII", "Any", "Assigned"):
        add(name, properties.ranges(name))

    # Numeric_Value compares binary64 numbers and also accepts an absent numeric value.
    numeric = sorted({properties.numeric(code) for code in range(0x110000)})
    numbers = b"".join(struct.pack("<dI", value, properties.ranges("nv", repr(value)))
                       for value in numeric)
    combining = [struct.pack("<256I", *(properties.ranges(name, str(n)) for n in range(256)))
                 for name in ("ccc", "lccc", "tccc")]
    versions = sorted({tuple(int(n) for n in alias.split("."))
                       for group in values["age"] for alias in group
                       if all(part.isdecimal() for part in alias.split("."))})
    ages = b"".join(bytes(version).ljust(4, b"\0") +
                    struct.pack("<I", properties.ranges("age", ".".join(map(str, version))))
                    for version in versions)
    # These properties also accept free-form names, numbers or versions. Preserve every
    # alias for the property itself so the runtime can interpret its original value.
    special = {
        loose(alias): index
        for index, short in enumerate(("na", "nv", "age", "ccc", "lccc", "tccc"))
        for alias in declarations[short][1]
    }
    # ICU checks the invariant character repertoire before it parses any property value.
    # An Age value with an invariant suffix after "0x" always selects version zero, so the
    # public property API reports exactly which characters can appear in an operand.
    invariant = bytes(properties.ranges("age", "0x" + chr(code)) is not None
                      for code in range(128))
    return sections([dictionary(aliases), sections(list(properties.range_ids)),
                     numbers, ages, *combining, dictionary(special), invariant])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ucd", type=Path, help="ICU 76.1 unidata/ppucd.txt")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    data = args.ucd.read_bytes()
    if hashlib.sha256(data).hexdigest() != PPUCD_SHA256:
        raise ValueError("expected ICU 76.1 Unicode 16 ppucd.txt")
    library = ctypes.CDLL(ctypes.util.find_library("icuuc"))
    version = (ctypes.c_uint8 * 4)()
    symbol(library, "u_getVersion", None, POINTER)(version)
    if tuple(version[:2]) != (76, 1):
        raise ValueError("expected ICU 76.1")
    args.output.write_bytes(export(library, data.decode("utf-8")))


if __name__ == "__main__":
    main()
