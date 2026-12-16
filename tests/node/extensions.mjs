//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import { execFile } from "node:child_process";
import { once } from "node:events";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { Worker } from "node:worker_threads";
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { ticks } from "../../examples/extensions/ticks/ticks.mjs";
import { exercise, edit, initialize, install, large, read, upgrade, verify } from "../parity/extensions.mjs";

const root = new URL("../../examples/extensions/ticks/", import.meta.url);
const manifest = readFileSync(new URL("package.json", root), "utf8");
const artifact = readFileSync(new URL("ticks.mjs", root));

function directory(t) {
  const path = mkdtempSync(join(tmpdir(), "uqa-js-ext-"));
  t.after(() => rmSync(path, { recursive: true, force: true }));
  return path;
}

export function registerExtensionTests(uqa) {
  const implementation = options => ticks(uqa, manifest, artifact, options);
  const registry = options => new uqa.ExtensionRegistry([implementation(options)]);

  test("extension SDK deploys a type and an optimized model on async and direct calls", async t => {
    const path = join(directory(t), "clock.db");
    const plans = [], calls = [];
    const db = uqa.open(path, registry({plan: p => plans.push(p), observe: c => calls.push(c)}));
    const value = await exercise(uqa, db, calls, plans);
    assert.equal(db.sqlSync("SELECT $1::text AS v", [value]).rows[0].v, "-123");
    assert.throws(() => db.sqlSync("INSERT INTO baseline VALUES ('003')"));
    const session = db.newSession();
    await db.close();
    assert.equal(await read(session, large), -large);
    await session.close();
    assert.throws(() => uqa.open(path));
    const other = new uqa.Engine(registry());
    other.sqlSync(install);
    assert.throws(() => other.sqlSync("SELECT $1::text", [value]));
    await other.close();
    const reopened = uqa.Engine.openAuto(path, undefined, registry());
    await verify(reopened, value);
    await reopened.close();
  });

  test("extension SDK never blocks the callback owner behind a submitted operation", async () => {
    const db = new uqa.Engine(registry());
    db.sqlSync(install);
    const pending = db.sql("SELECT '21'::tick::text AS label");
    assert.throws(() => db.sqlSync("SELECT 0"), /pending task/);
    assert.throws(() => db.close(), /pending task/);
    assert.equal((await pending).rows[0].label, "21");
    assert.equal(db.sqlSync("SELECT 1 AS n").rows[0].n, 1);
    db.close();
    db.close();
  });

  test("extension callbacks can finish while sibling sessions share the writer", async t => {
    const db = uqa.open(join(directory(t), "clock.db"), registry());
    db.sqlSync(install);
    db.sqlSync("CREATE TABLE samples (v tick)");
    const sibling = db.newSession();
    const independent = new uqa.Engine();
    try {
      const pending = db.sql("INSERT INTO samples VALUES ('21')");
      assert.throws(() => sibling.sqlSync("INSERT INTO samples VALUES ('22')"), /pending task/);
      assert.throws(() => sibling.close(), /pending task/);
      assert.equal(independent.sqlSync("SELECT 1 AS n").rows[0].n, 1);
      await pending;
      sibling.sqlSync("INSERT INTO samples VALUES ('22')");
      const failure = sibling.sql("INSERT INTO samples VALUES ('invalid')");
      assert.throws(() => db.sqlSync("SELECT 1"), /pending task/);
      await assert.rejects(failure);
      assert.equal(db.sqlSync("SELECT count(*) AS n FROM samples").rows[0].n, 2);
    } finally {
      independent.close();
      sibling.close();
      db.close();
    }
  });

  const shutdown = new URL("./extension_shutdown.mjs", import.meta.url);
  test("extension SDK retires maintenance while the owner closes synchronously", async t => {
    await promisify(execFile)(process.execPath, [fileURLToPath(shutdown), join(directory(t), "clock.db")],
      { timeout: 60000 });
  });

  test("extension SDK retires pending work when a Worker exits", {timeout: 60000}, async () => {
    const worker = new Worker(shutdown, {workerData: new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT)});
    try {
      const [status] = await once(worker, "message");
      assert.equal(status, "submitted");
    } finally {
      await worker.terminate();
    }
    const db = new uqa.Engine(registry());
    db.sqlSync(install);
    assert.equal((await db.sql("SELECT '13'::tick::text AS v")).rows[0].v, "13");
    db.close();
  });

  test("extension SDK rejects invalid deployment, nested entry and asynchronous results", async () => {
    assert.throws(() => registry({ expectedDigest: new Uint8Array(32) }), /digest/);
    assert.throws(() => registry({ codec: { receive: null, send: null } }), /binary/);
    assert.throws(() => new uqa.ExtensionRegistry([implementation(), implementation()]), /duplicate/);
    const db = new uqa.Engine(registry({codec: {
      input(context, text) {
        if (text === "async") return Promise.resolve(new Uint8Array(8));
        if (text === "reopen") return uqa.Engine.open("unused");
        return db.sqlSync("SELECT 2");
      },
    }}));
    db.sqlSync(install);
    await assert.rejects(db.sql("SELECT 'async'::tick"), /synchronous/);
    assert.throws(() => db.sqlSync("SELECT 'reopen'::tick"), /cannot be called/);
    await assert.rejects(db.sql("SELECT 'nested'::tick"), /cannot be called/);
    await db.close();
  });

  test("extension SDK rolls back late failures and closes failed generators", async () => {
    let fail = true;
    const db = new uqa.Engine(registry({ staged() { if (fail) throw new Error("late failure"); } }));
    await initialize(db);
    await assert.rejects(edit(db, 5, 3), /late failure/);
    assert.equal(await read(db, 5), null);
    fail = false;
    await edit(db, 5, 7);
    assert.equal(await read(db, 5), 7n);
    await db.close();
    const closed = [];
    const rejected = new uqa.Engine(registry({model: {
      *begin(call) {
        if (call.kind === "scan") {
          try { yield new uqa.Read(1, call.limits.batch_rows + 1); }
          finally { closed.push(call.kind); }
        }
      },
    }}));
    await initialize(rejected);
    await assert.rejects(read(rejected, 1));
    assert.deepEqual(closed, ["scan"]);
    await rejected.close();
  });

  for (const provider of ["memory", "sqlite"]) {
    test(`extension SDK restores ${provider} full and incremental cuts`, async t => {
      const directoryPath = directory(t);
      const db = provider === "memory" ? new uqa.Engine(registry()) : uqa.open(join(directoryPath, "clock"), registry());
      const repository = await uqa.createBackupRepository(join(directoryPath, "store"));
      async function backup(parent) {
        const job = await db.beginBackup(repository, { parent });
        const { id } = await job.finish();
        await job.close();
        return id;
      }
      await initialize(db);
      let parent = await backup();
      let sequence = 0;
      for (const [index, value] of [large, -1, -1, null].entries()) {
        await edit(db, 5, value);
        if (index === 0) await db.sql("INSERT INTO baseline VALUES ('81')");
        if (index === 1) {
          await db.sql("UPDATE baseline SET v = '-9'");
          await db.sql(upgrade);
        }
        if (value === null) await db.sql("DELETE FROM baseline");
        const full = await backup();
        parent = await backup(parent);
        for (const id of [full, parent]) {
          const dest = provider === "memory" ? { provider } : { provider, directory: join(directoryPath, String(sequence++)) };
          const job = await db.beginRestore(repository, id, dest);
          const copy = await job.finish();
          assert.equal(await read(copy, 5), value === null ? null : BigInt(value));
          const query = "SELECT v::text AS v FROM baseline";
          assert.deepEqual((await copy.sql(query)).rows, (await db.sql(query)).rows);
          await copy.close();
          await job.close();
        }
      }
      await repository.close();
      await db.close();
    });
  }
}
