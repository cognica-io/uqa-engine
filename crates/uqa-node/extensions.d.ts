//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

export class InvalidInput extends Error {}
export class Payload {
  constructor(exportID: number, format: number, data: Uint8Array);
  readonly export: number;
  readonly format: number;
  readonly data: Uint8Array;
}
export interface TypeDescriptor {
  id: number;
  semantic_revision: string;
  domain: string;
  formats: readonly { number: number; maximum_bytes: number }[];
  writable: number;
  io: { input: string; output: string; receive?: string | null; send?: string | null };
  limits: { memory_bytes: number; text_bytes: number; binary_bytes?: number | null };
}
export interface TypeContext { format: number; typmod: number | null }
export interface TypeCodec {
  validate(context: TypeContext, data: Uint8Array): void;
  input(context: TypeContext, text: string): Uint8Array;
  output(context: TypeContext, data: Uint8Array): string;
  receive?(context: TypeContext, bytes: Uint8Array): Uint8Array;
  send?(context: TypeContext, data: Uint8Array): Uint8Array;
}

export interface ModelField {
  name: string;
  domain: { builtin: number } | { export: number };
  nullable: boolean;
}
export interface OrderedColumn { position: number; descending: boolean; nulls_first: boolean }
export interface AccessPath {
  id: number;
  section: number;
  ordering?: readonly OrderedColumn[];
  required_arguments?: readonly number[];
  maximum_rows?: number | null;
}
export interface ModelOperation {
  id: number;
  name: string;
  arguments: readonly ModelField[];
  effect: { command: { result: ModelField } } |
          { scan: { columns: readonly ModelField[]; paths: readonly AccessPath[]; default_path: number } };
  documents?: { population: string; mapping: string };
}
export interface ModelLimits {
  configuration_bytes: number;
  invocation_bytes: number;
  batch_rows: number;
  batch_bytes: number;
  steps: number;
}
export interface ModelDescriptor {
  id: number;
  name: string;
  semantic_revision: string;
  limits: ModelLimits;
  formats: readonly {
    id: number;
    sections: readonly {
      id: number; kind: "entities" | "index" | "metadata" | "counter"; key_bytes: number; value_bytes: number;
    }[];
    operations: readonly ModelOperation[];
  }[];
  default_format: number;
  migrations: readonly { from: number; to: number }[];
}

export interface Predicate {
  rule: number;
  column: number;
  condition: { equal: { argument: number } } | { half_open: { start: number; end: number } };
}
export class Access {
  constructor(path: number, revision: number, predicate?: Predicate | null, payload?: Uint8Array);
  readonly path: number;
  readonly revision: number;
  readonly predicate: Predicate | null;
  readonly payload: Uint8Array;
  static equal(rule: number, column: number, argument: number): Predicate;
  static halfOpen(rule: number, column: number, start: number, end: number): Predicate;
}
export type IntegerCount = number | bigint;
export type ModelCell = null | string | boolean | bigint | number | Uint8Array | Payload | Readonly<Record<string, unknown>> | readonly unknown[];
export class Unknown {
  constructor(kind: string);
  readonly kind: string;
}
export interface Planning {
  target: { oid: number; object_id: number[]; schema_generation: number[]; operation: number };
  configuration: string;
  generations: {
    contract: number[]; artifact: number[]; model: number; format: number;
    storage: number[]; index: number[]; statistics: number[] | null;
  };
  statistics: readonly { section: number; records: bigint; key_bytes: bigint; value_bytes: bigint }[] | null;
  arguments: readonly (Unknown | ModelCell)[];
  order: readonly OrderedColumn[];
  units: { sequential_row: number; indexed_row: number; predicate: number; output: number; sort: number };
}
export interface Work {
  startup: IntegerCount;
  candidates: IntegerCount;
  rows: IntegerCount;
  decoded_bytes: IntegerCount;
  comparisons: IntegerCount;
  memory_bytes: IntegerCount;
  spill_bytes: IntegerCount;
  rescan_startup: IntegerCount;
}
export interface Optimizer {
  keys?: readonly (readonly number[])[];
  propose(input: Planning): readonly Access[];
  estimate(input: Planning, access: Access): Work;
  properties?(input: Planning): number | null;
}

export class Read {
  private readonly selection: unknown;
  constructor(section: number, maximumRows: number, bounds?: { key: Uint8Array } | {
    start?: Uint8Array; end?: Uint8Array; includeStart?: boolean; includeEnd?: boolean;
  });
}
export class Replace {
  private readonly replace: unknown;
  constructor(section: number, key: Uint8Array, expected: Uint8Array | null, replacement: Uint8Array | null);
}
export class Counter {
  private readonly counter: unknown;
  constructor(section: number, key: Uint8Array, delta: IntegerCount);
}
export class Stage {
  constructor(changes: readonly (Replace | Counter)[]);
  readonly changes: readonly (Replace | Counter)[];
}
export class Rows {
  constructor(cells: readonly ModelCell[]);
  readonly cells: readonly ModelCell[];
}
export class Documents {
  constructor(ids: readonly IntegerCount[]);
  readonly ids: readonly IntegerCount[];
}
export interface Page { records: readonly (readonly [Uint8Array, Uint8Array])[]; more: boolean }
export interface Definition { format: number; configuration: string }
export type ModelCall = {
  definition: Definition; arguments: readonly ModelCell[]; limits: ModelLimits;
} & ({ kind: "create" } | { kind: "apply"; operation: number } |
     { kind: "scan"; operation: number; access: Access; documents: boolean } |
     { kind: "migrate"; source: Definition });
export interface Model {
  configuration(definition: Definition): void;
  record(definition: Definition, section: number, key: Uint8Array, value: Uint8Array): void;
  begin(call: ModelCall): Generator<Read | Stage | Rows | Documents, ModelCell | void, Page | undefined>;
}
export interface PackageArtifact { artifact: Uint8Array; expectedDigest?: Uint8Array }
export interface PackageDefinition extends PackageArtifact {
  key: string;
  revision: string;
  name: string;
  version: string;
  script: string;
  types?: readonly TypeDescriptor[];
  models?: readonly ModelDescriptor[];
  control?: Readonly<Record<string, unknown>>;
}
export class ExtensionPackage {
  constructor(manifest: object | string, options: PackageArtifact);
  static create(options: PackageDefinition): ExtensionPackage;
  bindType(id: number, implementation: TypeCodec): this;
  bindModel(id: number, model: Model, optimizer?: Optimizer): this;
}
