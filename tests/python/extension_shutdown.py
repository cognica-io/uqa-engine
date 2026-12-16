#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Run the last-client close schedule in a separately bounded interpreter."""

from __future__ import annotations

import gc
import sys
from threading import Event, get_ident

import uqa
from uqa.extensions import Model

from test_extensions import initialize, ticks


def run(path, explicit):
    owner = get_ident()
    entered, release, returned = Event(), Event(), Event()

    def configuration(definition):
        if get_ident() != owner:
            entered.set()
            if not release.wait(timeout=30):
                raise RuntimeError("close did not release maintenance")
            returned.set()
        ticks.configuration(definition)

    source = uqa.open(path, extensions=ticks.registry())
    initialize(source)
    source.close()
    registry = ticks.registry(model=Model(configuration, ticks.record, ticks.begin))
    db = uqa.open(path, extensions=registry)
    try:
        if not entered.wait(timeout=30):
            raise RuntimeError("maintenance did not validate the installed model")
    finally:
        release.set()
    if explicit:
        db.close()
    else:
        del db
        gc.collect()
    assert returned.is_set()


if __name__ == "__main__":
    run(sys.argv[1], sys.argv[2] == "explicit")
