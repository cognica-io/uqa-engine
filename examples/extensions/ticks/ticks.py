#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""An independently deployed Python implementation of the ticks contract."""

from __future__ import annotations

import json
import re
from pathlib import Path

from uqa.extensions import (
    Access, ExtensionPackage, ExtensionRegistry, InvalidInput, Model, Optimizer, Payload,
    Predicate, Read, Replace, Rows, Stage, TypeCodec, Work,
)

MANIFEST = Path(__file__).with_name("package.json")
WORD = 8
SIGN = 1 << (8 * WORD - 1)


def encode(value):
    return value.to_bytes(WORD, "big", signed=True)


def key(item):
    return (item + SIGN).to_bytes(WORD, "big")


def integer(text):
    if not isinstance(text, str) or re.fullmatch(r"[+-]?[0-9]+", text) is None:
        raise InvalidInput()
    magnitude = text.lstrip("+-").lstrip("0") or "0"
    if len(magnitude) > len(str(SIGN)):
        raise InvalidInput()
    number = -int(magnitude) if text.startswith("-") else int(magnitude)
    if not -SIGN <= number < SIGN:
        raise InvalidInput()
    return number


def parse(context, text):
    return encode(integer(text))


def validate(context, data):
    if len(data) != WORD:
        raise InvalidInput()


def output(context, data):
    return str(int.from_bytes(data, "big", signed=True))


def transfer(context, data):
    validate(context, data)
    return data


def prefix(definition):
    return b"" if definition.format == 1 else bytes([definition.format])


def configuration(definition):
    if json.loads(definition.configuration) != {}:
        raise InvalidInput()


def record(definition, section, item, value):
    header = prefix(definition)
    if len(item) != WORD or not value.startswith(header) or len(value) != WORD + len(header):
        raise InvalidInput()


def begin(call):
    header = prefix(call.definition)
    if call.kind == "create":
        return
    if call.kind == "apply":
        edit = json.loads(call.arguments[0]["value"])
        if not isinstance(edit, dict) or "value" not in edit:
            raise InvalidInput()
        item = key(integer(edit.get("item")))
        replacement = None if edit["value"] is None else header + encode(integer(edit["value"]))
        page = yield Read(1, 1, key=item)
        previous = page.records[0][1] if page.records else None
        if previous == replacement:
            return 0
        yield Stage([Replace(1, item, previous, replacement)])
        return 1

    migrating = call.kind == "migrate"
    if migrating:
        old = prefix(call.source)
        point = None
    else:
        item = call.arguments[0]
        wanted = key(item)
        if call.access.payload and call.access.payload != wanted:
            raise InvalidInput()
        point = wanted if call.access.path == 2 else None
    start = None
    while True:
        page = yield Read(1, call.limits["batch_rows"], key=point, start=start, include_start=False)
        if migrating and page.records:
            yield Stage([Replace(1, k, None, header + v[len(old):]) for k, v in page.records])
        elif not migrating:
            for stored, data in page.records:
                if stored == wanted:
                    yield Rows([item, Payload(1, 1, data[len(header):])])
                    return
        if not page.more:
            return
        start = page.records[-1][0]


def propose(plan):
    argument = plan.arguments[0]
    data = key(argument) if isinstance(argument, int) else b""
    return [Access(2, 1, Predicate.equal(1, 0, 0), data)]


def estimate(plan, access):
    count = plan.statistics[0]["records"] if plan.statistics else 1024
    inspected = min(count, 1) if access.path == 2 else count
    return Work(1, inspected, min(count, 1), inspected * WORD * 2, inspected, WORD * 2, 0, 1)


def package(*, codec=None, model=None, optimizer=None, manifest=None, **options):
    return (
        ExtensionPackage(
            manifest if manifest is not None else MANIFEST.read_text(),
            artifact=Path(__file__).read_bytes(),
            **options,
        )
        .bind_type(1, codec or TypeCodec(validate, parse, output, transfer, transfer))
        .bind_model(
            1,
            model or Model(configuration, record, begin),
            optimizer or Optimizer(propose, estimate, keys=((0,),), properties=lambda _: 0),
        )
    )


def registry(**options):
    return ExtensionRegistry([package(**options)])
