//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

export const install = "CREATE EXTENSION ticks";
export const upgrade = "CALL uqa_data_model.upgrade_instance('readings',2,'{}')";
export const find = "SELECT * FROM uqa_data_model.scan('readings','find',$1::bigint)";
export const large = (1n << 63n) - 3n;

export async function initialize(engine) {
  await engine.sql(install);
  await engine.sql("CALL uqa_data_model.create_instance('readings','ticks.clock','{}')");
  await engine.sql("CREATE TABLE baseline (v tick)");
  await engine.sql("CREATE UNIQUE INDEX tick_order ON baseline(v)");
}

export async function edit(engine, item, value) {
  await engine.sql("CALL uqa_data_model.apply('readings','edit',$1::jsonb)", [
    JSON.stringify({ item: String(item), value: value === null ? null : String(value) }),
  ]);
}

function check(condition, label) {
  if (!condition) throw new Error("extension mismatch in " + label);
}

export async function read(engine, item) {
  const {rows} = await engine.sql(find, [item]);
  if (!rows.length) return null;
  check(rows.length === 1 && BigInt(rows[0].item) === BigInt(item), "model result");
  const bytes = rows[0].reading.payload;
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getBigInt64(0);
}

function sameBytes(actual, expected) {
  return actual instanceof Uint8Array && actual.length === expected.length &&
    actual.every((byte, index) => byte === expected[index]);
}

async function rejectNested(action) {
  try {
    await action();
  } catch (error) {
    if (/extension values require a local scalar parameter/.test(error.message)) return;
    throw error;
  }
  throw new Error("nested extension value was admitted");
}

export async function exercise(sdk, engine, calls, plans) {
  await initialize(engine);
  const {rows: [{v}]} = await engine.sql("SELECT '-123'::tick AS v");
  check(v instanceof sdk.ExtensionValue, "extension type");
  check(v.format === 1 && v.database.length === 16 && v.objectId.length === 16, "stored identity");
  const bytes = v.payload;
  bytes.fill(0);
  check(v.payload.length === BigInt64Array.BYTES_PER_ELEMENT && v.payload[0] !== 0, "copied payload");
  for (const nested of [[v], {v}, [{deep: [v]}]]) {
    await rejectNested(() => engine.sql("SELECT $1", [nested]));
    await rejectNested(() => sdk.SQLParam.scalar(nested));
  }
  const results = await engine.sqlBatch([
    ["SELECT $1 AS a", [v]], ["SELECT tick_send($1) AS b", [sdk.SQLParam.scalar(v)]],
  ]);
  check(sameBytes(results[0].rows[0].a.objectId, v.objectId), "parameter identity");
  check(sameBytes(results[1].rows[0].b, v.payload), "binary send");
  await engine.sql("INSERT INTO baseline VALUES ($1), ('22'), ('3')", [v]);
  const ordered = await engine.sql("SELECT v::text AS n FROM baseline ORDER BY v");
  check(ordered.rows.map(row => row.n).join(",") === "-123,3,22", "comparator");
  check(await read(engine, large) === null, "empty model");
  await edit(engine, large, -large);
  check(await read(engine, large) === -large, "large value");
  check(plans.some(plan => plan.arguments[0] instanceof sdk.Unknown &&
    plan.arguments[0].kind === "parameter"), "unknown parameter");
  check(calls[calls.length - 1].arguments[0] === large, "resolved invocation parameter");
  await engine.sql(find.replace("$1", String(large)));
  check(plans.some(plan => plan.arguments[0] === large), "exact argument");
  check(calls[calls.length - 1].access.path === 2, "optimizer path");
  const before = calls.length;
  await engine.sql("EXPLAIN " + find, [large]);
  check(calls.length === before, "pure planning");
  for (let i = 0; i < 18; i++) await edit(engine, i, i * 3);
  await engine.sql("BEGIN");
  await engine.sql("SAVEPOINT original");
  await engine.sql(upgrade);
  check(await read(engine, large) === -large, "migrated value");
  await engine.sql("ROLLBACK TO original");
  await engine.sql("COMMIT");
  await engine.sql(upgrade);
  check(calls.filter(call => call.kind === "migrate").length === 2, "migration");
  return v;
}

export async function verify(engine, v) {
  check(await read(engine, large) === -large && await read(engine, 17) === 51n, "reopened records");
  const {rows} = v ? await engine.sql("SELECT v FROM baseline WHERE v=$1", [v])
    : await engine.sql("SELECT v FROM baseline WHERE v='-123'");
  check(rows.length === 1 && rows[0].v.payload[0] === 255, "reopened index");
  await edit(engine, large, null);
  check(await read(engine, large) === null, "removed record");
}
