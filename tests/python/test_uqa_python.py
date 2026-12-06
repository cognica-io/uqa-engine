#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import json
import os
import subprocess
import sys
import sysconfig
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

import uqa
from concurrent_transactions import ISOLATION_LEVELS, ORACLE, run_concurrent_writer_case

BINDING_FEATURES = {
    language: os.environ.get(f"UQA_TEST_{language.upper()}", "enabled")
    for language in ("nori", "kuromoji")
}
for language, feature in BINDING_FEATURES.items():
    assert feature in {"enabled", "disabled"}, f"UQA_TEST_{language.upper()} must be enabled or disabled"
NORI_FEATURE = BINDING_FEATURES["nori"]


def test_packed_bit_values_survive_python_conversion_and_reopen(tmp_path):
    fixture = json.loads((Path(__file__).parents[1] / "parity" / "bit_strings.json").read_text())
    assert fixture["schema_version"] == 1
    path = str(tmp_path / "bits.db")
    engine = uqa.open(path)

    def check(sql, expected):
        rows = [dict(row) for row in fixture[expected]]
        for row in rows:
            if "fields" in row:
                row["fields"] = tuple(row["fields"])
        assert engine.sql(sql).rows == rows

    try:
        check(fixture["literal_query"], "literal_rows")
        for sql in fixture["setup"]:
            engine.sql(sql)
        check(fixture["query"], "initial_rows")
        engine.sql(fixture["parameter_sql"], fixture["params"])
        check(fixture["query"], "rows")
        engine.sql(fixture["index_sql"])
        check(fixture["probe_sql"], "probe_rows")
        with pytest.raises(RuntimeError) as caught:
            engine.sql(fixture["invalid_sql"])
        assert fixture["error_contains"] in str(caught.value)
        engine.sql(fixture["rollback_sql"])
        check(fixture["query"], "rows")
        engine.close()
        engine = None
        engine = uqa.open(path)
        check(fixture["query"], "rows")
        check(fixture["probe_sql"], "probe_rows")
    finally:
        if engine is not None:
            engine.close()


@pytest.mark.parametrize("input_mode", ["stdin", "script"])
def test_installed_usql_dispatches_python_arguments(tmp_path, input_mode):
    executable = Path(sysconfig.get_path("scripts")) / (
        "usql.exe" if os.name == "nt" else "usql"
    )
    environment = dict(os.environ, UQA_HISTORY=str(tmp_path / "history"))
    sql = "SELECT 42 AS python_cli_answer;\n"
    arguments = []
    stdin = sql + "\\q\n"
    if input_mode == "script":
        script = tmp_path / "query with spaces \ud55c\uae00.sql"
        script.write_text(sql, encoding="utf-8")
        arguments.append(str(script))
        stdin = ""
    result = subprocess.run(
        [str(executable), *arguments],
        input=stdin,
        capture_output=True,
        text=True,
        env=environment,
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert "python_cli_answer" in result.stdout
    assert "42" in result.stdout
    if input_mode == "stdin":
        assert "UQA interactive SQL shell" in result.stdout


def test_python_cli_uses_sys_argv_instead_of_interpreter_arguments(tmp_path):
    program = (
        "import sys; from uqa.cli import main; "
        "sys.argv = ['usql', '--copy-text', '-c', 'SELECT 42']; "
        "raise SystemExit(main())"
    )
    result = subprocess.run(
        [sys.executable, "-I", "-X", "utf8", "-c", program],
        capture_output=True,
        text=True,
        env=dict(os.environ, UQA_HISTORY=str(tmp_path / "history")),
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == "42"


class _HTTPHandler(BaseHTTPRequestHandler):
    def do_POST(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler API
        assert self.headers["Authorization"] == "Bearer uqa_db_test"
        length = int(self.headers["Content-Length"])
        request = json.loads(self.rfile.read(length))
        if self.path == "/v1/sql":
            assert request["params"][0] == {"type": "int64", "value": 7}
            self._json(
                {
                    "columns": ["answer", "payload"],
                    "rows": [{"answer": 7, "payload": {"$uqa_type": "bytes", "hex": "00ff"}}],
                    "affected_rows": 0,
                    "request_id": "qry_python",
                },
                "qry_python",
            )
        elif self.path == "/v1/sql/batch":
            assert len(request["statements"]) == 2
            self._json(
                {
                    "results": [
                        {"columns": [], "rows": [], "affected_rows": 1},
                        {"columns": ["n"], "rows": [{"n": 1}], "affected_rows": 0},
                    ],
                    "request_id": "qry_python_batch",
                },
                "qry_python_batch",
            )
        elif self.path == "/v1/sql/stream":
            body = "".join(
                [
                    json.dumps(
                        {
                            "type": "metadata",
                            "columns": ["n"],
                            "row_count": 1,
                            "spilled_to_disk": False,
                            "request_id": "qry_python_stream",
                        }
                    )
                    + "\n",
                    json.dumps({"type": "row", "row": {"n": 1}}) + "\n",
                    json.dumps(
                        {
                            "type": "complete",
                            "row_count": 1,
                            "request_id": "qry_python_stream",
                        }
                    )
                    + "\n",
                ]
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/x-ndjson")
            self.send_header("X-Request-Id", "qry_python_stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_error(404)

    def _json(self, payload: object, request_id: str) -> None:
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("X-Request-Id", request_id)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: object) -> None:
        pass


@pytest.fixture
def http_origin():
    server = ThreadingHTTPServer(("127.0.0.1", 0), _HTTPHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}/"
    finally:
        server.shutdown()
        thread.join()
        server.server_close()


def test_http_engine_sql_batch_and_stream(http_origin: str) -> None:
    engine = uqa.HttpEngine(http_origin, "uqa_db_test")
    result, request_id = engine.sql_with_metadata("SELECT $1", [7])
    assert request_id == "qry_python"
    assert result.rows == [{"answer": 7, "payload": b"\x00\xff"}]

    results, request_id = engine.sql_batch_with_metadata(
        [("INSERT INTO t VALUES (1)", []), ("SELECT 1 AS n", [])]
    )
    assert request_id == "qry_python_batch"
    assert results[-1].rows == [{"n": 1}]

    stream = engine.sql_stream("SELECT 1 AS n")
    assert stream.request_id == "qry_python_stream"
    frames = list(stream)
    assert [frame["type"] for frame in frames] == ["metadata", "row", "complete"]
    assert frames[1]["row"] == {"n": 1}
    assert "uqa_db_test" not in repr(engine)


@pytest.mark.skipif(os.name == "nt", reason="POSIX fake CLI fixture")
def test_http_engine_resolves_local_and_cloud_projects(
    http_origin: str, tmp_path
) -> None:
    cli = tmp_path / "uqa"
    cli.write_text(
        "#!/bin/sh\n"
        "test \"$2\" = connection || exit 19\n"
        "if test \"$1\" = cloud; then "
        "test \"$6\" = --org && test \"$7\" = acme || exit 20; fi\n"
        f"printf '%s\\n' '{{\"url\":\"{http_origin}\",\"token\":\"uqa_db_test\"}}'\n",
        encoding="ascii",
    )
    cli.chmod(0o700)

    local = uqa.HttpEngine.local("notes", cli_path=cli)
    assert local.sql("SELECT $1", [7]).rows[0]["answer"] == 7
    cloud = uqa.HttpEngine.cloud("analytics", organization="acme", cli_path=cli)
    assert cloud.sql("SELECT $1", [7]).rows[0]["answer"] == 7


def test_sql_text_vector_tensor_and_cypher_surfaces() -> None:
    engine = uqa.Engine()
    result = engine.sql(
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT, body TEXT, embedding VECTOR(3), chunks TENSOR(3))"
    )
    assert result.affected_rows == 0

    engine.sql(
        "INSERT INTO notes (id, title, body, embedding, chunks) VALUES ($1, $2, $3, $4, $5)",
        [
            1,
            "rust database",
            "rust query engine",
            uqa.vector([1.0, 0.0, 0.0]),
            uqa.tensor([[1.0, 0.0, 0.0], [0.8, 0.1, 0.0]]),
        ],
    )
    engine.sql(
        "INSERT INTO notes (id, title, body, embedding, chunks) VALUES ($1, $2, $3, $4, $5)",
        [
            2,
            "python client",
            "python package binding",
            uqa.vector([0.0, 1.0, 0.0]),
            uqa.tensor([[0.0, 1.0, 0.0]]),
        ],
    )
    engine.sql("CREATE INDEX notes_body_idx ON notes USING gin (body)")

    text = engine.sql(
        "SELECT id, _score FROM notes WHERE text_match(body, 'rust') ORDER BY _score DESC"
    )
    assert text.rows[0]["id"] == 1

    vector = engine.sql(
        "SELECT id, _score FROM notes WHERE knn_match(embedding, $1, 1)",
        [uqa.vector([1.0, 0.0, 0.0])],
    )
    assert vector.rows[0]["id"] == 1

    direct = engine.knn_search("notes", "embedding", [1.0, 0.0, 0.0], top_k=1)
    assert direct[0]["doc_id"] == 1

    cypher = engine.run_cypher(
        "social",
        "CREATE (:Person {name: $name}) RETURN $name AS name",
        {"name": "Ada"},
    )
    assert cypher.rows == [{"name": "Ada"}]


def test_nori_diagnostics_match_the_requested_feature_configuration() -> None:
    engine = uqa.Engine()
    listed = engine.sql("SELECT analyzer_name FROM list_analyzers() ORDER BY analyzer_name")
    assert ("nori" in [row["analyzer_name"] for row in listed.rows]) == (NORI_FEATURE == "enabled")
    if NORI_FEATURE == "disabled":
        with pytest.raises(RuntimeError, match="is not registered"):
            engine.sql("SELECT * FROM analyze_text('nori', '나물은')")
        engine.close()
        return

    result = engine.sql("SELECT analysis FROM analyze_text('nori', '나물은')")
    assert result.columns == ["analysis"]
    analysis = result.rows[0]["analysis"]
    assert len(analysis["analyzer_fingerprint"]) == 64
    assert analysis["final_offsets"]["utf16"]["end"] == 3
    assert any("korean_morphology" in token for token in analysis["tokens"])
    engine.close()


@pytest.mark.parametrize("language", BINDING_FEATURES)
def test_morphology_user_dictionary_and_retained_graph_revisions_survive_reopen(tmp_path, language):
    fixture = json.loads(
        (Path(__file__).parents[1] / f"parity/{language}/bindings.json").read_text(encoding="utf-8")
    )
    assert fixture["schema_version"] == 1
    path = tmp_path / f"{language}.db"
    engine = uqa.open(path)
    try:
        for step in fixture[BINDING_FEATURES[language]]:
            if step.get("reopen"):
                engine.close()
                engine = None
                engine = uqa.open(path)
            elif "error_contains" in step:
                with pytest.raises(RuntimeError) as error:
                    engine.sql(step["sql"], step.get("params", []))
                assert step["error_contains"] in str(error.value), step["name"]
            else:
                result = engine.sql(step["sql"], step.get("params", []))
                if "rows_ref" in step or "rows" in step:
                    expected = fixture[step["rows_ref"]] if "rows_ref" in step else step["rows"]
                    assert result.rows == expected, step["name"]
    finally:
        if engine is not None:
            engine.close()


def test_persistent_open_and_batch(tmp_path) -> None:
    path = tmp_path / "uqa.db"
    engine = uqa.open(path)
    results = engine.sql_batch(
        [
            ("CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT)", []),
            ("INSERT INTO docs (id, body) VALUES ($1, $2)", [1, "hello"]),
            ("SELECT body FROM docs WHERE id = $1", [1]),
        ]
    )
    assert results[-1].rows == [{"body": "hello"}]

    reopened = uqa.open(path)
    assert reopened.sql("SELECT count(*) AS n FROM docs").rows == [{"n": 1}]


@pytest.mark.parametrize(
    "open_engine",
    (
        uqa.open,
        uqa.open_compressed,
        lambda path: uqa.open_encrypted(path, "binding-concurrent-writer-fixture"),
        lambda path: uqa.open_compressed_encrypted(path, "binding-concurrent-writer-fixture"),
    ),
    ids=("sqlite", "compressed", "encrypted", "compressed-encrypted"),
)
@pytest.mark.parametrize("isolation", ISOLATION_LEVELS)
@pytest.mark.parametrize("schedule", ORACLE["cases"], ids=lambda schedule: schedule["name"])
def test_concurrent_writer_progress_and_isolation(tmp_path, open_engine, isolation, schedule):
    run_concurrent_writer_case(open_engine, tmp_path / "concurrent.db", schedule, isolation)


def test_close_releases_persistent_file_and_is_idempotent(tmp_path) -> None:
    path = tmp_path / "close.db"
    engine = uqa.open(path)
    engine.sql("CREATE TABLE docs (id INTEGER PRIMARY KEY)")

    engine.close()
    engine.close()

    with pytest.raises(RuntimeError, match="engine is closed"):
        engine.sql("SELECT 1")
    path.unlink()
    assert not path.exists()


def test_enum_values_reach_python_as_their_current_labels() -> None:
    engine = uqa.Engine()
    engine.sql("CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')")
    engine.sql("CREATE TABLE moods (id INTEGER, m mood, ms mood[])")
    engine.sql("INSERT INTO moods VALUES (1, 'happy', '{sad,ok}'), (2, 'sad', NULL)")
    assert engine.sql("SELECT id, m, ms FROM moods ORDER BY m").rows == [
        {"id": 2, "m": "sad", "ms": None},
        {"id": 1, "m": "happy", "ms": ["sad", "ok"]},
    ]
    engine.sql("ALTER TYPE mood RENAME VALUE 'ok' TO 'neutral'")
    assert engine.sql("SELECT ms FROM moods WHERE id = 1").rows == [
        {"ms": ["sad", "neutral"]}
    ]
    results = engine.sql_batch(
        [
            ("CREATE TYPE fleeting AS ENUM ('a')", []),
            ("SELECT 'a'::fleeting AS f", []),
            ("DROP TYPE fleeting", []),
        ]
    )
    assert results[1].rows == [{"f": "a"}]
    engine.register_scalar_function("py_label", lambda value: f"label:{value}")
    assert engine.sql("SELECT py_label(m) AS l FROM moods ORDER BY id").rows == [
        {"l": "label:happy"},
        {"l": "label:sad"},
    ]


def test_python_user_defined_functions() -> None:
    engine = uqa.Engine()
    engine.sql("CREATE TABLE samples (grp TEXT, val INTEGER)")
    engine.sql(
        "INSERT INTO samples (grp, val) VALUES ('a', 1), ('a', 2), ('b', 3)"
    )

    engine.register_scalar_function(
        "py_prefix",
        lambda value: f"tag:{value}",
        volatility="immutable",
        may_mutate_engine=False,
    )
    scalar = engine.sql(
        "SELECT py_prefix(grp) AS tagged FROM samples WHERE val = 3"
    )
    assert scalar.rows == [{"tagged": "tag:b"}]

    def repeat_rows(label, times):
        return (["label", "idx"], [[label, idx] for idx in range(times)])

    engine.register_table_function("py_repeat_rows", repeat_rows)
    table = engine.sql(
        "SELECT label, idx FROM py_repeat_rows('row', 3) AS r(label, idx) ORDER BY idx"
    )
    assert table.rows == [
        {"idx": 0, "label": "row"},
        {"idx": 1, "label": "row"},
        {"idx": 2, "label": "row"},
    ]

    class SumSquares:
        def __init__(self):
            self.total = 0

        def observe(self, value):
            if value is not None:
                self.total += value * value

        def finish(self):
            return self.total

    engine.register_aggregate_function("py_sum_squares", SumSquares)
    aggregate = engine.sql(
        "SELECT grp, py_sum_squares(val) AS total FROM samples GROUP BY grp ORDER BY grp"
    )
    assert aggregate.rows == [
        {"grp": "a", "total": 5},
        {"grp": "b", "total": 9},
    ]

    with pytest.raises(RuntimeError, match="must be VOLATILE"):
        engine.register_scalar_function(
            "invalid_options", lambda value: value, volatility="stable"
        )


def test_table_callback_accepts_a_row_iterator_in_declared_key_order() -> None:
    engine = uqa.Engine()

    def rows():
        yield {"z": "first", "a": 1}
        yield {"a": 2, "ignored": object()}

    try:
        engine.register_table_function("py_streamed_rows", rows)
        result = engine.sql("SELECT * FROM py_streamed_rows() ORDER BY a")
        assert result.columns == ["z", "a"]
        assert result.rows == [{"a": 1, "z": "first"}, {"a": 2, "z": None}]
    finally:
        engine.close()


def test_result_column_names_are_shared_across_rows() -> None:
    engine = uqa.Engine()
    result = engine.sql('SELECT n AS "column with spaces" FROM generate_series(1, 128) AS s(n) ORDER BY n')
    column, = result.columns
    rows = result.rows
    assert [row[column] for row in rows] == list(range(1, 129))
    assert all(next(iter(row)) is column for row in rows)
    encoded = result.to_dict()
    assert encoded["columns"][0] is column
    assert all(next(iter(row)) is column for row in encoded["rows"])
    rows[0][column] = -1
    assert result.rows[0][column] == 1


def test_aggregate_resolves_each_bound_method_once_per_group() -> None:
    from collections import Counter

    counts = []

    class Sum:
        def __init__(self):
            self.total = 0
            self.lookups = Counter()
            counts.append(self.lookups)

        def __getattribute__(self, name):
            if name in ("observe", "step", "finish", "finalize"):
                object.__getattribute__(self, "lookups")[name] += 1
            return object.__getattribute__(self, name)

        def step(self, value):
            self.total += value

        def finalize(self):
            return self.total

    engine = uqa.Engine()
    engine.register_aggregate_function("py_group_sum", Sum)
    result = engine.sql(
        "SELECT n % 2 AS g, py_group_sum(n) AS s "
        "FROM generate_series(1, 128) AS v(n) GROUP BY n % 2 ORDER BY g"
    )
    assert result.rows == [{"g": 0, "s": 4160}, {"g": 1, "s": 4096}]
    assert counts == [dict.fromkeys(("observe", "step", "finish", "finalize"), 1)] * 2


def test_aggregate_only_reports_a_missing_method_when_used() -> None:
    class Empty:
        def finish(self):
            return 7

    engine = uqa.Engine()
    engine.register_aggregate_function("empty_only", Empty)
    assert engine.sql("SELECT empty_only(n) AS s FROM generate_series(1, 0) AS v(n)").rows == [{"s": 7}]
    with pytest.raises(RuntimeError, match="find aggregate observe"):
        engine.sql("SELECT empty_only(n) FROM generate_series(1, 1) AS v(n)")


def test_python_conversions_preserve_decimal_json_and_iterable_subclasses() -> None:
    from decimal import Decimal

    class ReverseList(list):
        def __iter__(self):
            return reversed(self)

    engine = uqa.Engine()
    row = engine.sql(
        "SELECT $1::numeric AS d, $2 AS a, $3::jsonb AS j",
        [Decimal("0.00123456789123456789"), ReverseList([1, 2, 3]), '{"payload": [null, true]}'],
    ).rows[0]
    assert row == {"d": Decimal("0.00123456789123456789"), "a": [3, 2, 1], "j": {"payload": [None, True]}}
    assert isinstance(row["d"], Decimal)


def test_open_auto_and_format_detection(tmp_path) -> None:
    plain = tmp_path / "plain.db"
    assert uqa.detect_database_file(plain) == "missing"
    engine = uqa.open(plain)
    engine.sql("CREATE TABLE t (id INTEGER PRIMARY KEY)")
    engine.close()
    assert uqa.detect_database_file(plain) == "sqlite"
    reopened = uqa.open_auto(plain)
    assert reopened.sql("SELECT count(*) AS n FROM t").rows == [{"n": 0}]
    reopened.close()

    encrypted = tmp_path / "encrypted.db"
    engine = uqa.open_auto(encrypted, key="uqa-python-test")
    engine.sql("CREATE TABLE t (id INTEGER PRIMARY KEY)")
    engine.sql("INSERT INTO t (id) VALUES (1)")
    engine.close()
    assert uqa.detect_database_file(encrypted) == "unrecognized"
    reopened = uqa.open_auto(encrypted, key="uqa-python-test")
    assert reopened.sql("SELECT count(*) AS n FROM t").rows == [{"n": 1}]
    reopened.close()

    compressed = tmp_path / "compressed.db"
    engine = uqa.open_compressed(compressed)
    engine.sql("CREATE TABLE t (id INTEGER PRIMARY KEY)")
    engine.close()
    assert uqa.detect_database_file(compressed) == "compressed"
    reopened = uqa.open_auto(compressed)
    assert reopened.sql("SELECT count(*) AS n FROM t").rows == [{"n": 0}]
    reopened.close()


def test_hybrid_search_with_fractional_count() -> None:
    engine = uqa.Engine()
    engine.create_default_table("docs", ["body"])
    engine.create_vector_field("docs", "embedding", 3)
    engine.add_document_with_vectors("docs", 42, {"body": "rust"}, {"embedding": [1.0, 0.0, 0.0]})
    args = ("docs", "body", "rust", "embedding", [1.0, 0.0, 0.0])
    for search in (engine.hybrid_search, engine.robust_hybrid_search):
        with pytest.raises(RuntimeError, match="expected_relevant"):
            search(*args)
        hits = search(*args, expected_relevant=0.5)
        assert [hit["doc_id"] for hit in hits] == [42]
        assert 0.0 <= hits[0]["score"] <= 1.0


def test_scoring_params_calibration_workflow() -> None:
    engine = uqa.Engine()
    engine.create_default_table("docs", ["body"])
    corpus = [
        "rust query engine with calibrated scoring",
        "python bindings for the rust engine",
        "vector search and text fusion",
        "probability calibrated hybrid retrieval",
        "postgresql compatible sql surface",
        "graph queries over the same storage",
    ]
    for doc_id, body in enumerate(corpus, start=1):
        engine.add_document("docs", doc_id, {"body": body})

    params = engine.estimate_scoring_params(
        "docs", "body", n_samples=8, tokens_per_query=2, seed=42
    )
    assert {"alpha", "beta", "base_rate"} <= set(params)

    assert engine.load_scoring_params("docs.body") == params
    assert engine.load_all_scoring_params()["docs.body"] == params

    calibrated = engine.search("docs", "body", "rust engine", top_k=5, scoring="bayesian")
    assert calibrated
    assert all(0.0 <= hit["score"] <= 1.0 for hit in calibrated)

    labels = [1 if "rust" in body else 0 for body in corpus]
    report = engine.calibration_report("docs", "body", "rust engine", labels)
    assert set(report) == {"ece", "brier", "log_loss", "bins"}
    assert report["bins"]

    learned = engine.learn_scoring_params("docs", "body", "rust engine", labels)
    assert {"alpha", "beta"} <= set(learned)

    raw = engine.search("docs", "body", "rust engine", top_k=1, scoring="bm25")
    engine.update_scoring_params("docs", "body", raw[0]["score"], 1)
    with pytest.raises(ValueError, match="label"):
        engine.update_scoring_params("docs", "body", raw[0]["score"], 2)

    assert engine.drop_scoring_params("docs.body") is True
    assert engine.drop_scoring_params("docs.body") is False

    # Hand-written parameters drive bayesian search: an extreme beta
    # pushes every posterior to ~0, which the identity calibration
    # (alpha=1, beta=0) could never produce for matching documents.
    engine.save_scoring_params(
        "docs.body", {"alpha": 2.0, "beta": 1000.0, "base_rate": 0.5}
    )
    suppressed = engine.search(
        "docs", "body", "rust engine", top_k=5, scoring="bayesian"
    )
    assert suppressed
    assert all(hit["score"] < 0.01 for hit in suppressed)

    override = engine.search(
        "docs", "body", "rust engine", top_k=1, scoring="bayesian", expected_relevant=2.0
    )
    assert override[0]["score"] > suppressed[0]["score"]
    report = engine.calibration_report("docs", "body", "rust engine", labels, expected_relevant=2.0)
    assert sum(b["count"] * b["avg_predicted"] for b in report["bins"]) == pytest.approx(2.0)

    pooled = engine.learn_scoring_params_many(
        "docs", "body", {"rust": {5: 1, 1: 1, 2: 0}, "vector": {6: 0, 3: 1}}
    )
    assert pooled["base_rate"] == pytest.approx(3 / 5)
    assert engine.load_scoring_params("docs.body") == pytest.approx(pooled, rel=1e-14)


def test_sql_notices_and_function_depth_limit() -> None:
    engine = uqa.Engine()
    engine.sql("DO $$ BEGIN RAISE NOTICE 'v=% w=%% x=%', 1, 'two'; END $$")
    engine.sql("DO $$ BEGIN RAISE WARNING 'careful'; END $$")
    assert engine.take_sql_notices() == [
        {
            "level": "NOTICE",
            "sqlstate": "00000",
            "message": "v=1 w=% x=two",
            "detail": None,
            "hint": None,
        },
        {
            "level": "WARNING",
            "sqlstate": "01000",
            "message": "careful",
            "detail": None,
            "hint": None,
        },
    ]
    assert engine.take_sql_notices() == []

    engine.sql(
        """
        CREATE FUNCTION rec(n integer) RETURNS integer AS $$
        BEGIN
          IF n <= 0 THEN
            RETURN 0;
          END IF;
          RETURN rec(n - 1);
        END;
        $$ LANGUAGE plpgsql
        """
    )
    assert engine.sql_function_depth_limit() >= 1
    assert engine.sql("SELECT rec(10) AS v").rows == [{"v": 0}]
    engine.set_sql_function_depth_limit(3)
    assert engine.sql_function_depth_limit() == 3
    with pytest.raises(RuntimeError, match="stack depth limit exceeded"):
        engine.sql("SELECT rec(10) AS v")
    engine.set_sql_function_depth_limit(64)
    assert engine.sql("SELECT rec(10) AS v").rows == [{"v": 0}]
    engine.set_sql_function_depth_limit(0)
    assert engine.sql_function_depth_limit() == 1
