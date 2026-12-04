#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Extract comparison and tailoring tables from ICU 76.1's Unihan root."""

import argparse
import hashlib
import struct
from pathlib import Path

ROOT_SHA256 = "57ca8fa4ed257687cedd0420094edc808122003600fc2de57bfcab787c1972ac"
# ICU's UCol format stores section offsets relative to the end of the data header.
IX_ROOT_ELEMENTS_OFFSET = 12
IX_SCRIPTS_OFFSET = 16
IX_COMPRESSIBLE_BYTES_OFFSET = 17


def section(data, header_size, index):
    start, end = struct.unpack_from("<II", data, header_size + 4 * index)
    return data[header_size + start:header_size + end]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="ICU 76.1 ucadata-unihan.icu")
    parser.add_argument("output", type=Path, help="primary compression table")
    parser.add_argument("--script-ranges", type=Path, help="script indices and primary boundaries")
    parser.add_argument("--root-elements", type=Path, help="root collation weights and tailoring boundaries")
    args = parser.parse_args()
    data = args.root.read_bytes()
    if hashlib.sha256(data).hexdigest() != ROOT_SHA256:
        raise ValueError("expected the ICU 76.1 Unihan root collation")
    header_size, = struct.unpack_from("<H", data)
    flags = section(data, header_size, IX_COMPRESSIBLE_BYTES_OFFSET)
    if len(flags) != 256 or any(flag > 1 for flag in flags):
        raise ValueError("invalid primary compression table")
    if args.root_elements:
        elements = section(data, header_size, IX_ROOT_ELEMENTS_OFFSET)
        weights = [word for word, in struct.iter_unpack("<I", elements)]
        tertiary, secondary, primary, common, _ = weights[:5]
        if not (5 <= tertiary < secondary < primary < len(weights)
                and common == 0x05000500 and weights[-1] == 0xffffff00):
            raise ValueError("invalid root collation element boundaries")
        args.root_elements.write_bytes(elements)
    if args.script_ranges:
        scripts = section(data, header_size, IX_SCRIPTS_OFFSET)
        words = [word for word, in struct.iter_unpack("<H", scripts)]
        split = 1 + words[0] + 16  # ICU reserves sixteen group indices after the script indices.
        indices, starts = words[1:split], words[split:]
        if not (2 < len(starts) <= 256 and starts[0] == 0 and starts[-1] == 0xff00
                and all(a < b for a, b in zip(starts, starts[1:]))
                and all(index < len(starts) - 1 for index in indices)):
            raise ValueError("invalid script indices or primary boundaries")
        args.script_ranges.write_bytes(scripts)
    args.output.write_bytes(flags)


if __name__ == "__main__":
    main()
