#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""One interpreter-local continuation per engine invocation."""

from __future__ import annotations

import inspect
import json
import struct
from contextlib import nullcontext
from dataclasses import asdict
from threading import Lock

from .extensions import (
    Access, Call, Counter, Definition, Documents, InvalidInput, Page, Payload, Planning, Predicate,
    Read, Replace, Rows, Stage, TypeContext, Unknown, Work,
)


def _synchronous(result):
    if inspect.isawaitable(result) or inspect.isasyncgen(result):
        if inspect.iscoroutine(result):
            result.close()
        raise TypeError("extension callbacks must be synchronous")
    return result


def _octets(value):
    if not isinstance(value, (bytes, bytearray, memoryview)):
        raise TypeError("expected a byte buffer")
    return list(bytes(value))


def _count(value):
    if type(value) is not int:
        raise TypeError("expected an integer")
    return str(value)


def _argument(slot):
    if isinstance(slot, str):
        return Unknown(slot)
    if "integer" in slot:
        return int(slot["integer"])
    if "float" in slot:
        return struct.unpack(">d", int(slot["float"]).to_bytes(8, "big"))[0]
    if "extension" in slot:
        item = slot["extension"]
        return Payload(item["export"], item["format"], bytes(item["bytes"]))
    value = slot["value"]
    if isinstance(value, dict) and value.get("$uqa_type") == "bytes":
        return bytes.fromhex(value["hex"])
    return value


def _cell(value):
    if type(value) is int:
        return {"integer": str(value)}
    if isinstance(value, float):
        return {"float": str(int.from_bytes(struct.pack(">d", value), "big"))}
    if isinstance(value, Payload):
        return {"extension": {"export": value.export, "format": value.format, "bytes": _octets(value.data)}}
    if isinstance(value, bytes):
        value = {"$uqa_type": "bytes", "hex": value.hex()}
    return {"value": value}


def _access(data):
    if data is None:
        return None
    predicate = data["predicate"]
    return Access(data["path"], data["revision"], Predicate(**predicate) if predicate else None, bytes(data["payload"]))


def _proposal(access):
    if not isinstance(access, Access):
        raise TypeError("expected an Access proposal")
    return {**asdict(access), "payload": _octets(access.payload)}


def _endpoint(key, include):
    if key is None:
        return None
    return {"included" if include else "excluded": _octets(key)}


def _edit(change):
    item = {"section": change.section, "key": _octets(change.key)}
    if isinstance(change, Counter):
        return {"counter": {**item, "delta": _count(change.delta)}}
    if isinstance(change, Replace):
        for key in ("expected", "replacement"):
            data = getattr(change, key)
            item[key] = None if data is None else _octets(data)
        return {"replace": item}
    raise TypeError("expected a Replace or Counter")


def _effect(value):
    if isinstance(value, Read):
        if value.key is not None:
            if value.start is not None or value.end is not None:
                raise ValueError("a point read cannot have range bounds")
            selection = {"key": _octets(value.key)}
        else:
            selection = {"range": {
                "start": _endpoint(value.start, value.include_start),
                "end": _endpoint(value.end, value.include_end),
            }}
        return {"read": {"section": value.section, "selection": selection, "maximum_rows": value.maximum_rows}}
    if isinstance(value, Stage):
        return {"stage": [_edit(change) for change in value.changes]}
    if isinstance(value, Rows):
        return {"rows": [_cell(cell) for cell in value.cells]}
    if isinstance(value, Documents):
        return {"documents": [_count(doc) for doc in value.ids]}
    raise TypeError("expected a Read, Stage, Rows or Documents effect")


def _pure(function, *args):
    if _synchronous(function(*args)) is not None:
        raise TypeError("validation callbacks must return None")


def _codec(codec, request):
    context = TypeContext(request["format"], request["typmod"])
    hook = request["hook"]
    if hook == "validate":
        return _pure(codec.validate, context, bytes(request["bytes"]))
    argument = request["text"] if hook == "input" else bytes(request["bytes"])
    result = _synchronous(getattr(codec, hook)(context, argument))
    if hook == "output":
        if not isinstance(result, str):
            raise TypeError("expected text from the output codec")
        return result
    return _octets(result)


def _planning(optimizer, request):
    planning = Planning(
        request["target"], request["configuration"], request["generations"],
        None if request["statistics"] is None else [
            {key: int(value) for key, value in section.items()} for section in request["statistics"]
        ],
        tuple(map(_argument, request["arguments"])), request["order"], request["units"],
    )
    if request["hook"] == "properties":
        return None if optimizer.properties is None else _synchronous(optimizer.properties(planning))
    if request["hook"] == "propose":
        return [_proposal(item) for item in _synchronous(optimizer.propose(planning))]
    work = _synchronous(optimizer.estimate(planning, _access(request["access"])))
    if not isinstance(work, Work):
        raise TypeError("expected Work from the estimator")
    return {key: _count(value) for key, value in asdict(work).items()}


class Dispatcher:
    def __init__(self, types, models, reentrant):
        self._types = types
        self._models = models
        self._frames = {}
        self._lock = nullcontext() if reentrant else Lock()
        for codec in types.values():
            self._check(codec.validate, codec.input, codec.output)
            self._check(*(hook for hook in (codec.receive, codec.send) if hook is not None))
        for model, optimizer in models.values():
            self._check(model.configuration, model.record, model.begin)
            if optimizer is not None:
                self._check(optimizer.propose, optimizer.estimate)
                if optimizer.properties is not None:
                    self._check(optimizer.properties)

    @staticmethod
    def _check(*functions):
        for function in functions:
            if not callable(function) or inspect.iscoroutinefunction(function) or inspect.isasyncgenfunction(function):
                raise TypeError("expected a synchronous extension callback")

    def __call__(self, text, maximum):
        with self._lock:
            try:
                reply = {"ok": self._dispatch(json.loads(text))}
            except InvalidInput:
                reply = "invalid"
            except ZeroDivisionError:
                reply = "division_by_zero"
            except OverflowError:
                reply = "numeric_out_of_range"
            encoded = json.dumps(reply, separators=(",", ":"), allow_nan=False)
            if len(encoded) > maximum:
                raise MemoryError("extension reply exceeds available memory")
            return encoded

    def _dispatch(self, request):
        hook = request["hook"]
        if hook == "close":
            frame = self._frames.pop(request["token"], None)
            if frame is not None:
                frame[0].close()
            return None
        if hook == "resume":
            token = request["token"]
            response = request["response"]
            if isinstance(response, dict):
                page = response["page"]
                response = Page(tuple((bytes(k), bytes(v)) for k, v in page["records"]), page["more"])
            else:
                response = None
            return self._advance(token, response)
        export = request["export"]
        if hook in ("input", "output", "validate", "send", "receive"):
            return _codec(self._types[export], request)
        model, optimizer = self._models[export]
        if hook in ("estimate", "properties", "propose"):
            return _planning(optimizer, request)
        definition = Definition(**request["definition"])
        if hook == "configuration":
            return _pure(model.configuration, definition)
        if hook == "record":
            return _pure(model.record, definition, request["section"], bytes(request["key"]), bytes(request["value"]))
        if hook != "begin":
            raise ValueError("unknown extension operation")
        command = request["command"]
        call = Call(
            definition, command["kind"], command.get("operation"), tuple(map(_argument, request["arguments"])),
            request["limits"], _access(command.get("access")),
            Definition(**command["source"]) if "source" in command else None,
            command.get("documents", False),
        )
        token = request["token"]
        if token in self._frames:
            raise RuntimeError("repeated extension invocation")
        frame = _synchronous(model.begin(call))
        if not inspect.isgenerator(frame):
            raise TypeError("model begin must return a generator")
        self._frames[token] = frame, call.kind
        return self._advance(token, None)

    def _advance(self, token, response):
        generator, kind = self._frames[token]
        try:
            step = generator.send(response)
        except StopIteration as end:
            del self._frames[token]
            result = _synchronous(end.value)
            if kind == "apply":
                return {"complete": _cell(result)}
            if result is not None:
                raise TypeError("only model commands return a result")
            return {"complete": None}
        return _effect(_synchronous(step))
