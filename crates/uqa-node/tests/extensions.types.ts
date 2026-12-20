//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import {
  Access, Engine, ExtensionPackage, ExtensionRegistry, ExtensionValue, SQLParam, Read, Rows, Stage, Replace,
  type Model, type ModelDescriptor, type TypeDescriptor, type TypeCodec, type Optimizer,
} from "@cognica-io/uqa";

export function register(script: string, descriptor: TypeDescriptor, codec: TypeCodec,
                         model: ModelDescriptor, artifact: Uint8Array) {
  const body: Model = {
    configuration(definition) { JSON.parse(definition.configuration); },
    record(definition, section, key, data) {},
    *begin(call) {
      if (call.kind === "create") return;
      const key = Uint8Array.of(1);
      const page = yield new Read(1, call.limits.batch_rows, { key });
      if (call.kind === "scan") {
        if (page?.records.length) yield new Rows([key]);
        return;
      }
      if (call.kind === "apply") {
        yield new Stage([new Replace(1, key, null, key)]);
        return 1n;
      }
    },
  };
  const planner: Optimizer = {
    keys: [[0]],
    propose: plan => [new Access(2, 1, Access.equal(1, 0, 0))],
    estimate(plan, path) {
      return { startup: 1, candidates: plan.statistics?.[0].records ?? 1n, rows: 1,
        comparisons: 1, decoded_bytes: 1, memory_bytes: 1, spill_bytes: 0, rescan_startup: 1 };
    },
  };
  const pkg = ExtensionPackage.create({ key: "example.custom", name: "custom", script, artifact,
    version: "1", revision: "1", types: [descriptor], models: [model] });
  return new ExtensionRegistry([pkg.bindType(descriptor.id, codec).bindModel(model.id, body, planner)]);
}

export function memory(database: string, registry: ExtensionRegistry) {
  new Engine();
  new Engine(registry);
  new Engine(null);
  new Engine(undefined);
  // @ts-expect-error A file path must go through a persistent factory.
  new Engine(database);
  // @ts-expect-error A plain object cannot substitute for a native registry.
  new Engine({});
  // @ts-expect-error A registry cannot be followed by a path.
  new Engine(registry, database);
}

export async function bind(database: string, registry: ExtensionRegistry, value: ExtensionValue) {
  const db = Engine.open(database, registry);
  const result = await db.sql("SELECT $1 AS v", [value]);
  db.sqlSync("SELECT $1 AS v", [SQLParam.scalar(value)]);
  // @ts-expect-error Opaque handles cannot be embedded in an array.
  db.sqlSync("SELECT $1 AS v", [[value]]);
  // @ts-expect-error A map cannot contain an opaque handle either.
  SQLParam.scalar({nested: [value]});
  db.close();
  return result.rows[0].v instanceof ExtensionValue;
}

// @ts-expect-error Only a validated database value can create this handle.
new ExtensionValue();
