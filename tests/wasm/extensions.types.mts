//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import {
  Engine, ExtensionPackage, ExtensionRegistry, ExtensionValue, SQLParam,
} from "../../crates/uqa-wasm/js/index.js";

export async function bind(pkg: ExtensionPackage, value: ExtensionValue) {
  const db = await Engine.inMemory(new ExtensionRegistry([pkg]));
  const result = await db.sql("SELECT $1 AS v", [value]);
  await db.sql("SELECT $1", [SQLParam.scalar(value)]);
  // @ts-expect-error An opaque handle must be the entire parameter.
  await db.sql("SELECT $1", [[value]]);
  // @ts-expect-error Plain maps cannot contain opaque handles.
  SQLParam.scalar({nested: [value]});
  await db.close();
  return result.rows[0].v instanceof ExtensionValue;
}
