#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Own the lifetime of executable installations used by native package checks."""

from __future__ import annotations

from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
import shutil
import tempfile
import time

_ERROR_SHARING_VIOLATION = 32
_CLEANUP_TIMEOUT_SECONDS = 5.0
_RETRY_INTERVAL_SECONDS = 0.05


@contextmanager
def temporary_installation(*, prefix: str) -> Iterator[Path]:
    """Remove the installation after its consumers exit, even when a check fails."""
    # TemporaryDirectory.cleanup can detach its finalizer before a failed
    # removal. Own the path so every attempt reaches the filesystem.
    work = Path(tempfile.mkdtemp(prefix=prefix))
    try:
        yield work
    finally:
        # Windows can briefly retain an executable image after process exit.
        deadline = time.monotonic() + _CLEANUP_TIMEOUT_SECONDS
        while True:
            try:
                shutil.rmtree(work)
                break
            except OSError as error:
                if getattr(error, "winerror", None) != _ERROR_SHARING_VIOLATION:
                    raise
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise
                time.sleep(min(_RETRY_INTERVAL_SECONDS, remaining))
