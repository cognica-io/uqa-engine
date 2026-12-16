type JSPrimitive = null | boolean | number | bigint | string | Uint8Array | Float32Array | Float64Array
export type JSInputValue = JSPrimitive | Array<JSInputValue> | { [key: string]: JSInputValue }
export type JSValue = JSPrimitive | ExtensionValue | Array<JSValue> | { [key: string]: JSValue }
export type RestorePhase = "reading" | "validating" | "prepared" | "publishing" | "complete" | "cancelled" | "failed"
declare const sqlParameter: unique symbol
export interface SQLParam { readonly [sqlParameter]: never }
export type ParamInput = SQLParam | ExtensionValue | JSInputValue
export type SQLTableFunctionRows = JSInputValue[][] | Array<Record<string, JSInputValue>>
export type SQLTableFunctionResult = { columns: string[]; rows: SQLTableFunctionRows } | [string[], SQLTableFunctionRows]
export type SQLAggregateState = ({ observe(...args: JSValue[]): unknown } | { step(...args: JSValue[]): unknown }) & ({ finish(): JSInputValue } | { finalize(): JSInputValue })
export interface HttpSQLStream extends AsyncIterable<HttpSQLStreamFrame> { [Symbol.asyncIterator](): AsyncIterator<HttpSQLStreamFrame> }
export { HttpEngineError } from "./http";
export * from "./notifications";
export interface HttpEngine { subscribeNotifications(channels: readonly string[], options: import("./notifications").HttpNotificationOptions): Promise<import("./notifications").HttpNotificationSubscription> }
export interface Engine { subscribeNotifications(channels: readonly string[], options: import("./notifications").NotificationSubscriptionOptions): Promise<import("./notifications").NotificationSubscription> }
export declare class _NativeNotificationHandle {
  run(): Promise<NativeNotificationIdentity>
  nextEvent(): Promise<NativeNotificationEvent | null>
  stop(): void
  close(): Promise<void>
  get isClosed(): boolean
  diagnostic(): string | null
  get failureCode(): string | null
}
export type NativeNotificationHandle = _NativeNotificationHandle

export declare class BackupJob {
  /** Release the capture and its repository leases. Use cancel to record cancellation. */
  close(): Promise<void>
  get id(): Buffer
  progress(): Promise<BackupProgress>
  report(): Promise<BackupReport | null>
  advance(maximumPositions: number, maximumBytes: number): Promise<'pending' | 'prepared' | 'complete'>
  publish(): Promise<BackupRoot>
  finish(): Promise<BackupRoot>
  cancel(): Promise<BackupRoot | null>
}

export declare class BackupListing {
  next(): Promise<BackupRoot | null>
  close(): Promise<void>
}

export declare class BackupRepository {
  collectGarbage(maximumFiles: number, maximumWorkspaceBytes?: number | undefined | null): Promise<BackupCollectionReport>
  copyTo(id: Buffer, destination: BackupRepository, options?: BackupOptions | undefined | null): Promise<BackupRoot>
  resumePublication(id: Buffer, maximumWorkspaceBytes?: number | undefined | null): Promise<BackupRoot>
  /** Release this handle. Active jobs and listings retain their own repository resources. */
  close(): Promise<void>
  get id(): Buffer
  verify(id: Buffer, maximumWorkspaceBytes?: number | undefined | null): Promise<BackupRoot>
  remove(id: Buffer): Promise<void>
  list(maximumWorkspaceBytes?: number | undefined | null): Promise<BackupListing>
}

export declare class Engine {
  backupCapabilities(): BackupCapabilities
  beginBackup(repository: BackupRepository, options?: BackupOptions | undefined | null): Promise<BackupJob>
  beginRestore(repository: BackupRepository, backup: Buffer, destination: RestoreDestination, options?: RestoreOptions | undefined | null): Promise<RestoreJob>
  resumeRestore(repository: BackupRepository, id: Buffer, destination: RestoreDestination, options?: RestoreOptions | undefined | null): Promise<RestoreJob>
  /** Create an in-memory engine. */
  constructor(extensions?: ExtensionRegistry | undefined | null)
  static open(path: string, extensions?: ExtensionRegistry | undefined | null): Engine
  /** Create an independent SQL session over this persistent database. */
  newSession(): Engine
  static openEncrypted(path: string, key: string, extensions?: ExtensionRegistry | undefined | null): Engine
  static openAuto(path: string, key?: string | undefined | null, extensions?: ExtensionRegistry | undefined | null): Engine
  static openCompressed(path: string, options?: CompressionOptions | undefined | null, extensions?: ExtensionRegistry | undefined | null): Engine
  static openCompressedEncrypted(path: string, key: string, options?: CompressionOptions | undefined | null, extensions?: ExtensionRegistry | undefined | null): Engine
  static detectDatabaseFile(path: string): string
  sql(query: string, params?: Array<ParamInput> | undefined | null): Promise<SQLResult>
  sqlSync(query: string, params?: Array<ParamInput> | undefined | null): SQLResult
  sqlBatch(statements: Array<[string, Array<ParamInput>]>): Promise<Array<SQLResult>>
  sqlBatchSync(statements: Array<[string, Array<ParamInput>]>): Array<SQLResult>
  registerScalarFunction(name: string, callback: (...args: JSValue[]) => JSInputValue, options?: SQLFunctionOptions | undefined | null): void
  registerTableFunction(name: string, callback: (...args: JSValue[]) => SQLTableFunctionResult | Array<Record<string, JSInputValue>>, options?: SQLFunctionOptions | undefined | null): void
  registerAggregateFunction(name: string, factory: () => SQLAggregateState, options?: SQLFunctionOptions | undefined | null): void
  createDefaultTable(name: string, ftsFields: Array<string>): void
  createVectorField(table: string, field: string, dimensions: number): boolean
  addDocument(table: string, docId: number, document: Record<string, JSInputValue>): void
  addDocumentWithVectors(table: string, docId: number, document: Record<string, JSInputValue>, vectors: Record<string, Array<number> | Array<Array<number>>>): void
  addVector(table: string, docId: number, field: string, vector: Float32Array | Array<number>): boolean
  addVectorValues(table: string, docId: number, field: string, vectors: Array<Array<number>>): boolean
  getDocument(table: string, docId: number): Record<string, JSValue> | null
  deleteDocument(table: string, docId: number): void
  documentCount(table: string): number
  search(table: string, field: string, query: string, topK?: number | undefined | null, scoring?: string | undefined | null, expectedRelevant?: number | undefined | null): Promise<Array<SearchHit>>
  searchSync(table: string, field: string, query: string, topK?: number | undefined | null, scoring?: string | undefined | null, expectedRelevant?: number | undefined | null): Array<SearchHit>
  knnSearch(table: string, field: string, vector: Float32Array | Array<number>, topK?: number | undefined | null): Promise<Array<SearchHit>>
  knnSearchSync(table: string, field: string, vector: Float32Array | Array<number>, topK?: number | undefined | null): Array<SearchHit>
  vectorSimilaritySearch(table: string, field: string, vector: Float32Array | Array<number>, threshold: number): Promise<Array<SearchHit>>
  hybridSearch(table: string, textField: string, textQuery: string, vectorField: string, queryVector: Float32Array | Array<number>, topK?: number | undefined | null, knnPool?: number | undefined | null, expectedRelevant?: number | undefined | null): Promise<Array<SearchHit>>
  robustHybridSearch(table: string, textField: string, textQuery: string, vectorField: string, queryVector: Float32Array | Array<number>, topK?: number | undefined | null, knnPool?: number | undefined | null, alpha?: number | undefined | null, expectedRelevant?: number | undefined | null): Promise<Array<SearchHit>>
  estimateScoringParams(table: string, field: string, nSamples?: number | undefined | null, tokensPerQuery?: number | undefined | null, seed?: number | undefined | null): Promise<Record<string, number>>
  learnScoringParams(table: string, field: string, query: string, labels: Array<number>): Promise<Record<string, number>>
  learnScoringParamsMany(table: string, field: string, judgments: Record<string, Record<string, number>>): Promise<Record<string, number>>
  updateScoringParams(table: string, field: string, score: number, label: number): void
  calibrationReport(table: string, field: string, query: string, labels: Array<number>, expectedRelevant?: number | undefined | null): Promise<CalibrationReport>
  saveScoringParams(name: string, params: Record<string, number>): void
  loadScoringParams(name: string): Record<string, number> | null
  loadAllScoringParams(): Record<string, Record<string, number>>
  dropScoringParams(name: string): boolean
  runCypher(graph: string, query: string, params?: Record<string, JSInputValue> | undefined | null): Promise<SQLResult>
  runCypherSync(graph: string, query: string, params?: Record<string, JSInputValue> | undefined | null): SQLResult
  createGraph(name: string): boolean
  dropGraph(name: string): boolean
  listGraphs(): Array<string>
  listPathIndexes(): Array<string>
  tableNames(): Array<string>
  listViews(): Array<string>
  listSchemas(): Array<string>
  listSequences(): Array<string>
  listNamedAnalyzers(): Array<string>
  listForeignServers(): Array<string>
  listForeignTables(): Array<string>
  takeSQLNotices(): Array<SQLNotice>
  sqlFunctionDepthLimit(): number
  setSQLFunctionDepthLimit(limit: number): void
  cancel(): void
  close(): void

}

export declare class ExtensionRegistry {
  constructor(packages: Array<Deployment>)
}

export declare class ExtensionValue {
  get database(): Buffer
  get objectId(): Buffer
  get format(): number
  get payload(): Buffer
}

export declare class HttpEngine {
  /** Connect to one local or Cloud UQA data-plane origin. */
  constructor(url: string, token: string)
  /** Read `UQA_URL` and `UQA_TOKEN` from the process environment. */
  static fromEnv(): HttpEngine
  /** Resolve a local project through the installed `uqa` CLI. */
  static local(project: string, options?: HttpEngineLocalOptions | undefined | null): Promise<HttpEngine>
  /** Resolve a Cloud project and optional organization through the installed `uqa` CLI. */
  static cloud(project: string, options?: HttpEngineCloudOptions | undefined | null): Promise<HttpEngine>
  sql(query: string, params?: Array<ParamInput> | undefined | null): Promise<SQLResult>
  sqlWithMetadata(query: string, params?: Array<ParamInput> | undefined | null): Promise<HttpSQLExecution>
  sqlBatch(statements: Array<[string, Array<ParamInput>]>): Promise<Array<SQLResult>>
  sqlBatchWithMetadata(statements: Array<[string, Array<ParamInput>]>): Promise<HttpSQLBatchExecution>
  sqlStream(query: string, params?: Array<ParamInput> | undefined | null): Promise<HttpSQLStream>
}

export declare class HttpSQLStream {
  get requestId(): string
  nextFrame(): Promise<HttpSQLStreamFrame | null>
}

export declare class RestoreJob {
  /** Release this handle and its leases. A durable restore can be resumed by ID. */
  close(): Promise<void>
  get id(): Buffer | null
  get backup(): Buffer
  phase(): Promise<RestorePhase>
  advance(maximumObjectBytes: number): Promise<RestorePhase>
  advancePublication(maximumSteps: number): Promise<Engine | null>
  publish(): Promise<Engine>
  finish(): Promise<Engine>
  cancel(): Promise<Engine | null>
}

export declare class SQLParam {
  static scalar(value: JSInputValue | ExtensionValue): SQLParam
  static vector(values: Float32Array | Array<number>): SQLParam
  static tensor(values: Array<Array<number>>): SQLParam
}

export interface BackupCapabilities {
  export: boolean
  import: boolean
  snapshotFingerprints: boolean
}

export interface BackupCollectionReport {
  completedBackups: bigint
  preparedBackups: bigint
  activeOperations: bigint
  referencedFrameBytes: bigint
  retainedObjectBytes: bigint
  unreferencedObjectBytes: bigint
  removedObjects: bigint
  removedObjectBytes: bigint
  removedStagingFiles: bigint
  removedStagingBytes: bigint
  remainingFiles: bigint
  workspacePeakBytes: bigint
}

export interface BackupOptions {
  parent?: Buffer
  maximumEncodedBytes?: number
  maximumWorkspaceBytes?: number
  memoryBytes?: number
  allowPlaintextExport?: boolean
}

export interface BackupProgress {
  phase: string
  visitedPositions: bigint
  copiedPayloadBytes: bigint
  metadataReadBytes: bigint
  excludedUnits: bigint
  parentUnits: bigint
  hashedPayloadBytes: bigint
  certifiedReusedUnits: bigint
  certifiedReusedBytes: bigint
  reusedUnits: bigint
  reusedPayloadBytes: bigint
  writtenUnits: bigint
  writtenPayloadBytes: bigint
  writtenObjectBytes: bigint
  verifiedObjectBytes: bigint
}

export interface BackupReport {
  units: bigint
  decodedBytes: bigint
  imageDigest: Buffer
  progress: BackupProgress
}

export interface BackupRepositoryOptions {
  maxKeyBytes?: number
  maxFrameBytes?: number
  memoryBytes?: number
  protectionDomain?: Buffer
  key?: Buffer
}

export interface BackupRoot {
  id: Buffer
  parent?: Buffer
  repository: Buffer
  units: bigint
  decodedBytes: bigint
  imageDigest: Buffer
}

export interface CalibrationReport {
  ece: number
  brier: number
  logLoss: number
  bins: Array<ReliabilityBin>
}

export interface CompressionOptions {
  codec?: string
  pageSize?: number
  chunkPages?: number
  level?: number
}

export declare function createBackupRepository(path: string, options?: BackupRepositoryOptions | undefined | null): Promise<BackupRepository>

export interface Deployment {
  registration: string
  artifact: Uint8Array
  dispatch: (request: string, maximum: number) => string
}

export declare function detectDatabaseFile(path: string): string

export interface HttpEngineCloudOptions {
  organization?: string
  cliPath?: string
}

export interface HttpEngineLocalOptions {
  cliPath?: string
}

export interface HttpSQLBatchExecution {
  results: Array<SQLResult>
  requestId: string
}

export interface HttpSQLExecution {
  result: SQLResult
  requestId: string
}

export interface HttpSQLStreamFrame {
  type: string
  columns?: Array<string>
  row?: Record<string, JSValue>
  rowCount?: number
  spilledToDisk?: boolean
  requestId?: string
  code?: string
  message?: string
  diagnostic?: import("./http").HttpSQLDiagnostic
}

export declare const enum JSFunctionVolatility {
  Volatile = 'volatile',
  Stable = 'stable',
  Immutable = 'immutable'
}

export declare function migratePythonDB(source: string, destination: string): MigrationReport

export interface MigrationReport {
  sourcePath: string
  destinationPath: string
  tables: number
  documents: number
  ftsFields: number
  vectorFields: number
  indexes: number
  analyzers: number
  tableFieldAnalyzers: number
  foreignServers: number
  foreignTables: number
  graphs: number
  graphVertices: number
  graphEdges: number
  pathIndexes: number
  scoringParams: number
  models: number
  columnStats: number
}

export interface NativeNotificationEvent {
  kind: string
  epoch: string
  requestId?: string
  sequence?: bigint
  processId?: number
  channel?: string
  payload?: string
  cause?: string
}

export interface NativeNotificationIdentity {
  epoch: string
  requestId?: string
}

export interface NativeNotificationOptions {
  maxActiveSubscriptions: number
  maxChannels: number
  maxQueuedNotifications: number
  maxQueuedBytes: number
  maxRegistryEntriesPerPoll: number
}

export declare function open(path: string, extensions?: ExtensionRegistry | undefined | null): Engine

export declare function openAuto(path: string, key?: string | undefined | null, extensions?: ExtensionRegistry | undefined | null): Engine

export declare function openBackupRepository(path: string, options?: BackupRepositoryOptions | undefined | null): Promise<BackupRepository>

export declare function openCompressed(path: string, options?: CompressionOptions | undefined | null, extensions?: ExtensionRegistry | undefined | null): Engine

export declare function openCompressedEncrypted(path: string, key: string, options?: CompressionOptions | undefined | null, extensions?: ExtensionRegistry | undefined | null): Engine

export declare function openEncrypted(path: string, key: string, extensions?: ExtensionRegistry | undefined | null): Engine

export const PACKAGE_PROTOCOL: number

export interface ReliabilityBin {
  avgPredicted: number
  avgActual: number
  count: number
}

export interface RestoreDestination {
  provider: "memory" | "sqlite" | "sqlite-kv"
  directory?: string
  compression?: CompressionOptions
  key?: string
}

export interface RestoreOptions {
  maximumWorkspaceBytes?: number
  maximumValueBytes?: number
  retainedBytes?: number
  memoryBytes?: number
}

export interface SearchHit {
  docId: number
  score: number
}

export interface SQLFunctionOptions {
  volatility?: "volatile" | "stable" | "immutable"
  mayMutateEngine?: boolean
}

export interface SQLNotice {
  level: string
  sqlstate: string
  message: string
  detail?: string
  hint?: string
}

export interface SQLResult {
  columns: Array<string>
  rows: Array<Record<string, JSValue>>
  affectedRows: number
}

export declare function tensor(values: Array<Array<number>>): SQLParam

export declare function vector(values: Float32Array | Array<number>): SQLParam
