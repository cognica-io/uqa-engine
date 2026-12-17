//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

// This module runs unchanged in Node.js and in a browser. The caller supplies
// the installed SDK, the common manifest and the deployed module's bytes.
const WORD = BigInt64Array.BYTES_PER_ELEMENT;
const SIGN = 1n << (BigInt(WORD * 8) - 1n);

function buffer(data) {
  return new DataView(data.buffer, data.byteOffset, data.byteLength);
}

function same(a, b) {
  return a === b || (a != null && b != null && a.length === b.length && a.every((x, i) => x === b[i]));
}

function prefix(definition) {
  return definition.format === 1 ? new Uint8Array() : Uint8Array.of(definition.format);
}

export function ticks(sdk, manifest, artifact, options = {}) {
  const { Access, ExtensionPackage, InvalidInput, Payload, Read, Replace, Rows, Stage } = sdk;

  function encode(number, ordered = false) {
    if (number < -SIGN || number >= SIGN) throw new InvalidInput();
    const data = new Uint8Array(WORD);
    if (ordered) buffer(data).setBigUint64(0, number + SIGN);
    else buffer(data).setBigInt64(0, number);
    return data;
  }

  function integer(text) {
    if (typeof text !== "string" || !/^[+-]?[0-9]+$/.test(text)) throw new InvalidInput();
    return BigInt(text);
  }

  function validate(context, bytes) {
    if (bytes.length !== WORD) throw new InvalidInput();
  }

  function transfer(context, data) {
    validate(context, data);
    return data;
  }

  const codec = {
    validate,
    input(context, text) { return encode(integer(text)); },
    output(context, data) { return String(buffer(data).getBigInt64(0)); },
    send: transfer,
    receive: transfer,
    ...options.codec,
  };

  const model = {
    configuration({configuration}) {
      const config = JSON.parse(configuration);
      if (config === null || typeof config !== "object" || Array.isArray(config) || Object.keys(config).length) {
        throw new InvalidInput();
      }
    },
    record(definition, section, key, data) {
      const header = prefix(definition);
      if (key.length !== WORD || data.length !== WORD + header.length || !same(header, data.subarray(0, header.length))) {
        throw new InvalidInput();
      }
    },
    *begin(call) {
      options.observe?.(call);
      const header = prefix(call.definition);
      if (call.kind === "create") return;
      if (call.kind === "apply") {
        const edit = JSON.parse(call.arguments[0].value);
        if (edit === null || typeof edit !== "object" || Array.isArray(edit)) throw new InvalidInput();
        const key = encode(integer(edit.item), true);
        const data = edit.value === null ? null : Uint8Array.of(...header, ...encode(integer(edit.value)));
        const page = yield new Read(1, 1, { key });
        const previous = page.records[0]?.[1] ?? null;
        if (same(previous, data)) return 0n;
        yield new Stage([new Replace(1, key, previous, data)]);
        options.staged?.();
        return 1n;
      }

      const migrating = call.kind === "migrate";
      const item = call.arguments[0];
      const wanted = migrating ? null : encode(item, true);
      if (!migrating && call.access.payload.length && !same(wanted, call.access.payload)) throw new InvalidInput();
      const point = !migrating && call.access.path === 2;
      let start;
      do {
        const bounds = point ? { key: wanted } : { start, includeStart: false };
        const { records, more } = yield new Read(1, call.limits.batch_rows, bounds);
        if (migrating && records.length) {
          const offset = prefix(call.source).length;
          yield new Stage(records.map(([key, bytes]) =>
            new Replace(1, key, null, Uint8Array.of(...header, ...bytes.subarray(offset)))));
        } else if (!migrating) {
          for (const [key, bytes] of records) {
            if (same(wanted, key)) {
              yield new Rows([item, new Payload(1, 1, bytes.subarray(header.length))]);
              return;
            }
          }
        }
        if (!more) return;
        start = records[records.length - 1][0];
      } while (true);
    },
    ...options.model,
  };

  const optimizer = {
    keys: [[0]],
    properties() { return 0; },
    propose(plan) {
      options.plan?.(plan);
      const value = plan.arguments[0];
      const bytes = typeof value === "bigint" ? encode(value, true) : new Uint8Array();
      return [new Access(2, 1, Access.equal(1, 0, 0), bytes)];
    },
    estimate(plan, access) {
      const count = plan.statistics?.[0]?.records ?? 1024n;
      const rows = count > 0n ? 1n : 0n;
      const candidates = access.path === 2 ? rows : count;
      const stride = BigInt(2 * WORD);
      return { startup: 1, candidates, rows, decoded_bytes: candidates * stride, comparisons: candidates,
        memory_bytes: stride, spill_bytes: 0, rescan_startup: 1 };
    },
    ...options.optimizer,
  };

  return new ExtensionPackage(manifest, { artifact, expectedDigest: options.expectedDigest })
    .bindType(1, codec).bindModel(1, model, optimizer);
}
