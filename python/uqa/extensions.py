#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Build a local implementation of a portable SQL extension package."""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any, Callable, Generator, Mapping, Sequence, TypedDict

from ._uqa import PACKAGE_PROTOCOL, ExtensionRegistry, ExtensionValue


class InvalidInput(ValueError):
    """Reject a literal, wire message, configuration or model record."""


class TypeDescriptor(TypedDict):
    id: int
    semantic_revision: str
    domain: str
    formats: Sequence[Mapping[str, int]]
    writable: int
    io: Mapping[str, str | None]
    limits: Mapping[str, int | None]


class ModelDescriptor(TypedDict):
    id: int
    name: str
    semantic_revision: str
    limits: Mapping[str, int]
    formats: Sequence[Mapping[str, Any]]
    default_format: int
    migrations: Sequence[Mapping[str, int]]


@dataclass(frozen=True)
class TypeContext:
    format: int
    typmod: int | None


@dataclass(frozen=True)
class TypeCodec:
    validate: Callable[[TypeContext, bytes], None]
    input: Callable[[TypeContext, str], bytes]
    output: Callable[[TypeContext, bytes], str]
    receive: Callable[[TypeContext, bytes], bytes] | None = None
    send: Callable[[TypeContext, bytes], bytes] | None = None


@dataclass(frozen=True)
class Payload:
    """A model result whose export belongs to the package manifest."""

    export: int
    format: int
    data: bytes


@dataclass(frozen=True)
class Definition:
    format: int
    configuration: str


@dataclass(frozen=True)
class Predicate:
    rule: int
    column: int
    condition: Mapping[str, Mapping[str, int]]

    @classmethod
    def equal(cls, rule: int, column: int, argument: int) -> Predicate:
        return cls(rule, column, {"equal": {"argument": argument}})

    @classmethod
    def half_open(cls, rule: int, column: int, start: int, end: int) -> Predicate:
        return cls(rule, column, {"half_open": {"start": start, "end": end}})


@dataclass(frozen=True)
class Access:
    path: int
    revision: int
    predicate: Predicate | None = None
    payload: bytes = b""


@dataclass(frozen=True)
class Call:
    definition: Definition
    kind: str
    operation: int | None
    arguments: tuple[Any, ...]
    limits: Mapping[str, int]
    access: Access | None = None
    source: Definition | None = None
    documents: bool = False


@dataclass(frozen=True)
class Read:
    section: int
    maximum_rows: int
    key: bytes | None = None
    start: bytes | None = None
    end: bytes | None = None
    include_start: bool = True
    include_end: bool = False


@dataclass(frozen=True)
class Page:
    records: tuple[tuple[bytes, bytes], ...]
    more: bool


@dataclass(frozen=True)
class Replace:
    section: int
    key: bytes
    expected: bytes | None
    replacement: bytes | None


@dataclass(frozen=True)
class Counter:
    section: int
    key: bytes
    delta: int


@dataclass(frozen=True)
class Stage:
    changes: Sequence[Replace | Counter]


@dataclass(frozen=True)
class Rows:
    cells: Sequence[Any]


@dataclass(frozen=True)
class Documents:
    ids: Sequence[int]


@dataclass(frozen=True)
class Model:
    configuration: Callable[[Definition], None]
    record: Callable[[Definition, int, bytes, bytes], None]
    begin: Callable[[Call], Generator[Read | Stage | Rows | Documents, Page | None, Any]]


@dataclass(frozen=True)
class Unknown:
    """A parameter, outer reference or expression unavailable at planning."""

    kind: str


@dataclass(frozen=True)
class Planning:
    target: Mapping[str, Any]
    configuration: str
    generations: Mapping[str, Any]
    statistics: Sequence[Mapping[str, int]] | None
    arguments: tuple[Any, ...]
    order: Sequence[Mapping[str, Any]]
    units: Mapping[str, float]


@dataclass(frozen=True)
class Work:
    startup: int
    candidates: int
    rows: int
    decoded_bytes: int
    comparisons: int
    memory_bytes: int
    spill_bytes: int
    rescan_startup: int


@dataclass(frozen=True)
class Optimizer:
    propose: Callable[[Planning], Sequence[Access]]
    estimate: Callable[[Planning, Access], Work]
    keys: Sequence[Sequence[int]] = field(default_factory=tuple)
    properties: Callable[[Planning], int | None] | None = None


class ExtensionPackage:
    """Bind positional export identities to synchronous callbacks before opening."""

    def __init__(
        self,
        manifest: Mapping[str, Any] | str,
        *,
        artifact: bytes,
        expected_digest: bytes | None = None,
        reentrant: bool = False,
    ):
        self._manifest = json.loads(manifest) if isinstance(manifest, str) else manifest
        self._artifact = artifact
        self._digest = expected_digest
        self._reentrant = reentrant
        self._types: dict[int, TypeCodec] = {}
        self._models: dict[int, tuple[Model, Optimizer | None]] = {}

    @classmethod
    def create(
        cls,
        key: str,
        revision: str,
        name: str,
        version: str,
        script: str,
        *,
        artifact: bytes,
        types: Sequence[TypeDescriptor] = (),
        models: Sequence[ModelDescriptor] = (),
        control: Mapping[str, Any] | None = None,
        **options: Any,
    ) -> ExtensionPackage:
        extension = {
            "name": name,
            "default_version": version,
            "versions": [{"version": version, "install": script}],
            "types": types,
            "models": models,
            "control": {"module_pathname": key, **(control or {})},
        }
        return cls(
            {"key": key, "revision": revision, "protocol": PACKAGE_PROTOCOL, "extensions": [extension]},
            artifact=artifact,
            **options,
        )

    def bind_type(self, export: int, codec: TypeCodec) -> ExtensionPackage:
        if export in self._types:
            raise ValueError("duplicate type implementation")
        self._types[export] = codec
        return self

    def bind_model(self, export: int, model: Model, optimizer: Optimizer | None = None) -> ExtensionPackage:
        if export in self._models:
            raise ValueError("duplicate model implementation")
        self._models[export] = (model, optimizer)
        return self

    def _deployment(self):
        from ._extension_protocol import Dispatcher

        dispatcher = Dispatcher(self._types.copy(), self._models.copy(), self._reentrant)
        registration = {
            "manifest": self._manifest,
            "expected_digest": None if self._digest is None else list(self._digest),
            "types": [
                {"id": key, "receive": codec.receive is not None, "send": codec.send is not None}
                for key, codec in self._types.items()
            ],
            "models": [
                {"id": key, "optimizer": None if optimizer is None else {"keys": optimizer.keys}}
                for key, (_, optimizer) in self._models.items()
            ],
        }
        return json.dumps(registration, allow_nan=False), self._artifact, dispatcher
