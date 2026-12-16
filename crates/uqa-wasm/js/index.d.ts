//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

export { HttpNotificationSubscription, NotificationSubscription, NotificationError } from "./notifications.js";
export type { NotificationEvent, NotificationFailureCode, NotificationRetryOptions, HttpNotificationOptions, NotificationSubscriptionOptions } from "./notifications.js";

export * from "./extensions.js";
export class ExtensionRegistry {
  constructor(packages: readonly import("./extensions.js").ExtensionPackage[]);
}
export class ExtensionValue {
  private constructor();
  readonly database: Uint8Array;
  readonly objectId: Uint8Array;
  readonly payload: Uint8Array;
  readonly format: number;
}

type JSPrimitive = bigint | null | boolean | number | string | Uint8Array;
export type JSInputValue = JSPrimitive | JSInputValue[] | { [key: string]: JSInputValue };
export type JSValue = JSPrimitive | ExtensionValue | JSValue[] | { [key: string]: JSValue };

export type ParamInput = SQLParam | ExtensionValue | JSInputValue;

export type SQLFunctionVolatility = "volatile" | "stable" | "immutable";

export interface SQLFunctionOptions {
  volatility?: SQLFunctionVolatility;
  mayMutateEngine?: boolean;
}

export type SQLTableFunctionRows = JSInputValue[][] | Array<Record<string, JSInputValue>>;

export type SQLTableFunctionResult =
  | { columns: string[]; rows: SQLTableFunctionRows }
  | [string[], SQLTableFunctionRows];

export type SQLAggregateState =
  & ({ observe(...args: JSValue[]): unknown } | { step(...args: JSValue[]): unknown })
  & ({ finish(): JSInputValue } | { finalize(): JSInputValue });

export interface SQLResult {
  columns: string[];
  rows: Array<Record<string, JSValue>>;
  affectedRows: number;
}

export interface HttpSQLExecution {
  result: SQLResult;
  requestId: string;
}

export interface HttpSQLBatchExecution {
  results: SQLResult[];
  requestId: string;
}

export type HttpSQLStreamFrame =
  | { type: "metadata"; columns: string[]; rowCount: number; spilledToDisk: boolean; requestId: string }
  | { type: "row"; row: Record<string, JSValue> }
  | { type: "complete"; rowCount: number; requestId: string }
  | { type: "error"; code: string; message: string; requestId: string };

export interface HttpLimit {
  readonly kind: "request_body_bytes" | "sql_bytes" | "parameters" | "batch_statements" |
    "result_bytes" | "query_admission" | "authentication_admission";
  readonly limit: number;
  readonly actual: number;
  readonly actualIsLowerBound: boolean;
  readonly executingLimit?: number;
}

export declare class HttpEngineError extends Error {
  readonly code?: string;
  readonly status?: number;
  readonly limit?: HttpLimit;
  readonly requestId?: string;
}

export declare class HttpSQLStream implements AsyncIterable<HttpSQLStreamFrame> {
  readonly requestId: string;
  nextFrame(): Promise<HttpSQLStreamFrame | null>;
  [Symbol.asyncIterator](): AsyncIterator<HttpSQLStreamFrame>;
}

export declare class HttpEngine {
  subscribeNotifications(channels: readonly string[], options: import("./notifications.js").HttpNotificationOptions): Promise<import("./notifications.js").HttpNotificationSubscription>;
  constructor(url: string, token: string);
  static fromEnv(environment?: { UQA_URL?: string; UQA_TOKEN?: string }): HttpEngine;
  sql(query: string, params?: ParamInput[]): Promise<SQLResult>;
  sqlWithMetadata(query: string, params?: ParamInput[]): Promise<HttpSQLExecution>;
  sqlBatch(statements: Array<[string, ParamInput[]]>): Promise<SQLResult[]>;
  sqlBatchWithMetadata(statements: Array<[string, ParamInput[]]>): Promise<HttpSQLBatchExecution>;
  sqlStream(query: string, params?: ParamInput[]): Promise<HttpSQLStream>;
}

export interface SearchHit {
  docId: number;
  score: number;
}

export interface SQLNotice {
  level: string;
  sqlstate: string;
  message: string;
  detail?: string;
  hint?: string;
}

export interface ReliabilityBin {
  avgPredicted: number;
  avgActual: number;
  count: number;
}

export interface CalibrationReport {
  ece: number;
  brier: number;
  logLoss: number;
  bins: ReliabilityBin[];
}

export interface CompressionOptions {
  codec?: string;
  pageSize?: number;
  chunkPages?: number;
  level?: number;
}

/** Tagged SQL parameter (vector / tensor); scalars pass directly. */
export declare class SQLParam {
  private constructor();
  private readonly parameter: never;
  static scalar(value: JSInputValue | ExtensionValue): SQLParam;
  static vector(values: Float32Array | number[]): SQLParam;
  static tensor(values: Array<Float32Array | number[]>): SQLParam;
}

export declare function vector(values: Float32Array | number[]): SQLParam;
export declare function tensor(values: Array<Float32Array | number[]>): SQLParam;

export declare const UQA: {
  /** Preload the WASM module and restore persisted databases. */
  load(): Promise<void>;
  /** Flush every persistent database to IndexedDB; rejects when IndexedDB is unavailable. */
  persist(): Promise<void>;
  /** Directory on the virtual filesystem that persists to IndexedDB. */
  persistDir: string;
  detectDatabaseFile(
    path: string
  ): Promise<"missing" | "sqlite" | "compressed" | "compressed_encrypted" | "unrecognized">;
};

export declare class Engine {
  subscribeNotifications(channels: readonly string[], options: import("./notifications.js").NotificationSubscriptionOptions): Promise<import("./notifications.js").NotificationSubscription>;
  /** Create an in-memory engine. */
  static inMemory(extensions?: ExtensionRegistry): Promise<Engine>;
  /**
   * Open a persistent database on the virtual filesystem. Place it
   * under `UQA.persistDir` and call `UQA.persist()` to survive page
   * reloads. Encryption is not available in browser builds.
   */
  static open(path: string, extensions?: ExtensionRegistry): Promise<Engine>;
  static openAuto(path: string, extensions?: ExtensionRegistry): Promise<Engine>;
  static openCompressed(path: string, options?: CompressionOptions, extensions?: ExtensionRegistry): Promise<Engine>;

  /** Create an independent SQL session over the same persistent database. */
  newSession(): Promise<Engine>;

  sql(query: string, params?: ParamInput[]): Promise<SQLResult>;
  sqlBatch(statements: Array<[string, ParamInput[]]>): Promise<SQLResult[]>;
  /** Register a synchronous JavaScript scalar callback. Promise results are rejected. */
  registerScalarFunction(
    name: string,
    callback: (...args: JSValue[]) => JSInputValue,
    options?: SQLFunctionOptions
  ): Promise<void>;
  /** Register a synchronous JavaScript table callback. Promise results are rejected. */
  registerTableFunction(
    name: string,
    callback: (...args: JSValue[]) => SQLTableFunctionResult,
    options?: SQLFunctionOptions
  ): Promise<void>;
  /** Register a factory that creates one synchronous JavaScript state object per SQL group. */
  registerAggregateFunction(
    name: string,
    factory: () => SQLAggregateState,
    options?: SQLFunctionOptions
  ): Promise<void>;
  createDefaultTable(name: string, ftsFields: string[]): Promise<void>;
  createVectorField(table: string, field: string, dimensions: number): Promise<boolean>;
  addDocument(table: string, docId: number, document: Record<string, JSInputValue>): Promise<void>;
  addDocumentWithVectors(
    table: string,
    docId: number,
    document: Record<string, JSInputValue>,
    vectors: Record<string, number[] | number[][]>
  ): Promise<void>;
  addVector(table: string, docId: number, field: string, vector: Float32Array | number[]): Promise<boolean>;
  addVectorValues(
    table: string,
    docId: number,
    field: string,
    vectors: Array<Float32Array | number[]>
  ): Promise<boolean>;
  getDocument(table: string, docId: number): Promise<Record<string, JSValue> | null>;
  deleteDocument(table: string, docId: number): Promise<void>;
  documentCount(table: string): Promise<number>;
  search(
    table: string,
    field: string,
    query: string,
    topK?: number,
    scoring?: "bm25" | "bayesian",
    expectedRelevant?: number
  ): Promise<SearchHit[]>;
  knnSearch(table: string, field: string, vector: Float32Array | number[], topK?: number): Promise<SearchHit[]>;
  vectorSimilaritySearch(
    table: string,
    field: string,
    vector: Float32Array | number[],
    threshold: number
  ): Promise<SearchHit[]>;
  hybridSearch(
    table: string,
    textField: string,
    textQuery: string,
    vectorField: string,
    queryVector: Float32Array | number[],
    topK?: number,
    knnPool?: number,
    expectedRelevant?: number
  ): Promise<SearchHit[]>;
  robustHybridSearch(
    table: string,
    textField: string,
    textQuery: string,
    vectorField: string,
    queryVector: Float32Array | number[],
    topK?: number,
    knnPool?: number,
    alpha?: number,
    expectedRelevant?: number
  ): Promise<SearchHit[]>;
  estimateScoringParams(
    table: string,
    field: string,
    nSamples?: number,
    tokensPerQuery?: number,
    seed?: number
  ): Promise<Record<string, number>>;
  learnScoringParamsMany(table: string, field: string, judgments: Record<string, Record<string, 0 | 1>>): Promise<Record<string, number>>;
  learnScoringParams(
    table: string,
    field: string,
    query: string,
    labels: Array<0 | 1>
  ): Promise<Record<string, number>>;
  updateScoringParams(table: string, field: string, score: number, label: 0 | 1): Promise<void>;
  calibrationReport(
    table: string,
    field: string,
    query: string,
    labels: Array<0 | 1>,
    expectedRelevant?: number
  ): Promise<CalibrationReport>;
  saveScoringParams(name: string, params: Record<string, number>): Promise<void>;
  loadScoringParams(name: string): Promise<Record<string, number> | null>;
  loadAllScoringParams(): Promise<Record<string, Record<string, number>>>;
  dropScoringParams(name: string): Promise<boolean>;
  runCypher(graph: string, query: string, params?: Record<string, JSInputValue>): Promise<SQLResult>;
  createGraph(name: string): Promise<boolean>;
  dropGraph(name: string): Promise<boolean>;
  listGraphs(): Promise<string[]>;
  listPathIndexes(): Promise<string[]>;
  tableNames(): Promise<string[]>;
  listViews(): Promise<string[]>;
  listSchemas(): Promise<string[]>;
  listSequences(): Promise<string[]>;
  listNamedAnalyzers(): Promise<string[]>;
  listForeignServers(): Promise<string[]>;
  listForeignTables(): Promise<string[]>;
  takeSQLNotices(): Promise<SQLNotice[]>;
  sqlFunctionDepthLimit(): Promise<number>;
  setSQLFunctionDepthLimit(limit: number): Promise<void>;
  cancel(): Promise<void>;
  close(): Promise<void>;
}
