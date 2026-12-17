# Extension Points

UQA Engine extends through runtime SQL functions, foreign data handlers, model specifications, fluent query construction, protocol codecs, and language bindings. Extensions attach at explicit boundaries instead of modifying the SQL parser for every backend.

## SQL package registration

A host registers SQL packages before opening a database. The sealed registry owns the package scripts for the lifetime of the engine and its derived sessions. Registration neither executes a script nor creates an entry in `pg_extension`. The bundled PL/pgSQL installation remains available with the default startup settings.

```rust
use uqa_engine::{
    extensions::{ExtensionRegistryBuilder, PackageManifest, SQLExtension},
    DatabaseStartup,
};

let mut extension = SQLExtension::new(
    "readings", "first", "CREATE TABLE readings (n integer)",
);
extension.control.relocatable = true;
let package = PackageManifest::new("org.example.readings", "1", vec![extension]);
let registry = ExtensionRegistryBuilder::default().register(package)?.seal()?;
let db = DatabaseStartup::default().with_extensions(registry).in_memory()?;
let rows = db.sql(
    "SELECT default_version, installed_version FROM pg_available_extensions WHERE name = 'readings'",
    &[],
)?.rows;
assert_eq!(rows.len(), 1);
db.sql("CREATE EXTENSION readings", &[])?;
db.sql("INSERT INTO readings VALUES (42)", &[])?;
let rows = db.sql("SELECT n FROM readings", &[])?.rows;
assert_eq!(rows.len(), 1);
```

[SQL extension commands](../sql/02-ddl.md#sql-extensions) manage installations, updates and membership. The installation records the package key and the digest of the entire manifest. To make a later version available to an installation, include its script and update paths in the deployed manifest before the initial installation.

`PackageManifest::new(key, revision, extensions)` selects the current protocol. A key contains at least two dot-separated ASCII components. Each starts with a letter or digit and may continue with letters, digits, underscores or hyphens. The revision identifies the package contract. Extension names are separate database-wide SQL identifiers. Pass the exact stored spelling, including case for quoted identifiers. Versions are opaque strings. An empty installation script is valid. An absent installation script requires a directed path from a directly installable version for that version to appear in the available views.

`SQLExtension::new(name, version, script)` creates a single directly installable version. Add releases to `versions` and directed `UpdateScript { from, to, sql }` entries to `updates`. `ExtensionControl` holds the comment, schema, privilege flags, relocation policy and ordered prerequisites. A version can supply its own complete effective control. A fixed schema excludes relocation. By default installation requires a superuser, is untrusted and does not permit relocation.

`register` takes a manifest. `register_json` accepts UTF-8 JSON and an optional expected SHA-256 digest. `register_verified` applies the same digest check to a Rust manifest. By default the registry admits 16 MiB of canonical descriptors and 4,096 versions and update edges combined. `ExtensionRegistryBuilder::with_limits` accepts a different byte and count budget. Registration rejects malformed identifiers, duplicate exports, unsupported protocols, conflicting controls, unknown update endpoints, an unreachable default or an incorrect digest. `seal` resolves forward references and rejects missing or cyclic prerequisites. Both operations return `PackageError` on failure.

Use `DatabaseStartup::from_persistent_provider` for a persistent store, `open_auto` for SQLite format detection, `open_with_connection` for an existing SQLite connection, `from_persistent_backends` for a paired catalog and data backend or `client_sessions` for authenticated logins. A session retains its host's registry. Supply it again when reopening in a new host. For a full or incremental restore, use `RestoreConfiguration::with_database_startup` or `RestoreOptions::with_runtime`. Backup archives do not distribute scripts.

Set `ExtensionControl::module_pathname` to substitute a module name for each literal `MODULE_PATHNAME` in an installation or update script. Each script uses the effective control of its destination version. If the field is absent, the marker remains unchanged. This substitution performs no library loading.

## Host type codecs

Use `ExtensionRegistryBuilder::register(manifest)?.deploy(deployment)?.seal()?` to bind type implementations before opening a database. Import these types from `uqa_engine::extensions`. Registered codecs can be exercised directly through the Rust registry. SQL installation and the creation of a column type are separate operations.

Each member of `SQLExtension::types` declares a `TypeExportKey` unique within its package, a semantic revision, a domain description, readable storage formats and one writable format. Each `TypeFormat` sets a positive format number and the maximum payload size in bytes. `TypeIO` names the required input and output symbols and optional receive and send symbols. Symbol spelling is case sensitive within its package. `TypeLimits` supplies a per-call memory limit, a UTF-8 byte limit and a binary byte limit whenever a binary hook is present.

Use `PackageManifest::canonical_digest` to compute the logical SHA-256 digest. Construct an `ArtifactIdentity` from that contract and the executable artifact's independent digest, or use `ArtifactIdentity::from_bytes` for an in-memory artifact. Supply it to `Deployment::new` with the package key. Attach each implementation with `with_type(key, TypeImplementation::new(codec))`. A `TypeCodec` implements `input`, `output` and `validate`. Use `with_receive` and `with_send` only for declared binary operations. The application must verify that its implementation satisfies the declared semantics before attesting the contract.

`DatabaseStartup::extensions()` returns the sealed registry. Its `artifact(package)` method returns the pinned implementation identity if one is deployed. Its `type_runtime(package, key, identity)` method binds the implementation to a database and type incarnation. The caller supplies an existing storage identity and durable object identity. A local catalog OID or a display name cannot identify an incarnation. A `TypeRequest` carries the caller's memory allowance, cancellation token and optional type modifier. Input and receive return an immutable `ExtensionValue` after validation. Output and send return budgeted UTF-8 and byte buffers. The same storage reader accepts all declared readable formats and writers use the selected writable format.

Sealing rejects missing or extra implementations, duplicate keys or symbols, incompatible protocol versions, digest mismatches and mismatched binary capabilities. A rejected frame, domain error, cancellation, exhausted allowance or unwinding callback discards partial results. A failed write invalidates the output even if the implementation catches the error. Native code must account for its own allocations and honor cancellation through the supplied context. The database stores the package contract during installation. On reopen or restore the application must supply an implementation compatible with that contract.

The [Rust rational fixture](../../../examples/rust/extensibility/src/rational.rs) implements the codec using controlled integer operations. Run its text, storage and installation tests with the following command.

```sh
cargo test --locked -p example-extensibility -- rational::tests
```

## Host data models

A Rust package can register a data model in `SQLExtension::models`. Use `uqa_engine::extensions::models` for its descriptor, callback and invocation types. A `ModelExportKey` identifies the model in the package. A `ModelFormatID` selects its sections and operations. An operation declares the types of its arguments and output, independently of any database contents. Use a built-in scalar OID or a local type export for each field. Declare a fixed-width vector or tensor with a positive dimension, for example `{"vector": 2}` or `{"tensor": 3}`. A bare vector or tensor OID takes its width from each non-null value. Every tensor row must have the same width. A tensor with no rows needs an explicit dimension. A scan names a default access path and declares the section, required argument positions, order and optional cardinality bound of each alternative. Field positions start at zero.

Use `Deployment::with_model` once per model export. The registry checks the logical package digest, the complete set of implementations, section and path references, limits and declared migration edges before opening the database. A model belongs to its SQL extension. Installing the extension records the logical contract. Reopening or restoring an installation requires the same contract. Neither operation calls the model to rebuild its definition. The loaded artifact and invocation state remain local to the process.

### Model instances

Install the SQL extension before creating one of its models. The first argument to `create_instance` is a local or schema-qualified SQL identifier. The second names the extension and the exported model. Both use SQL identifier quoting. The third is the model's JSONB configuration. With an extension `sensors` that exports a model `readings` and an operation `scan`, an owner can run the following commands.

```sql
CREATE EXTENSION sensors;
CALL uqa_data_model.create_instance('public.samples', 'sensors.readings', '{}'::jsonb);
CALL uqa_data_model.grant_operation('public.samples', 'scan', 'analyst');
CALL uqa_data_model.rename_instance('public.samples', 'readings');
CALL uqa_data_model.set_schema('public.readings', 'telemetry');
CALL uqa_data_model.revoke_operation('telemetry.readings', 'scan', 'analyst');
CALL uqa_data_model.set_owner('telemetry.readings', 'collector');
```

The destination schema and roles must already exist. Unqualified names use the session search path. Creation requires the schema's CREATE privilege. The owner controls instance names, ownership and grants. Grants refer to the operation and the role incarnation, so reusing a role name does not transfer access. A rename or schema move preserves the instance identity and records.

`CALL uqa_data_model.drop_instance('telemetry.readings')` uses RESTRICT. A second argument of `true` selects CASCADE. Dropping the parent extension or schema checks its dependencies on instances. Deleting and recreating a name allocates a new identity. Creation, initial data, grants, renames and retirement participate in the SQL transaction, savepoints, full backups and incremental backups.

An instance has its own catalog identity. Ordinary table DML does not target its internal records. Opening a database validates the installed package, selected format, role identities and configuration without replaying the creation callback.

### Inspecting instances and operations

The functions `uqa_data_model.instances()` and `uqa_data_model.operations()` read the transaction's catalog snapshot. Join on `instance_oid` to list operations for each instance.

```sql
SELECT i.instance_name, i.model_name, i.format_id,
       o.operation_name, o.kind, o.argument_count, o.path_count
FROM uqa_data_model.instances() AS i
JOIN uqa_data_model.operations() AS o USING (instance_oid)
ORDER BY i.schema_oid, i.instance_name, o.operation_id;
```

`instances()` exposes the instance identity, namespace, owner, installation and the current schema, index and storage generations. `operations()` reports each scan or command, its declared arguments and paths, and any document population and mapping. Reading either catalog does not run the model or grant access to its operations.

### Querying a model

Use `uqa_data_model.scan` in FROM. Its first two arguments select the instance and operation. They must be known when the query is bound. The remaining arguments use the operation's declared SQL types. They can include prepared parameters and references to preceding sources in a LATERAL join.

For an operation `range(series_id bigint, start_ns bigint, end_ns bigint)` on the `telemetry.readings` instance, a client can bind the interval once and pass different bounds on each execution.

```sql
PREPARE readings_window AS
SELECT * FROM uqa_data_model.scan('telemetry.readings', 'range', $1, $2, $3);
EXECUTE readings_window(7, 100, 200);
```

The caller must own the instance or hold a grant for the selected operation. The engine derives the result columns from the installed descriptor and streams bounded batches from the transaction's snapshot. A stored view retains the selected instance and operation identities. Renaming the instance updates the name shown by `pg_get_viewdef`. Creating another instance with the old name leaves the view bound to its original source.

### Planning model scans

A Rust package can implement `ModelOptimizer` and return it from `ModelImplementation::optimizer`. A scan always has a complete default path. Omitting the optimizer or proposing no additional paths keeps the default available. A malformed proposal, a failed estimate or a callback error stops planning. The host never opens a model cursor to estimate work.

`ModelPlanning` borrows the installed operation, configuration, section statistics, generation identifiers, argument slots, requested order and host cost units. Handle a known literal, a parameter without a value, an outer reference and an expression separately. An invocation evaluates the original arguments, including argument errors, even when an estimate predicts no rows. A generic prepared plan can bind a key at execution. A custom plan can carry a key encoded for the actual parameter value. An outer reference is bound again for each LATERAL invocation. An expression that contains both an outer column and a parameter depends on the outer row.

| Callback | Package responsibility | Host checks |
| --- | --- | --- |
| `derive_properties` | Identify a key that determines every field of a single invocation, independent of the data sampled so far. | The output positions must be distinct, in bounds and non-nullable. A single-column key can inform equality join estimates. |
| `propose` | Emit an `AccessProposal` with a declared path, a payload revision and optional candidate predicate. | The host limits proposal visits and payload bytes, checks argument and field positions, and coalesces identical proposals. |
| `estimate` | Report work in counts and bytes for each distinct candidate, including the default. | Startup and rescan work must be positive. Output cannot exceed candidate rows or the declared bound. |

A `CandidatePredicate` restricts a leading ordered field by equality or by a half-open interval. The argument positions must belong to the operation, be required by the path and match the non-nullable field domain. The package must prove that the candidate set includes every matching row. It must recheck the operation predicate and preserve duplicates, null behavior and diagnostics. A proposal cannot remove an SQL filter, change a join condition or evaluate an expression in a different scope.

Planner charges row visits using its relational scan and index units. It charges comparisons and startup using predicate units, and arguments and output using projection units. Decoded and working bytes are divided by the declared record width and charged in projection units. Spill uses the sequential scan rate. A missing order adds the relational sort cost. Equal totals are compared by rescan work, path, predicate, revision and payload. Hash join enumeration compares admissible uncorrelated plans with the ordinary tables in the query. For a LATERAL scan the planner compares each path using the cost of the initial scan and the expected number of rescans of the right input.

The model step limit bounds proposals per invocation. The planner bounds the combined search separately. For a graph of $n$ relations and an exact join search limit of $m$ relations, it evaluates up to $2^{\max(0, m-n)}$ assignments in deterministic order. The first assignment uses the cheapest individual inputs. The planner retains the best complete plan it has costed when it reaches this bound.

Use `EXPLAIN (FORMAT JSON)` to inspect the `Model Scan` entry in `Physical Plans`. It identifies the selected path, rule, argument positions, payload size, residual, order prefix, statistics source, candidate and output estimates, and cost components. An ordered path can avoid a sort when its leading columns cover the entire requested order with compatible direction, null placement and comparison semantics. Any unmatched expression still requires a sort. The planner uses the default built-in B-tree family for noncollatable columns and stops the usable prefix at an unsupported column.

The selected access is bound to its package contract and artifact, instance incarnation, schema, storage format, index and statistics generations. Stored SQL retains the logical identity. A new plan derives its own physical selection. The execution host accepts reads of the selected section and single-entity lookups. Only actual reads register serializable observations.

The [inventory example](../../../examples/rust/extensibility/src/dictionary.rs) implements an ordered walk and a direct key lookup. Its [planner](../../../examples/rust/extensibility/src/dictionary/planning.rs) can encode a signed integer key for a known argument. The [time-series planner](../../../examples/rust/extensibility/src/series/optimizer.rs) compares a primary scan with time and value indexes. A value probe keeps the time filter. A time probe keeps the value filter.

### Collecting model statistics

An owner can measure an instance with `CALL uqa_data_model.analyze_instance('telemetry.readings')`. The engine visits the visible records in each section, including secondary indexes and counters. It sums the lengths of the logical key suffixes and values. These numbers exclude storage headers and file overhead.

```sql
SELECT i.instance_name, s.section_id, s.record_count, s.key_bytes, s.value_bytes
FROM uqa_data_model.statistics() AS s
JOIN uqa_data_model.instances() AS i USING (instance_oid)
ORDER BY i.schema_oid, i.instance_name, s.section_id;
```

The report has one row per measured section. An instance has no rows until its first successful analysis. Each analysis replaces all section summaries under one new `statistics_generation`. Subsequent writes can make the measurements stale. Run the command again to refresh them. Renaming the instance preserves the observations. Upgrading or dropping the instance removes them. The measurements follow transaction and savepoint rollback and are included in full and incremental backups.

### Commands and format changes

A package can declare a command with a JSONB argument. For example, a model that exports an `append` command can receive a batch as one SQL statement.

```sql
CALL uqa_data_model.apply('telemetry.readings', 'append', '[{"time":1,"value":3},{"time":2,"value":5}]'::jsonb);
```

The caller needs permission to execute the selected operation. The engine checks the input and result against the declared SQL types. A command publishes its writes only after the implementation finishes and the result passes validation. `CALL` returns no result rows.

An owner can use `CALL uqa_data_model.upgrade_instance('telemetry.readings', 2, '{"interval":4}'::jsonb)` if the package declares a migration from the installed format to format 2. The migration reads the original records and stages a replacement in a new storage generation. A successful upgrade preserves the instance identity, ownership and grants. The configuration, index and storage generations change together. A failure or rollback leaves the old generation active. Existing scans retain their schema generation when their argument and result declarations are preserved. An incompatible change requires removing dependent views first. Each granted operation must keep its identity, argument and result declarations.

### Exact measurements in a time series

The [Rust example](../../../examples/rust/extensibility/src/series.rs) registers a package that exports both the SQL type `rational` and the model `samples`. Start the database with [the rational registry](../../../examples/rust/extensibility/src/rational.rs). After installing the extension, an instance starts with a `double precision` value column. Upgrade an empty instance before appending the first measurement to store exact fractions from the start.

```sql
CREATE EXTENSION rational;
CALL uqa_data_model.create_instance('gauges', 'rational.samples', '{}'::jsonb);
CALL uqa_data_model.upgrade_instance('gauges', 3, '{}'::jsonb);
CALL uqa_data_model.apply('gauges', 'append',
    '[{"series_id":7,"timestamp_ns":100,"sequence":0,"value":"-14/-6"},
      {"series_id":7,"timestamp_ns":101,"sequence":0,"value":"3","quality":8}]'::jsonb);

SELECT timestamp_ns, value::text AS reading
FROM uqa_data_model.scan('gauges', 'by_value', 7, 100, 200, '2'::rational, '3'::rational);
```

Both intervals include their lower bound and exclude their upper bound. The query returns one row with timestamp 100 and reading `7/3`. Each reading is a JSON string containing an integer or a fraction. The package reduces fractions, makes the denominator positive and rejects a zero denominator. A bad row rolls back the entire append. A measurement is identified by the series, timestamp and sequence, so equal values at the same time can have distinct identities.

The model uses an [ordered byte key](../../../examples/rust/extensibility/src/rational/order.rs) for its value index. For SQL comparisons and `ORDER BY value`, also run [order.sql](../../../examples/rust/extensibility/postgresql/order.sql) after `CREATE EXTENSION rational`. It defines the operators and default B-tree class. The column and bounds have the installed type, so a prepared query can take two `rational` parameters and a lateral scan can read them from a table.

Upgrading an existing instance from format 1 or 2 preserves the exact stored binary64 value and rebuilds the indexes. For example, a binary64 measurement entered as `0.1` becomes `3602879701896397/36028797018963968`. Enter `"1/10"` after the upgrade to store exactly one tenth. Format 2 quality values survive the upgrade. Format 1 rows receive a null quality. A rollback restores the preceding type, records and access paths. Supply the same compatible package when reopening a database or restoring a full or incremental backup.

### Model records

The host selects the instance and storage generation. Extensions supply only the section ID and the binary suffix of a key. Within a section, keys follow unsigned byte order. Empty keys and embedded zero bytes are valid. Renaming an instance preserves the storage address. Replacing its generation selects a separate set of records.

`PageWriter::fill` reads from a pinned memory source or a logical storage session. It stops at the first row that cannot fit in the current page. A serializable range read includes absent keys within its bounds. An exclusive endpoint remains outside the range.

`EvaluatedBatch::stage` applies a validated batch to a private memory candidate or the current provider transaction. A replacement compares its expected value with the latest private value. An absent expectation requires an absent key. Repeated changes within a batch observe earlier changes in that batch. A counter section stores a signed 64-bit integer in big-endian order. Adding to an absent counter starts at zero. Concurrent additions to a common counter combine at publication, with overflow checks at evaluation and publication.

Memory uses the database's existing snapshot and rollback mechanism. Native SQLite, SQLite Key/Value and redb retain their logical sessions. Full and incremental backups include model data and counters.

At `READ COMMITTED`, the next statement can see another session's committed writes. At `REPEATABLE READ` and `SERIALIZABLE`, a scan uses the transaction's fixed data snapshot with its private changes. For a shared counter, only this transaction's delta is added to the value on that snapshot. Rolling back to a savepoint restores both the private rows and their counter changes. Serializable scans also register reads of empty key ranges.

### Invocation and output

A `ModelImplementation` validates the configuration and stored records and creates a separate `Invocation` for each call. Keep mutable state in that invocation. Return one effect from `resume`. The driver processes it after the callback returns. A page owns its bytes and the next callback borrows them only for the duration of that call. An index scan may fetch an entity by key. It cannot switch to an undeclared scan or write records.

Use `Effect::stage(&changes, control)` when one write affects several sections. The effect owns the change descriptors and charges them to the invocation. The keys, expected values and replacements can borrow buffers held by the invocation. The host validates them before the next call to `resume`. The [time-series writer](../../../examples/rust/extensibility/src/series/writes.rs) uses a single batch for a primary row, two secondary entries and one counter delta.

| Effect | Host behavior |
| --- | --- |
| `Read` | Read a key or bounded interval from the selected snapshot. A nonempty partial page reports more data. Resume after its last key with an exclusive lower bound. |
| `Stage` | Check the entire batch before submitting replacements or counter deltas to the private command. |
| `Rows` | Copy a whole number of rows in declared column order. Nullability and the host's field validation apply to every cell. Repeated rows retain their multiplicity. |
| `Documents` | Return document IDs for the requested population and mapping. IDs must increase strictly across the entire invocation, including batch boundaries. |
| `Complete` | End a scan, creation or migration without a value, or return the single declared command result. |

Call `advance` with ownership of a cursor. A batch returns its successor cursor. Completion returns the host with its private changes. The host owns snapshot isolation, type checks and rollback of unpublished effects on failure or early drop. Each continuation consumes a step, including reads without output. The invocation uses a child of the statement memory budget and observes the original cancellation token. Output keeps its reservation until the consumer releases it.

For a scan with output width $w$ and a batch of $n$ cells, the driver admits exactly $n/w$ rows when $w>0$, $n>0$ and $w$ divides $n$. Copying each consecutive group of $w$ cells once preserves row order and bag multiplicity. The driver accumulates the row count and the last document ID across callbacks. Consequently, splitting a valid output into smaller batches leaves the count and document order checks unchanged. Every read and stage borrows the original host. The callback has no transaction handle and cannot replace that host.

### Rust time-series example

The [telemetry package](../../../examples/rust/extensibility/src/series.rs) registers its descriptor and runtime through `DatabaseStartup`. In an engine opened with that registry, the following statements insert two samples and select the first one. The range includes its lower bound and excludes its upper bound.

```sql
CREATE EXTENSION telemetry;
CALL uqa_data_model.create_instance('readings', 'telemetry.samples', '{}');
CALL uqa_data_model.apply('readings', 'append',
    '[{"series_id":7,"timestamp_ns":100,"sequence":0,"value":21.5},
      {"series_id":7,"timestamp_ns":200,"sequence":0,"value":22.0}]'::jsonb);
SELECT * FROM uqa_data_model.scan('readings', 'range', 7, 100, 200);
```

The package defines the sample key as `(series_id, timestamp_ns, sequence)`. Each field is a signed 64-bit integer and the sequence must be nonnegative. The `by_value` operation takes the same arguments as `range` followed by the inclusive lower and exclusive upper limits for the measured value. It traverses a value index and checks the series and time interval against each candidate. The `count_samples` operation reads a shared counter. The `delete_samples` command accepts an array of sample keys.

To migrate this example, call `CALL uqa_data_model.upgrade_instance('readings', 2, '{}')`. Format 2 adds a nullable `quality` column. The writer reads the old generation and populates the new one using the same primary, index and counter edits as a new sample. Existing samples have NULL quality.

## Runtime SQL functions

The engine registries accept scalar, table, and aggregate implementations:

| Trait | Execution role |
| --- | --- |
| `SQLScalarFunction` | Receives `&[Value]` and returns one `Value` or `SQLError` |
| `SQLTableFunction` | Returns a table result or pull-based `SQLTableFunctionStream` |
| `SQLRowSource<T>` | Produces rows and explicitly closes a scan with a fallible result |
| `SQLAggregateFunction` | Existing infallible Rust aggregate factory, adapted to `SQLAggregateFactory` |
| `SQLAggregateFactory` | Creates an independent `SQLAggregateState` or returns `SQLError` |
| `SQLAggregateState` | Observes argument rows, reads a value and explicitly closes host resources |

The `register_*_function_with_options` methods attach volatility and mutation properties. The default is `VOLATILE` and may mutate, which prevents unsafe optimizer assumptions.

Aggregate registration accepts `SQLAggregateFactory::try_create_state`. Existing `SQLAggregateFunction` implementations and infallible factory closures receive a blanket adapter, so they retain their source interface. Execution propagates creation errors before observing or finishing a missing state, including global aggregates over empty inputs, sorted and DISTINCT replay, and window frame restarts. Partially constructed accumulator sets release their successful states when a later creation fails. Window state starts when a frame is first evaluated; planning and empty window inputs do not invoke the factory. The owning transaction receives the original SQLSTATE, message, detail and hint.

Custom native `AggregateFunctionRegistry` adapters return `Arc<dyn SQLAggregateFactory>`; shared runtime maps store that same factory interface. This owner-level change does not add a second aggregate registration name or require existing infallible callback implementations to change their state factory.

`SQLAggregateState::finish` reads a value without consuming the state; a window can read the same state for multiple frames. `close` releases host resources after their final use and may return `SQLError`. Execution consumes ownership before calling `close`, so a failing cleanup is not retried. The default implementation succeeds and preserves existing Rust states that use infallible `Drop`. Explicit cleanup covers partial group construction, grouped and global aggregation, ordered and DISTINCT replay, window frame replacement, partition completion, input or expression failure and cancellation. `AggregateExecutor::close` carries cleanup through the physical operator when input ends early. Every initialized state is closed before statement completion; if both execution and cleanup fail, the original diagnostic remains primary and typed cleanup failures are attached to it. Dropping an abandoned state is a best-effort fallback and cannot report a cleanup error.

`SQLFunctionContext` carries host-owned invocation data from the calling session. Scalar and table implementations may override `call_with_context`; streaming table implementations override `call_stream_with_context`; fallible aggregate factories may override `try_create_state_with_context`. Defaults forward to the existing Rust methods. Install a context once with `Engine::install_sql_function_context` before accepting queries. Public sibling sessions start without host data. Internal readers share the installation cell, including readers created before installation, and portal workers use the calling session's cell. A bound aggregate factory keeps that context through state creation; a context should contain weak session references where the host needs session access. Custom `QueryRuntimeView` constructors supply its borrowed `function_context`; their owner can retain an empty context when no host data is needed.

```mermaid
flowchart LR
    A[Registration or retirement] --> B[Validate name and options]
    B --> C[Acquire registry membership and idle session gates]
    C -->|Active execution| D[Return Busy without changing registration]
    C --> E[Invalidate shared session plans]
    E --> F[Publish entry or retire its exact identity]
    F --> G[Advance runtime registry revision]
    G --> H[Release locks before callback destruction]
```

`register_scalar_function_retained`, `register_table_function_retained` and `register_aggregate_function_retained` accept a name, `SQLFunctionOptions` and an implementation, and return `SQLFunctionRegistration`. The handle owns the shared registry independently of the creating session. Existing registration methods retain their signatures and leave the entry registered without an explicit retirement handle. Dropping a handle releases its lease without unregistering the entry; `unregister` explicitly retires it. Retirement returns `SQLFunctionRegistrationError::Busy` while execution or escaped function resources retain the registration, preserving the handle and current entry. A handle for a replaced entry cannot remove its replacement. Successful retirement releases both the function and the handle's shared registry lease; retaining an already-retired handle cannot retain unrelated callbacks after Engine close. Repeated successful retirement is a no-op.

Registry mutation serializes membership and takes every live session's existing statement gate without waiting for active execution. This also rejects mutation from inside a callback on the same thread. A new sibling joins that membership before publication. Changes invalidate statement, prepared and routine plans across those sessions; prepared definitions remain registered and reanalyze when next used. Statement cache entries carry the nontransactional function-registry revision, so restoring a transaction or savepoint snapshot cannot restore a valid pre-change plan. Registration validates before publication and does not execute prepared definitions or eagerly rebind unrelated SQL. Registry errors do not alter transaction state.

Escaped table scans and aggregate states hold their original registration identity until resource release. Explicit row/state close retains its fallible completion path, and cleanup failure consumes that resource once. Retained aggregate factories also prevent premature retirement. Plan invalidation keeps replaced function objects alive until all registry and session locks are released; host destructors and callbacks therefore execute outside those locks. Engine owns these session and resource adapters; Execution owns callback dispatch, row production and aggregate execution.

## Function safety

An immutable function depends only on arguments. A stable function may observe statement context but remains stable during that statement. A volatile function may change per call. Any callback that may mutate engine-visible state must be volatile.

Callbacks are shared by derived sessions and are not stored in the durable catalog. Register them before accepting concurrent work; subsequent registry changes require every shared session to be idle and can return Busy. A Rust callback that refers back to its owning engine or a sibling session must capture a `Weak<Engine>` and upgrade it only for the invocation; capturing a strong `Arc<Engine>` forms a cycle through the shared callback registry and retains that session's database resources. Keep the session's strong owner in the host. Do not hold engine registry locks while invoking callback code.

Host-language callbacks need a reverse call boundary in addition to the forward method dispatch used by a generated binding. Node.js must move callback execution from an engine worker back to the owning JavaScript thread, while browser WASM must re-enter JavaScript through Emscripten and retain callback and aggregate-state identities for the full registry lifetime. Without those lifecycle-safe bridges, registration would violate runtime thread ownership or leave dangling callback state, so forward binding generation alone cannot expose UDF callbacks correctly.

Node.js owns a strong function reference for same-thread execution and a weak thread-safe function bridge for asynchronous SQL workers. A worker sends converted arguments to the owning JavaScript thread, waits for the synchronous result, and converts thrown errors into SQL errors. The package wrapper rejects `Engine` method re-entry while a callback is active.

Browser WASM assigns numeric callback and aggregate-state identifiers in JavaScript. Emscripten imports perform synchronous reverse dispatch across a JSON value bridge, and aggregate state is released after finish, query failure, or engine-group teardown. Derived sessions retain the shared callback group until its last engine closes, and the wrapper rejects `Engine` method re-entry during reverse dispatch.

Streaming table functions can yield a late error after rows. `SQLTableFunctionStream::new` adapts an ordinary iterator whose release is infallible. A scan with fallible cleanup implements `SQLRowSource<Vec<Value>>` and passes it to `SQLTableFunctionStream::from_source(columns, source)`. Its `next_row` returns a row, EOF or the original SQL error; `close` releases the source even when release reports an error. The owned `SQLRowStream` calls close once at EOF, a production error or explicit early termination. It consumes the source before invoking close, so a failing close is never retried. A cleanup error is an error item, never EOF, and subsequent pulls remain exhausted.

Physical table scans, set projections and lateral inputs retain this stream owner through cancellation, row-width checks and ordinality. Use `map_rows` for row conversion; erasing the stream into an ordinary iterator discards its explicit cleanup interface. Custom physical adapters use `PhysicalRowIteratorScan::from_stream`, and the `PhysicalProjectRows` and `LateralRows` aliases carry `SQLRowStream` rather than boxed iterators. Explicitly close an unfinished stream while its consumer can report failure. Dropping an abandoned Rust stream provides best-effort release but cannot report its cleanup error.

When execution and cleanup both fail, the primary SQLSTATE, message, hint, position and typed cause remain authoritative. `SQLError::with_cleanup` retains the secondary typed diagnostic, makes it available through `cleanup()`, and includes its fields after the original DETAIL. A cleanup failure alone retains its own diagnostic. The statement's ordinary failure and rollback boundary receives that result before reporting successful completion.

## SQL and PL/pgSQL routines

Durable SQL routines are compiled by `uqa-sql` and owned by the engine catalog. Their source, signature, volatility, language, defaults, return shape, and compiled plan identity survive reopen. They are distinct from runtime host-language callbacks.

Routine depth is bounded in `QueryRuntime`. Dynamic SQL re-enters normal parse, plan, transaction, and error boundaries.

## Foreign data wrappers

`uqa-fdw` defines foreign servers, foreign tables, projection, predicates, limit pushdown, and handler contracts. Concrete handlers are:

- In-memory relations
- DuckDB databases, expressions, and file sources
- Arrow IPC files and streams

The SQL compiler owns generic `CREATE SERVER` and `CREATE FOREIGN TABLE` syntax but does not depend on DuckDB or Arrow. `uqa-engine` resolves a server type to a handler at the extension boundary.

Engine and Execution depend on the lightweight `uqa-fdw` contracts and memory implementation. Native Arrow and DuckDB dependencies are selected independently by the default-disabled `arrow` and `duckdb` features; an omitted handler reports an explicit unavailable-scan error. CLI catalog display consumes retained SQL definitions and has no direct FDW dependency. See the [feature boundary and preservation proof](../../design/optional-foreign-data-wrappers.md).

A handler must validate options, report unsupported pushdown, preserve row and type errors, and avoid claiming a predicate was pushed when it remains required as an engine residual.

## QueryBuilder

`uqa-api::QueryBuilder` is a fluent client layer over engine SQL and retrieval primitives. It does not define a second planner. Builder output enters the same `Engine::sql`, columnar, Arrow, or Parquet execution boundaries.

New builder methods should compose existing engine syntax or typed operations and include exact SQL-generation tests. Raw expression hooks remain trust boundaries.

## Models

`uqa-ml` owns serializable model specifications, CPU inference, and analytical training. Its current `mlx` feature is an experimental direct-crate probe, not an engine-selected or packaged runtime; the replacement model, runtime, isolation, and distribution contracts are tracked in the [MLX runtime support plan](../../plans/0004-mlx-runtime-support.md). Model catalog records are durable, while backend process objects and runtime resources must remain process-local and reconstructible.

The current bare `DeepModel` JSON is a legacy unversioned format. A replacement or additional model kind must version input schema, layer specification, parameter encoding, normalization, precision, output semantics, and backend requirements, and loading must validate all of them before publication.

## PostgreSQL wire codec

`uqa-pg-wire` decodes frontend and encodes backend PostgreSQL v3 messages. Its shared format-code resolver expands extended-query and function-call zero, one, or one-per-value text/binary formats; its authentication exchange decodes the context-dependent password, MD5, GSS, SSPI, and SASL response shapes while enforcing message order; and its cancellation-key API preserves opaque downstream secrets through bounded middleware prefixes. It deliberately does not own sockets, TLS, credential verification or storage, scheduling, SQL planning, transaction policy, pooling, or process recovery. An embedding server maps protocol messages to independent engine sessions and closes malformed peers.

## Language bindings

C, Python, Node.js and Emscripten WASM use the same SQL engine. Each binding manages its native values, errors, callback dispatch and resource lifetimes.

| Binding | Special boundary |
| --- | --- |
| C | Borrowed value views, opaque handles, synchronous callback tables and explicit resource release |
| Python | PyO3 value conversion, interpreter lock release, and Python callbacks |
| Node.js | Node-API promises, synchronous variants, buffers, typed arrays, cancellation, and thread-safe JavaScript callback dispatch |
| WASM | Emscripten request and reverse-callback dispatch, browser async lifecycle, callback-state ownership, and IndexedDB synchronization |

When adding an engine method, decide explicitly whether each binding can support its storage, threading, native-library, callback, and security requirements. Absence from a binding should be deliberate and documented.

### Authoring a package in C

The [C implementation of ticks](../../../examples/extensions/ticks/ticks.h) uses the same [manifest](../../../examples/extensions/ticks/package.json) as the other hosts. It defines a signed 64-bit SQL type, a clock model, an indexed lookup and a migration. The [native client](../../../crates/uqa-ffi/tests/native/extensions.c) runs the package as both C11 and C++17.

Build a `uqa_extension_package` for each package. Supply the manifest as UTF-8 and, for executable packages, pass the bytes of the implementation artifact. The engine hashes those bytes with the admitted manifest identity. An optional `expected_digest` checks the canonical manifest digest. SQL-only packages can omit the artifact and callback tables. Pass the entire array to `uqa_extension_registry_create(packages, count, &registry)` so one package can depend on another in the same set.

```c
#include <uqa/uqa_extension.h>

uqa_status open_with_packages(const char *path, uqa_open_flags flags,
                              uqa_extension_registry registry, uqa_engine *out) {
    uqa_config config = NULL;
    uqa_status status = uqa_config_create(&config);
    if (status == UQA_OK) status = uqa_config_set_extension_registry(config, registry);
    if (status == UQA_OK) status = uqa_engine_open(path, flags, config, out);
    uqa_config_destroy(&config);
    return status;
}
```

Initialize the output handle to `NULL`. After opening, the host can call `uqa_extension_registry_destroy(&registry)` and run `CREATE EXTENSION ticks` on the new database. For a persistent database, supply a compatible registry on every open. For a full or incremental restore, set the registry on the destination configuration or let the restore inherit it from the authorizing engine. The archive contains the installed contracts and data. The host supplies the executable code.

Each type descriptor binds an export ID to validation, text input and output, and any declared binary receive and send functions. Read the storage identity and optional type modifier from the callback context. Write output in chunks through `uqa_extension_writer_write_bytes` or `uqa_extension_writer_write_text_n`. The engine enforces the declared limits. A failed write invalidates the conversion, even when the callback ignores its status.

A model's `begin` callback receives a create, scan, apply or migrate request. Store only the state needed for the next step. Each `resume` submits one read, one batch of mutations, one batch of rows or document IDs, or a completion. For a replacement, a null expected view requires an absent key and a null replacement deletes the record. The engine drives subsequent page, staging and consumption responses. For migration it supplies the source definition, reads the source data and stages writes in the target format. A rollback discards the target.

Each `uqa_model_argument` reports its declared `builtin_oid` or package-local `export_id` at planning and execution time. Only `UQA_MODEL_ARGUMENT_KNOWN` supplies a value handle. Use `uqa_value_get_is_null` to distinguish a known SQL NULL from other known values. The declared type selects the accessor, so a `smallint` argument uses `uqa_value_get_int16`. A callback can return `uqa_callback_fail(UQA_ERROR_INVALID_ARGUMENT, message)` to explain a rejected input. A model reports SQLSTATE `22023`, a text input codec reports `22P02` and a binary receive codec reports `22P03`.

Return an ordinary SQL value through the cell's `value` field. This includes handles created by `uqa_value_create_vector_f32` and `uqa_value_create_tensor_f32`. To emit an extension payload, leave `value` null and supply the export ID, format and bytes. The engine resolves the installed identity and validates the payload after the callback returns. An optimizer can declare unique keys, propose access paths and estimate work using argument kinds, requested order and available statistics. The planner compares costs and keeps the residual predicates.

All views passed to callbacks expire on return. Copy any argument that must survive the call. A package may receive concurrent calls, while a single model state advances serially. Returning `UQA_OK` from `begin` transfers ownership of the state, even if the callback also recorded an error. The engine destroys that state once on completion, cancellation or failure. Keep host code loaded until the last user-data destructor runs. Report failures with `uqa_callback_fail` and keep exceptions inside the host.

### Authoring a package in Python or JavaScript

The [ticks example](../../../examples/extensions/ticks/package.json) declares one signed 64-bit type, one model with two storage formats and a migration. Its [Python](../../../examples/extensions/ticks/ticks.py) and [JavaScript](../../../examples/extensions/ticks/ticks.mjs) implementations share a manifest. Each host supplies its own executable code when it opens the database. The first connection installs the SQL objects with `CREATE EXTENSION`. Reopening only requires the registry.

Run this Python example in the directory containing `ticks.py` and `package.json`. Start with an empty database.

```python
import ticks
import uqa

db = uqa.open("clock.db", extensions=ticks.registry())
try:
    db.sql("CREATE EXTENSION ticks")
    db.sql("CALL uqa_data_model.create_instance('readings','ticks.clock','{}')")
    db.sql("CALL uqa_data_model.apply('readings','edit',$1::jsonb)",
           ['{"item":"5","value":"-19"}'])
    value = db.sql("SELECT reading FROM uqa_data_model.scan('readings','find',5)").rows[0]["reading"]
    assert db.sql("SELECT $1::text AS v", [value]).rows[0]["v"] == "-19"
finally:
    db.close()
```

Open the same file in Node.js from the same directory. The two implementations agree on the export identifiers, storage formats, ordering and semantic revision. They can have different artifact bytes.

```javascript
import { readFileSync } from "node:fs";
import uqa from "@cognica-io/uqa";
import { ticks } from "./ticks.mjs";

const pkg = ticks(uqa, readFileSync("package.json", "utf8"), readFileSync("ticks.mjs"));
const registry = new uqa.ExtensionRegistry([pkg]);
const db = uqa.open("clock.db", registry);
try {
  const query = "SELECT reading::text AS v FROM uqa_data_model.scan('readings','find',$1::bigint)";
  console.log((await db.sql(query, [5n])).rows[0].v);
} finally {
  await db.close();
}
```

In a browser, use the WASM SDK for both the package and the registry. Serve the two example files alongside this module. The database below belongs to the page's origin. On a fresh page, construct the registry again and call `Engine.openAuto(path, registry)` to read it.

```javascript
import * as uqa from "@cognica-io/uqa-wasm";
import { ticks } from "./ticks.mjs";

const manifest = await fetch(new URL("package.json", import.meta.url));
const source = await fetch(new URL("ticks.mjs", import.meta.url));
const pkg = ticks(uqa, await manifest.text(), new Uint8Array(await source.arrayBuffer()));
const registry = new uqa.ExtensionRegistry([pkg]);
await uqa.UQA.load();
const path = uqa.UQA.persistDir + "/clock.db";
const db = await uqa.Engine.open(path, registry);
try {
  await db.sql("CREATE EXTENSION IF NOT EXISTS ticks");
  console.log((await db.sql("SELECT '-19'::tick::text AS v")).rows[0].v);
} finally {
  await db.close();
}
await uqa.UQA.persist();
```

### Package callbacks

Use `ExtensionPackage.create` to build a single-version package from a script and descriptors, or construct `ExtensionPackage` from a manifest. Supply the implementation artifact as bytes. To check a manifest against a known contract, provide the canonical digest as `expected_digest` in Python or `expectedDigest` in JavaScript. Register every declared export before constructing the registry. Opening a database checks its installed contracts before invoking user codecs.

| Contract | Python | Node.js and browser WASM |
| --- | --- | --- |
| Type implementation | `bind_type(id, TypeCodec(...))` | `bindType(id, codec)` |
| Model and optional optimizer | `bind_model(id, model, optimizer)` | `bindModel(id, model, optimizer)` |
| In-memory database | `uqa.Engine(extensions=registry)` | `new uqa.Engine(registry)` in Node.js or `await uqa.Engine.inMemory(registry)` in a browser |
| Storage bytes | `bytes` | `Uint8Array` |
| Exact 64-bit integers | `int` | `bigint` |

A codec validates stored bytes and implements text input and output. Declare binary receive and send hooks separately. A query returns an `ExtensionValue` with a database and type identity, format and payload. Bind that value to another statement on the same database. Pass it as a direct SQL parameter. Node.js and browser applications can also wrap it with `SQLParam.scalar(value)`. Embedding the handle in a list, a map or a document raises an error. During model execution use `Payload` for a value of a declared type export.

Implement the model's configuration and record checks as synchronous functions. Its `begin` callback returns a synchronous generator. Yield `Read` to request a bounded page and inspect the returned records and continuation flag. Yield `Stage` with `Replace` or `Counter` changes to write through the transaction. Yield `Rows` in declared column order or `Documents` for a declared projection. A command returns its declared result. The migration callback can read the original definition and stage the new generation. If a later step raises an exception, the statement rolls back the staged changes.

Optimizer callbacks inspect the arguments, requested order, generations and available statistics. Use `Unknown` to distinguish an unbound argument from SQL NULL. Propose only declared paths, and provide work counts for the planner to price. The generator receives the selected access for the invocation. Callbacks must complete synchronously and must not reenter the engine.

In Node.js, await pending operations before making a synchronous call or closing the engine. This applies across sessions created by `newSession()` on the same database. A write can hold the shared writer while waiting for the event loop to run a callback. Asynchronous calls and cancellation remain available during that wait.

Python and Node.js backup and restore jobs use the engine's registry. Supply the matching packages on the engine that starts a restore, including for incremental backups. A browser saves the virtual filesystem with `UQA.persist()` after closing the database.

## Adding an extension

1. Put syntax-only behavior in `uqa-sql` and concrete execution behind an owning trait or engine boundary.
2. Define input and output carriers, error behavior, and type conversion.
3. Declare transaction class, volatility, mutation, and session sharing.
4. Define persistence and reopen behavior, or state that the extension is runtime-only.
5. Define cache dependencies and epoch invalidation.
6. Add unit tests for the implementation and engine integration tests for registration, execution, failure, rollback, and rebind.
7. Add binding and type-declaration coverage where the capability is exposed.
8. Update the workspace dependency policy if a runtime dependency edge changes.

## Source entry points

| Area | Path |
| --- | --- |
| Function traits | [`crates/uqa-engine/src/functions.rs`](../../../crates/uqa-engine/src/functions.rs) |
| Function registry | [`crates/uqa-engine/src/sql_registry.rs`](../../../crates/uqa-engine/src/sql_registry.rs) |
| FDW contracts | [`crates/uqa-fdw/src/lib.rs`](../../../crates/uqa-fdw/src/lib.rs) |
| QueryBuilder | [`crates/uqa-api/src/query_builder.rs`](../../../crates/uqa-api/src/query_builder.rs) |
| ML runtime | [`crates/uqa-ml/src/lib.rs`](../../../crates/uqa-ml/src/lib.rs) |
| Wire codec | [`crates/uqa-pg-wire/src/lib.rs`](../../../crates/uqa-pg-wire/src/lib.rs) |
