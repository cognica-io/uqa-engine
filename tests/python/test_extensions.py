#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Exercise the installed extension SDK and native callbacks end to end."""

from __future__ import annotations

import gc
import importlib.util
import json
import subprocess
import sys
import weakref
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

import uqa
from uqa.extensions import Model, Optimizer, Read, Stage, TypeCodec

EXAMPLE = Path(__file__).parents[2] / "examples" / "extensions" / "ticks" / "ticks.py"
spec = importlib.util.spec_from_file_location("ticks", EXAMPLE)
ticks = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ticks)

INSTALL = "CREATE EXTENSION ticks"
CREATE = "CALL uqa_data_model.create_instance('readings','ticks.clock','{}')"
UPGRADE = "CALL uqa_data_model.upgrade_instance('readings',2,'{}')"
FIND = "SELECT * FROM uqa_data_model.scan('readings','find',$1::bigint)"
LARGE = 2**63 - 3


def initialize(db):
    db.sql(INSTALL)
    db.sql(CREATE)
    db.sql("CREATE TABLE baseline (v tick)")
    db.sql("CREATE UNIQUE INDEX ordered_ticks ON baseline(v)")


def edit(db, key, value):
    message = json.dumps({"item": str(key), "value": None if value is None else str(value)})
    db.sql("CALL uqa_data_model.apply('readings','edit',$1::jsonb)", [message])


def read(db, key):
    rows = db.sql(FIND, [key]).rows
    if not rows:
        return None
    row, = rows
    assert row["item"] == key
    tick = row["reading"]
    assert isinstance(tick, uqa.ExtensionValue)
    return int.from_bytes(tick.payload, "big", signed=True)


def test_registered_type_value_identity_index_and_reopen(tmp_path):
    path = tmp_path / "clock.db"
    db = uqa.open(path, extensions=ticks.registry())
    initialize(db)
    token = db.sql("SELECT '-123'::tick AS v").rows[0]["v"]
    assert isinstance(token, uqa.ExtensionValue)
    assert token.format == 1 and token.payload == ticks.encode(-123)
    assert len(token.database) == len(token.object_id) == 16
    assert db.sql("SELECT $1::text AS v", [token]).rows == [{"v": "-123"}]
    assert db.sql("SELECT tick_send($1) AS bytes", [token]).rows == [{"bytes": token.payload}]
    db.sql("CREATE TABLE unindexed (v tick)")
    db.sql("INSERT INTO unindexed VALUES ($1),($1::tick)", [token])
    assert db.sql("SELECT v::text AS v FROM unindexed").rows == [{"v": "-123"}] * 2
    db.sql("INSERT INTO baseline VALUES ($1), ('22'), ('3')", [token])
    with pytest.raises(RuntimeError):
        db.sql("INSERT INTO baseline VALUES ('+003')")
    assert db.sql("SELECT v::text AS n FROM baseline ORDER BY v").rows == [
        {"n": "-123"}, {"n": "3"}, {"n": "22"},
    ]
    results = db.sql_batch([("SELECT $1 AS t", [token]), ("SELECT '19'::tick::bigint AS n", [])])
    assert results[0].rows[0]["t"].object_id == token.object_id
    assert results[1].rows == [{"n": 19}]
    db.close()
    db.close()
    with pytest.raises(RuntimeError):
        uqa.open(path)
    other = uqa.Engine(extensions=ticks.registry())
    other.sql(INSTALL)
    with pytest.raises(RuntimeError):
        other.sql("SELECT $1::text", [token])
    other.close()
    reopened = uqa.Engine.open_auto(path, extensions=ticks.registry())
    assert reopened.sql("SELECT v FROM baseline WHERE v = $1", [token]).rows[0]["v"].payload == token.payload
    reopened.close()


def test_model_requires_decimal_strings_for_keys_and_values():
    db = uqa.Engine(extensions=ticks.registry())
    initialize(db)
    try:
        for item, value in [(5.9, "7"), ("5", -19.9), (True, "3"), ("5", False),
                            (5, "7"), ("5", 7), ("5", str(2**63)), ("5", "1_000")]:
            message = json.dumps({"item": item, "value": value})
            with pytest.raises(RuntimeError):
                db.sql("CALL uqa_data_model.apply('readings','edit',$1::jsonb)", [message])
        assert read(db, 5) is None and read(db, 1) is None
        edit(db, "+005", "-019")
        assert read(db, 5) == -19
    finally:
        db.close()


def test_optimizer_effects_reopen_and_migration(tmp_path):
    path = tmp_path / "model.db"
    observed = []
    plans = []

    def begin(call):
        observed.append((call.kind, call.access))
        return ticks.begin(call)

    def propose(plan):
        plans.append(plan)
        return ticks.propose(plan)

    registry = ticks.registry(
        model=Model(ticks.configuration, ticks.record, begin),
        optimizer=Optimizer(propose, ticks.estimate, keys=((0,),), properties=lambda _: 0),
    )
    db = uqa.Engine.open(path, extensions=registry)
    initialize(db)
    assert read(db, LARGE) is None
    edit(db, LARGE, -LARGE)
    assert read(db, LARGE) == -LARGE
    assert observed[-1][1].path == 2 and plans
    before = len(observed)
    db.sql("EXPLAIN " + FIND, [LARGE])
    assert len(observed) == before
    for item in range(18):
        edit(db, item, item * 3)
    db.sql("BEGIN")
    db.sql("SAVEPOINT original")
    db.sql(UPGRADE)
    assert read(db, LARGE) == -LARGE
    db.sql("ROLLBACK TO original")
    db.sql("COMMIT")
    db.sql(UPGRADE)
    assert [kind for kind, _ in observed].count("migrate") == 2
    session = db.new_session()
    db.close()
    del registry
    with ThreadPoolExecutor(max_workers=1) as pool:
        assert pool.submit(read, session, LARGE).result(timeout=60) == -LARGE
    session.close()
    reopened = uqa.open(path, extensions=ticks.registry())
    assert [read(reopened, i) for i in (0, 17, LARGE)] == [0, 51, -LARGE]
    edit(reopened, LARGE, None)
    assert read(reopened, LARGE) is None
    reopened.close()


def test_late_exception_rolls_back_and_retires_generator():
    ended = []
    fail = True

    def begin(call):
        if call.kind != "apply":
            return (yield from ticks.begin(call))
        frame = ticks.begin(call)
        answer = None
        try:
            while True:
                try:
                    effect = frame.send(answer)
                except StopIteration as complete:
                    return complete.value
                answer = yield effect
                if isinstance(effect, Stage) and fail:
                    raise RuntimeError("late failure")
        finally:
            frame.close()
            ended.append(call.kind)

    reference = weakref.ref(begin)
    db = uqa.Engine(extensions=ticks.registry(model=Model(ticks.configuration, ticks.record, begin)))
    initialize(db)
    with pytest.raises(RuntimeError, match="late failure"):
        edit(db, 1, 2)
    assert ended == ["apply"] and read(db, 1) is None
    fail = False
    edit(db, 1, 3)
    assert read(db, 1) == 3
    del begin
    gc.collect()
    assert reference() is not None
    db.close()
    gc.collect()
    assert reference() is None


def test_rejected_effect_closes_suspended_generator():
    released = []

    def begin(call):
        if call.kind != "scan":
            return (yield from ticks.begin(call))
        try:
            yield Read(1, call.limits["batch_rows"] + 1)
        finally:
            released.append(True)

    db = uqa.Engine(extensions=ticks.registry(model=Model(ticks.configuration, ticks.record, begin)))
    initialize(db)
    with pytest.raises(RuntimeError):
        read(db, 1)
    assert released == [True]
    db.close()


def test_callbacks_are_synchronous_and_cannot_reenter():
    async def later():
        return b""

    def parse(context, text):
        if text == "next":
            return later()
        if text == "nested":
            db.sql("SELECT 2")
        return ticks.parse(context, text)

    codec = TypeCodec(ticks.validate, parse, ticks.output, ticks.transfer, ticks.transfer)
    db = uqa.Engine(extensions=ticks.registry(codec=codec))
    db.sql(INSTALL)
    with pytest.raises(RuntimeError, match="synchronous"):
        db.sql("SELECT 'next'::tick")
    with pytest.raises(RuntimeError, match="cannot enter"):
        db.sql("SELECT 'nested'::tick")
    assert db.sql("SELECT '77'::tick::text AS v").rows == [{"v": "77"}]
    db.close()


@pytest.mark.parametrize("mode", ["explicit", "drop"])
def test_close_can_join_a_worker_reentering_the_interpreter(mode, tmp_path):
    subprocess.run(
        [sys.executable, Path(__file__).with_name("extension_shutdown.py"), tmp_path / "clock.db", mode],
        check=True,
        timeout=90,
    )


def test_registry_checks_deployment_before_open():
    with pytest.raises(RuntimeError, match="digest"):
        ticks.registry(expected_digest=bytes(32))
    with pytest.raises(RuntimeError, match="binary"):
        ticks.registry(codec=TypeCodec(ticks.validate, ticks.parse, ticks.output))
    with pytest.raises(RuntimeError, match="duplicate"):
        uqa.ExtensionRegistry([ticks.package(), ticks.package()])


@pytest.mark.parametrize("persistent", [False, True])
def test_full_and_incremental_cuts(tmp_path, persistent):
    registry = ticks.registry()
    db = uqa.open(tmp_path / "source.db", extensions=registry) if persistent else uqa.Engine(extensions=registry)
    repository = uqa.BackupRepository.create(tmp_path / "backups")
    initialize(db)
    parent = db.begin_backup(repository).finish()
    for cut, value in enumerate((LARGE, -1, -1, None)):
        edit(db, 5, value)
        if value == LARGE:
            db.sql("INSERT INTO baseline VALUES ('81')")
        elif value is None:
            db.sql("DELETE FROM baseline")
        elif cut == 1:
            db.sql("UPDATE baseline SET v='-9'")
            db.sql(UPGRADE)
        full = db.begin_backup(repository).finish()
        child = db.begin_backup(repository, parent=parent).finish()
        for backup in (full, child):
            destination = (
                uqa.RestoreDestination.sqlite(tmp_path / backup.hex())
                if persistent else uqa.RestoreDestination.memory()
            )
            copy = db.begin_restore(repository, backup, destination=destination).finish()
            assert read(copy, 5) == value
            query = "SELECT v::text AS v FROM baseline"
            assert copy.sql(query).rows == db.sql(query).rows
            copy.close()
        parent = child
    db.close()
