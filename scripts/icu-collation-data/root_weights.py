#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Extract ICU 76.1's primary compression flags from its Unihan root collation."""

import argparse
import hashlib
import struct
from pathlib import Path

ROOT_SHA256 = "57ca8fa4ed257687cedd0420094edc808122003600fc2de57bfcab787c1972ac"
# ICU's UCol format stores section offsets relative to the end of the data header.
IX_COMPRESSIBLE_BYTES_OFFSET = 17


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path, help="ICU 76.1 ucadata-unihan.icu")
    parser.add_argument("output", type=Path, help="primary compression table")
    args = parser.parse_args()
    data = args.root.read_bytes()
    if hashlib.sha256(data).hexdigest() != ROOT_SHA256:
        raise ValueError("expected the ICU 76.1 Unihan root collation")
    header_size, = struct.unpack_from("<H", data)
    start, end = struct.unpack_from("<II", data, header_size + 4 * IX_COMPRESSIBLE_BYTES_OFFSET)
    flags = data[header_size + start:header_size + end]
    if len(flags) != 256 or any(flag > 1 for flag in flags):
        raise ValueError("invalid primary compression table")
    args.output.write_bytes(flags)


if __name__ == "__main__":
    main()
