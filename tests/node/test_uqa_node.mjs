//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { bindingFeatures, noriEnabled, runBindings } from "../parity/bindings.mjs";
import { concurrentIsolationLevels, runConcurrentWriterCase } from "../parity/concurrent_transactions.mjs";
import { runVectorKNN, verifyVectorKNNReopen } from "../../examples/javascript/vector-knn.mjs";
import { registerNativeNotificationTests } from "./notifications/native.mjs";
import { registerBackupTests } from "./backup.mjs";
import { registerExtensionTests } from "./extensions.mjs";
import { runCLIFixture } from "./http_cli.mjs";
import { temporalOracle } from "../parity/http_temporal.mjs";
import { runBitStringBinding } from "../parity/bit_strings.core.mjs";

const require = createRequire(import.meta.url);
const packagePath = require.resolve(process.env.UQA_TEST_PACKAGE ? resolve(process.env.UQA_TEST_PACKAGE) : "../../crates/uqa-node");
const uqa = require(packagePath);
registerBackupTests(uqa);
registerExtensionTests(uqa);
registerNativeNotificationTests(uqa, packagePath);
const concurrentWriterOracle = JSON.parse(readFileSync(new URL("../parity/pg18/concurrent_writes.expected.json", import.meta.url), "utf8"));

test("packed bit values survive Node conversion and reopen", async () => {
  const fixture = JSON.parse(readFileSync(new URL("../parity/bit_strings.json", import.meta.url), "utf8"));
  const directory = mkdtempSync(join(tmpdir(), "uqa-node-bits-"));
  try {
    await runBitStringBinding((path) => uqa.open(path), join(directory, "bits.db"), fixture, assert.deepEqual);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

async function readRequestJSON(request) {
  const chunks = [];
  for await (const chunk of request) {
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks).toString("utf8"));
}

function sendJSON(response, requestId, payload) {
  const body = JSON.stringify(payload);
  response.writeHead(200, {
    "content-length": Buffer.byteLength(body),
    "content-type": "application/json",
    "x-request-id": requestId,
  });
  response.end(body);
}

async function withHTTPServer(run, streamFrames) {
  const server = createServer(async (request, response) => {
    assert.equal(request.headers.authorization, "Bearer uqa_db_test");
    const payload = await readRequestJSON(request);
    if (request.url === "/v1/sql") {
      assert.deepEqual(payload.params[0], { type: "int64", value: 7 });
      sendJSON(response, "qry_node", {
        columns: ["answer", "payload"],
        rows: [{ answer: 7, payload: { $uqa_type: "bytes", hex: "00ff" } }],
        affected_rows: 0,
        request_id: "qry_node",
      });
      return;
    }
    if (request.url === "/v1/sql/batch") {
      assert.equal(payload.statements.length, 2);
      sendJSON(response, "qry_node_batch", {
        results: [
          { columns: [], rows: [], affected_rows: 1 },
          { columns: ["n"], rows: [{ n: 1 }], affected_rows: 0 },
        ],
        request_id: "qry_node_batch",
      });
      return;
    }
    if (request.url === "/v1/sql/stream") {
      const frames = streamFrames ?? [
        {
          type: "metadata",
          columns: ["n"],
          row_count: 1,
          spilled_to_disk: false,
          request_id: "qry_node_stream",
        },
        { type: "row", row: { n: 1 } },
        { type: "complete", row_count: 1, request_id: "qry_node_stream" },
      ];
      const body = frames.map((frame) => `${JSON.stringify(frame)}\n`).join("");
      response.writeHead(200, {
        "content-length": Buffer.byteLength(body),
        "content-type": "application/x-ndjson",
        "x-request-id": "qry_node_stream",
      });
      response.end(body);
      return;
    }
    response.writeHead(404);
    response.end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  assert.notEqual(address, null);
  try {
    await run(`http://127.0.0.1:${address.port}/`);
  } finally {
    await new Promise((resolve, reject) => {
      server.close((error) => error === undefined ? resolve() : reject(error));
    });
  }
}

async function withConcurrentHTTPServer(run) {
  let activeRequests = 0;
  let peakRequests = 0;
  const server = createServer(async (request, response) => {
    assert.equal(request.headers.authorization, "Bearer uqa_db_test");
    const payload = await readRequestJSON(request);
    assert.equal(request.url, "/v1/sql");
    assert.equal(payload.sql, "SELECT 1");
    assert.deepEqual(payload.params, []);
    activeRequests += 1;
    peakRequests = Math.max(peakRequests, activeRequests);
    await new Promise((resolve) => setTimeout(resolve, 150));
    activeRequests -= 1;
    sendJSON(response, "qry_node_concurrent", {
      columns: ["n"],
      rows: [{ n: 1 }],
      affected_rows: 0,
      request_id: "qry_node_concurrent",
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  assert.notEqual(address, null);
  try {
    await run(`http://127.0.0.1:${address.port}/`, () => peakRequests);
  } finally {
    await new Promise((resolve, reject) => {
      server.close((error) => error === undefined ? resolve() : reject(error));
    });
  }
}

test("HTTP engine executes SQL, atomic batches, and streams", async () => {
  await withHTTPServer(async (origin) => {
    const engine = new uqa.HttpEngine(origin, "uqa_db_test");
    const execution = await engine.sqlWithMetadata("SELECT $1", [7]);
    assert.equal(execution.requestId, "qry_node");
    assert.equal(execution.result.rows[0].answer, 7);
    assert.deepEqual(execution.result.rows[0].payload, Buffer.from([0, 255]));

    const batch = await engine.sqlBatchWithMetadata([
      ["INSERT INTO t VALUES (1)", []],
      ["SELECT 1 AS n", []],
    ]);
    assert.equal(batch.requestId, "qry_node_batch");
    assert.deepEqual(batch.results.at(-1).rows, [{ n: 1 }]);

    const stream = await engine.sqlStream("SELECT 1 AS n");
    assert.equal(stream.requestId, "qry_node_stream");
    const frames = [];
    for await (const frame of stream) {
      frames.push(frame);
    }
    assert.deepEqual(frames.map((frame) => frame.type), ["metadata", "row", "complete"]);
    assert.deepEqual(frames[1].row, { n: 1 });
  });
});

test("native and JavaScript streams return the same SQL diagnostic fields", async () => {
  const { HttpEngine: NativeHttpEngine } = require(join(dirname(packagePath), "index.js"));
  for (const [diagnostic, expected] of [
    [{ sqlstate: "42703", category: "undefined_column", statement_index: 0, position: 8 },
      { sqlstate: "42703", category: "undefined_column", statementIndex: 0, position: 8 }],
    [{ category: "other" }, { category: "other" }],
  ]) {
    const frame = { type: "error", code: "SQL_EXECUTION_FAILED", message: "failed",
      request_id: "qry_node_stream", diagnostic };
    await withHTTPServer(async (origin) => {
      for (const Client of [NativeHttpEngine, uqa.HttpEngine]) {
        const stream = await new Client(origin, "uqa_db_test").sqlStream("SELECT missing");
        assert.deepEqual((await stream.nextFrame()).diagnostic, expected);
        assert.equal(await stream.nextFrame(), null);
      }
    }, [frame]);
  }
});

test("HTTP engine resolves local and Cloud projects through the CLI", async () => {
  await withHTTPServer(async (origin) => {
    await runCLIFixture(packagePath, "native", origin);
  });
});

test("HTTP engine does not serialize concurrent requests onto the libuv worker pool", async () => {
  await withConcurrentHTTPServer(async (origin, peakRequests) => {
    const engine = new uqa.HttpEngine(origin, "uqa_db_test");
    const results = await Promise.all(
      Array.from({ length: 8 }, () => engine.sql("SELECT 1", [])),
    );
    assert.equal(peakRequests(), 8);
    assert.ok(results.every((result) => result.rows[0].n === 1));
  });
});

test("JavaScript HTTP values agree with the native client across SQL carriers", async () => {
  const { HttpEngine: NativeHttpEngine } = require(join(dirname(packagePath), "index.js"));
  const fixtures = [
    "9223372036854775807", "-9223372036854775808", "9223372036854775808", "1e30",
    '{"$uqa_type":"void"}',
    '{"$uqa_type":"bytes","hex":"00fF"}',
    '{"$uqa_type":"bytes","hex":"00ff","extra":true}',
    '{"$uqa_type":"decimal","value":"12345678901234567890.1200"}',
    '{"$uqa_type":"decimal","value":"NaN"}',
    '{"$uqa_type":"fixed_char","value":"abc  "}',
    '{"$uqa_type":"json","value":"{\\"n\\":9223372036854775807}"}',
    '{"$uqa_type":"jsonb","value":"{\\"$uqa_type\\":\\"bytes\\",\\"hex\\":\\"ff\\"}"}',
    '{"$uqa_type":"array","lower_bounds":[-2],"values":[9223372036854775807,1]}',
    '{"$uqa_type":"row","values":[1,{"$uqa_type":"bytes","hex":"ff"}]}',
    '{"$uqa_type":"record","fields":[["n",1],["n",2]]}',
    '{"$uqa_type":"date","days":-2147483648}',
    '{"$uqa_type":"date","days":20000}',
    '{"$uqa_type":"date","days":-2147483647}',
    '{"$uqa_type":"date","days":2147483646}',
    '{"$uqa_type":"date","days":-2440589}',
    '{"$uqa_type":"time","micros":9223372036854775807}',
    '{"$uqa_type":"time","micros":1.0}',
    '{"$uqa_type":"time_tz","micros":-1,"offset_minutes":-330}',
    '{"$uqa_type":"timestamp_tz","micros":9007199254740993}',
    '{"$uqa_type":"timestamp","micros":-9223372036854775808}',
    '{"$uqa_type":"timestamp","micros":9223372036854775807}',
    '{"$uqa_type":"timestamp","micros":-9223372036854775806}',
    '{"$uqa_type":"timestamp_tz","micros":9223372036854775807}',
    '{"$uqa_type":"interval","months":-13,"days":2,"micros":9223372036854775807}',
    ...temporalOracle.cases.map((fixture) => fixture.wire),
  ];
  const server = createServer(async (request, response) => {
    const query = await readRequestJSON(request);
    const fixture = fixtures[Number(query.sql)];
    assert.notEqual(fixture, undefined);
    response.writeHead(200, { "content-type": "application/json", "x-request-id": "carrier-test" });
    response.end('{"request_id":"carrier-test","columns":["v"],"affected_rows":0,"rows":[{"v":' + fixture + "}]}");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  try {
    const url = "http://127.0.0.1:" + server.address().port;
    const current = new uqa.HttpEngine(url, "token");
    const native = new NativeHttpEngine(url, "token");
    for (let index = 0; index < fixtures.length; index += 1) {
      const output = await current.sql(String(index));
      assert.deepEqual(output, await native.sql(String(index)), fixtures[index]);
      const oracleIndex = index - (fixtures.length - temporalOracle.cases.length);
      if (oracleIndex >= 0) {
        assert.equal(output.rows[0].v, temporalOracle.cases[oracleIndex].expected, fixtures[index]);
      }
    }
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test("CommonJS and ESM package exports agree", async () => {
  const esm = await import(pathToFileURL(packagePath).href);
  assert.equal(esm.Engine, uqa.Engine);
  assert.equal(esm.HttpEngine, uqa.HttpEngine);
  assert.equal(esm.HttpSQLStream, uqa.HttpSQLStream);
  assert.equal(esm.NotificationSubscription, uqa.NotificationSubscription);
  assert.equal(esm.HttpNotificationSubscription, uqa.HttpNotificationSubscription);
  assert.equal(esm.NotificationError, uqa.NotificationError);
  assert.equal(esm.vector, uqa.vector);
  assert.equal(esm.JSFunctionVolatility, uqa.JSFunctionVolatility);
  assert.equal(esm.createBackupRepository, uqa.createBackupRepository);
  assert.equal(esm.openBackupRepository, uqa.openBackupRepository);
  for (const name of ["ExtensionValue", "ExtensionRegistry", "ExtensionPackage", "Read", "Stage", "Access"]) {
    assert.equal(esm[name], uqa[name]);
    assert.equal(typeof esm[name], "function");
  }
  assert.throws(() => new esm.ExtensionValue(), /created by the engine/);
  for (const name of ["BackupJob", "BackupListing", "BackupRepository", "RestoreJob"]) {
    assert.equal(esm[name], uqa[name]);
    assert.equal(typeof esm[name], "function");
    assert.throws(() => new esm[name](), {
      name: "TypeError", message: `${name} is created by its backup or restore operation`,
    });
  }
});

test("DiskANN example preserves canonical scores and committed rows through reopen", async () => {
  const directory = mkdtempSync(join(tmpdir(), "uqa-node-diskann-"));
  const path = join(directory, "vectors.db");
  try {
    const engine = uqa.open(path);
    let results;
    try {
      results = await runVectorKNN(engine, uqa.vector);
    } finally {
      engine.close();
    }
    const reopened = uqa.open(path);
    try {
      await verifyVectorKNNReopen(reopened, uqa.vector, results.afterCommit);
    } finally {
      reopened.close();
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("native result objects keep nested JSON numbers, ordering, and independent rows", async () => {
  const engine = new uqa.Engine();
  try {
    const query = `SELECT '{"z":[9223372036854775807,18446744073709551615,1.25],"a":null}'::json AS payload,
                  ARRAY[1,2] AS numbers FROM generate_series(1,2)`;
    const result = await engine.sql(query);
    assert.deepEqual(result, engine.sqlSync(query));
    assert.deepEqual(result.columns, ["payload", "numbers"]);
    assert.deepEqual(Object.keys(result.rows[0]), ["numbers", "payload"]);
    assert.deepEqual(Object.keys(result.rows[0].payload), ["a", "z"]);
    assert.deepEqual(result.rows[0].payload.z, [9223372036854775807n, Number("18446744073709551615"), 1.25]);
    result.rows[0].numbers[0] = 9;
    result.rows[0].payload.z.length = 0;
    assert.deepEqual(result.rows[1].numbers, [1, 2]);
    assert.equal(result.rows[1].payload.z.length, 3);
  } finally {
    engine.close();
  }
});

test("sql, params, vector, tensor, and cypher surfaces", async () => {
  const engine = new uqa.Engine();
  const created = await engine.sql(
    "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT, body TEXT, embedding VECTOR(3), chunks TENSOR(3))"
  );
  assert.equal(created.affectedRows, 0);

  await engine.sql(
    "INSERT INTO notes (id, title, body, embedding, chunks) VALUES ($1, $2, $3, $4, $5)",
    [
      1,
      "rust database",
      "rust query engine",
      uqa.vector([1.0, 0.0, 0.0]),
      uqa.tensor([
        [1.0, 0.0, 0.0],
        [0.8, 0.1, 0.0],
      ]),
    ]
  );
  await engine.sql(
    "INSERT INTO notes (id, title, body, embedding, chunks) VALUES ($1, $2, $3, $4, $5)",
    [
      2,
      "node client",
      "typescript package binding",
      uqa.vector(new Float32Array([0.0, 1.0, 0.0])),
      uqa.tensor([[0.0, 1.0, 0.0]]),
    ]
  );
  await engine.sql("CREATE INDEX notes_body_idx ON notes USING gin (body)");

  const text = await engine.sql(
    "SELECT id, _score FROM notes WHERE text_match(body, 'rust') ORDER BY _score DESC"
  );
  assert.equal(text.rows[0].id, 1);

  const viaParam = await engine.sql(
    "SELECT id FROM notes WHERE knn_match(embedding, $1, 1)",
    [uqa.SQLParam.vector([1.0, 0.0, 0.0])]
  );
  assert.equal(viaParam.rows[0].id, 1);

  const direct = await engine.knnSearch(
    "notes",
    "embedding",
    new Float32Array([1.0, 0.0, 0.0]),
    1
  );
  assert.equal(direct[0].docId, 1);

  const directSync = engine.knnSearchSync("notes", "embedding", [1.0, 0.0, 0.0], 1);
  assert.deepEqual(directSync, direct);

  const cypher = await engine.runCypher(
    "social",
    "CREATE (:Person {name: $name}) RETURN $name AS name",
    { name: "Ada" }
  );
  assert.deepEqual(cypher.rows, [{ name: "Ada" }]);
});

test("Node Nori diagnostics match the requested feature configuration", async () => {
  const engine = new uqa.Engine();
  const listed = await engine.sql(
    "SELECT analyzer_name FROM list_analyzers() ORDER BY analyzer_name",
  );
  assert.equal(listed.rows.some((row) => row.analyzer_name === "nori"), noriEnabled);
  if (!noriEnabled) {
    await assert.rejects(engine.sql("SELECT * FROM analyze_text('nori', '나물은')"), /is not registered/);
    await engine.close();
    return;
  }

  const result = await engine.sql("SELECT analysis FROM analyze_text('nori', '나물은')");
  assert.deepEqual(result.columns, ["analysis"]);
  const analysis = result.rows[0].analysis;
  assert.equal(analysis.analyzer_fingerprint.length, 64);
  assert.equal(analysis.final_offsets.utf16.end, 3);
  assert.ok(analysis.tokens.some((token) => "korean_morphology" in token));
  await engine.close();
});

for (const [language, enabled] of bindingFeatures) {
  test(`${language} user dictionaries and retained graph revisions survive Node reopen`, async () => {
    const dir = mkdtempSync(join(tmpdir(), `uqa-node-${language}-`));
    try {
      await runBindings(language, (path) => uqa.open(path), join(dir, `${language}.db`), enabled);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
}

test("async errors reject the promise", async () => {
  const engine = new uqa.Engine();
  await assert.rejects(engine.sql("SELECT FROM FROM"), (error) => {
    assert.ok(error instanceof Error);
    return true;
  });
});

test("value round-trip through documents", async () => {
  const engine = new uqa.Engine();
  engine.createDefaultTable("docs", ["body"]);
  const bigValue = 2n ** 60n;
  engine.addDocument("docs", 1, {
    body: "value round trip",
    flag: true,
    missing: null,
    count: 42,
    ratio: 2.5,
    big: bigValue,
    blob: Buffer.from([1, 2, 3]),
    tags: ["a", "b"],
    nested: { inner: [1, 2] },
  });

  const doc = engine.getDocument("docs", 1);
  assert.equal(doc.body, "value round trip");
  assert.equal(doc.flag, true);
  assert.equal(doc.missing, null);
  assert.equal(doc.count, 42);
  assert.equal(doc.ratio, 2.5);
  assert.equal(doc.big, bigValue);
  assert.ok(Buffer.isBuffer(doc.blob));
  assert.deepEqual([...doc.blob], [1, 2, 3]);
  assert.deepEqual(doc.tags, ["a", "b"]);
  assert.deepEqual(doc.nested, { inner: [1, 2] });

  assert.equal(engine.documentCount("docs"), 1);
  engine.deleteDocument("docs", 1);
  assert.equal(engine.getDocument("docs", 1), null);
});

test("the in-memory constructor accepts only an optional extension registry and never opens a path", () => {
  const dir = mkdtempSync(join(tmpdir(), "uqa-node-constructor-"));
  try {
    const file = join(dir, "should-stay-absent.db");
    const secret = "value-that-must-not-be-printed";
    const registry = new uqa.ExtensionRegistry([]);
    for (const args of [[file], [{}], [file, secret], [null, file], [undefined, file], [registry, file]]) {
      assert.throws(() => new uqa.Engine(...args), (error) => {
        assert.ok(error instanceof TypeError);
        assert.match(error.message, /new Engine\(\) accepts only an optional ExtensionRegistry/);
        for (const method of ["open", "openAuto", "openEncrypted"]) {
          assert.ok(error.message.includes("Engine." + method + "("));
        }
        assert.ok(!error.message.includes(file) && !error.message.includes(secret));
        return true;
      });
    }
    assert.equal(existsSync(file), false);
    class Derived extends uqa.Engine {}
    for (const [Constructor, args] of [
      [uqa.Engine, []], [uqa.Engine, [null]], [uqa.Engine, [undefined]],
      [uqa.Engine, [registry]], [Derived, [registry]],
    ]) {
      const memory = new Constructor(...args);
      try {
        assert.ok(memory instanceof Constructor);
        assert.ok(memory instanceof uqa.Engine);
        assert.deepEqual(memory.sqlSync("SELECT 1 AS n").rows, [{ n: 1 }]);
      } finally {
        memory.close();
      }
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("persistent handles reopen the same data and rejected opens preserve the input", () => {
  const dir = mkdtempSync(join(tmpdir(), "uqa-node-opening-"));
  try {
    const plain = join(dir, "plain.db");
    const encrypted = join(dir, "encrypted.db");
    const invalid = join(dir, "invalid.db");
    const key = "synthetic-key";
    const sql = "SELECT body FROM notes WHERE id = 1";
    function write(engine) {
      try {
        engine.sqlSync("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)");
        engine.sqlSync("INSERT INTO notes VALUES (1, 'saved')");
      } finally {
        engine.close();
      }
    }
    function read(engine) {
      try {
        assert.deepEqual(engine.sqlSync(sql).rows, [{ body: "saved" }]);
      } finally {
        engine.close();
      }
    }
    function rejected(path, open, matcher) {
      const before = readFileSync(path);
      assert.throws(open, matcher);
      assert.deepEqual(readFileSync(path), before);
    }

    write(uqa.Engine.open(plain));
    rejected(plain, () => new uqa.Engine(plain), TypeError);
    read(uqa.Engine.openAuto(plain));
    const owner = uqa.Engine.open(plain);
    try {
      read(uqa.Engine.open(plain));
      const result = execFileSync(process.execPath, ["-e", [
        "const { Engine } = require(process.argv[1]);",
        "const db = Engine.open(process.argv[2]);",
        "try { process.stdout.write(JSON.stringify(db.sqlSync(process.argv[3]).rows)); }",
        "finally { db.close(); }",
      ].join("\n"), packagePath, plain, sql], { encoding: "utf8" });
      assert.deepEqual(JSON.parse(result), [{ body: "saved" }]);
      assert.deepEqual(owner.sqlSync(sql).rows, [{ body: "saved" }]);
    } finally {
      owner.close();
    }
    read(uqa.Engine.open(plain));

    write(uqa.Engine.openEncrypted(encrypted, key));
    rejected(encrypted, () => new uqa.Engine(encrypted, key), TypeError);
    rejected(encrypted, () => uqa.Engine.openAuto(encrypted), /encryption key/i);
    rejected(encrypted, () => uqa.Engine.openEncrypted(encrypted, "other-key"), /file is not a database/i);
    read(uqa.Engine.openAuto(encrypted, key));
    read(uqa.Engine.openEncrypted(encrypted, key));

    writeFileSync(invalid, "synthetic invalid content".repeat(80));
    rejected(invalid, () => uqa.Engine.open(invalid), /file is not a database/i);

    const container = join(dir, "compressed.db");
    write(uqa.Engine.openCompressedEncrypted(container, key));
    rejected(container, () => uqa.Engine.openAuto(container), /requires an encryption key/i);
    rejected(container, () => uqa.Engine.openAuto(container, "other-key"), /header authentication failed/i);
    read(uqa.Engine.openAuto(container, key));

    // The little-endian version follows the NUL-terminated container magic.
    const header = readFileSync(container);
    const versionOffset = header.indexOf(0) + 1;
    assert.ok(versionOffset > 0);
    header.writeUInt32LE(header.readUInt32LE(versionOffset) + 1, versionOffset);
    writeFileSync(container, header);
    rejected(container, () => uqa.Engine.openAuto(container, key), /unsupported compressed container version/i);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("persistent open, batch, and format detection", async () => {
  const dir = mkdtempSync(join(tmpdir(), "uqa-node-"));

  const plain = join(dir, "plain.db");
  assert.equal(uqa.detectDatabaseFile(plain), "missing");
  const engine = uqa.open(plain);
  const results = await engine.sqlBatch([
    ["CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT)", []],
    ["INSERT INTO docs (id, body) VALUES ($1, $2)", [1, "hello"]],
    ["SELECT body FROM docs WHERE id = $1", [1]],
  ]);
  assert.deepEqual(results.at(-1).rows, [{ body: "hello" }]);
  engine.close();
  assert.equal(uqa.detectDatabaseFile(plain), "sqlite");

  const reopened = uqa.openAuto(plain);
  const count = reopened.sqlSync("SELECT count(*) AS n FROM docs");
  assert.deepEqual(count.rows, [{ n: 1 }]);
  reopened.close();

  const compressed = join(dir, "compressed.db");
  const compressedEngine = uqa.openCompressed(compressed);
  compressedEngine.sqlSync("CREATE TABLE t (id INTEGER PRIMARY KEY)");
  compressedEngine.close();
  assert.equal(uqa.detectDatabaseFile(compressed), "compressed");
  const compressedReopened = uqa.openAuto(compressed);
  assert.deepEqual(
    compressedReopened.sqlSync("SELECT count(*) AS n FROM t").rows,
    [{ n: 0 }]
  );
  compressedReopened.close();
});

for (const [mode, open] of [
  ["sqlite", (path) => uqa.open(path)],
  ["compressed", (path) => uqa.openCompressed(path)],
  ["encrypted", (path) => uqa.openEncrypted(path, "binding-concurrent-writer-fixture")],
  ["compressed-encrypted", (path) => uqa.openCompressedEncrypted(path, "binding-concurrent-writer-fixture")],
]) {
  for (const isolation of concurrentIsolationLevels) {
    for (const schedule of concurrentWriterOracle.cases) {
      test(`concurrent writer progress and isolation: ${mode}, ${isolation}, ${schedule.name}`, { timeout: 90_000 }, async () => {
        const directory = mkdtempSync(join(tmpdir(), "uqa-node-concurrent-"));
        try {
          await runConcurrentWriterCase(open, join(directory, "concurrent.db"), concurrentWriterOracle, schedule, isolation, assert.deepEqual);
        } finally {
          rmSync(directory, { recursive: true, force: true });
        }
      });
    }
  }
}

test("close releases persistent files and is idempotent", () => {
  const dir = mkdtempSync(join(tmpdir(), "uqa-node-close-"));
  const path = join(dir, "close.db");
  const engine = uqa.open(path);
  engine.sqlSync("CREATE TABLE docs (id INTEGER PRIMARY KEY)");

  engine.close();
  engine.close();

  assert.throws(() => engine.sqlSync("SELECT 1"), /engine is closed/);
  rmSync(dir, { recursive: true });
});

test("scoring params calibration workflow", async () => {
  const engine = new uqa.Engine();
  engine.createDefaultTable("docs", ["body"]);
  const corpus = [
    "rust query engine with calibrated scoring",
    "typescript bindings for the rust engine",
    "vector search and text fusion",
    "probability calibrated hybrid retrieval",
    "postgresql compatible sql surface",
    "graph queries over the same storage",
  ];
  corpus.forEach((body, index) => {
    engine.addDocument("docs", index + 1, { body });
  });

  const params = await engine.estimateScoringParams("docs", "body", 8, 2, 42);
  assert.ok("alpha" in params && "beta" in params && "base_rate" in params);
  assert.deepEqual(engine.loadScoringParams("docs.body"), params);
  assert.deepEqual(engine.loadAllScoringParams()["docs.body"], params);

  const calibrated = await engine.search("docs", "body", "rust engine", 5, "bayesian");
  assert.ok(calibrated.length > 0);
  for (const hit of calibrated) {
    assert.ok(hit.score >= 0.0 && hit.score <= 1.0);
  }

  const labels = corpus.map((body) => (body.includes("rust") ? 1 : 0));
  const report = await engine.calibrationReport("docs", "body", "rust engine", labels);
  assert.ok(report.bins.length > 0);
  for (const key of ["ece", "brier", "logLoss"]) {
    assert.equal(typeof report[key], "number");
  }

  const learned = await engine.learnScoringParams("docs", "body", "rust engine", labels);
  assert.ok("alpha" in learned && "beta" in learned);

  const raw = await engine.search("docs", "body", "rust engine", 1, "bm25");
  engine.updateScoringParams("docs", "body", raw[0].score, 1);
  assert.throws(() => engine.updateScoringParams("docs", "body", raw[0].score, 2), /label/);

  assert.equal(engine.dropScoringParams("docs.body"), true);
  assert.equal(engine.dropScoringParams("docs.body"), false);

  // Hand-written parameters drive bayesian search: an extreme beta
  // pushes every posterior to ~0, which the identity calibration
  // (alpha=1, beta=0) could never produce for matching documents.
  engine.saveScoringParams("docs.body", { alpha: 2.0, beta: 1000.0, base_rate: 0.5 });
  const suppressed = engine.searchSync("docs", "body", "rust engine", 5, "bayesian");
  assert.ok(suppressed.length > 0);
  for (const hit of suppressed) {
    assert.ok(hit.score < 0.01);
  }
});

test("hybrid search fuses text and vector signals", async () => {
  const engine = new uqa.Engine();
  engine.createDefaultTable("docs", ["body"]);
  engine.createVectorField("docs", "embedding", 3);
  engine.addDocumentWithVectors("docs", 1, { body: "rust engine" }, { embedding: [1, 0, 0] });
  engine.addDocumentWithVectors("docs", 2, { body: "node binding" }, { embedding: [0, 1, 0] });

  const hits = await engine.hybridSearch("docs", "body", "rust", "embedding", [1, 0, 0], 2);
  assert.ok(hits.length > 0);
  assert.equal(hits[0].docId, 1);
  engine.deleteDocument("docs", 2);
  const args = ["docs", "body", "rust", "embedding", [1, 0, 0], 2, 5];
  await assert.rejects(engine.hybridSearch(...args), /expected_relevant/);
  const exact = await engine.hybridSearch(...args, 0.5);
  const robust = await engine.robustHybridSearch(...args, 0.5, 0.5);
  for (const [hit] of [exact, robust]) {
    assert.equal(hit.docId, 1);
    assert.ok(Number.isFinite(hit.score));
  }
});

test("sql notices and function depth limit", async () => {
  const engine = new uqa.Engine();
  await engine.sql("DO $$ BEGIN RAISE NOTICE 'v=% w=%% x=%', 1, 'two'; END $$");
  await engine.sql("DO $$ BEGIN RAISE WARNING 'careful'; END $$");
  assert.deepEqual(engine.takeSQLNotices(), [
    { level: "NOTICE", sqlstate: "00000", message: "v=1 w=% x=two" },
    { level: "WARNING", sqlstate: "01000", message: "careful" },
  ]);
  assert.deepEqual(engine.takeSQLNotices(), []);

  await engine.sql(`
    CREATE FUNCTION rec(n integer) RETURNS integer AS $$
    BEGIN
      IF n <= 0 THEN
        RETURN 0;
      END IF;
      RETURN rec(n - 1);
    END;
    $$ LANGUAGE plpgsql
  `);
  assert.ok(engine.sqlFunctionDepthLimit() >= 1);
  engine.setSQLFunctionDepthLimit(3);
  assert.equal(engine.sqlFunctionDepthLimit(), 3);
  await assert.rejects(engine.sql("SELECT rec(10) AS v"), /stack depth limit exceeded/);
  engine.setSQLFunctionDepthLimit(64);
  assert.deepEqual((await engine.sql("SELECT rec(10) AS v")).rows, [{ v: 0 }]);
  engine.setSQLFunctionDepthLimit(0);
  assert.equal(engine.sqlFunctionDepthLimit(), 1);
});

test("enum values reach JavaScript as their current labels", async () => {
  const engine = new uqa.Engine();
  engine.sqlSync("CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')");
  engine.sqlSync("CREATE TABLE moods (id INTEGER, m mood, ms mood[])");
  engine.sqlSync("INSERT INTO moods VALUES (1, 'happy', '{sad,ok}'), (2, 'sad', NULL)");
  assert.deepEqual(engine.sqlSync("SELECT id, m, ms FROM moods ORDER BY m").rows, [
    { id: 2, m: "sad", ms: null },
    { id: 1, m: "happy", ms: ["sad", "ok"] },
  ]);
  engine.sqlSync("ALTER TYPE mood RENAME VALUE 'ok' TO 'neutral'");
  assert.deepEqual((await engine.sql("SELECT ms FROM moods WHERE id = 1")).rows, [
    { ms: ["sad", "neutral"] },
  ]);
  const results = engine.sqlBatchSync([
    ["CREATE TYPE fleeting AS ENUM ('a')", []],
    ["SELECT 'a'::fleeting AS f", []],
    ["DROP TYPE fleeting", []],
  ]);
  assert.deepEqual(results[1].rows, [{ f: "a" }]);
  engine.registerScalarFunction("js_label", (value) => `label:${value}`);
  assert.deepEqual(engine.sqlSync("SELECT js_label(m) AS l FROM moods ORDER BY id").rows, [
    { l: "label:happy" },
    { l: "label:sad" },
  ]);
});

test("JavaScript scalar, table, and aggregate SQL callbacks", async () => {
  const engine = new uqa.Engine();
  engine.sqlSync("CREATE TABLE samples (grp TEXT, val INTEGER)");
  engine.sqlSync("INSERT INTO samples (grp, val) VALUES ('a', 1), ('a', 2), ('b', 3)");

  engine.registerScalarFunction(
    "js_prefix",
    (value) => `tag:${value}`,
    { volatility: "immutable", mayMutateEngine: false }
  );
  assert.deepEqual(engine.sqlSync("SELECT js_prefix('sync') AS tagged").rows, [
    { tagged: "tag:sync" },
  ]);
  assert.deepEqual((await engine.sql("SELECT js_prefix(grp) AS tagged FROM samples WHERE val = 3")).rows, [
    { tagged: "tag:b" },
  ]);

  engine.registerTableFunction("js_repeat_rows", (label, times) => ({
    columns: ["label", "idx"],
    rows: Array.from({ length: times }, (_, idx) => [label, idx]),
  }));
  assert.deepEqual(
    (
      await engine.sql(
        "SELECT label, idx FROM js_repeat_rows('row', 3) AS r(label, idx) ORDER BY idx"
      )
    ).rows,
    [
      { idx: 0, label: "row" },
      { idx: 1, label: "row" },
      { idx: 2, label: "row" },
    ]
  );

  engine.registerTableFunction("js_object_rows", () => [
    { name: "first", score: 2 },
    { name: "second", score: 1 },
  ]);
  assert.deepEqual(
    engine.sqlSync("SELECT name, score FROM js_object_rows() ORDER BY score").rows,
    [
      { name: "second", score: 1 },
      { name: "first", score: 2 },
    ]
  );

  engine.registerTableFunction("js_pair_rows", () => [
    ["label", "idx"],
    [["pair", 0]],
  ]);
  assert.deepEqual(
    engine.sqlSync("SELECT label, idx FROM js_pair_rows() AS r(label, idx)").rows,
    [{ idx: 0, label: "pair" }]
  );

  engine.registerAggregateFunction("js_sum_squares", () => ({
    total: 0,
    observe(value) {
      if (value !== null) {
        this.total += value * value;
      }
    },
    finish() {
      return this.total;
    },
  }));
  assert.deepEqual(
    (
      await engine.sql(
        "SELECT grp, js_sum_squares(val) AS total FROM samples GROUP BY grp ORDER BY grp"
      )
    ).rows,
    [
      { grp: "a", total: 5 },
      { grp: "b", total: 9 },
    ]
  );

  engine.registerAggregateFunction("js_sum_aliases", () => ({
    total: 0,
    step(value) {
      this.total += value;
    },
    finalize() {
      return this.total;
    },
  }));
  assert.deepEqual(engine.sqlSync("SELECT js_sum_aliases(val) AS total FROM samples").rows, [
    { total: 6 },
  ]);
});

test("JavaScript SQL callbacks are shared by sessions and propagate errors", async () => {
  const dir = mkdtempSync(join(tmpdir(), "uqa-node-callbacks-"));
  const engine = uqa.open(join(dir, "callbacks.db"));
  engine.registerScalarFunction("js_double", (value) => value * 2);
  const session = engine.newSession();

  const [parent, child] = await Promise.all([
    engine.sql("SELECT js_double(4) AS value"),
    session.sql("SELECT js_double(5) AS value"),
  ]);
  assert.deepEqual(parent.rows, [{ value: 8 }]);
  assert.deepEqual(child.rows, [{ value: 10 }]);

  session.registerScalarFunction("js_double", (value) => value * 3);
  assert.deepEqual(engine.sqlSync("SELECT js_double(4) AS value").rows, [{ value: 12 }]);

  engine.registerScalarFunction("js_throws", () => {
    throw new Error("callback exploded");
  });
  assert.throws(() => engine.sqlSync("SELECT js_throws()"), /callback exploded/);
  await assert.rejects(engine.sql("SELECT js_throws()"), /callback exploded/);

  engine.registerScalarFunction("js_promise", async () => 1);
  assert.throws(() => engine.sqlSync("SELECT js_promise()"), /must return synchronously/);
  await assert.rejects(engine.sql("SELECT js_promise()"), /must return synchronously/);

  engine.registerTableFunction("js_table_promise", async () => []);
  await assert.rejects(engine.sql("SELECT * FROM js_table_promise()"), /must return synchronously/);

  engine.registerAggregateFunction("js_factory_promise", async () => ({
    observe() {},
    finish() {
      return 1;
    },
  }));
  await assert.rejects(
    engine.sql("SELECT js_factory_promise(val) AS value FROM (VALUES (1)) AS t(val)"),
    /must return synchronously/
  );

  engine.registerScalarFunction("js_reenter", () => engine.sqlSync("SELECT 1"));
  assert.throws(
    () => engine.sqlSync("SELECT js_reenter()"),
    /Engine methods cannot be called from a JavaScript SQL callback/
  );
  await assert.rejects(
    engine.sql("SELECT js_reenter()"),
    /Engine methods cannot be called from a JavaScript SQL callback/
  );

  assert.throws(
    () =>
      engine.registerScalarFunction("invalid_options", (value) => value, {
        volatility: "stable",
      }),
    /must be VOLATILE/i
  );

  session.close();
  engine.close();
});
