#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Python bindings for the UQA Rust engine."""

from __future__ import annotations

from ._uqa import (
    BackupJob,
    BackupListing,
    BackupOptions,
    BackupRepository,
    Engine,
    ExtensionRegistry,
    ExtensionValue,
    HttpEngine,
    HttpEngineError,
    HttpSQLStream,
    HttpNotificationOptions,
    NotificationError,
    NotificationEvent,
    NotificationFailure,
    NotificationRetryOptions,
    NotificationSubscription,
    NotificationSubscriptionOptions,
    RestoreDestination,
    RestoreJob,
    RestoreOptions,
    SQLParam,
    SQLResult,
    __version__,
    detect_database_file,
    migrate_python_db,
    open,
    open_auto,
    open_compressed,
    open_compressed_encrypted,
    open_encrypted,
    scalar,
    tensor,
    vector,
)

from ._notifications import AsyncNotificationSubscription
from .extensions import ExtensionPackage

__all__ = [
    "BackupJob",
    "BackupListing",
    "BackupOptions",
    "BackupRepository",
    "Engine",
    "ExtensionPackage",
    "ExtensionRegistry",
    "ExtensionValue",
    "HttpEngine",
    "HttpEngineError",
    "HttpSQLStream",
    "HttpNotificationOptions",
    "NotificationError",
    "NotificationEvent",
    "NotificationFailure",
    "NotificationRetryOptions",
    "NotificationSubscription",
    "NotificationSubscriptionOptions",
    "AsyncNotificationSubscription",
    "RestoreDestination",
    "RestoreJob",
    "RestoreOptions",
    "SQLParam",
    "SQLResult",
    "__version__",
    "detect_database_file",
    "migrate_python_db",
    "open",
    "open_auto",
    "open_compressed",
    "open_compressed_encrypted",
    "open_encrypted",
    "scalar",
    "tensor",
    "vector",
]
