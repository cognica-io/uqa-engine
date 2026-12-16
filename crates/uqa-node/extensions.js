//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

"use strict";

// Portable package declarations and the only interpreter-owned generator table.
// Both native Node.js and an initialized WASM module consume these deployments.
class InvalidInput extends Error {}

function octets(bytes) {
  if (!(bytes instanceof Uint8Array)) throw new TypeError("expected a Uint8Array");
  return Array.from(bytes);
}

function count(value) {
  if (typeof value !== "bigint" && !Number.isSafeInteger(value)) {
    throw new TypeError("expected a safe integer or BigInt");
  }
  return value.toString();
}

function synchronous(value) {
  if (value != null && (typeof value.then === "function" || value[Symbol.asyncIterator])) {
    if (value instanceof Promise) value.catch(() => {});
    throw new TypeError("extension callbacks must be synchronous");
  }
  return value;
}

function checked(callback, ...args) {
  if (synchronous(callback(...args)) !== undefined) {
    throw new TypeError("extension validation must return undefined");
  }
  return null;
}

class Payload {
  constructor(exportID, format, data) {
    this.export = exportID;
    this.format = format;
    this.data = data;
  }
}

class Unknown {
  constructor(kind) { this.kind = kind; }
}

class Access {
  constructor(path, revision, predicate = null, payload = new Uint8Array()) {
    this.path = path;
    this.revision = revision;
    this.predicate = predicate;
    this.payload = payload;
  }
  static equal(rule, column, argument) {
    return { rule, column, condition: { equal: { argument } } };
  }
  static halfOpen(rule, column, start, end) {
    return { rule, column, condition: { half_open: { start, end } } };
  }
}

function cell(value) {
  if (typeof value === "bigint") return { integer: count(value) };
  if (typeof value === "number") {
    const bits = new DataView(new ArrayBuffer(Float64Array.BYTES_PER_ELEMENT));
    bits.setFloat64(0, value);
    return { float: count(bits.getBigUint64(0)) };
  }
  if (value instanceof Payload) {
    return { extension: { export: value.export, format: value.format, bytes: octets(value.data) } };
  }
  if (value instanceof Uint8Array) {
    value = { $uqa_type: "bytes", hex: Array.from(value, x => x.toString(16).padStart(2, "0")).join("") };
  }
  if (value === undefined) throw new TypeError("use null for SQL NULL");
  return { value };
}

function argument(slot) {
  if (typeof slot === "string") return new Unknown(slot);
  if (slot.integer !== undefined) return BigInt(slot.integer);
  if (slot.float !== undefined) {
    const bits = new DataView(new ArrayBuffer(Float64Array.BYTES_PER_ELEMENT));
    bits.setBigUint64(0, BigInt(slot.float));
    return bits.getFloat64(0);
  }
  if (slot.extension) {
    const x = slot.extension;
    return new Payload(x.export, x.format, Uint8Array.from(x.bytes));
  }
  if (slot.value?.$uqa_type === "bytes") {
    return Uint8Array.from(slot.value.hex.match(/../g) ?? [], x => parseInt(x, 16));
  }
  return slot.value;
}

function endpoint(key, include) {
  return key == null ? null : { [include ? "included" : "excluded"]: octets(key) };
}

class Read {
  constructor(section, maximumRows, {key, start, end, includeStart = true, includeEnd = false} = {}) {
    if (key != null && (start != null || end != null)) {
      throw new TypeError("a point read cannot have range bounds");
    }
    this.section = section;
    this.maximum_rows = maximumRows;
    this.selection = key == null
      ? { range: { start: endpoint(start, includeStart), end: endpoint(end, includeEnd) } }
      : { key: octets(key) };
  }
}

class Replace {
  constructor(section, key, expected, replacement) {
    this.replace = { section, key: octets(key),
      expected: expected === null ? null : octets(expected),
      replacement: replacement === null ? null : octets(replacement) };
  }
}

class Counter {
  constructor(section, key, delta) { this.counter = { section, key: octets(key), delta: count(delta) }; }
}

class Stage {
  constructor(changes) { this.changes = changes; }
}

class Rows {
  constructor(cells) { this.cells = cells; }
}

class Documents {
  constructor(ids) { this.ids = ids; }
}

function effect(step) {
  if (step instanceof Read) return { read: step };
  if (step instanceof Stage) return { stage: step.changes };
  if (step instanceof Rows) return { rows: step.cells.map(cell) };
  if (step instanceof Documents) return { documents: step.ids.map(count) };
  throw new TypeError("expected a Read, Stage, Rows or Documents effect");
}

function codec(implementation, request) {
  const {hook, format, typmod} = request;
  const context = {format, typmod};
  const input = hook === "input" ? request.text : Uint8Array.from(request.bytes);
  const result = synchronous(implementation[hook](context, input));
  if (hook === "validate") {
    if (result !== undefined) throw new TypeError("extension validation must return undefined");
    return null;
  }
  if (hook === "output") {
    if (typeof result !== "string") throw new TypeError("expected text from output");
    return result;
  }
  return octets(result);
}

function access(value) {
  return new Access(value.path, value.revision, value.predicate, Uint8Array.from(value.payload));
}

function plan(optimizer, request) {
  const input = {...request, arguments: request.arguments.map(argument)};
  if (input.statistics) {
    input.statistics = input.statistics.map(section => ({
      section: section.section, records: BigInt(section.records), key_bytes: BigInt(section.key_bytes),
      value_bytes: BigInt(section.value_bytes),
    }));
  }
  if (request.hook === "properties") return synchronous(optimizer.properties?.(input)) ?? null;
  if (request.hook === "propose") {
    return synchronous(optimizer.propose(input)).map(proposal => ({
      ...proposal, payload: octets(proposal.payload),
    }));
  }
  const work = synchronous(optimizer.estimate(input, access(request.access)));
  return Object.fromEntries(Object.entries(work).map(([key, n]) => [key, count(n)]));
}

function dispatcher(types, models) {
  const frames = new Map();

  function advance(token, response) {
    const frame = frames.get(token);
    if (!frame) throw new Error("stale extension invocation");
    const step = synchronous(frame.generator.next(response));
    const result = synchronous(step.value);
    if (!step.done) return effect(result);
    frames.delete(token);
    if (frame.kind === "apply") return { complete: cell(result) };
    if (result !== undefined) throw new TypeError("only model commands return results");
    return { complete: null };
  }

  function dispatch(request) {
    const {hook, token, definition} = request;
    if (hook === "close") {
      const frame = frames.get(token);
      frames.delete(token);
      if (frame) synchronous(frame.generator.return());
      return null;
    }
    if (hook === "resume") {
      const page = request.response.page;
      return advance(token, page && {
        more: page.more,
        records: page.records.map(([key, data]) => [Uint8Array.from(key), Uint8Array.from(data)]),
      });
    }
    if (["validate", "input", "output", "receive", "send"].includes(hook)) {
      return codec(types.get(request.export), request);
    }
    const {model, optimizer} = models.get(request.export);
    if (["properties", "propose", "estimate"].includes(hook)) return plan(optimizer, request);
    if (hook === "configuration") return checked(model.configuration, definition);
    if (hook === "record") {
      return checked(model.record, definition, request.section, Uint8Array.from(request.key), Uint8Array.from(request.value));
    }
    if (hook !== "begin" || frames.has(token)) throw new Error("invalid extension invocation");
    const call = { ...request.command, definition, arguments: request.arguments.map(argument), limits: request.limits };
    if (call.access) call.access = access(call.access);
    const generator = synchronous(model.begin(call));
    if (typeof generator?.next !== "function" || typeof generator.return !== "function") {
      throw new TypeError("model begin must return a generator");
    }
    frames.set(token, { generator, kind: call.kind });
    return advance(token, undefined);
  }

  const encoder = new TextEncoder();
  return function invoke(text, maximum) {
    try {
      const result = dispatch(JSON.parse(text));
      const encoded = JSON.stringify({ ok: result });
      if (encoder.encode(encoded).length > maximum) throw new RangeError("extension reply exceeds available memory");
      return encoded;
    } catch (error) {
      if (error instanceof InvalidInput) return JSON.stringify("invalid");
      try {
        return JSON.stringify({ error: String(error instanceof Error ? error.message : error) });
      } catch {
        return JSON.stringify({ error: "extension callback failed" });
      }
    }
  };
}

function hooks(target, required, optional = []) {
  const callbacks = {};
  for (const name of [...required, ...optional]) {
    const method = target[name];
    if (method == null && optional.includes(name)) continue;
    if (typeof method !== "function") throw new TypeError("expected a synchronous extension callback");
    callbacks[name] = method.bind(target);
  }
  return Object.freeze(callbacks);
}

class ExtensionPackage {
  #manifest;
  #artifact;
  #digest;
  #types = new Map();
  #models = new Map();

  constructor(manifest, {artifact, expectedDigest}) {
    this.#manifest = typeof manifest === "string" ? JSON.parse(manifest) : manifest;
    if (!(artifact instanceof Uint8Array)) throw new TypeError("expected artifact bytes");
    this.#artifact = Uint8Array.from(artifact);
    this.#digest = expectedDigest == null ? null : octets(expectedDigest);
  }

  static create({key, revision, name, version, script, types = [], models = [], control, ...options}) {
    return new ExtensionPackage({key, revision, extensions: [{
      name, default_version: version, versions: [{version, install:script}],
      types, models, control: {module_pathname:key, ...control},
    }]}, options);
  }

  bindType(id, implementation) {
    if (this.#types.has(id)) throw new Error("duplicate type implementation");
    this.#types.set(id, hooks(implementation, ["input", "output", "validate"], ["receive", "send"]));
    return this;
  }

  bindModel(id, model, optimizer) {
    if (this.#models.has(id)) throw new Error("duplicate model implementation");
    this.#models.set(id, {
      model: hooks(model, ["begin", "record", "configuration"]),
      optimizer: optimizer && {
        ...hooks(optimizer, ["propose", "estimate"], ["properties"]),
        keys: Array.from(optimizer.keys ?? [], key => Array.from(key)),
      },
    });
    return this;
  }

  deployment(protocol) {
    const manifest = {protocol, ...this.#manifest};
    const types = Array.from(this.#types, ([id, entry]) => ({
      id, receive: entry.receive != null, send: entry.send != null,
    }));
    const models = Array.from(this.#models, ([id, {optimizer}]) => ({
      id, optimizer: optimizer ? { keys: optimizer.keys ?? [] } : null,
    }));
    const registration = JSON.stringify({ manifest, types, models, expected_digest: this.#digest });
    return { registration, artifact: this.#artifact, dispatch: dispatcher(new Map(this.#types), new Map(this.#models)) };
  }
}

module.exports = { Access, Counter, Documents, ExtensionPackage, InvalidInput, Payload, Read, Replace, Rows, Stage, Unknown };
