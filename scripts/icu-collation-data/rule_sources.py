#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Extract the ICU 76.1 rule sequences used by PostgreSQL and the ICU import directive."""

import argparse
import ctypes
import ctypes.util
from pathlib import Path
import sys

from locale_names import E, I, P, S, symbol


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("catalog", type=Path, help="directory containing the installed locales and collation types")
    parser.add_argument("destination", type=Path, help="output directory")
    args = parser.parse_args()
    lib = ctypes.CDLL(ctypes.util.find_library("icuuc"))
    i18n = ctypes.CDLL(ctypes.util.find_library("icui18n"))
    version = (ctypes.c_uint8 * 4)()
    symbol(lib, "u_getVersion", None, P)(version)
    if list(version)[:2] != [76, 1]:
        raise ValueError("expected ICU 76.1")
    package = b"icudt76" + (b"l" if sys.byteorder == "little" else b"b") + b"-coll"
    available = symbol(lib, "ures_openAvailableLocales", P, S, E)
    next_locale = symbol(lib, "uenum_next", S, P, P, E)
    close_locales = symbol(lib, "uenum_close", None, P)
    direct = symbol(lib, "ures_openDirect", P, S, S, E)
    at = symbol(lib, "ures_getByIndex", P, P, I, P, E)
    by_key = symbol(lib, "ures_getByKey", P, P, S, P, E)
    name = symbol(lib, "ures_getKey", S, P)
    size = symbol(lib, "ures_getSize", I, P)
    kind = symbol(lib, "ures_getType", I, P)
    value = symbol(lib, "ures_getStringByKey", P, P, S, E, E)
    close = symbol(lib, "ures_close", None, P)
    language_tag = symbol(lib, "uloc_toLanguageTag", I, S, P, I, ctypes.c_uint8, E)
    unicode_type = symbol(lib, "uloc_toUnicodeLocaleType", S, S, S)
    open_collator = symbol(i18n, "ucol_open", P, S, E)
    rules = symbol(i18n, "ucol_getRules", P, P, E)
    close_collator = symbol(i18n, "ucol_close", None, P)
    status = I()
    handle = available(package, ctypes.byref(status))
    locales = {b"root"}
    while locale := next_locale(handle, None, ctypes.byref(status)):
        locales.add(locale)
    close_locales(handle)
    if status.value > 0:
        raise ValueError("could not enumerate ICU collation resources")

    def utf8(pointer, length):
        text = ctypes.string_at(pointer, length * 2) if length else b""
        return text.decode("utf-16-le" if sys.byteorder == "little" else "utf-16-be").encode()

    sources = {}
    for locale in sorted(locales):
        status = I()
        tag = ctypes.create_string_buffer(256)
        language_tag(locale, tag, len(tag), 1, ctypes.byref(status))
        bundle = direct(package, locale, ctypes.byref(status))
        tables = by_key(bundle, b"collations", None, ctypes.byref(status))
        if status.value not in (0, 2):  # U_MISSING_RESOURCE_ERROR on a locale inheriting all tables
            raise ValueError((locale, status.value))
        for i in range(size(tables) if tables else 0):
            table = at(tables, i, None, ctypes.byref(status))
            if kind(table) == 2:  # URES_TABLE
                key = unicode_type(b"co", name(table))
                length = I()
                status = I()
                pointer = value(table, b"Sequence", ctypes.byref(length), ctypes.byref(status))
                if status.value > 0:
                    raise ValueError((locale, key, status.value))
                sources[tag.value.decode(), key.decode()] = utf8(pointer, length.value)
            close(table)
        close(tables)
        close(bundle)
    # Collators with identical compiled weights can expose different rule text.
    # PostgreSQL passes the text from the requested ICU4C locale to ucol_openRules.
    catalog = (args.catalog / "pg18_icu_locales.tsv").read_text().splitlines()
    locales = {line.split("\t")[2] for line in catalog}
    for line in (args.catalog / "icu76-collation-types.tsv").read_text().splitlines():
        for setting in line.split("\t")[1:]:
            selected = setting.split("=", 1)[1].rsplit(":", 1)[0]
            locales.add(selected)
    base = {}
    for locale in sorted(locales, key=lambda name: (name != "und", name.count("-"), name)):
        status = I()
        collator = open_collator(locale.encode(), ctypes.byref(status))
        if not collator or status.value > 0:
            raise ValueError((locale, status.value))
        length = I()
        pointer = rules(collator, ctypes.byref(length))
        sequence = utf8(pointer, length.value)
        close_collator(collator)
        parent = locale
        while parent not in base and parent != "und":
            parent = parent.rpartition("-")[0] or "und"
        if base.get(parent) != sequence:
            sources[locale, ""] = sequence
        base[locale] = sequence

    with (args.destination / "icu76-rule-sources.tsv").open("wb") as output:
        first_occurrence = {}
        for index, ((locale, kind), text) in enumerate(sorted(sources.items())):
            if any(delimiter in text for delimiter in (b"\n", b"\r", b"\t")):
                raise ValueError((locale, kind, "unexpected row delimiter in ICU rule sequence"))
            fields = [locale.encode(), kind.encode()]
            if text:
                first = first_occurrence.setdefault(text, index)
                fields.extend([b"", text] if first == index else [str(first).encode()])
            output.write(b"\t".join(fields).rstrip(b"\t") + b"\n")


if __name__ == "__main__":
    main()
