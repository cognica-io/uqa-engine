#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Export ICU 76.1 locale aliases and collator selections for user declarations."""

import argparse
import ctypes
import ctypes.util
import hashlib
from pathlib import Path
import xml.etree.ElementTree as ET
import zipfile

CLDR_SHA256 = "c3828c9280c6b3bb921bc96baf53be2174b5416d72e740ec3915c1ff91a50a80"
P, S, I = ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int32
E = ctypes.POINTER(I)


def symbol(library, name, result, *arguments):
    function = getattr(library, name + "_76")
    function.restype = result
    function.argtypes = arguments
    return function


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cldr", type=Path, help="Unicode CLDR 46.1 core.zip")
    parser.add_argument("catalog", type=Path, help="pg18_icu_locales.tsv")
    parser.add_argument("output", type=Path, help="directory for both tables")
    args = parser.parse_args()
    if hashlib.sha256(args.cldr.read_bytes()).hexdigest() != CLDR_SHA256:
        raise ValueError("expected the Unicode CLDR 46.1 core.zip")
    common = ctypes.CDLL(ctypes.util.find_library("icuuc"))
    i18n = ctypes.CDLL(ctypes.util.find_library("icui18n"))
    version = (ctypes.c_uint8 * 4)()
    symbol(common, "u_getVersion", None, P)(version)
    if list(version)[:2] != [76, 1]:
        raise ValueError("expected ICU 76.1")
    to_tag = symbol(common, "uloc_toLanguageTag", I, S, P, I, ctypes.c_uint8, E)
    to_legacy = symbol(common, "uloc_forLanguageTag", I, S, P, I, E, E)
    keyword = symbol(common, "uloc_toUnicodeLocaleKey", S, S)
    key_type = symbol(common, "uloc_toUnicodeLocaleType", S, S, S)
    open_collator = symbol(i18n, "ucol_open", P, S, E)
    close_collator = symbol(i18n, "ucol_close", None, P)
    get_locale = symbol(i18n, "ucol_getLocaleByType", S, P, I, E)
    get_version = symbol(i18n, "ucol_getVersion", None, P, P)
    aliases = {}

    def tag(name):
        buf, status = ctypes.create_string_buffer(1024), I()
        n = to_tag(name.encode(), buf, len(buf), 1, ctypes.byref(status))
        return buf.value.decode() if status.value <= 0 and n < len(buf) else None

    def legacy(name):
        buf, parsed, status = ctypes.create_string_buffer(1024), I(), I()
        n = to_legacy(name.encode(), buf, len(buf), ctypes.byref(parsed), ctypes.byref(status))
        if status.value > 0 or parsed.value != len(name) or n >= len(buf):
            raise ValueError(name)
        return buf.value.decode()

    def selection(locale):
        status = I()
        collator = open_collator(locale.encode(), ctypes.byref(status))
        if not collator or status.value > 0:
            return None
        try:
            name = get_locale(collator, 0, ctypes.byref(status)).decode()
            if status.value > 0:
                raise ValueError(locale)
            data = (ctypes.c_uint8 * 4)()
            get_version(collator, data)
            parts = list(data)
            while len(parts) > 2 and parts[-1] == 0:
                parts.pop()
            return tag(name), ".".join(map(str, parts))
        finally:
            close_collator(collator)

    def alias(key, before, after):
        if after and before.lower().replace("_", "-") != after.lower():
            aliases[(key, before.lower().replace("_", "-"))] = after

    types = {}
    with zipfile.ZipFile(args.cldr) as data:
        for path in sorted(data.namelist()):
            if not path.startswith("common/bcp47/") or not path.endswith(".xml"):
                continue
            for declaration in ET.fromstring(data.read(path)).iter("key"):
                key = declaration.get("name")
                if declaration.get("extension", "u") != "u":
                    continue
                for alternate in declaration.get("alias", "").split():
                    result = keyword(alternate.encode())
                    if result:
                        alias("key", alternate, result.decode())
                for item in declaration.iter("type"):
                    values = [item.get("name"), *item.get("alias", "").split()]
                    for value in values:
                        result = key_type(key.encode(), value.encode())
                        if result:
                            alias(key, value, result.decode())
                    if key == "co":
                        types[item.get("name")] = values[-1]
        supplemental = ET.fromstring(data.read("common/supplemental/supplementalMetadata.xml"))
        for item in supplemental.iter("languageAlias"):
            old = item.get("type")
            alias("id", old, tag(old))
        for item in supplemental.iter("territoryAlias"):
            old = "und_" + item.get("type")
            alias("id", old, tag(old))

    rows = [line.split("\t") for line in args.catalog.read_text().splitlines()]
    parent_profiles = {}
    profiles = {}
    for _, _, name, expected_version, _ in sorted(rows, key=lambda row: (row[2].count("-"), row[2] != "und", row[2])):
        base = legacy(name)
        alias("id", base, name)
        default = selection(base)
        if not default or default[1] != expected_version:
            raise ValueError((name, default, expected_version))
        alternatives = {}
        for unicode_key, old_key in types.items():
            loc = base + (";" if "@" in base else "@") + "collation=" + old_key
            chosen = selection(loc)
            if chosen is not None and chosen != default:
                alternatives[unicode_key] = chosen
        parent = name
        while "-" in parent:
            parent = parent.rsplit("-", 1)[0]
            if parent in parent_profiles:
                break
        else:
            parent = "und"
        inherited = parent_profiles.get(parent)
        if alternatives != inherited:
            profiles[name] = alternatives
        parent_profiles[name] = alternatives
    with (args.output / "icu76-locale-aliases.tsv").open("w") as out:
        for (key, alias_from), alias_to in sorted(aliases.items()):
            print(key, alias_from, alias_to, sep="\t", file=out)
    with (args.output / "icu76-collation-types.tsv").open("w") as out:
        for name, choices in sorted(profiles.items()):
            print(name, *(f"{kind}={resource}:{ver}" for kind, (resource, ver) in sorted(choices.items())), sep="\t", file=out)


if __name__ == "__main__":
    main()
