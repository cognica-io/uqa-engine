#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Extract SQL command tags and event eligibility from the imported PostgreSQL header."""

import argparse
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[3]
HEADER = ROOT / "crates/uqa-pg-query/libpg_query/src/postgres/include/tcop/cmdtaglist.h"
DESTINATION = ROOT / "crates/uqa-sql/src/ast/command_tag/postgresql.rs"
ENTRY = re.compile(r'PG_CMDTAG\(CMDTAG_(\w+), "([^"]+)", (true|false), (true|false), (true|false)\)')


def extract():
    rows = []
    names = []
    for line in HEADER.read_text(encoding="utf-8").splitlines():
        if not line.startswith("PG_CMDTAG("):
            continue
        match = ENTRY.fullmatch(line)
        if match is None:
            raise ValueError(f"Unsupported command tag declaration {line!r}")
        symbol, name, event, rewrite, _ = match.groups()
        if symbol == "UNKNOWN":
            continue
        variant = "".join(word.capitalize() for word in symbol.split("_"))
        names.append(name)
        rows.append(f'    {variant}, "{name}", {event}, {rewrite};')
    if not rows or names != sorted(set(names)):
        raise ValueError("Expected unique command tags in PostgreSQL lookup order")
    return "\n".join([
        "//", "// Unified Query Algebra", "//", "// Copyright (c) 2023-2026 Cognica, Inc.", "//",
        "", "// Generated from PostgreSQL's tcop/cmdtaglist.h by tests/parity/pg18/generate_command_tags.py.",
        "", "command_tags! {", *rows, "}", "",
    ])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="verify the published SQL crate's table")
    args = parser.parse_args()
    contents = extract()
    if args.check:
        if DESTINATION.read_text(encoding="utf-8") != contents:
            parser.exit(1, "SQL command tags differ from the PostgreSQL command table\n")
    else:
        DESTINATION.write_text(contents, encoding="utf-8")
