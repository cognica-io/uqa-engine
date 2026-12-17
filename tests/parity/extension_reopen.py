#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Exercise both native writers with separate interpreters and a shared logical contract."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

import uqa

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests" / "python"))
from test_extensions import LARGE, UPGRADE, edit, initialize, read, ticks


def node(operation, path):
    subprocess.run(["node", ROOT / "tests/node/extension_reopen.mjs", operation, path], check=True)


def run(directory):
    for first in ("python", "node"):
        path = directory / (first + ".db")
        if first == "python":
            db = uqa.open(path, extensions=ticks.registry())
            initialize(db)
            edit(db, LARGE, -LARGE)
            db.sql("INSERT INTO baseline VALUES ('+0081')")
            db.close()
            node("migrate", path)
        else:
            node("create", path)
        incompatible = json.loads(ticks.MANIFEST.read_text())
        incompatible["extensions"][0]["models"][0]["semantic_revision"] += "-changed"
        try:
            uqa.open(path, extensions=ticks.registry(manifest=incompatible))
        except RuntimeError as error:
            assert str(error)
        else:
            raise AssertionError("incompatible model accepted")
        db = uqa.open_auto(path, extensions=ticks.registry())
        migrate = first == "node"
        n = 81 if migrate else -LARGE
        assert read(db, LARGE) == (-LARGE if migrate else LARGE)
        row, = db.sql(
            "SELECT v, v::text AS t, tick_send(v) AS b FROM baseline WHERE v = $1::tick", [str(n)]
        ).rows
        assert row["t"] == str(n)
        assert row["b"] == row["v"].payload == ticks.encode(n)
        if migrate:
            db.sql(UPGRADE)
            edit(db, LARGE, LARGE)
            db.sql("UPDATE baseline SET v = $1::tick", [str(-LARGE)])
        db.close()
        if migrate:
            node("verify", path)
        print(f"{first} writer, migration in the other runtime, original reader passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temporary:
        run(Path(temporary))
