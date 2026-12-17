//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

// Keep the native event loop occupied after startup. A maintenance request
// queued while the owner is busy must retire before the last close joins it.
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { parentPort, workerData } from "node:worker_threads";
import { ticks } from "../../examples/extensions/ticks/ticks.mjs";
import { install } from "../parity/extensions.mjs";

const require = createRequire(import.meta.url);
const sdk = require(process.env.UQA_TEST_PACKAGE ? resolve(process.env.UQA_TEST_PACKAGE) : "../../crates/uqa-node");
const root = new URL("../../examples/extensions/ticks/", import.meta.url);
const pkg = ticks(sdk, readFileSync(new URL("package.json", root), "utf8"), readFileSync(new URL("ticks.mjs", root)));
const registry = new sdk.ExtensionRegistry([pkg]);
if (workerData) {
  const db = new sdk.Engine(registry);
  db.sqlSync(install);
  const pending = db.sql("SELECT '123'::tick");
  parentPort.postMessage("submitted");
  Atomics.wait(new Int32Array(workerData), 0, 0);
  await pending;
  db.close();
} else {
  const db = sdk.open(process.argv[2], registry);
  db.sqlSync(install);
  db.sqlSync("CALL uqa_data_model.create_instance('readings','ticks.clock','{}')");
  db.sqlSync("CREATE TABLE baseline (v tick)");
  db.sqlSync("INSERT INTO baseline VALUES ('-42')");
  Atomics.wait(new Int32Array(new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT)), 0, 0, 3600);
  db.close();
  const reopened = sdk.open(process.argv[2], registry);
  const result = await reopened.sql("SELECT v::text AS v FROM baseline");
  if (result.rows[0].v !== "-42") throw new Error("reopened value changed after close");
  reopened.close();
}
