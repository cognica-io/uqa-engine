# Rust Engine API

The `uqa` facade is the primary application dependency and re-exports the `uqa-engine` crate documented here. `uqa-engine` is the composition facade for persistent providers, session-local SQL state, runtime extensions and retained resources, and remains available as a direct dependency. SQL analysis, planning, storage and execution algorithms belong to their [owning crates](../internals/01-architecture.md).

## Construct an engine

| API | Result |
| --- | --- |
| `Engine::new()` | In-memory engine |
| `Engine::open(path)` | Default persistent SQLite engine |
| `Engine::detect_database_file(path)` | File format detection without opening the engine |
| `Engine::open_auto(path, key)` | Detect plain, encrypted, compressed, or compressed-encrypted SQLite formats |
| `Engine::open_encrypted(path, key)` | SQLCipher-backed persistent engine |
| `Engine::open_compressed(path, options)` | Compressed SQLite container |
| `Engine::open_compressed_encrypted(path, key, options)` | Compressed and encrypted container |
| `Engine::open_compressed_encrypted_with_anchor(...)` | Compressed and encrypted container with a trusted rollback anchor |
| `Engine::from_persistent_provider(provider)` | Engine over a `PersistentStorageProvider`, including redb |

Use `Engine::close()` when the application needs an explicit close boundary. It rolls back open transactions, then removes the session's temporary objects and their dependents in a separately completed cleanup transaction. Cancellation and read-only session defaults do not prevent finalization, and the original cancellation signal remains set. A failed completion retains its transaction receipt and returns an error so the caller can retry close; successful close is idempotent. Session timeouts use the same finalization owner, including temporary-object cleanup before explicit close. Drop attempts the same cleanup before releasing the physical owner, but cannot report a failure. Do not submit new work after successful close.

For two-phase commit, set the capacity when opening the database. Subsequent connections share that limit, including connections from other processes on SQLite. An explicit conflicting limit raises `55000`. The default of zero disables `PREPARE TRANSACTION`.

```rust
let startup = uqa_engine::DatabaseStartup::default().with_max_prepared_transactions(4)?;
let engine = startup.in_memory()?;
engine.sql("BEGIN", &[])?;
engine.sql("PREPARE TRANSACTION 'delivery-1'", &[])?;
engine.sql("ROLLBACK PREPARED 'delivery-1'", &[])?;
# Ok::<(), uqa_engine::SQLError>(())
```

Use `startup.from_persistent_provider(provider, resources, parameters)` for persistent storage. Pass `engine.database_startup()` to `RestoreConfiguration::with_database_startup` to restore with the same capacity. See [prepared transactions](../sql/08-transactions-and-routines.md#prepared-transactions) for the SQL commands and lock lifetime.

## Capture a backup

`Engine::backup_capabilities()` reports connected export, import and snapshot-fingerprint capabilities. `Engine::begin_backup(repository, options, control)` starts a full export or an incremental export when `options.parent` names a completed compatible root. The same entry point is available as `uqa_api::backup::begin_backup(engine, repository, options, control)`; its types are re-exported by that module and `uqa_engine::backup`.

Export supports memory, native SQLite, SQLite Key/Value and redb on native filesystem targets, including all four SQLite source file modes. The effective SQL role must be a superuser because an image includes security metadata and every owned relation. The transaction owner rejects failed transactions and preserves active private state. Capture selects committed state and excludes temporary objects. An idle memory engine needs no SQL transaction, while an existing transaction supplies its original generation. After admission, the source Engine may close while the job completes. The provider reports support for snapshot fingerprints through `backup_capabilities().snapshot_fingerprints`.

Incremental capture compares SHA-256 and encoded length against the selected parent address. Native SQLite, SQLite Key/Value and redb record the digest of each newly written MVCC revision alongside its value. Memory records a digest after the native codec first reaches EOF and retains it in a bounded process-local cache. An unchanged memory document can reuse that digest after a different row is updated. A changed or unrecognized owner, an older on-disk record without a digest, or an evicted cache entry uses bounded content comparison. Headers, allocator watermarks and SQLite compacted runs also use this comparison. Capture reads the stored function declarations on every cut because application registrations can change between backups while all stored rows remain unchanged. The capture report counts certified reused units and bytes separately from all reused payloads, source bytes copied, bytes hashed and encoded pack bytes written.

Create or open a `LocalRepository` with explicit `Protection` and `BackupLimits`. `BackupOptions::new(maximum_encoded_bytes, maximum_workspace_bytes)` requires positive encoded-output and staging limits; the supplied `StorageReadControl` owns retained-source and working-memory admission and cancellation. An encrypted source requires an encrypted repository by default. Set `allow_plaintext_export: true` only when an unencrypted archive is intended; source encryption never encrypts the repository automatically.

```rust
use uqa_engine::{Engine, backup::{
    BackupCaptureStep, BackupOptions, BackupRoot, LocalRepository, StorageReadControl,
}};

fn capture(engine: &Engine, repository: &LocalRepository,
           control: &StorageReadControl) -> Result<BackupRoot, Box<dyn std::error::Error>> {
    let options = BackupOptions::new(1 << 30, 1 << 30);
    let mut job = engine.begin_backup(repository, options, control)?;
    while job.advance(128, 16 * 1024)? == BackupCaptureStep::Pending {}
    Ok(job.publish()?)
}
```

`advance` performs one bounded source, payload, frame or verification step; filesystem synchronization may wait independently. `progress`, `report`, `id`, `cut` and `completed` expose the existing repository state and actual work counters. `publish` requires complete verification and resolves a repeated completed publication without rewriting it. `cancel` retires unfinished source/workspace ownership; dropping a job releases its leases. Use the job's original cancellation token after source retirement. Source admission errors use `SQLError` with typed backup causes; later job errors use `BackupError`. The [repository contract](../internals/03-storage.md) describes root verification, retirement and independent incremental references.

Use `job.finish()` to run capture, verification and publication to completion. `OwnedBackupJob::begin` accepts an `Arc<LocalRepository>` when a host handle needs an independent lifetime. Its bounded operations and `finish` drive the same capture job.

## Restore a backup

`Engine::begin_restore(repository, backup, destination, options, control)` and `uqa_api::backup::begin_restore` open a full or incremental backup by its `BackupId`. Each incremental backup has a complete inventory and can be restored after its parent has been removed. The authorizing session needs superuser privileges. The returned job can outlive that session. Restore each backup with the release that created it. [Upgrading](10-upgrading.md#085)

Choose `RestoreDestination::Memory` for a memory image. For a persistent image, pass `RestoreDestination::Persistent { directory, target }` with a fresh destination and the matching provider and mapping. Configure the destination's compression and encryption on the target. The archive key belongs to the repository. `RestoreOptions::new(maximum_workspace_bytes, maximum_value_bytes)` sets positive limits for temporary storage and individual values. The `retained_bytes` option sets the allowance for the published Engine.

For a database that uses application-defined SQL functions, register its scalar, table or aggregate functions on an Engine and pass `options.with_registered_functions(&runtime)`. Restore uses those registrations to bind required stored calls and keeps them stable until the job publishes, fails or is dropped. Supply the registrations again when resuming a persistent restore in another process. The archive retains SQL references and available column descriptions. Function implementations stay in the application.

Stored views, materialized views, domain defaults and domain `CHECK` constraints can call an application function that shares its name with a builtin. Backups from memory, native SQLite, SQLite Key/Value and redb record which registrations those calls consulted at the snapshot. Restore requires the same registration kinds for those names, including an absent registration when a call fell back to a builtin. Table defaults and checks, routine argument defaults, SQL-standard routine bodies, trigger `WHEN` predicates, and rewrite-rule conditions and actions also retain the registrations they used. For example, if a column default used a registered scalar named `abs`, omitting that scalar causes restore to fail before publication. If the function was removed before capture, restore preserves the builtin fallback and a later application registration can take effect. A call originally bound to the builtin keeps using it. Capture and restore never invoke the callback. It first runs when the restored database uses it, for example on an insert that fires a trigger.

Use `options.with_analyzer_resources(resources)` to supply an `uqa_analysis::AnalyzerResources` owner with installed dictionaries and analyzer limits. A persistent image requests the dictionary by its recorded digest. Missing or mismatched content fails before installation. A memory image supplies its own dictionary data. The restored Engine shares the selected resources with its sessions. To reopen the persistent database later, use `Engine::from_persistent_provider_with_analyzer_resources(provider, resources)`. The analyzer and registered-function options can be combined.

Call `advance(maximum_object_bytes)` with a positive byte window until it returns `RestorePhase::Prepared`, then call `publish()` to obtain a writable `RestoredEngine`. During catalog validation the same argument selects up to 64 work steps per call. Pass `1` for a single step. Applications that need to yield during activation can call `advance_publication(maximum_steps)` from the prepared state until it returns `Some(RestoredEngine)`. On a persistent destination, the job installs the validated directory, then opens its catalog in the requested work windows. The restore ID resolves an interruption after installation. Repeated publication returns the same runtime and preserves intervening writes.

To abandon a pending job, call `cancel()`. On a persistent destination, cancellation removes the unpublished database files. Keep the job's `RestoreId` and use `resume_restore` or `cancel_restore` with the same destination after an interruption. An already published database retains its subsequent writes. Persistent cancellation and recovery of a prepared or completed operation can finish after removal of the archive. Memory jobs live in the process that owns them.

On native filesystem targets, memory, native SQLite, SQLite Key/Value and redb report `backup_capabilities().import == true` for full and standalone incremental restore. For a custom persistent provider, the Engine reports the import capability declared by that provider. The [Rust example](../../../crates/uqa-api/examples/backup.rs) captures a full backup and a child, verifies the child after removing the parent, then restores it and writes another row. From a repository checkout, run `cargo run --locked -p uqa-api --example backup`.

`RestoreJob::finish()` drives reading, validation and publication to completion. Use `OwnedRestoreJob::begin` or `OwnedRestoreJob::resume` for a job scheduled across host threads. It retains the repository and returns the same writable runtime as the borrowed job. [Native language APIs](08-bindings-and-extensions.md#native-backup-and-restore)

## Execute SQL

The central method is:

```rust
pub fn sql(
    &self,
    query: &str,
    params: &[SQLParam],
) -> Result<SQLResult, SQLError>
```

`SQLParam` accepts scalar values and also has explicit vector and tensor constructors. Positional placeholders are `$1`, `$2`, and so on.

`SQLParam::tensor_with_control(values, dimensions, control)` copies packed row-major float32 input into `SQLParam::TypedTensor(SQLTensor)`. The dimension is positive and the element count must be its multiple; all elements must be finite. Empty input retains the supplied dimension. The native `SQLTensor` exposes its packed values, dimension and row count, and observes the caller's memory allowance and both cancellation tokens. The existing nested `SQLParam::Tensor` constructor remains available. The current HTTP parameter protocol cannot retain a separately declared empty-tensor dimension, so the HTTP client rejects the new typed carrier before sending a request.

`SQLParam::uuid_with_control(bytes, control)` admits all sixteen network-order UUID octets and retains the canonical UUID value and descriptor. `SQLParam::packed_bits_with_control(bytes, bit_length, kind, control)` copies MSB-first BIT or VARBIT input, with `kind` selected by `uqa_sql::expr::bit_string::BitStringKind`; the byte count must exactly match the logical length, and unused low padding bits are discarded. These constructors return `Produced<SQLParam>`, retain allocations under the supplied allowance, observe both cancellation tokens and require no Engine or catalog lookup. Their values preserve SQL type identity when bound, and dropping the produced parameter releases its reservations.

`Engine::create_typed_parameter_with_control(type_name, text, control)` resolves a native SQL type declaration and returns a retained `Produced<SQLParam>`. `Some(text)` uses native explicit conversion from unknown text; `None` creates a typed NULL and still applies domain constraints. Type modifiers, catalog identities and session input settings are preserved. The operation shares the session's statement and transaction boundary, including routine effects during domain input, failure of an active frame and savepoint recovery. Reusing the admitted parameter does not rerun its input checks. The supplied `ProductionControl` retains output allocations and observes both cancellation tokens; dropping the produced parameter releases its reservations.

`Engine::create_array_parameter_with_control(type_name, dimensions, lower_bounds, elements, control)` and `Engine::create_record_parameter_with_control(type_name, fields, control)` construct retained structural parameters in the same native scope. SQL binds every supplied source identity before converting elements or fields and applies enclosing domain constraints after construction. Arrays take a declared array type, explicit shape and flat row-major elements; array-valued domains remain scalar children. Records accept a named composite/domain with its exact live field count, or the `record` pseudotype with retained anonymous field metadata. Both methods preserve the supplied production allowance and native transaction effects.


`Engine::create_range_parameter_with_control(type_name, bounds, control)` accepts `RangeParameterBounds::Empty` or lower/upper parameter references with inclusion flags. Absent bounds represent unboundedness. SQL resolves both source identities, converts endpoints and constructs the selected range before checking any enclosing domain. `Engine::create_multirange_parameter_with_control(type_name, members, control)` converts members to the associated range type, rejects NULL members, normalizes their union and applies an enclosing domain. Both return `Produced<SQLParam>` in the same statement scope and production allowance. Execution invokes selected catalog support; observation through `RangeComparisonValue::bounds`, `member_count` and `member_value_with_control` never repeats catalog input or canonical routines.

Each host execution resolves declared catalog parameter types in its current scope, including NULL and unused inputs. Renames preserve identity; a dropped type reports `XX000` with its original OID, including the outer array OID. This applies to SQL, cursors and host prepared arguments, and to empty SQL or transaction commands with supplied parameters. Failed transactions reject such parameterized requests with `25P02`; parameterless transaction recovery keeps its existing behavior. Type binding does not decode retained Datum bytes or change the lazy semantics of already-admitted procedural variables.

```rust
use uqa_core::Value;
use uqa_engine::{Engine, SQLParam};

let engine = Engine::new();
engine.sql(
    "CREATE TABLE items (id INTEGER PRIMARY KEY, embedding VECTOR(3))",
    &[],
)?;
engine.sql(
    "INSERT INTO items (id, embedding) VALUES ($1, $2)",
    &[
        SQLParam::scalar(Value::Int(1)),
        SQLParam::vector(vec![1.0, 0.0, 0.0]),
    ],
)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

`SQLResult` contains:

- `columns`: projected column labels in order
- `column_types`: SQL types in projection order, including empty results
- `row_schema`: optional native `RowSchema` containing ordered names, types, selected collations and nested record metadata; `row_schema()` borrows it, or reconstructs the names and types supplied by an external result source
- `rows`: compatibility rows represented as `BTreeMap<String, Value>`
- `value_at(row, column)`: positional access that distinguishes repeated labels
- `affected_rows`: the DML row count
- `command_tag`: optional PostgreSQL command completion text, such as `SELECT 2`, `INSERT 0 1`, or `CREATE TABLE`
- `kind`: `SQLResultKind::Command` or `Rows`, distinguishing commands from zero-column queries; clients without descriptor information use `Unknown`

When projected labels repeat, `SQLResult` retains the distinct final values in a positional carrier while keeping `rows` for existing named-map callers. Use `value_at`, a cursor, or the columnar path to address repeated labels by position. Native query and `RETURNING` results retain their output descriptor even when no rows are returned. SQL FETCH results share the retained descriptor across batches. For custom Rust result producers, use the existing row constructors or `from_schema_rows_with_positions` when a complete dense output descriptor is available; explicit struct literals must also supply the optional `row_schema` field.

`REGTYPE` results, including `pg_typeof`, use `Value::Int` for the catalog OID. Request `pg_typeof(expression)::text` for the visible type name, or use `sql::format_postgres_text(value, column_type, Some(&engine))` with the result's declared type. `sql::postgres_result_type` returns the PostgreSQL type OID, size, and modifier; scalar domain results expose their base type in a PostgreSQL client descriptor.

### Composite value metadata

Core's `RecordValue` stores positional values beside a shared immutable `RecordDescriptor` containing ordered names and an optional opaque type OID. `RowValue` similarly retains an optional `RowDescriptor` containing OIDs, type modifiers and collations. Cloning either carrier shares its descriptor while copying mutable values. Field order, duplicate names, SQL equality and tagged JSON remain unchanged; a present all-NULL or zero-field record remains distinct from `Value::Null`. SQL still owns type resolution, field interpretation and catalog-dependent validation.

Rust callers that previously relied on `RecordValue` dereferencing to `Vec<(String, Value)>` must use explicit access: `values()` and `values_mut()` address positional values; `descriptor().field_names()` borrows names; `iter()` yields `(&String, &Value)` and `iter_mut()` yields `(&String, &mut Value)`; `get(index)` returns the same borrowed pair. Names cannot be mutated through a shared descriptor. To change names or width, consume `into_parts()`, edit its owned pairs, and reconstruct with `RecordValue::from_parts(fields, type_oid)`. This owned conversion moves exclusive names and copies shared names. `new`, `from_parts`, `with_fields`, owned iteration and tagged serialization preserve their value semantics.

Producers that already own a shape can use `RecordValue::from_shared_parts(values, descriptor)` or `RowValue::typed_shared(values, descriptor)`. Both check width. Consuming `into_shared_parts()` retains descriptor sharing; `into_values()` discards metadata. Anonymous `RowValue::into_parts()` retains its owned-vector interface by copying field-type metadata. Controlled construction and cloning charge each value's logical metadata even when its allocation is shared; immutable sharing is not an exemption from memory admission.

### Enum labels in results

Enum results arrive as `Value::Enum`, which carries the type OID and an immutable label key rather than the label text, because a label can be renamed without rewriting stored values. `sql::format_postgres_text(value, column_type, Some(&engine))` renders the current label, including inside arrays and records. `Engine::render_enum_labels(&mut result)` replaces every enum value of a result by its label while keeping the declared column types, as a PostgreSQL client receives enum values; it reports an error if a value's type has since been dropped. `Engine::sql_batch_with_labels` runs a batch like `Engine::sql_batch` and renders each result before the next statement runs, so a later statement that drops the type cannot invalidate an earlier result. The Python, Node.js and browser bindings, the Arrow and Parquet `QueryBuilder` outputs, and arguments passed to registered host functions use these labels.

`sql::format_postgres_text(value, column_type, Some(&engine))` also reads the session's current `IntervalStyle`, including when a retained result is rendered after its statement returns. `TemporalValue::to_sql_string()` remains the canonical PostgreSQL-style carrier formatter; use the SQL formatter for session-dependent presentation.

```rust
let engine = uqa_engine::Engine::new();
engine.sql("CREATE TYPE mood AS ENUM ('sad', 'happy')", &[])?;
let mut result = engine.sql("SELECT 'happy'::mood AS m", &[])?;
engine.render_enum_labels(&mut result)?;
assert_eq!(result.value_at(0, 0), Some(&uqa_core::Value::Str("happy".into())));
# Ok::<(), uqa_engine::SQLError>(())
```

### Simple Query messages

`Engine::sql_simple_query(query, params, consume)` accepts a SQL message containing zero or more statements and a `FnMut(&SQLResult) -> Result<(), SQLError>` callback. It parses the complete message before executing any statement, then delivers results in statement order. An empty message delivers one empty result with no `command_tag`.

Statements outside explicit transaction blocks share an implicit transaction segment. Explicit transaction commands control the segment boundaries. The final result is delivered after its implicit transaction commits, so a deferred constraint failure prevents that final callback. Earlier callbacks may already have observed results when a later statement fails; those earlier results do not establish that the segment committed. An execution error stops the remaining statements, and a callback error rolls back an implicit segment that is still open. A final callback runs after commit and cannot undo that commit.

```rust
let engine = uqa_engine::Engine::new();
let mut tags = Vec::new();
engine.sql_simple_query("SELECT 1; SELECT 2", &[], |result| {
    tags.push(result.command_tag.clone());
    Ok(())
})?;
assert_eq!(tags, [Some("SELECT 1".into()), Some("SELECT 1".into())]);
# Ok::<(), uqa_engine::SQLError>(())
```

## Prepared statement handles

`Engine::prepare_statement(sql, declared_types)` prepares one native SQL statement or an empty input and returns a `PreparedStatement` identity for that session. Multiple commands are rejected with SQLSTATE `42601`. `declared_types` is a slice of SQL `ColumnType` declarations; an empty slice uses native inference. `describe_prepared_statement(&statement)` returns the inferred parameter types and optional positional result schema, preserving duplicate labels and empty query descriptors.

CALL preparation resolves procedure overloads, named/default arguments and parameter types, including parameters written in OUT positions. OUT and INOUT columns form the positional result descriptor. Describing a row-producing statement rechecks invalidated analysis and its fixed result shape without building an execution plan or increasing plan-use counters. Reanalysis uses the current session settings; a removed procedure or changed result shape reports its native error. A definition without row columns remains describable without catalog reanalysis.

`execute_prepared_statement(&statement, params)` requires the complete parameter list and returns an ordinary owned `SQLResult`. It uses native argument coercion, custom/generic plan selection, dependency invalidation and fixed result schemas for statements that undergo analysis. Preparation and execution enter the existing session statement boundary; prepared transaction commands retain their transaction-control behavior. Source text is available in `pg_prepared_statements`, with `from_sql = false` for these host-created entries.

The transaction owner covers syntax parsing, retained-identity lookup, parameter-count validation, analysis, binding and execution failures. A wrong host parameter count reports `08P01` and aborts the active transaction or savepoint, including for unused utility declarations. In an aborted transaction, empty input and transaction exits can be prepared, and definitions without a row descriptor can be described. Binding a transaction exit is allowed only with zero parameters; other execution and descriptions with row columns report `25P02`. A prepared COMMIT in a failed block completes as ROLLBACK. Recovery and parameter-count diagnostics preserve their native ordering.

Empty and comment-only inputs retain a native definition with no result descriptor. Execution returns no rows or command tag and does not establish a transaction snapshot. Explicit parameter declarations remain visible and must still receive values; an empty definition uses a generic plan even under `force_custom_plan`. Empty preparation and description are allowed in an aborted transaction, while execution reports `25P02` until rollback or savepoint recovery. Ordinary empty Simple Query messages retain their own no-command behavior.

Preparation of `SHOW`, `FETCH`, `MOVE` and SQL `EXECUTE` reads existing session metadata without executing the utility or selecting a query snapshot. `SHOW` describes its canonical text columns and rejects an unknown setting during preparation. `FETCH` copies the named portal's current descriptor; `MOVE` has none. SQL `EXECUTE` copies the referenced prepared definition's descriptor. A missing portal or referenced definition leaves the utility without a descriptor at preparation; execution resolves the named resource and reports a missing resource then.

These session utilities always use generic plans, including with unused declared parameters under `force_custom_plan`. Their original descriptions survive `DISCARD PLANS` and replacement of the referenced cursor or prepared definition. Execution uses that resource's current result shape, which can differ from the utility's retained description. Read the returned `SQLResult` metadata to interpret its rows.

SQL `EXECUTE saved($1)` does not bind `$1` from the host prepared handle's arguments; it reports `42P02` during execution even when the outer handle declares a parameter. Literal SQL `EXECUTE` arguments remain ordinary SQL expressions. Direct execution of the prepared handle binds its supplied values through the native host parameter interface.

`finalize_prepared_statement(&statement)` removes that definition. Prepared definitions survive transaction rollback; explicit finalization, SQL `DEALLOCATE` and `DISCARD ALL` invalidate the handle. A different session or a removed/replaced definition reports SQLSTATE `26000`; finalizing such a handle is harmless and never removes its replacement. Retained results and descriptors keep their native ownership after finalization. Dropping the identity alone does not finalize its session definition.

```rust
use uqa_engine::{Engine, SQLParam};
use uqa_core::Value;

let engine = Engine::new();
let statement = engine.prepare_statement("SELECT $1::integer AS answer", &[])?;
let result = engine.execute_prepared_statement(&statement, &[SQLParam::scalar(Value::Int(42))])?;
engine.finalize_prepared_statement(&statement);
assert_eq!(result.value_at(0, 0), Some(&Value::Int(42)));
# Ok::<(), uqa_engine::SQLError>(())
```

## Stream results

`Engine::sql_cursor` accepts one read query and returns a row cursor. The engine uses bounded spill when needed, and the read snapshot is committed before the cursor is returned. This makes the cursor suitable for large results without holding an open storage transaction for the consumer lifetime.

`Engine::sql_columnar` consumes result batches through a callback. It is the preferred path for column-oriented consumers and export code.

```mermaid
flowchart TD
    A[SQL text and parameters] --> B{Consumer shape}
    B -->|Materialized result| C[Engine::sql]
    B -->|Row stream| D[Engine::sql_cursor]
    B -->|Column batches| E[Engine::sql_columnar]
```

## COPY streams

`Engine::copy_from(statement, reader)` consumes a `COPY relation [(column, ...)] FROM STDIN` text, CSV or binary stream and returns the inserted row count. `Engine::copy_to(statement, writer)` emits `COPY relation [(column, ...)] TO STDOUT` or `COPY (query) TO STDOUT` and returns the emitted row count. COPY options are parsed with the PostgreSQL 18 grammar; the embedded stream endpoints implement text and CSV with `DELIMITER`, `NULL`, `HEADER`, `QUOTE`, `ESCAPE`, and UTF-8 `ENCODING`.

```rust
let engine = uqa_engine::Engine::new();
engine.sql(
    "CREATE TABLE events (id INTEGER, payload TEXT DEFAULT 'pending')",
    &[],
)?;
engine.copy_from(
    "COPY events (id) FROM STDIN",
    b"1\n2\n".as_slice(),
)?;
let mut output = Vec::new();
engine.copy_to(
    "COPY (SELECT id, payload FROM events ORDER BY id) TO STDOUT",
    &mut output,
)?;
assert_eq!(output, b"1\tpending\n2\tpending\n");
# Ok::<(), Box<dyn std::error::Error>>(())
```

With `FORMAT binary`, each projected column supplies its PostgreSQL binary codec. Input consumes the signature, flags, optional header extension and length-delimited fields. Output writes one header, the rows and a signed −1 trailer. A missing binary codec reports `42883`. Invalid framing reports `22P04`. Embedded type OIDs and binary representations must be compatible between the source and the destination. Use [backup](#capture-a-backup) and [restore](#restore-a-backup) to retain database definitions along with the data.

To filter a stream, put the condition after the options, as in `COPY events (id, payload) FROM STDIN WITH (FORMAT csv) WHERE id > 0`. The engine checks the condition before reading data. Each input row is converted and receives defaults for omitted columns before the condition runs. Only a true result proceeds to partition routing, triggers and insertion. False and NULL results count as excluded rows in COPY progress. A skipped row can consume an identity or sequence value. A malformed field fails the statement even when a different field would exclude the row. The condition cannot read generated columns or contain a subquery, aggregate, window function or set-returning function.

`COPY FROM` uses the ordinary INSERT path as one statement: declarative partition parents route each row after defaults, identity allocation, and stored generation; a direct partition validates every ancestor bound; ordinary inheritance writes only the named relation; and any format, conversion, or constraint error publishes no rows. Direct `COPY relation TO` reads only the named physical relation and omits generated columns, so a partitioned parent raises `42809`; use `COPY (SELECT ... FROM parent) TO STDOUT` to include descendants or put `ONLY` inside that query to exclude them. A generated column named in a direct COPY column list is `42P10`, duplicate and missing names are `42701` and `42703`, malformed row widths are `22P04`, invalid text conversion uses the target type's PostgreSQL SQLSTATE, and a COPY failure aborts the current explicit transaction.

For a `VECTOR(N)` target, `COPY FROM` accepts the JSON numeric array emitted by `COPY TO`. A `TENSOR(N)` accepts an array of those vectors. Each vector must have exactly `N` finite elements in the float32 range. CSV quoting and text escapes are decoded before this check, and fields assigned to text retain their original strings. The conversion preserves the stored values because each float32 is represented exactly in the float64 used for JSON output, and its round-trip decimal reads back to the same number. No change to the stored representation or to index construction is required.

```rust
use uqa_core::Value::{Float, List};

let engine = uqa_engine::Engine::new();
engine.sql("CREATE TABLE embeddings (v VECTOR(2), t TENSOR(2))", &[])?;
let csv = b"\"[1,2]\",\"[[0.5,0.25]]\"\n";
let count = engine.copy_from("COPY embeddings FROM STDIN WITH (FORMAT csv)", csv.as_slice())?;
assert_eq!(count, 1);

let result = engine.sql("SELECT v, t FROM embeddings", &[])?;
assert_eq!(result.value_at(0, 0), Some(&List(vec![Float(1.0), Float(2.0)])));
assert_eq!(result.value_at(0, 1), Some(&List(vec![List(vec![Float(0.5), Float(0.25)])])));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`COPY FROM` decodes each record as it arrives and buffers ordinary inserts in the statement transaction. Row triggers that run before insertion and volatile defaults that can read earlier rows cause individual inserts. Cancellation is checked before and after each source read, including EOF. A blocked reader must return before the engine can observe cancellation. Cancellation reports its native SQLSTATE, and a source error reports `58030`. Either rolls back all rows inserted by the statement.

COPY TO writes text, CSV and binary records incrementally without retaining a second, encoded copy of the result. Formatting scratch for the current field is admitted under `work_mem`; ordinary text fields are borrowed. Writes and escape scans check cancellation in bounded chunks, partial writes are completed, and sink errors report `58030`. COPY flushes the supplied writer before its implicit transaction commits; write, flush and cancellation errors roll back that statement or abort an existing explicit transaction. Already emitted bytes cannot be retracted. The caller retains ownership of the writer and closes it. SELECT output uses the existing bounded query spool, spilling under the query allowance and delivering one decoded batch at a time. Query evaluation completes before sink delivery, so concurrent source changes do not alter the exported rows. Command RETURNING and data-modifying CTE output use retained, byte-bounded row captures at their existing completion boundaries. A single indivisible value, the query plan, provider caches and algorithm-specific retrieval state remain outside the encoded-output bound; this API does not impose a process-wide RSS ceiling.

## Transactions and batches

The engine exposes explicit transaction primitives:

- `begin`, `commit`, and `rollback`
- `savepoint`, `release_savepoint`, and `rollback_to_savepoint`
- `transaction_failed` and `pending_transaction_completion` for failed or unresolved transaction state; `pending_commit` exposes only a physical write identity
- SQL forms such as `BEGIN`, `SAVEPOINT`, and `COMMIT`

`Engine::transaction` executes a Rust closure as one transaction. An error or panic from the closure rolls the transaction back; a successful closure attempts to commit it.

`Engine::execute_with_completion(|engine| operation)` returns `ExecutionOutcome { result, completion }` while retaining the operation's original return value or error. It holds the session statement gate and observes confirmed transaction publication and rollback during that operation; it does not start a transaction or repeat work. `ExecutionCompletion::Pending` identifies retained unresolved completion, and `InTransaction` identifies a remaining active or failed frame. Without a remaining frame, confirmed commit or rollback produces `Committed` or `RolledBack`; both kinds in one operation, unconfirmed cleanup, or exhausted observation counters produce `Unknown`. A failed operation with no completed transaction produces `None`, independently of earlier requests. Successful implicit evaluation, including a memory read without a physical transaction, produces `Committed`. These facts describe this session's boundaries: an explicit transaction can remain after an earlier segment committed, and sequence effects can survive rollback. No outcome authorizes automatic replay.

Versioned provider sessions retain uncertain completion. A commit or rollback whose durable result cannot be confirmed returns SQLSTATE `08007` and leaves `Engine::pending_transaction_completion()` set to `TransactionOutcomeId::Records` for a physical publication or `TransactionOutcomeId::Serializable` for logical SSI completion without a write receipt. `pending_commit()` continues to expose only a physical write identity; its absence does not establish that logical completion finished. Ordinary SQL, nested BEGIN and savepoint commands are blocked until the caller resolves the attempt with `commit`/`COMMIT` or requests whole-transaction rollback. `transaction_failed()` is false for an unresolved commit attempt and true for retained failed-transaction rollback; check `pending_transaction_completion()` before resuming work. SQL statements, SQL cursors and the direct document, retrieval and graph queries described below admit their SERIALIZABLE participant at the first data snapshot through the common storage session. The [completed implementation plan](../../plans/0008-concurrent-storage-transactions.md) records the transaction, provider and recovery acceptance released in 0.4.0.

Repeating COMMIT after an unresolved commit resolves the same evaluated storage batch and does not rerun the Rust callback, deferred triggers, held-cursor materialization or temporary-table COMMIT actions. If rollback discovers a matching committed receipt, Engine finishes that commit's session publication and returns `25000` explaining that rollback could not undo it. If a later COMMIT confirms a recorded abort, Engine restores the rolled-back session state and returns `25000` instead of a successful COMMIT.

If statement-error cleanup cannot finish storage rollback, Engine retains the transaction frame, selected caches and logical locks for later cleanup. An uncertain rollback retains its original completion identity and returns `08007`; a failure before any completion attempt keeps the transaction failed and blocks ordinary work with `25P02`. COMMIT on that failed transaction still requests rollback and cannot publish its private writes. COMMIT AND CHAIN or ROLLBACK AND CHAIN starts the next transaction only after the retained rollback finishes.

The same uncertain-outcome contract applies when a transaction callback returns an error or panics, deferred commit validation fails, or an implicit document/graph operation cannot finish rollback. Cleanup context preserves `08007`, including through storage error wrappers and `close()`. A scoped callback that reports an uncertain rollback leaves the original attempt for explicit completion resolution; dropping the scope does not silently retry it, even if the provider has become available again.

An unresolved result must not be treated as proof of rollback or a reason to replay application operations. Providers recover durable publication through their receipt and process-recovery protocol; session receipt resolution alone does not provide exactly-once application acknowledgement after process loss.

The transaction adapter preserves typed storage diagnostics: a rejected MVCC row or definition conflict reports `40001`, user or statement-timeout cancellation reports `57014`, lock timeout reports `55P03`, and memory exhaustion reports `53200`. Embedded SQL diagnostics, including constraint errors, retain their SQLSTATE; an unrelated provider error is not classified as a serialization failure. An indeterminate outer commit remains `08007` even when its underlying diagnostic describes a conflict. A rejected commit restores the session after storage rollback, preserves independently committed data, and does not replay application callbacks. If that rollback is indeterminate, `08007` includes both the rejected commit diagnostic and the rollback failure; completion remains pending, and a subsequent COMMIT still finishes rollback. Native SQLite, SQLite Key/Value and redb use the shared concurrent SQL transaction model; serialized custom providers retain their declared transaction model.

An error or panic while applying a direct mutation or document read inside an explicit transaction uses the same abort boundary as SQL: private data, index changes and logical write intents roll back to the active user savepoint or transaction frame. `transaction_failed()` remains true until recovery. `ROLLBACK TO SAVEPOINT` restores the usable savepoint while preserving earlier writes; COMMIT of an unrecovered failed frame performs rollback. The original error or panic is preserved when cleanup succeeds, and a cleanup failure reports both causes. Unless physical completion is unresolved (`08007`), an original SQL error retains its SQLSTATE, position, hint and batch-member index; cleanup diagnostics are appended to DETAIL and remain available through `SQLError::cleanup`. Catalog refresh also retains typed cancellation and memory diagnostics. Existing read dependencies remain retained according to the isolation contract.

`get_document(table, doc_id)`, `table_doc_ids(table)` and `document_count(table)` use the active transaction's selected data view and retain an AccessShare relation lock until transaction completion. A persistent session without an explicit transaction opens and completes one implicit read transaction using its default isolation, read-only and deferrable settings. A direct read inside a SQL callback shares that statement's snapshot. SERIALIZABLE observes absent document IDs and empty scans/counts as well as returned data; concurrent changes can therefore cause commit to report `40001`. An unknown table reports `42P01`, a read in a failed transaction reports `25P02`, and cancellation of deferrable admission reports `57014`. For example, after `begin()`, calling `get_document("items", id)` and then `commit()` keeps the read and its retained lock in that transaction. Internal execution adapters retain their caller's existing scope and keep query reads separate from current-row mutation checks. `document_count` counts documents retained by the table's text index; a row without indexed text fields contributes no indexed document.

For an exact index key, `term_doc_freq(table, field, term)` counts each matching document once. Use `query_term_doc_freqs(table, field, query)` to apply the field's current search analyzer and get a `Vec<(String, u64)>`. Entries follow analyzer order, including repetitions and terms with zero matches. A term that cannot be represented as a Unicode string returns an error. These reads use the same transaction view as `document_count`. Serializable transactions track reads of both present and absent terms in the selected field.

`get_vector(table, field, doc_id)` reads the first raw vector of a document. `get_document_vectors(table, field, doc_id)` reads every raw vector in ordinal order. An absent document or empty tensor gives `None` and an empty list respectively. Use document IDs from the engine. A primary key stored in a column can have a different value.

For exact cosine ranking over a subset, pass a `&uqa_core::DocSet` to `knn_search_filtered(table, field, query_vector, top_k, allowed)` or pass a slice of document IDs to `knn_search_filtered_by_ids`. The search reads only allowed documents, takes each document's best ordinal score and returns at most `top_k` distinct hits. The same rule applies to brute-force, IVF, HNSW and DiskANN indexes. Serializable transactions observe requested IDs including absent ones.

Use `vector_background_moments(table, field, query)` to describe all live vector ordinals in the selected snapshot. An empty field returns `None`. Otherwise `vector_count` counts each tensor element once, including zero vectors. The mean cosine is the dot product of the unit query and the maintained sum of unit vectors, divided by that count. Zero vectors contribute zero. Brute-force, IVF, HNSW and DiskANN all use this sum, so the mean takes work proportional to the dimension count regardless of corpus size. A serializable read observes the whole field.

Match `second_moment` on `uqa_storage::VectorSecondMoment`. A single vector or a zero query gives `Exact(mean_cosine²)`. With trained IVF cells, `IVFDirectional` estimates the population mean of squared cosines using the squared projections along each centroid and distributing the remaining energy equally among the perpendicular directions. A zero centroid distributes energy across all dimensions. The estimate stays between the squared mean and one. It reads one summary per centroid, independent of the probe count. Other cases give `Unavailable`.

Full and incremental backups carry the statistics for the selected generation. Opening a database created before these statistics existed reconstructs them once in the initial catalog transaction using its stored vectors and assignments.

Use `full_text_fields(table)` and `table_field_analyzer(table, field)` to inspect full-text registrations and bound analyzer names. Each entry in `vector_field_specs(table)` gives the field name, dimension count and physical `VectorIndexSpec`. Its `access_method()` identifies the method and `is_exact()` reports whether ordinary KNN guarantees exact selection. These lookups work before the first insert and after reopening a persistent database. To inspect edge types, select entries with `kind == uqa_graph::LabelKind::Edge` from `list_graph_labels(graph)`.

`has_table`, `table_columns`, `table_has_column`, `table_names`, `describe_table` and their `try_` aliases use the same first-query transaction boundary before metadata lookup. A first metadata query establishes the data snapshot used by subsequent REPEATABLE READ or SERIALIZABLE queries, including after savepoint undo. Implicit queries use the persistent session's defaults and complete before returning; nested callbacks retain their enclosing statement's view. Failed or unresolved transactions and cancelled admission retain their typed diagnostics through `StorageBackendError`. Metadata lookup preserves existing catalog visibility and does not manufacture a user-row read dependency. Internal execution and restoration adapters use their already selected scope.

Schema and namespace lookup/enumeration, current-schema resolution, index metadata, sequence listing/state snapshots, view lookup/enumeration, named and field analyzer lookup, `analyze_text`, foreign server/table lookup/enumeration, table constraint/default-expression queries, `load_model` and `deep_predict_features` enter this same boundary. Their `try_` aliases have the same transaction behavior. `SQLError` and `StorageBackendError` results retain typed transaction diagnostics; APIs returning `String` return the transaction diagnostic as text. Lookup or validation failure aborts the active transaction frame or savepoint, and unresolved completion rejects the query before catalog lookup. Backend-owned fixed readers keep their existing snapshot and completion owner.

`find_doc_id_by_field(table, field, value)` and `find_conflict(table, columns, values)` use the same transaction boundary, selected table view and retained AccessShare lock as document reads. Field lookup requires a stored field equal to the supplied value; conflict lookup treats a missing field as NULL and returns `None` for an empty or mismatched key. Those early results still honor transaction admission, failed-frame rejection and pending completion. With private changes, field lookup checks private matches first, then exact column-index candidates when their comparison is safe, or an evaluated scan otherwise; NULL candidates require a stored-field presence check. An unchanged view keeps the document store’s direct lookup and first-match stopping behavior. It retains its SERIALIZABLE relation observation for both indexed and scanned results. Conflict lookup selects the integer primary-key slot, the first answerable column index or an evaluated scan. SERIALIZABLE records the chosen row or index key, observes candidate rows used to check additional fields, and observes the relation for scans, including absent results. Private row changes mask their original documents and supply replacement matches. Internal mutation checks retain their current document/index view and reuse the enclosing statement.

`column_stats`, `try_column_stats`, `fts_index_stats` and standalone `optimised_tree_for` also enter the selected transaction before lookup or planning, including cached statistics and predicates that produce no operator tree. Column-statistics refresh retains the existing `ANALYZE` maintenance, read-only and rollback behavior. Full-text statistics read the selected table/index data and retain its relation identity and lock; enumeration on an attached reader uses that reader's table inventory. Internal SQL statistics and planner workers reuse their enclosing statement without entering another public query boundary.

Public text, profiled text, KNN, vector similarity, model-calibrated vector and hybrid search use this same boundary before planning or accessing analyzers and indexes. Their table binding retains an identity-checked AccessShare lock. `bayesian_params_for`, `calibration_report`, `deep_predict` and public `EngineDriver::execute_node` also enter the selected transaction before reading their inputs. Query-local Bayesian search and calibration reports read one snapshot. The explicit corpus accessor `bayesian_params_for` can estimate and persist a missing or stale field model in a writable transaction. In a read-only transaction that accessor computes the estimate without reserving a parameter writer. Explicit parameter saves and learning report `25006` in a read-only transaction. Parameter names retain the caller's original table spelling. Graph reads, graph/label/path-index lookup and listing, and `run_cypher` use the same session defaults and first-snapshot boundary. Errors returned by these operations abort an active frame or savepoint; owned implicit frames finish before results are returned. Nested calls retain their enclosing statement's view, and physical worker adapters use that existing scope.

`Engine::sql_batch` executes a slice of SQL statement and parameter pairs in one transaction. A statement failure requests rollback; an indeterminate completion follows the resolution contract above. `Engine::sql_batch_with_labels` has the same transaction contract and returns [enum labels](#enum-labels-in-results).

```rust
use uqa_core::Value;
use uqa_engine::SQLParam;

let first = [
    SQLParam::scalar(Value::Int(1)),
    SQLParam::scalar(Value::Int(100)),
];
let second = [
    SQLParam::scalar(Value::Int(2)),
    SQLParam::scalar(Value::Int(50)),
];
let statements = [
    ("INSERT INTO accounts (id, balance) VALUES ($1, $2)",
     &first[..]),
    ("INSERT INTO accounts (id, balance) VALUES ($1, $2)",
     &second[..]),
];
engine.sql_batch(&statements)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Do not issue concurrent statements through the same session while an explicit transaction is active. Create independent sessions instead.

## Sessions

`Engine::new_session()` creates a new SQL session over the same persistent provider. Each session has independent transaction state, session variables, prepared statements, statement caches, and cancellation tokens. Durable rows, catalog objects, indexes, graph data, and runtime UDF registries are shared.

`Engine::current_epochs()` returns an `EpochSnapshot` of the published `table_data`, `table_catalog` and `catalog_registry` counters shared by sibling sessions. Reading the counters opens no SQL statement and requires no notification listener. A session can see a change in a counter while its open transaction still reads an earlier snapshot. Counters are independent invalidation signals within one engine group. They do not serve as transaction IDs or persistent versions across restarts.

`Engine::new_session_for_user(user)` opens an independent session for a role authenticated by the embedding host. It verifies that the role exists, has `LOGIN`, and has database `CONNECT`, then sets both `session_user` and `current_user` to that role. The host owns credential verification and connection limits. The session runs the database's enabled login handlers before returning to the host.

A connection manager can open a `ClientSessionSource` for a database file or persistent provider. Starting the listener starts database services. Each incoming connection calls `prepare_login(user, database, connection, parameters)` after authenticating the client. The engine validates the requested database and role before reading the client parameters. The returned `ClientLogin` supplies the backend process ID, cancellation token and initial settings. Call `finish()` to run login handlers and obtain the engine. On rejection, `ClientLoginError` contains the SQL error and preceding notices.

`Engine::from_persistent_provider_with_options(provider, resources, parameters)` applies startup parameters to the first session when opening an existing database. For example, passing `&[("event_triggers", "off")]` lets the bootstrap role open a database to repair a login handler.

Session creation requires a persistent backend that can return an independent, transaction-affine catalog/data pair. Engine retains an explicit provider or adapts the backend's session factory when constructed through `from_persistent_backends`.

When the parent has a stable committed catalog and no private transaction or temporary namespace, a new session shares immutable schema, constraint, and durable-registry allocations instead of reloading and decoding them. Each session retains its own mutable catalog owners and physical storage handles; a mutation detaches the affected catalog value. A parent with private state, a changed storage generation, or a provider without a usable commit monitor requires a load from the new session's committed storage view. Statement catalog snapshots also share these immutable values.

Persistent engines maintain statistics in a separate database-level worker session. The worker collects missing estimates and refreshes an empty sample after the first insert unless the table specifies its own threshold. It refreshes a nonempty sample when the recorded number of committed changes exceeds the default threshold of `50 + analyzed_row_count / 10` or the [threshold configured for that table](../sql/02-ddl.md#automatic-analysis-and-column-statistics). Pending changes do not expire. The worker checks the storage change version approximately once per second. After a successful pass over an unchanged committed version, it skips table enumeration until that version changes. Providers without a usable change version retain ordinary checks. Opening another session, committing statistics changes and changing DiskANN policy retain the worker without sending redundant wake signals; the final client still interrupts its wait and joins it before returning. Updates are sampled from at most 4,096 hierarchy rows, project scalar columns, and do not hydrate opaque media/vector/JSON payloads. Existing statistics remain available until replacement. Pending changes survive reopen and follow transaction/savepoint rollback. `Engine::automatic_statistics_status()` reports worker activity, completed refreshes, and the last failure; failures retain pending work for retry. `Engine::column_stats(table)` returns current cached statistics, including sampled scalar statistics, and refreshes dirty statistics through the same transaction boundary as `ANALYZE`, including its read-only and rollback behavior. Explicit `ANALYZE` or `Engine::run_analyze` forces full collection regardless of cached statistics. Full collection pages retained snapshots and externally sorts eligible observations using the session workspace allowance; it retains exact distinct/NULL counts, histogram boundaries and most-common-value frequencies without keeping the complete value population in memory. Collected column statistics remain private until the transaction commits and revert on transaction or savepoint rollback, including in a read-only SQL transaction. Clean statistics are reused after reopen, and persistent SQL query planning never invokes this synchronous maintenance API. Memory-only engines collect missing statistics during query planning and refresh them lazily under the same change threshold. `Engine::column_stats` refreshes dirty statistics on request.

Persistent DiskANN indexes use the database maintenance worker to prune covered or committed-obsolete changes and rebuild their immutable graph. Each census or pruning page examines at most 64 keys from a fixed discovery snapshot. A rebuild consumes the exact canonical/catalog capture used for its census; later commits stay in the change path and older readers retain their original views. The worker uses independent provider transactions, the original memory/cancellation controls and its shared encrypted-temporary allowance. Successful pending steps continue without waiting a second between pages; idle and failed work retain the approximate one-second polling interval. One admitted build can span multiple physical staging batches and remains cancellable within Storage.

`DiskANNRebuildPolicy::default()` triggers reconstruction at 1,024 current uncovered documents or 64 MiB of logical raw vector bytes. Empty replacements count as documents; raw bytes are not compressed-file usage, journal size or reclaimed MVCC history. `DiskANNRebuildPolicy::new(documents, vector_bytes)` requires two positive thresholds. `Engine::diskann_rebuild_policy()` reads the policy and `Engine::set_diskann_rebuild_policy(policy)` changes it for this process's sessions sharing the database maintenance coordinator. The setting is not persisted. Admitted work keeps its original policy; a change also revisits pending changes on an otherwise unchanged database. These soft triggers do not increase memory or temporary limits or impose a write quota.

`Engine::automatic_diskann_maintenance_status()` returns `DiskANNMaintenanceStatus`. `completed_passes`, `examined` and `removed` retain their journal-pruning meanings. `completed_censuses` and `last_census` report complete captured change counts and their original generation; that generation is not the newly built head. `completed_rebuilds` advances only after confirmed publication. `phase` identifies counting, pruning, rebuilding or completion; `pending_completion` and `last_error` retain unresolved outcome/failure visibility. Commit retry resolves the original evaluated build without reconstructing it. The final Engine client releases the worker and its retained resources. See [automatic reconstruction](../../design/diskann-maintenance-capture.md#automatic-reconstruction) and the [journal contract](../../design/diskann-journal-pruning.md#automatic-finite-passes).

## Publish server configuration

Construct a snapshot with `ServerConfiguration::from_files(&installation, &files)` and publish it with `engine.set_server_configuration(snapshot)`.

Pass a `ServerInstallation` with the host's installation paths and a `ServerConfigurationFiles` with any of the `settings`, `overrides`, `hba` and `ident` roots. Register file contents with `insert` and empty include directories with `add_directory`. Includes resolve relative to the referring file within the supplied snapshot.

`from_files` returns `std::io::Result<ServerConfiguration>`. The setter returns `()`. Read the published records through the [configuration views](../sql/08-transactions-and-routines.md#inspecting-server-configuration).

Sessions created from the same engine share the new snapshot. Each scan retains the snapshot it opened. Publish a new snapshot when files change. The engine never opens these paths or reloads its session settings from them.

Full and incremental backups retain stored views and access grants. The restored engine reads the destination host's build metadata and file snapshot. Source configuration files and secrets stay with the source host.

A missing root returns an I/O error during construction. The views report errors within supplied files in their `error` columns.

```rust
use uqa_engine::{Engine, ServerConfiguration, ServerConfigurationFiles, ServerInstallation};

let db = Engine::new();
let mut files = ServerConfigurationFiles::default();
files.settings = Some("config/server.conf".into());
files.insert("config/server.conf", "include 'memory.conf'\n");
files.insert("config/memory.conf", "work_mem = '8MB'\n");
let snapshot = ServerConfiguration::from_files(&ServerInstallation::default(), &files)?;
db.set_server_configuration(snapshot);
let result = db.sql("SELECT setting FROM pg_file_settings WHERE applied", &[])?;
assert_eq!(result.rows.len(), 1);
```

## Receive SQL notifications

Execute `LISTEN`, `UNLISTEN`, `NOTIFY`, and `pg_notify` through `Engine::sql`. `Engine::poll_sql_notifications()` imports committed messages without draining them, `Engine::wait_for_sql_notifications(timeout)` waits for availability, and `Engine::take_sql_notifications()` drains them as `SQLNotification { process_id, channel, payload }`, where `process_id` matches the sending session's `Engine::backend_process_id()` and SQL `pg_backend_pid()`. Sessions made with `new_session()` and independently opened engines share one bounded database-scoped queue while retaining independent subscriptions, cursors, and drained messages; on native file-backed databases the same queue also coordinates independent OS processes.

```rust
let directory = tempfile::tempdir()?;
let root = uqa_engine::Engine::open(&directory.path().join("notifications.db"))?;
let listener = root.new_session()?;
let sender = root.new_session()?;
listener.sql("LISTEN jobs", &[])?;
sender.sql("NOTIFY jobs, 'ready'", &[])?;
assert!(listener.wait_for_sql_notifications(std::time::Duration::from_secs(1))?);
let messages = listener.take_sql_notifications();
assert_eq!(messages[0].channel, "jobs");
assert_eq!(messages[0].payload, "ready");
assert_eq!(messages[0].process_id, sender.backend_process_id());
# Ok::<(), Box<dyn std::error::Error>>(())
```

Subscription changes and outgoing messages take effect at outer commit, rollback and savepoint rollback discard their transactional changes, and identical channel-and-payload pairs are delivered once per transaction. Polling, waiting, or draining while the listener has an open transaction returns no messages and leaves them queued until the transaction ends. SQL exposes committed channels through `pg_listening_channels()` and queue occupancy through `pg_notification_queue_usage()`. Native file-backed coordination uses an explicitly versioned sidecar for the queue, database-wide backend-process identifier allocation, and listener-liveness leases; opaque identities and targets without native process support remain process-local. An embedding server must drain messages and encode the existing `uqa-pg-wire::NotificationResponse` itself because the engine does not own its client connection.

`open_encrypted`, encrypted `open_auto`, and compressed-encrypted constructors accept the database credential and protect notification payloads and channels with a key specific to the notification file. SQLite provider and backend factories preserve that protection for independently opened engines and new sessions. An existing plaintext sidecar or a mismatched sidecar key causes open to fail; it is never silently overwritten or opened without encryption. Custom encrypted file providers must implement `auxiliary_encryption_key` on their provider and backend. See [auxiliary storage encryption](../internals/03-storage.md#encryption-and-compression) for ownership and upgrade boundaries.

### Notification policy for stateless SQL hosts

UQA Engine 0.8.5 provides `Engine::require_notification_subscriptions() -> Result<(), SQLError>`. A host serving SQL without a retained notification session must call it before executing requests. It rejects SQL `LISTEN` and `UNLISTEN` with `SQLError::NotificationRequiresSubscription`: `code()` returns `Some("NOTIFICATION_REQUIRES_SUBSCRIPTION")` and `sqlstate()` returns `Some("0A000")`. `NOTIFY`, `pg_notify` and independently owned subscription handles remain available.

Configuration requires an idle session with no SQL transaction or committed SQL listener; otherwise it returns SQLSTATE `55000`. Successful configuration is irreversible for that session and repeated calls are harmless. Rollback, `DISCARD`, nested execution and cached/prepared plans retain the restriction. Subsequently created sibling sessions inherit it; existing peers retain their own policy. Ordinary Engine sessions keep their PostgreSQL notification behavior by default.

Direct `LISTEN`/`UNLISTEN` in one SQL message or anywhere in `sql_batch` are rejected before that batch executes or emits results. Commands reached through routines, triggers or dynamic SQL are rejected at execution and retain normal rollback and exception-handler behavior. Comments, strings, notification payloads and unevaluated function definitions are not treated as commands. The [preservation argument](../../design/stateless-notification-policy.md) states these boundaries. The HTTP server adapter and wire error mapping remain tracked separately in the [implementation ledger](../../plans/0015-sql-notifications-and-sse.md).

```rust
let session = uqa_engine::Engine::new();
session.require_notification_subscriptions()?;
let error = session.sql("LISTEN jobs", &[]).unwrap_err();
assert_eq!(error.code(), Some("NOTIFICATION_REQUIRES_SUBSCRIPTION"));
session.sql("NOTIFY jobs, 'ready'", &[])?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Bounded notifications on one SQL session

`Engine::configure_sql_notifications(SQLNotificationOptions)` opts the current session into bounded `LISTEN` delivery before any transaction, channel registration or queued message exists. All four options are positive: `max_channels`, `max_queued_notifications`, `max_queued_bytes` and `max_registry_entries_per_poll`. Configuration is immutable and does not register an independent listener or change the session's backend process ID. Bytes include queue capacity, string capacity and native prepared-delivery overlap.

Use `Engine::try_take_sql_notifications() -> Result<Vec<SQLNotification>, SQLError>` for this adapter. It synchronizes the original provider, atomically drains committed messages and preserves a terminal queue or source failure on every subsequent read. A count or byte overflow closes delivery explicitly; the adapter must close the SQL session rather than silently reconnect, replay a transaction or call an empty result success. `LISTEN`, `UNLISTEN`, publisher deduplication, transaction deferral and savepoint rollback retain their existing semantics. The channel ceiling is checked before commit and rejects the attempted channel change with SQLSTATE `54000`. The historical unchecked `take_sql_notifications` cannot express terminal failures and is intended for the default unbounded adapter. See the [preservation proof](../../design/bounded-sql-session-notifications.md).

`Engine::try_take_sql_notification_with(prepare)` receives one event from a configured bounded session inbox as `NotificationReceive<T>`. It preserves transaction deferral and synchronizes the original provider before reception. The callback admits adapter-owned storage before dequeue under the same constraints as the independent listener's `poll_with` below; rejection leaves the message and sequence intact. Each inbox has an opaque epoch and exact `u64` sequence beginning at one. An unconfigured inbox returns `NotificationFailureKind::InvalidRequest`; retained source/overflow errors keep their original native category and optional private cause. Choose either the single-event receiver or whole-queue drain for an adapter; the whole-queue drain does not expose or advance delivery sequences.

### Independent owned listeners

UQA Engine 0.8.5 provides `Engine::subscribe_notifications(&[&str], NotificationSubscriptionOptions) -> Result<NotificationSubscription, NotificationSubscriptionError>`. The returned handle is ready for all requested channels and remains independent of the caller's transaction and low-level SQL listener. It uses the original memory database or retained persistent provider, including encryption, and retains the effective role incarnation selected at registration. It neither creates a new SQL session nor reconnects through HTTP. Channels must be unique, nonempty, NUL-free exact UTF-8 strings of at most 63 bytes; invalid input fails before registering any channel.

Every option is required and positive: `max_active_subscriptions`, `max_channels`, `max_queued_notifications`, `max_queued_bytes` and `max_registry_entries_per_poll`. Pending registrations and retained handles share the active-subscription allowance on the same hub and must satisfy every retained permit's ceiling. Admission rejects capacity or concurrent admission-metadata contention before entering another wait; a failed registration releases its permit, while a ready handle retains it until cleanup releases its resources. Queue bytes include retained string and queue capacity, private prepared deliveries and buffer replacement overlap. Original provider caches, fixed listener/channel/admission state and values already returned to the application remain separate resources. These options have no deployment defaults; the small example below supplies limits for its two-message fixture.

`subscribe_notifications_with_cancellation(channels, options, &CancellationToken)` additionally accepts an independent registration signal. Cancellation interrupts Engine gate waits and native registry lock/statement/commit waits and returns the stable `Cancelled` failure category without partially registering channels. Successful registration may win a simultaneous cancellation race. After readiness this token does not close the handle; use its explicit close/drop lifecycle. The caller's SQL cancellation and transaction remain independent. Operating-system file opening or provider construction already in progress remains synchronous, so this API does not promise an end-to-end registration or cleanup deadline.

Runtime adapters reserve admission before submitting work with `reserve_notification_subscription(options, &CancellationToken) -> Result<NotificationSubscriptionPermit, NotificationSubscriptionError>`. This operation uses the original shared allowance without waiting on Engine or provider gates. The opaque permit fixes all five options and is consumed once by `subscribe_notifications_with_permit(channels, permit, &CancellationToken)`, which performs the same native registration without acquiring another slot. A different hub rejects the permit with `InvalidRequest`; the permit is not an authorization grant. Retain the original Engine separately while work is pending. Dropping an unused permit releases only capacity metadata and performs no provider I/O; successful registration transfers the same permit through the listener's completed cleanup. An adapter must reserve this capacity before placing registration in its runtime queue; this Rust interface does not establish a particular language adapter.

`poll()` returns `Poll::Pending`, `Poll::Ready(Some(NotificationEvent))` or `Poll::Ready(None)` after closure without a retained failure. `wait(Duration)` returns `NotificationWait::Event`, `TimedOut` or `Closed`; a receive timeout does not unsubscribe. `next_event().await` returns `Some(NotificationEvent)` or `None` on closure without blocking a thread or requiring a particular async runtime. All three preserve a retained terminal error, including after cleanup. Serialize consumption of a handle; a second pending asynchronous receive returns `InvalidRequest`. Dropping a pending receive releases its single wake slot without consuming an event or unsubscribing. Embedded events use a fresh `NotificationIdentity.epoch`, no HTTP request ID and contiguous exact `u64` sequences beginning at one. The original notification retains its channel, payload and sender process ID.

`poll_with(prepare)` and `wait_with(timeout, prepare)` return `NotificationReceive<T>::Event { event, admitted }`, `TimedOut` or `Closed`. Their `FnOnce(&SQLNotification) -> Result<T, E>` callback runs at most once, while the inbox lock protects the next event; `E` must convert `NotificationSubscriptionError`. Use it only to reserve the receiving adapter's storage. It must not reenter Engine or the subscription, block on unrelated work, or invoke host callbacks. A rejected or unwound admission leaves the original payload, queue order and next sequence untouched. The callback is not called for an empty, closed or terminally failed inbox. Successful admission transfers the original notification with its exact sequence alongside `T`; ordinary poll, blocking wait and async receive retain their existing behavior.

`close()` is idempotent and wakes blocked receivers; concurrent close calls wait for the same retained-resource cleanup, and dropping the handle closes it. `is_closed()` reports delivery closure, which can precede completed provider cleanup. `stop_delivery()` supplies only the non-I/O wake/closure signal for runtime adapters; registration and admission remain retained until the adapter calls and joins `close()` outside its event-loop worker. The last external owner cancels and joins shared recovery before releasing its provider; other Engine or subscription owners keep recovery alive. Close all retained handles before replacing a database file. Registration and close can perform native I/O; asynchronous runtime adapters must schedule that work outside their event-loop worker. The [cleanup argument](../../design/owned-notification-listeners.md#cleanup-completion-and-recovery-shutdown) states the completion boundary and remaining native-I/O limits.

An independent handle's close releases its local listener and native liveness lease without acquiring the shared notification-registry writer. Other processes observe retirement through their existing lease checks. Registration, publication, queue-usage and recovery operations reap the obsolete registry metadata before using live-listener cursors. Closing one handle preserves other listeners and their shared recovery task; the last retained owner joins that task before returning.

Count or byte overflow terminates the affected receiver with `NotificationFailureKind::Backpressure`. Source failures and sequence exhaustion also remain visible to every subsequent poll; another receiver cannot consume that error. `NotificationSubscriptionError::kind()` and `code()` expose closed content-free diagnostics, while `original_error()` explicitly inspects any private local cause. A terminal error does not imply replay. The application must create another subscription explicitly after handling loss of continuity.

```rust
use std::time::Duration;
use uqa_core::notifications::NotificationEvent;
use uqa_engine::{Engine, NotificationSubscriptionOptions, NotificationWait};

let engine = Engine::new();
let subscription = engine.subscribe_notifications(&["jobs", "results"], NotificationSubscriptionOptions {
    max_active_subscriptions: 1,
    max_channels: 2,
    max_queued_notifications: 2,
    max_queued_bytes: 4_096,
    max_registry_entries_per_poll: 2,
})?;
engine.sql("BEGIN; NOTIFY jobs, 'ready'; NOTIFY results, 'done'; COMMIT", &[])?;
for (expected_sequence, expected_channel) in [(1, "jobs"), (2, "results")] {
    let NotificationWait::Event(NotificationEvent::Notification { sequence, notification, .. }) = subscription.wait(Duration::from_secs(1))? else {
        panic!("expected committed notification");
    };
    assert_eq!(sequence, expected_sequence);
    assert_eq!(notification.channel, expected_channel);
}
subscription.close();
# Ok::<(), Box<dyn std::error::Error>>(())
```

The [ownership and preservation argument](../../design/owned-notification-listeners.md) describes cursor publication, queue/admission limits, controlled registration and final-owner cleanup. The [implementation ledger](../../plans/0015-sql-notifications-and-sse.md) tracks remaining startup/cleanup bounds, complete resource qualification and HTTP/language adapters; this Rust API does not imply those interfaces are available.

## Document and retrieval APIs

The API also exposes typed operations that bypass SQL text:

- Table and field setup: `create_default_table`, `create_vector_field`
- Documents: `add_document`, `add_document_with_vectors`, `get_document`, `delete_document`, `document_count`
- Vectors: `add_vector`, `knn_search`, `vector_similarity_search`
- Text: `search`, `search_profiled`
- Hybrid search uses `hybrid_search` for exact single-prior log-odds fusion and `robust_hybrid_search` for positive-evidence pooling. Both have a `_with_count` variant that accepts the expected relevant document count for the lexical query.
- Calibration: Bayesian parameter fitting and calibration reports

SQL and typed operations use the same durable state and indexes. Applications can mix them, but a single transaction boundary should use one clear ownership path.

Direct document insertion, replacement, field updates and deletion register changed persistent row identities with the active SERIALIZABLE transaction, independently of text, value or vector index changes. Field updates, patches and deletion observe their selected persistent row before fetching it, including an absent row. An absent target registers a point read without registering a row write, so it participates in serialization conflicts even when no document changes. Statement and savepoint rollback discard write intents together with the private changes; read observations and dependencies already established with other transactions remain. Whole-transaction rollback releases that transaction's read observations too.

## Query calibration and evidence pooling

`uqa_scoring::query_calibration::fit_query_scores` takes the raw lexical scores, population size, expected relevance count and `QueryCalibrationOptions`. Pass one score per matching document. An omitted document contributes the same mass as an explicit zero. The default `FullMatched` unit is the population standard deviation of positive scores. `UpperHalf` uses the highest half, rounding its size up. `UpperHalfAndPopulation` takes the larger of that deviation and the deviation across the collection including zeros. A flat upper half falls back to the matched scale when the selected unit is zero. A constant positive match supplies its own unit.

`TailExcess { k }` uses the mean excess of the best `k - 1` observations above the score at rank `k`. A tied tail with zero excess cannot determine a slope. For dense cosine scores use `fit_tail_unit_vector_scores` with the complete score population. Negative and zero similarities participate in the fit. The slope is `vartheta` divided by the mean excess.

For an interior solution, `QueryCalibrationResult::Ok` carries a model with posterior `omega_col * sigmoid(alpha * score - c_q)`. The ceiling lies in (0, 1]. The offset sets the sum of the posteriors to the expected count. The evidence is the posterior log odds minus the log odds of the population prevalence. It crosses zero at `beta`, and a lexical nonmatch contributes `e_null`. The model reports the sum of latent Bernoulli variances and the offset derivatives with respect to the count and log slope. The `eps_v` floor stabilizes derivative denominators and leaves the fitted probabilities unchanged. Match `EmptyScope`, `ZeroCount`, `InfeasibleCount` and `SingletonExact` explicitly when the data do not define a finite interior fit.

`uqa_fusion::EvidencePool` returns a signed log likelihood ratio for conditionally independent evidence and for the two Gaussian models. Use `equicorrelated_gaussian` for equal conditional standard deviations and a common correlation. For unequal strengths, `gaussian_precision` takes the conditional standard deviations and the inverse correlation matrix in channel order. It checks symmetry, positive definiteness and the unit diagonal of the inverse. The `empirical_correlation` adjustment labels its output `PooledEvidence::Empirical`.

`uqa_operators::PooledEvidenceOperator` combines the ordered union of candidate documents. Select the score domain for each channel. A missing probability or signed logit is neutral. A missing calibrated lexical score contributes the fitted evidence at zero. `FusionCalibration::Prior` adds one prior. `FusionCalibration::Count` fits the intercept over the complete union before applying `top_k`. Selection uses log odds before conversion to probabilities, so rounding two strong posteriors to one cannot change which document enters the result. A zero count gives every document probability zero and breaks ties by ascending document ID. The same intercept fit is available through `uqa_fusion::fit_post_fusion_count` for slices of pooled logits.

## Fixed-model DiskANN calibration

`Engine::diskann_calibration_target(table, field, embedding_model_id, embedding_model_version, candidate_k)` returns a `uqa_scoring::VectorCalibrationTarget` for the actual selected DiskANN index. Table and field are direct-API names; the two embedding identifiers must be nonempty and remain the application's identity contract. `candidate_k` must be positive. The target includes resolved table/field names, dimensions, index kind, requested document count and opaque corpus/index versions verified by Storage.

Use that target when fitting a reusable model, then pass the same model and target to `calibrated_vector_search_with_model`. Execution retains one index snapshot, checks its actual canonical view and physical generation, and searches that same snapshot. Changed vector data, private writes, recreation, rebuilds and changed search settings invalidate an incompatible target. Unrelated table or model-catalog writes do not change the vector version. Rollback and retained readers use their selected earlier versions. Unknown metadata and mismatches are errors; they never trigger model refitting or select SQL's query-pool estimator.

The following assumes `docs.embedding` already has a two-dimensional DiskANN index. Its transform is a numerical fixture; applications supply independently fitted parameters and the corresponding fit sample count.

```rust
use uqa_scoring::{VectorCalibrationModel, VectorCalibrationProvenance, VectorProbabilityTransform};

let target = engine.diskann_calibration_target("docs", "embedding", "fixture", "1", 3)?;
let model = VectorCalibrationModel::new(
    VectorProbabilityTransform::new(0.0, 1.0, 1.0, 0.5)?,
    VectorCalibrationProvenance {
        model_version: "fixed-fixture".into(),
        target: target.clone(),
        fit_sample_count: 100,
    },
)?;
let rows = engine.calibrated_vector_search_with_model(
    "docs", "embedding", [1.0, 0.0], &model, &target,
)?;
```

The target lookup enters the ordinary direct-table read transaction and retains its relation lock, but does not execute KNN or register a serializable vector predicate. The actual model search retains normal vector read observations. Private target versions belong to the original view/process, and restored storage history can invalidate a previous target. Other index methods retain their existing caller-controlled version contract. Saving a model does not automatically apply it to `calibrated_vector_match` or hybrid SQL. See the [identity and preservation argument](../../design/diskann-calibration-identity.md).

## Analyzer APIs

Persistent custom analyzers are managed with `register_named_analyzer`, `list_named_analyzers`, `set_table_field_analyzer`, `table_field_analyzer`, `get_table_analyzer`, and `drop_named_analyzer`. Compatibility aliases use the shorter create, set, and drop names. An index-time or both-phase assignment rebuilds current postings; a search-only assignment changes query analysis without a rebuild.

The `uqa-analysis` crate exposes `Analyzer`, `CharFilter`, `Tokenizer`, and `TokenFilter` for constructing and previewing pipelines directly. Its process-global registry is not a replacement for engine catalog persistence. See [Text analyzer pipelines](06-text-analyzers.md) for JSON tags, component behavior, phase resolution, SQL examples, synonyms, and failure rules.

## Graph APIs

Named graph methods cover graph creation, deletion, listing, vertex and edge mutation, Cypher execution, traversal, and path indexes. SQL can address the same graph state through `cypher`, `rpq`, and `graph_*` functions. See [Graphs](07-graphs.md).

## Runtime extensions

Foreign source handlers require the optional `fdw` feature; `duckdb` additionally enables native DuckDB. Default builds retain SQL foreign-table DDL, listing and the `foreign_server_definition` / `foreign_table_definition` metadata accessors. The handler projection APIs `foreign_server`, `foreign_table` and `load_memory_foreign_table` require `fdw`. See the [binding and feature contract](08-bindings-and-extensions.md#foreign-data-wrappers).

Register scalar, table, and aggregate functions with:

- `register_scalar_function` and `register_scalar_function_with_options`
- `register_table_function` and `register_table_function_with_options`
- `register_aggregate_function` and `register_aggregate_function_with_options`

Default options are conservative: a function is `VOLATILE` and may mutate. Use `SQLFunctionOptions::read_only(volatility)` only when the callback is truly read-only. A callback that mutates state must remain `VOLATILE`.

Aggregate registration accepts `SQLAggregateFactory`, whose `try_create_state` returns `Result<Box<dyn SQLAggregateState>, SQLError>`. Existing `SQLAggregateFunction` implementations and infallible factory closures remain accepted through a blanket adapter. Creation failures retain their diagnostics and enter the invoking statement's ordinary transaction failure path, including empty global groups; empty grouped or window inputs create no state. See the [Execution lifecycle contract](../internals/08-extension-points.md#runtime-sql-functions).

Aggregate states may implement `SQLAggregateState::close` for fallible host resource release. Execution calls it once per created state before the statement completes, including when input, evaluation or another callback fails. Cleanup failure aborts the statement through its normal transaction boundary; an earlier error retains its SQLSTATE and includes the cleanup diagnostics. `finish` remains a repeatable value read, which window frames require. States that only need ordinary Rust destruction can keep the default successful `close`.

Streaming table callbacks with fallible cleanup implement `SQLRowSource<Vec<Value>>` and return `SQLTableFunctionStream::from_source(columns, source)`. `next_row` returns `Result<Option<Vec<Value>>, SQLError>`; `close` returns `Result<(), SQLError>` and releases resources even on failure. Execution closes the scan on EOF, row failure and explicit early stop. Cleanup failure reaches the statement's transaction boundary; if row evaluation also failed, its SQLSTATE and primary message remain intact and DETAIL includes the cleanup diagnostic. Ordinary iterator callbacks retain `SQLTableFunctionStream::new`. The stream's public `rows` field now holds `SQLRowStream`, whose `map_rows` preserves fallible cleanup and whose explicit `close` reports early-release errors. See the [stream ownership contract](../internals/08-extension-points.md#function-safety).

`SQLTableFunction::output_columns` may return an immutable, nonempty ordered slice of column names. SQL binds these names without calling the function; empty inputs and `LIMIT 0` retain their descriptors and do not create a scan. Each call must return the declared columns in order; an empty declaration or a mismatched result reports `42804`, and a mismatched source is closed. The default `None` keeps runtime-described output. A correlated runtime-described source obtains its descriptor from its first actual outer row and retains that invocation for execution; subsequent calls must keep that descriptor. An empty outer source cannot supply an invocation and reports `42P18`; declare output columns to support that shape without executing a callback.

Runtime callbacks are not serialized to persistent storage. Register them each time the process constructs an engine. New sessions share the runtime registry of their parent engine. The `register_scalar_function_retained`, `register_table_function_retained` and `register_aggregate_function_retained` forms accept explicit options and return `SQLFunctionRegistration`. Call its `unregister` method to retire that exact registration; active execution, retained factories, scans or states return `SQLFunctionRegistrationError::Busy` without consuming the handle. An older handle cannot remove a replacement. Changes invalidate relevant plans across sibling sessions, and runtime registry revisions prevent rollback from restoring a usable stale statement cache. Handle ownership is independent of the creating session; dropping it alone leaves the entry registered.

Hosts that need the actual calling session install `SQLFunctionContext` once with `install_sql_function_context` and override the contextual scalar, table or aggregate methods. Store a weak host session reference when appropriate. Public siblings install separate contexts, while internal readers and portal workers share the original installation. The [native context and retirement contract](../internals/08-extension-points.md#runtime-sql-functions) describes method signatures, default forwarding, lifetime and invalidation.

## Session settings and resource limits

Session settings use the same validation, canonical parameter names and transaction rules as [SQL SET and SHOW](../sql/08-transactions-and-routines.md#set-and-show). Invalid names or values return `SQLError` before replacing the setting.

| API | Contract |
| --- | --- |
| `set_variable(name, value) -> Result<(), SQLError>` | Apply a session `SET` using the parameter's accepted input text |
| `reset_variable(name) -> Result<(), SQLError>` | Restore that parameter's reset value |
| `set_client_parameter(name, value) -> Result<(), SQLError>` | Set a client startup value; ordinary parameters also use it as their subsequent `RESET` value |
| `search_path() -> Vec<String>` | Return the configured path elements, including the literal `$user` placeholder |
| `set_search_path(&[String]) -> Result<(), SQLError>` | Quote schema identifiers and assign the path; an empty slice keeps an empty path |
| `set_query_memory_limit(Option<usize>)` | Override this session's per-workspace query allowance in bytes; `Some(0)` is clamped to one byte and `None` returns to SQL `work_mem` |

The default `search_path` is `"$user", public`; resolution substitutes the effective role for `$user`. An empty path retains implicit system-schema lookup but provides no user schema for unqualified creation. Startup settings and session settings differ in their reset values; use `set_variable` for ordinary application changes and `set_client_parameter` when configuring a newly authenticated client session.

SQL `work_mem` has PostgreSQL's 64 kB minimum. The host memory override can force spill with smaller fixtures, such as `engine.set_query_memory_limit(Some(1))`, without changing `SHOW work_mem`. It is a query-workspace allowance, not a cap on the entire engine or the separate persistent-session retention budget. Operators use their existing spill or typed memory-error contract.

## Cancellation

Each session has its own cancellation token. `cancel()` requests cancellation, `is_cancelled()` observes it, and `cancellation_token()` returns the token for host coordination. Long-running execution paths poll the token at safe boundaries. `uqa_core::QueryCancelled` carries a `CancellationReason`; `QueryCancelled::USER_REQUEST` represents an explicit client request.

Tokens retain the shared deadline timer lazily after their first deadline or scheduled action. Successive deadlines reuse that worker. Dropping the final token and scheduled handle stops the worker and joins its thread cleanup; an action that releases the final owner on the timer thread finishes through the stopped queue itself. `CancellationToken::schedule` retains this ownership while the free `uqa_core::cancel::schedule` function retains it through the returned action handle. Scheduled actions run on the timer thread and must return promptly.

User cancellation is cooperative. Clear an explicit request with `reset_cancellation()`, inspect `transaction_failed()` and recover an aborted explicit transaction through rollback or an available savepoint before continuing. Statement and lock timeouts are consumed at their statement or exception-handler boundary; resetting cancellation does not undo a failed transaction.

| Cause | SQLSTATE | Session behavior |
| --- | --- | --- |
| User request or `statement_timeout` | `57014` | Cancels the statement; transaction recovery may be required |
| `lock_timeout` | `55P03` | Ends the lock wait; transaction recovery may be required |
| `idle_in_transaction_session_timeout` | `25P03` | Terminates the session and rolls back its transaction |
| `idle_session_timeout` | `57P05` | Terminates the idle session |
| `transaction_timeout` | `25P04` | Terminates the session and rolls back its transaction |

`Engine::session_termination() -> Option<SQLError>` exposes a permanent session-timeout error. Every later statement returns that error, and `reset_cancellation()` cannot revive the session; create a new session instead. The PostgreSQL server sends the error at FATAL severity and closes the connection. The [SQL timeout contract](../sql/08-transactions-and-routines.md#set-and-show) describes configuration and execution boundaries.

## QueryBuilder

The `uqa-api` crate provides `QueryBuilder` for fluent construction of select, filter, retrieval, graph, aggregate, facet, fusion, and model expressions. Use it when programmatic composition is clearer than assembling SQL text. Always bind user data or use builder methods that quote values; do not interpolate untrusted strings into raw fragments.

See [Bindings and extensions](08-bindings-and-extensions.md) for a broader API matrix.
