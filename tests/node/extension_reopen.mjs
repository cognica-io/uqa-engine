//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

// Companion process for tests/parity/extension_reopen.py.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { ticks } from "../../examples/extensions/ticks/ticks.mjs";
import { edit, initialize, large, read, upgrade } from "../parity/extensions.mjs";

const require = createRequire(import.meta.url);
const sdk = require(process.env.UQA_TEST_PACKAGE ? resolve(process.env.UQA_TEST_PACKAGE) : "../../crates/uqa-node");
const root = new URL("../../examples/extensions/ticks/", import.meta.url);
const manifest = JSON.parse(readFileSync(new URL("package.json", root), "utf8"));
const artifact = readFileSync(new URL("ticks.mjs", root));
const registry = (contract = manifest, options) => new sdk.ExtensionRegistry([ticks(sdk, contract, artifact, options)]);
const [operation, file] = process.argv.slice(2);
if (operation === "create") {
  const db = sdk.open(file, registry());
  await initialize(db);
  await edit(db, large, -large);
  await db.sql("INSERT INTO baseline VALUES ('+0081')");
  await db.close();
} else {
  const incompatible = JSON.parse(JSON.stringify(manifest));
  incompatible.extensions[0].types[0].semantic_revision += "-changed";
  const observed = [];
  assert.throws(() => sdk.open(file, registry(incompatible, { observe: call => observed.push(call) })));
  assert.deepEqual(observed, []);
  const db = sdk.openAuto(file, null, registry());
  const migrate = operation === "migrate";
  assert.ok(migrate || operation === "verify");
  const n = migrate ? 81n : -large;
  assert.equal(await read(db, large), migrate ? -large : large);
  const { rows: [row] } = await db.sql("SELECT v, v::text AS t, tick_send(v) AS b FROM baseline WHERE v = $1::tick", [String(n)]);
  assert.equal(row.t, String(n));
  assert.equal(row.b.readBigInt64BE(), n);
  assert.deepEqual(row.v.payload, row.b);
  if (migrate) {
    await db.sql(upgrade);
    await edit(db, large, large);
    await db.sql("UPDATE baseline SET v = $1::tick", [String(-large)]);
  }
  await db.close();
}
