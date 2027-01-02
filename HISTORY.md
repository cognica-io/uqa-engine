# History

All notable changes to `uqa-engine` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.0] - 2027-01-02

UQA Engine 0.9.0 adds array subqueries, SQL XML expressions, filtered `COPY FROM STDIN` and per-table controls for automatic analysis. It improves multicolumn index scans, rollback after failed statements and repeated vector inserts. Native SQLite upgrades its storage mapping on first open. Read the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.9.0/docs/manual/reference/10-upgrading.md#090) before opening an existing database.

### Added

- `XMLEXISTS` evaluates XPath expressions against XML documents. Views and SQL functions preserve the `PASSING` syntax.
- SQL `XMLPARSE` accepts document and content expressions. Stored definitions retain the input mode and whitespace option.
- SQL `pg_identify_object`, `pg_identify_object_as_address` and `pg_get_object_address` expose catalog identities and resolve operator signatures, including overloaded operators in user schemas.
- `COPY FROM STDIN` accepts a `WHERE` condition on converted input values and defaults. A filtered row still consumes any sequence value allocated for its default.
- Tables can suspend automatic analysis or set a change threshold and scale factor. Use `default_statistics_target` for a session or `ALTER TABLE ... ALTER COLUMN ... SET STATISTICS` for a column. Column and table settings survive full and incremental backup.
- Rust applications can fit query scores to an expected count and a relevance ceiling, use upper-tail cosine calibration and combine dependent evidence. Count calibration applies to the entire candidate set before ranking.
- SQL supports `tsquery`, `regconfig` and `regdictionary` values. Text search predicates accept direct operands, arrays and quantified subqueries. The C API exposes each type for parameters and results.
- `ARRAY(SELECT ...)` constructs an array from a single query column in result order. It accepts correlated queries, empty results and rectangular arrays.
- Rust clients can read published epochs, term document frequencies and field metadata. Vector reads now support raw tensor ordinals, exact cosine ranking within a document set and field-wide cosine moments on brute-force, IVF, HNSW and DiskANN indexes. Full and incremental restores retain these statistics.

### Changed

- Native SQLite upgrades from mapping 26 to 28 when opening a 0.8.5 database. The upgrade records unit-vector sums and field locations for wide documents. Save a consistent copy before upgrading and take a new full backup afterward to start the next incremental chain.
- Arrow export, Arrow IPC and Parquet output use Apache Arrow Rust 59. The Parquet writer no longer pulls in the Thrift runtime affected by CVE-2026-58389.
- Restoring full and incremental backups to native SQLite now commits rows in bounded batches. The restored database stays unavailable until verification and publication finish.
- The `uqa-core` decoder API now capitalizes `JSON` in `JSONScalarProtocol`, `JSONValueDecoder` and `JSONReadError::InvalidJSON`. Update affected Rust imports and error patterns.
- Index builds that spill to disk can reuse key blocks during comparisons and keep the sort order in the remaining `work_mem`. This reduces reads from encrypted temporary files while preserving which duplicate key a unique index reports.

### Fixed

- Native SQLite reuses a validated HNSW graph across small transactions when only tuple headers changed before commit. A writer in another session can update the same graph without copying every stored vector.
- Failed statements and read-only rollbacks keep an unchanged persistent catalog and its value indexes. Ending an aborted transaction no longer repeats completed table recovery. SQL analysis reuses immutable table definitions across statements while enforcing each reader’s memory limit. A duplicate key no longer forces the next statement to scan unchanged table revisions. Single statements and SQL batches that fail before writing avoid copying unrelated memory tables. Updates reuse incoming foreign keys for the same table definitions. When automatic analysis updates one table during an unwritten statement, rollback keeps the newly observed statistics.
- When a query matches the leading key of a multicolumn B-tree and bounds the next key, the scan checks the range within the matching group. `ORDER BY` with `LIMIT` no longer walks the same range across unrelated groups.
- Native SQLite records field locations for wide documents. The first filtered scan can skip unrelated JSON payloads after an open or restore. Repeated scans can also reuse decoded columns when document IDs follow heap order.
- Large statements fit the original planning memory budget again. Function calls in `FROM` keep the source position used to report routine resolution errors.
- Restoring a backup with a subquery in a rule condition releases the condition workspace before validating dependencies. Small rules fit the original catalog memory limit again.
- Direct scans keep column aliases on the table source. Queries without a table no longer reserve space for scan aliases in every query block.
- The planner uses sampled column widths to estimate heap and index scans. Direct projections in SQL plans carry these widths through aliases, repeated fields and star expansion. `EXPLAIN VERBOSE` lists the output expressions of direct scans in all four formats.
- `EXPLAIN` shows the scan inputs and index conditions selected for joins and scalar subqueries. If a unique index is replaced by a nonunique one, inner and left joins return every match for a repeated key.
- Index filters preserve SQL NULL semantics for comparison bounds, including either end of a range.
- A limited query with a parameterized range can seek to its index bound and stop after the requested rows even without `ORDER BY`.
- A syntax error in a direct Cypher query aborts the active transaction or savepoint. Rolling back to the savepoint restores the previous state.
- Prepared writes contribute to automatic analysis when they commit. Changing analysis options on a memory table preserves the previous sample and pending change count.
- Apache AGE graph and label functions resolve through `ag_catalog`, accept named arguments and expose their signatures and defaults in the PostgreSQL catalogs. Unqualified calls require `ag_catalog` on the search path.
- Index declarations now report missing or incompatible operator classes before selecting a physical index builder.
- `CREATE INDEX ... USING hash` supports single-key equality lookups. Scans recheck matching rows when distinct values share a hash code.
- The AGE catalog exposes operator families, classes and support routines for `graphid` and `agtype`. Unique B-tree indexes on `agtype` reject equal numeric values such as `2` and `2.0`.
- SQL preserves graph types when casting graph IDs, vertices, edges and paths and when selecting fields from graph rows. Graph operators use the selected SQL argument types, including the precision of mixed numeric inputs.
- Each Apache AGE label allocates graph IDs independently. Graphs can store different vertices and edges under the same ID. Reusing a label number starts a new sequence and preserves existing edge endpoints through full and incremental restores.
- An isolated write to a previously analyzed nonempty table no longer starts automatic statistics collection after one minute. Automatic refresh waits until recorded changes exceed the table threshold. Explicit `ANALYZE` remains available at any time.
- Opening a copied or restored database recovers the transaction IDs of existing rows. The first UPDATE or DELETE can now modify rows imported without an insertion command ID.
- Unfiltered `COUNT(*)` on a local table uses the visible row count when no row values are needed. This avoids reading and sorting tuple locations on persistent stores.
- Compressed SQLite databases avoid a second disk synchronization when closing a plain rollback journal whose last write has already been synchronized. Writes and truncation after that point still require synchronization.
- If a notification listener cannot bind and transaction rollback also fails, the SQL error retains the original listener diagnostic. The rollback error is available separately in the diagnostic detail.
- SQL sessions opened after a restart reuse the committed catalog on native SQLite databases. Previously, each new session could reload every table definition until the next schema change.
- Row locks now match only the names visible in the `FROM` clause. When unaliased relations in different schemas share a name, `FOR UPDATE OF` selects both. `VALUES` retains its ordering and row limits in subqueries and inserts, and an invalid lock reports the requested strength after expression analysis.
- Aggregate and window calls are checked in the query level and clause that owns them. Diagnostics identify the offending call. Aggregates used only by sorting, duplicate elimination or a window now determine the grouping of the query.
- Missing relations in queries and cursor declarations report the position of the original table name, including qualified names and aliased sources. PL/pgSQL reports the location inside the embedded statement.
- Filtered cursors retain only matching rows from shared pages and check for cancellation before reading the next page. A cancelled scan now reports SQLSTATE `57014` even when the filter rejected every row on the previous page.
- Cursors accept explicit `SCROLL` and `WITH HOLD` when only a nested query locks rows. Locks in `VALUES`, `LIMIT` and `OFFSET` subqueries now participate in statement locking and disable implicit backward movement.
- Opening a database checks the routines used by each stored view without copying its query plan.
- The optimizer charges pending scalar subqueries to the planning request. It also selects scan paths for subqueries in a set operation's `LIMIT` and `OFFSET` clauses. Subqueries in stored views can read folded CTEs even when a table has the same name.
- PL/pgSQL reuses one prepared expression for the record layout, return type and value of a recursive call. Nested calls keep less temporary state on the native stack.
- `ON CONFLICT` matches expression indexes built with `IN` or `NOT IN` to equivalent `ANY` or `ALL` comparisons. Different operand types, operators and array elements still distinguish the keys.
- Memory backups preserve the positions of expanded row fields in stored SQL functions alongside array subqueries.
- Array comparisons using `ANY`, `SOME` and `ALL` apply the selected Boolean operator to each element, including pattern and regular expression operators in stored functions and views.
- Restoring a view preserves nested query inputs and follows the same function dependencies in named and positional catalog records.
- When a stored call lacks collation metadata, the database recovers it from the selected function. This keeps text case conversion distinct from range bounds and user-defined functions named `lower` or `upper`.
- String-form SQL and PL/pgSQL routines apply the call's input collation to collatable parameters. PL/pgSQL declarations can select a local collation with `COLLATE`.
- Nested scalar queries retain outer column references when compiled from SQL, including in stored views.
- `initcap` follows ICU dictionary word boundaries when a repetition mark precedes cased text, including in stored expressions.
- PL/pgSQL exposes exception fields through `GET STACKED DIAGNOSTICS` and accepts object names in `RAISE ... USING`. PostgreSQL clients receive separate schema, table, column, data type and constraint fields. Foreign key action errors include the SQL statement that failed.
- PL/pgSQL assigns diagnostic values using their declared SQL types. Prepared assignments and runtime conversions retain the selected cast and respond to changes in its function.

## [0.8.5] - 2026-12-26

UQA Engine 0.8.5 adds deferrable keys, partition key collations and scan details in `EXPLAIN`. Ordered queries can stop an index scan once they have enough matching rows. Rust applications that use only `uqa-client` no longer compile the SQL parser or analyzer. Native SQLite upgrades its storage mapping on first open. Read the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.8.5/docs/manual/reference/10-upgrading.md#085) before opening an existing database.

### Added

- `ANALYZE` records physical order correlation and its ordering operator for table columns and index expressions. The statistics survive reopening and full or incremental restore.
- `EXPLAIN` identifies sequential, index, index-only and bitmap scans for direct table reads, including the selected relation, index and condition. `EXPLAIN ANALYZE` shows how many rows an index-only reader served from index entries and how many required fetching the underlying row.
- Partition keys accept `COLLATE` on columns and expressions. Range comparisons, list membership, hash routing and unique index checks use the selected collation after reopening and restoring a database.
- `PRIMARY KEY` and `UNIQUE` support `DEFERRABLE` and `INITIALLY DEFERRED`. Key swaps can complete in one statement, and `SET CONSTRAINTS` can postpone or force transaction checks.
- `ALTER TABLE ... ADD CONSTRAINT ... USING INDEX` can turn an existing unique index into a primary key or unique constraint. The index keeps its OID, storage and foreign key dependencies.
- SQL `age(xid)` measures signed transaction ID distance from a stable reference without assigning a new transaction ID.
- `SYSTEM_USER` reports NULL in the absence of an external authentication identity.
- SQL supports Unicode 16 normalization, normalization predicates, character assignment checks and Unicode version queries. Stored definitions preserve keyword and ordinary call syntax.
- SQL exposes `jsonb_hash`, `jsonb_hash_extended`, `hash_numeric` and `hash_numeric_extended` for JSONB and numeric values.
- SQL converts JSON and JSONB objects and arrays into records with declared columns or a composite base. `jsonb_populate_record_valid` checks the conversion.
- `generate_series` supports exact numeric steps, timestamp intervals and calendar arithmetic in an explicit or session time zone. Queries, lateral sources and stored views use the same PostgreSQL overloads. The last numeric term is retained even when the next step exceeds the numeric range.
- `age` resolves the one- and two-argument timestamp overloads before execution. It compares zoned timestamps in the session calendar, including across changes in the UTC offset.
- Stored table and domain constraints preserve SQL value functions and their precision. The catalog exposes `num_nulls` and `num_nonnulls` as variadic procedures.
- PostgreSQL routine metadata now includes variadic multirange constructor arguments, the default targets for statistics resets and the declared costs of visibility, privilege and object description functions.
- SQL accepts `jsonpath` values in tables, views, CHECK constraints, parameters and query results. JSON path calls share their selection and predicate behavior in expressions and function sources. The C API exposes `UQA_TYPE_JSONPATH`.
- SQL preserves the `point` type of a coordinate pair in query results, function sources, tables and views. The `pg_type` catalog reports its raw array subscript handler. The C API exposes `UQA_TYPE_POINT` and formats the coordinates as SQL text.
- SQL supports `date_bin` for both timestamp types and `to_timestamp(text, text)` for formatted input with time zones and fractional seconds.
- SQL supports `substring` on fixed and varying bit strings, SHA-2 digests over `bytea`, and `scale`, `min_scale` and `trim_scale` for exact decimals.
- SQL exposes `jsonb_exists`, `jsonb_exists_any` and `jsonb_exists_all`. The corresponding operators use the same PostgreSQL procedures in queries and stored expressions.

### Changed

- Rust applications that use only `uqa-client` no longer build the SQL compiler or PostgreSQL parser. The embedded engine and HTTP client share SQL parameters, result types and the asynchronous interface through `uqa-sql-types`. The `uqa_client` and `uqa_sql` imports for these types and the HTTP wire format are unchanged. SQL compiler users can import `uqa_sql::ExpressionTypeName` for `from_expression_type_name_with_control` and `uqa_sql::SetColumnCollation` for `common_column_collation`.
- `TRUNCATE` on native SQLite switches to an empty heap and keeps index definitions without deleting each committed row and index entry. Catalog reads and backups exclude the detached generation while older snapshots retain it. Database vacuum reclaims the detached storage once those snapshots release it.
- Workspace release builds optimize the SQL engine, planner, executor, storage and core libraries for throughput. Other packages keep their existing optimization settings.
- In-memory scans reuse the field layout across a page when all rows share it. Grouping on two short text columns can encode both values directly from the projected row.
- SQL comparisons can read scalar values directly from a prepared column or a resident constant. Joins and correlated subqueries build fewer copies of column lookup metadata.
- Rust callers constructing a raw `PartitionSpec` initialize `collations` with an empty vector. Analyzed keys retain their collation OIDs in ordinal order. Implementations of `unique_index_keys` return both the key definitions and the index column order for inherited unique indexes.
- Rust callers constructing `TableKeyConstraint` or `ForeignKey` directly set `partition_copy` to false for local declarations. The catalog image records the origin of copied keys across detach and restore.
- Rust `FunctionCallSyntax` adds `Normalize`, `IsNormalized`, `Position`, `Overlay`, `TrimBoth`, `TrimLeading`, `TrimTrailing`, `Substring`, `SimilarSubstring`, `TimeZone`, `Overlaps`, `CollationFor` and `SystemUser`. Exhaustive matches must cover these forms.
- The Rust variant `FunctionValueBinding::SQLValue` carries a `SQLValueExpression`. Exhaustive matches on function value bindings need an arm for this variant.
- Rust `ColumnType` and `OperandType` now use `JSON` and `JSONB`. The dispatch variant for sorting a JSON array is `ArraySortJSON`. The JSON extraction variants are `JSONExtractPath` and `JSONExtract`. The function declaration type is `JSONExtractPathFunction`. The serialized dispatch tags are unchanged.
- The Rust types in `uqa_core::json` now use `JSONReader`, `JSONReadError`, `JSONReadWork`, `JSONEvent`, `JSONExpected` and `JSONToken`. Update Rust imports that used the `Json` prefix for these six names. The JSON representation and stored data are unchanged.

### Fixed

- Correlated subqueries and `= ANY` can use indexed text keys. `EXPLAIN` resolves unqualified relations inside nested subqueries using the statement's namespace. [#1722](https://github.com/cognica-io/uqa-engine/issues/1722) [#1730](https://github.com/cognica-io/uqa-engine/issues/1730)
- A full composite key can locate a row directly even when its individual columns have many duplicates. A required equality can bound both branches of an `OR` in a pagination filter. [#1728](https://github.com/cognica-io/uqa-engine/issues/1728) [#1729](https://github.com/cognica-io/uqa-engine/issues/1729)
- `UPDATE` and `DELETE` can use indexed target keys with subqueries, `FROM` and `USING`. [#1727](https://github.com/cognica-io/uqa-engine/issues/1727)
- Keyset queries can stop an ordered index scan once enough rows pass the filter for `OFFSET` and `LIMIT`. Cursors can also read in index order and evaluate output expressions at each `FETCH`, including after a session time zone change. When a sort is necessary, volatile and expensive output expressions independent of the sort run on demand. [#1716](https://github.com/cognica-io/uqa-engine/issues/1716)
- Direct vector writes survive composite attribute changes and renames or drops of unrelated columns.
- Altering a composite type preserves the stored row's position and tuple metadata. Index lookups use the updated fields, including after a full or incremental restore.
- Registering a virtual text field through the document API indexes existing rows and subsequent writes. Rebuilding the text index or renaming a composite attribute keeps these rows searchable.
- A sequential scan selected after `ANALYZE` now uses the same page and per-row costs in the plan estimate and in access path selection.
- Catalog deletions lock parent tables before their descendants in the same order as statistics collection, preventing a deadlock when dropping a collation used by a partition key.
- Distinct rows, grouped outputs, window peers, set operations and recursive queries use the selected collation. Conflicts identify both collations by their current catalog names.
- Concurrent transactions can rename different constraint indexes on one table independently. A conflicting relation name reports a duplicate name after the competing transaction commits.
- A partition can supply an existing UNIQUE index for a primary key added to its parent. The child keeps its constraint name and kind. `pg_constraint` and `pg_depend` link each partition key and foreign key to its direct parent.
- `ALTER COLUMN TYPE` reports dependent views, rules, triggers, policies, SQL routines and generated columns before rewriting data. Collation changes rebind CHECK constraints and index expressions and reject conflicting existing rows atomically.
- Triggered commands reject conflicting schema changes on tables in use by the running statement, including data-modifying common table expressions and cascaded truncations.
- Trigger `WHEN` and rule `WHERE` conditions resolve whole rows and individual fields in their event scope. Table events expose the applicable row version attributes. Statement triggers skip false and NULL predicates, including on commands that affect no rows.
- `pg_depend` reports the system attributes read by rewrite rules, including references through relation aliases and nested queries.
- SQL resolves schema-qualified columns and stars from same-named tables in joins, nested queries and stored views. An ambiguous table reference reports SQLSTATE `42P09`. A scalar subquery in a join condition sees the join inputs, and a subquery in a lateral `VALUES` row can read the current outer row.
- Array indirection preserves the analyzed column name of a scalar subquery. In rule actions a local name exposed by that subquery takes precedence over the event row.
- Preserve subtotals and grand totals when a query reads only the aggregates of a grouped subquery or when one output expression uses multiple aggregates.
- ALTER COLUMN TYPE accepts schema-qualified references to the original table in USING expressions, including when an earlier schema has a table with the same name.
- Stored SQL functions retain the target relation of a schema-qualified UPDATE or DELETE when they bind additional sources.
- Sequential scans and mutations visit visible row versions in heap order, including after a key change, rollback or restore. Index lookups retain the original position across same-page updates that preserve indexed values.
- B-tree index builds report the first duplicate key compared by PostgreSQL 18, including when a table contains several conflicting keys.
- Schema-qualified column and star references use the selected relation identity. A hidden table name suggests its visible alias when the name resolves to the same relation.
- SQL diagnostics distinguish a missing table from an unavailable row in `INSERT` sources and unmatched `MERGE` actions. The error detail identifies the table by its range alias.
- Trigger, rule and policy errors use the catalog name of the affected relation. Notices from `DROP ... IF EXISTS` preserve explicit schema qualification and decode quoted identifiers.
- Grouping sets distinguish equal-valued output positions, including the fields of an expanded row. An omitted grouping key becomes NULL while independent constants keep their values.
- SQL preparation releases parameter and function selection workspace before analyzing nested calls, preventing stack overflow on collated string expressions.
- SQL preserves duplicate field positions when expanding a record from a subquery or storing a row constructor in a view or SQL function. View definitions preserve the fields selected by `USING` and resolve `ON` against the join inputs even when an enclosing alias hides them.
- SQL routine bodies resolve fields of composite parameters after visible columns. Function qualification disambiguates shadowed arguments, and row constructors can supply named composite arguments.
- SQL expands `(expression).*` in `SELECT`, `RETURNING`, `VALUES` and row constructors with the field types, collations and evaluation order of PostgreSQL 18.
- Stored SQL definitions preserve keyword and ordinary function syntax. Pretty-printed views retain PostgreSQL grouping for comparisons, concatenation, arithmetic and nested Boolean expressions.
- `TRIM` honors byte sets for `bytea` and removes only spaces by default for text. `OVERLAY` preserves byte and bit strings. Time zone conversions accept `time with time zone` values.
- Row locks retain key reservations directly during acquisition and release, avoiding a temporary relation name for each key.
- Range and multirange functions in `FROM` keep the selected endpoint type, including for empty ranges and NULL inputs. A fixed constructor takes precedence over a variadic expansion with the same input types. Range predicates infer the type of an untyped argument from a related range or multirange in projections and in `FROM`.
- Scalar built-ins in `FROM`, `LATERAL` and `ROWS FROM` produce one row per call, including NULL results. The selected overload determines the output type, and `WITH ORDINALITY` counts that row.
- SQL expands functions that return domains over composite types and `unnest` over composite and record arrays into fields in `FROM`. Whole-row references retain the declared type, and anonymous records require matching column definitions.
- The Node.js in-memory `Engine` constructor rejects file paths and excess arguments before loading the native addon. It still accepts an optional extension registry.
- `unnest(tsvector)` uses its declared OUT columns and rejects a redundant column definition list.
- A scalar table function keeps its result type when its column is renamed. A reference to the source alias reads the value, including its collation and SQL NULLs.
- JSON expansion retains duplicate keys and original member text. Raw array elements preserve Unicode escapes, and malformed escapes produce diagnostics at character boundaries. JSONB expansion returns typed values in canonical order. Both distinguish JSON null from SQL NULL and report invalid input and wrong container shapes separately.
- `current_schema` and `current_schemas` allocate the temporary schema when `pg_temp` is first on the effective search path and respect database privileges and transaction rollback.
- `div` truncates the exact quotient. `gcd` and `lcm` preserve decimal scale and check the selected integer width for overflow.
- JSONB key tests recognize top-level strings and skip NULL elements of key arrays.
- Persistent constraints can store packed bit constants, including empty and partial-byte values.
- SQL text and JSON timestamp output use the session time zone at the represented instant, including historical offsets and daylight saving transitions.

## [0.8.0] - 2026-12-18

UQA Engine 0.8.0 adds SQL extension packages with custom types, transactional data models and planner integration. It also adds two-phase commit, PostgreSQL server statistics and binary COPY. SQLite native upgrades its storage mapping on first open. Before upgrading, keep a consistent copy of the database files and read the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.8.0/docs/manual/reference/10-upgrading.md#080).

### Added

- C11 and C++17 applications can [register extension packages](https://github.com/cognica-io/uqa-engine/blob/v0.8.0/docs/manual/internals/08-extension-points.md#authoring-a-package-in-c) before opening or restoring a database. The C API supports type codecs, typed parameters and results, data models, optimizer callbacks and model migrations. Full and incremental restores use the destination registry or inherit it from the authorizing engine.
- The Rust time-series example can store exact rational measurements and migrate existing binary64 values without rounding. Typed scans accept both stored and prepared bounds. Sorts preserve extension values in temporary files.
- The PostgreSQL TCP listener supports prepared queries, portal descriptions, mixed text and binary parameters and results, and COPY streams. Rust and CLI COPY also support binary data, including registered extension types.
- Python, Node.js and browser WASM applications can register extension packages before opening a database. Packages can implement SQL types, transactional data models and optimizer callbacks. The ticks example opens the same database from Python and Node.js.
- Rust data models can propose access paths and report keys, work and row estimates to the SQL planner. EXPLAIN shows the selected access, candidate predicates and costs. The examples cover indexed time-series windows and dictionary lookups.
- SQL can create, rename, move and drop data model instances, transfer ownership and grant or revoke individual operations. A command can apply a JSONB batch atomically. A declared migration can replace the instance format and configuration. Both operations participate in transactions and incremental backups. The instance and operation catalogs are available as SQL table functions. Typed model scans support prepared parameters, LATERAL joins, views and operation grants. Instance owners can collect per-section record counts and byte totals with `uqa_data_model.analyze_instance`.
- The Rust extensibility example includes a time-series package with compound keys, time and value indexes, transactional counts and an explicit upgrade that adds sample quality.
- Rust extension packages can declare typed data models and register resumable implementations. Registration checks access paths, storage sections, limits and migration edges. Scans can return typed rows or ordered document IDs. Model records and counters participate in transactions and in full and incremental backups.
- Ranges can select a user-defined B-tree operator class for their endpoints. Range and multirange comparisons, containment, ordering and unique indexes use the selected class even after it is renamed.
- Added operator class selection for B-tree index keys. Index definitions, unique checks, conflict inference and clustering use the selected class, including after a class rename. Integer B-tree comparison routines can be called from SQL. A default B-tree class can supply ordering and grouping for a registered base type. Joins, row comparisons, membership tests, `IS DISTINCT FROM` and `NULLIF` resolve declared operators. Views retain selected array operators across search path changes. Unique indexes reserve equivalent keys until transaction completion, including keys removed by an update or delete.
- Added `CREATE`, `ALTER` and `DROP` for operator classes and families. The access method catalogs and visibility functions include declared objects and their support routines. Full and incremental backups preserve membership and dependencies.
- Added `CREATE OPERATOR`, `ALTER OPERATOR` and `DROP OPERATOR`, including extension members, prefix and binary overloads, commutators and negators. Views retain their operator references across procedure renames, reopen and full or incremental restoration.
- Added `regoper`, `regoperator`, `to_regoper`, `to_regoperator` and `pg_operator_is_visible`. C type descriptors expose `UQA_TYPE_REGOPER` and `UQA_TYPE_REGOPERATOR`.
- Added `CREATE CAST` and `DROP CAST` for SQL types, including extension types. Casts appear in `pg_cast` and retain their support functions across renames, reopening and incremental restore.
- Added `array_to_json` and the optional line break argument to `row_to_json`. SQL quoting, array text conversion and JSON construction use the registered output function for extension values.
- `CREATE TYPE name (...)` can complete a shell using registered package input and output functions. The type keeps its OID and acquires a generated array, storage attributes and dependencies on its support functions. Casts, table columns and array input and output use the registered type. Full and incremental backups preserve stored values. C type descriptors report `UQA_TYPE_EXTENSION` for the completed type.
- Superusers can bind `LANGUAGE C` type functions to registered package symbols. An input function can pass its value directly to an output function while the type is still a shell. The catalog retains their module, symbol, operation and type dependencies across shell completion, reopen and backup restoration.
- Rust extensions can declare versioned type codecs in a package, bind host implementations at startup and validate bounded text, binary and storage representations. The database retains the logical contract while the application supplies the implementation on each open.
- Added `CREATE EXTENSION`, `ALTER EXTENSION` and `DROP EXTENSION` for registered SQL packages. Installations retain their version, owner, schema, member objects, initial privileges and dump configuration across reopen and full or incremental restore.
- Rust applications can register SQL extension packages before opening a database. The `pg_available_extensions` and `pg_available_extension_versions` views show registered versions, including those reachable through update scripts. Registration alone leaves the installed catalog unchanged.
- Added `PREPARE TRANSACTION`, `COMMIT PREPARED` and `ROLLBACK PREPARED`. Set `max_prepared_transactions` above its default of zero at database startup to enable two-phase commit. `pg_prepared_xacts` lists pending transactions and `pg_locks` shows their locks with a null process ID. Full and incremental backups retain pending changes to rows and catalog definitions along with their locks.
- Added `pg_stat_replication` and `pg_stat_wal_receiver` for WAL workers registered through the Rust API. A failed progress update preserves the last report and the worker's claim. When a sender releases a slot, `pg_replication_slots.inactive_since` records the release time without advancing the slot.
- Full and incremental backups preserve permanent replication slots and their log positions. Restored databases start without temporary slots, active senders or receivers.
- Added physical and logical replication slots, including temporary slots, copying, advancement and removal. `pg_replication_slots` reports slot state and `pg_stat_replication_slots` reports logical decoding activity.
- Added per-table synchronization progress in `pg_subscription_rel`, live worker activity in `pg_stat_subscription` and error and conflict counts in `pg_stat_subscription_stats`. Full and incremental backups preserve table progress. Restores start with no active workers and fresh counters.
- Added `CREATE SUBSCRIPTION`, `ALTER SUBSCRIPTION` and `DROP SUBSCRIPTION`, with ownership checks and subscription definitions in `pg_subscription`.
- Added `Engine::set_subscription_publisher` for host-managed publisher operations. A subscription can be configured offline with `connect = false`.
- Added all six `has_any_column_privilege` overloads for checking table grants and grants on individual columns.
- Full and incremental backups now preserve subscription definitions, grants, replication origins and dependent views.
- Added session and transaction controls for replication origins. `pg_replication_origin_status` reports local and remote log positions. Full and incremental backups preserve progress even when no table changes.
- Added transactional replication origin registration, lookup and removal, with shared identifiers in `pg_replication_origin` and full and incremental backup support.
- Added the `pg_lsn` type for log positions, with unsigned ordering, exact byte differences, numeric offsets and binary output. Columns, indexes and arrays retain these values across full and incremental backups.
- Added publication DDL, the four publication catalogs, membership and eligibility functions, and replica identity checks for published changes. Full and incremental backups retain publication owners, options, column lists and row filters.
- Added server and backend I/O and WAL statistics, SQLite checkpoint counts, archive, background writer, recovery prefetch and SLRU reports, and independent resets for shared and backend counters.
- Added `pg_stat_database` and `pg_stat_database_conflicts` with per-database activity, snapshot reads, temporary file usage and privileged reset through `pg_stat_reset()`.
- Added table, index and sequence I/O statistics. DiskANN reports logical page reads and cache hits for each selected index. Sequence reservations distinguish shared position access from session-local values.
- Added table and index activity views with sequential, point and bitmap scan counts, transaction-local statistics and per-index reset. Range scans now use both bounds when selecting candidate rows.
- Added transaction-local and published table write counters, including heap-only updates and updates that move to another page. With `track_counts` enabled, the engine also reports time spent in `ANALYZE` and `VACUUM`. Published write counts include rolled-back attempts. Live and dead tuple estimates reflect the transaction outcome.
- Added `pg_stat_user_functions` and `pg_stat_xact_user_functions` to report call counts, total time and self time for each overload. Set `track_functions` to `pl` for PL/pgSQL or `all` to include SQL functions. Use `pg_stat_reset_single_function_counters(oid)` to reset one overload.
- Function and table statistics now honor `stats_fetch_consistency`. Call `pg_stat_force_next_flush()` to request publication when the session next becomes idle outside a transaction.
- Added `pg_config`, `pg_file_settings`, `pg_hba_file_rules` and `pg_ident_file_mappings`. A Rust host can publish a complete file snapshot for inspection across sessions.
- Added `CREATE INDEX CONCURRENTLY` and `REINDEX CONCURRENTLY`. The progress view reports writer waits, key construction, validation and waits for old snapshots. Full and incremental backups retain the committed index state after a failed build.
- Added `REINDEX` for individual indexes, tables, partition trees, schemas and the current database. The `pg_stat_progress_create_index` view identifies the index being rebuilt. Rebuilding a local index changes its `pg_class.relfilenode` and preserves its OID.
- Added collection of extended statistics in `ANALYZE`, the `pg_statistic_ext_data` catalog, the `pg_stats_ext` and `pg_stats_ext_exprs` views, and `pg_mcv_list_items`. Full and incremental backups retain collected values.
- Added extended statistics definitions, ownership, comments and dependency tracking, with SQL reconstruction and the `pg_statistic_ext` catalog.
- Added `CLUSTER`, `ALTER TABLE ... CLUSTER ON`, and `ALTER TABLE ... SET WITHOUT CLUSTER`. The `pg_stat_progress_cluster` view reports heap copies and index rebuilds for `CLUSTER` and `VACUUM FULL`.

### Fixed

- `GROUP BY` now recognizes `IS NULL` and `IS NOT NULL` tests on scalar and row values when the key is written as an expression, an output alias or a column number. Grouping also matches the complete conditions of `BETWEEN`, `IN` and `CASE` expressions.
- `COPY FROM` now reads the numeric arrays that `COPY TO` writes for `VECTOR(N)` and `TENSOR(N)` columns in text and CSV files. SQL casts and assignments accept the same input. Invalid dimensions or non-finite elements roll back the entire import.
- The C API now releases table and aggregate callback state when the factory returns `UQA_OK` after recording a callback error. The SQL operation still reports the original failure.
- Completing a read transaction releases its storage snapshot even when its catalog definitions remain cached. A subsequent `VACUUM` can reclaim old versions without closing the reader session.
- Changing an indexed column's type selects the new type's default operator class and preserves compatible nondefault classes. Attaching a partition can reuse a matching primary key or unique index.
- Stored views retain the operand conversions selected by numeric operators. `pg_get_viewdef` shows those conversions when reconstructing the expression.
- Deep joins now use bounded work stacks during plan construction, optimization, scalar rewrites and window normalization. Subqueries in `ON` clauses keep their original order.
- Table binding reuses column lookup indexes when attaching system columns and publishes query metadata in a single pass.
- Mutation commands without RETURNING omit the row description. Enum comparison functions resolve unknown labels against the concrete enum type selected for the call.
- `CREATE INDEX` again reports invalid storage parameters before errors in plain key columns, included columns and volatile key expressions. Errors in the predicate still take precedence.
- Native SQLite now checks `PRIMARY KEY` and `UNIQUE` constraints without loading entire indexes when automatic statistics collection finishes during an `INSERT`.
- Fixed the case-insensitive ordering of parameter names in `SHOW ALL` and `pg_settings`.
- Reclaimed disk space in the shared lock registry when a shorter relation identity replaces a large one.
- Preserved the declared argument positions when built-in functions with fixed signatures receive named arguments in a different order.
- Routine declarations, `GRANT` and `REVOKE` preserve quoted type names. For example, `pg_typeof("any")` identifies the built-in function, and a type named `"integer"` remains distinct from the SQL type `integer`.
- The engine reports column type errors in declaration order, including record columns in `FROM` and `ROWS FROM`. Unqualified names follow `search_path`. Explicit schema names and SQL keywords such as `integer` keep their meaning. Views retain the selected types and array dimensions of record results when the search path changes.
- Fixed precision and scale handling in `numeric` declarations and casts. For example, `12.34::numeric('3','1')` returns `12.3`. Invalid modifiers report the corresponding syntax, integer input or range error.
- `char(n)` and `varchar(n)` now enforce PostgreSQL’s length limit of 10,485,760 characters. Casts to `bpchar` accept quoted lengths. The engine rejects extra arguments in `pg_catalog.interval` declarations.
- `CREATE FUNCTION`, `regtype` and `regprocedure` now validate type modifiers before resolving a signature. For example, `numeric(0)` raises an invalid precision error. Valid lengths and precisions do not constrain function arguments or results, and they do not create separate overloads.
- Only new columns expand `serial` into an integer and an owned sequence. `ALTER COLUMN ... TYPE serial` looks up a type named `serial`. If it selects a domain, the column inherits its constraints. Sequences require a built-in integer type. `CREATE SEQUENCE` validates options before checking the destination schema. With `IF NOT EXISTS`, it checks the schema and name first.
- Fixed a stall when concurrent readers recovered a compressed SQLite database after a writer exited. One reader now checks the abandoned rollback journal while other readers wait. This also lets an idle `LISTEN` session recover a committed notification when its sender exits before waking it.
- Fixed a race in `pg_stat_activity.backend_xmin` when a serializable, read-only, deferrable transaction replaced an unsafe snapshot. A new snapshot that sees committed rows no longer counts their writer as running.
- Fixed calls to host-registered aggregates that share a name with a built-in function. Grouped, ordered, filtered and windowed calls now pass the original arguments to the callback. Explicit `pg_catalog` qualification still selects the built-in function.
- Fixed `every(boolean)` in grouped queries, filtered aggregates and window frames. It now uses the same boolean conjunction as `bool_and`.
- Kept the selected aggregate overload when inferring result types, grouping rows, evaluating window frames and merging spilled results. Grouping on projected columns reads their values directly without preparing duplicate expressions.
- Matched PostgreSQL's display of quoted function and procedure names in overload errors, including embedded quotes and named arguments.
- Reduced stack use when planning scalar subqueries in `VALUES` rows and window definitions. This fixes a stack overflow on threads with small stacks.
- Preserved the Emscripten toolchain when rebuilding libxml2 for WebAssembly.
- Included the shared Rust benchmark sources in Python source distributions so the packaged Cargo workspace can resolve its benchmark targets.
- Kept a session's tuple block reservation after it rolls back a heap replacement.
- Charged nested array types in catalog views such as `pg_hba_file_rules` to the query memory budget.
- Kept cached row counts across a concurrent `ANALYZE` on SQLite native, SQLite KV and redb when the table contents are unchanged. This avoids a full table scan on the next count.
- Fixed a spurious `tuple concurrently updated` error when `GRANT` or `REVOKE` waited across a catalog refresh after `VACUUM FULL`.
- Refreshed heap and index populations in `pg_class` after a rewrite. Repeatable-read transactions retain their view of the original rows across heap rewrites.
- Rebuilt expression indexes after copying all rows during a full heap rewrite. Each index now sees the complete replacement heap.

## [0.7.5] - 2026-12-11

This release adds row security policies, SQL large objects and event triggers for login and DDL. Progress views expose active maintenance, index builds, COPY operations and full or incremental backups. Before upgrading a persistent database, close all processes using it and retain a consistent copy. [Upgrade from 0.7.0](https://github.com/cognica-io/uqa-engine/blob/v0.7.5/docs/manual/reference/10-upgrading.md#075)

### Added

- Added `pg_stat_progress_basebackup` to report full and incremental backup writes, sender activity and completion of the database image stream.

- Added `SKIP_LOCKED` support to `VACUUM` and `ANALYZE`. Both commands continue with the other target tables when a selected relation is busy.
- Added `pg_stat_progress_create_index` and `pg_indexam_progress_phasename(oid, bigint)`. Ordinary index builds report their heap scan, B-tree tuple loading and partition completion, including reuse of existing child indexes.

- Added `pg_stat_progress_vacuum` to report the relation, phase, heap blocks scanned and vacuumed, and indexes processed during final index cleanup by an ordinary `VACUUM`. The view reports the running session’s `maintenance_work_mem` allowance in bytes. The planner receives the measured row count when final cleanup completes. Cancelling while that update is waiting preserves the previous count.
- Ordinary `VACUUM` now honors `INDEX_CLEANUP OFF` and can reclaim obsolete B-tree entries for a selected table while preserving older readers. Its heap scan reports progress on blocks whose rows have all been deleted or rolled back. VACUUM and VACUUM FULL reclaim committed row versions after the last transaction or cursor that can still read them releases its snapshot. Full and incremental backups preserve the result. Physical headers retain the document and inserting transaction of a locked or retired row version through heap pruning and backup restore. Memory, native SQLite, SQLite Key/Value and redb retain versions installed before a statement or savepoint rollback, including inserts and replacements rejected by an immediate unique index or a view check. A failed UPDATE, MERGE UPDATE or ON CONFLICT DO UPDATE leaves the original row visible with its physical retirement recorded. B-tree expression keys and partial-index predicates run before view check options, so the first failing operation supplies the SQL error.

- Added `pg_stat_progress_analyze` to show which relation ANALYZE is sampling, how many table blocks it has scanned and which child it is processing. ANALYZE supports per-table column lists, multiple targets and `ONLY`. Maintenance checks permissions independently for each selected relation. Full-table ANALYZE now records expression-index distributions and partial-index row estimates. Renaming an index column preserves its statistics.

- Added `pg_stat_progress_copy` and `pg_stat_get_progress_info(text)` to inspect active COPY operations, including the target relation, bytes transferred and rows processed.

- Added database event trigger definitions in `pg_event_trigger` and PL/pgSQL handlers for client login and the start and end of DDL commands.

- Added `pg_backend_memory_contexts` and `pg_get_backend_memory_contexts()` to inspect the current session's memory, including prepared plans, cursors and compiled regular expressions.
- Added `pg_aios` and `pg_get_aios()` to inspect active storage file requests, their byte ranges and their completion status.

- Added `pg_shmem_allocations` and `pg_shmem_allocations_numa` to inspect the database's shared memory. `pg_numa_available()` reports whether the host supports NUMA queries.

- Installed the PostgreSQL predefined roles and the three default grants to `pg_monitor`. The database owner is an implicit member of `pg_database_owner`. The read, write and maintenance roles grant their corresponding object privileges.

- Enabled row security for table reads, row locks, inserts, updates, deletes and merges. Policy checks use the row selected by the command, including changes made by a `BEFORE` trigger.

- Added table-owned row policy declarations and the `pg_policy` and `pg_policies` catalogs. Full and incremental backups preserve policy identities, role references and predicates.

- Anonymous SQL records now receive a session-local type modifier based on their field names, types, modifiers and collations. Repeated layouts reuse their modifier across statements and transaction rollback.

- Row locks record their owners and modes in tuple headers. When several transactions share a row lock, `pg_get_multixact_members(xid)` returns each member's transaction ID and mode. Full and incremental backups preserve the recorded membership.

- Added PostgreSQL's `cid` command identifier and `tid` tuple identifier types for SQL values, table columns and arrays. Tuple identifiers support comparison by block and item offset, B-tree indexes and binary output. The `ctid` system column exposes the physical version read or written by a statement, including both row images in `UPDATE ... RETURNING`. New row versions store their writing statement's command number, available through `cmin` and `cmax`. In `RETURNING`, the old row exposes the deleting command number, or the transaction's combined command ID when the same transaction inserted the row. Row writes and catalog writes share a transaction command sequence. Full and incremental restore preserve the addresses and stored command numbers.

- Added configuration parameter grants, grant options, `has_parameter_privilege` and the shared `pg_parameter_acl` catalog. Full and incremental backups preserve the grants and their role dependencies.

- Added `USING heap` and `TABLESPACE` to table and materialized-view creation. Partitioned tables retain their declared access method across reopen, full backups and incremental backups.

- Added SQL large objects with sparse reads and writes, transaction-scoped descriptors and object privileges. The `pg_largeobject` and `pg_largeobject_metadata` catalogs expose pages and ownership. Full and incremental backups retain object data and ACLs across all four storage backends.

- Exposed text search parsers, templates, dictionaries, configurations and ordered dictionary mappings through the five PostgreSQL `pg_ts_*` catalogs. Added configuration creation, copying and mapping changes, and dependency-aware removal of configurations and dictionaries. Full and incremental backups retain surviving identities, dictionary order and catalog deletions.

- Added `pg_catalog.pg_wait_events` and `pg_get_wait_events()` with the 273 built-in wait definitions from PostgreSQL 18.4. Full and incremental backups preserve the view and function grants.

- Added shared object descriptions through `COMMENT ON ROLE`, `COMMENT ON DATABASE`, `COMMENT ON TABLESPACE`, `pg_shdescription` and `shobj_description`. The `pg_tablespace` catalog exposes the bootstrap tablespaces. Full and incremental backups retain comments, removals of bootstrap descriptions and catalog privileges.

- Added foreign user mappings and the PostgreSQL catalogs `pg_user_mapping` and `pg_user_mappings`. The public view shows mapping options according to the current role's privileges. Full and incremental backups preserve the mappings and the grants on their servers and wrappers.

- Added database and role login defaults, `pg_db_role_setting` and the private login-role fields in `pg_shadow`. Full and incremental backups retain the settings, password verifiers and expiration timestamps.

- Added session security label providers, `SECURITY LABEL`, and the `pg_seclabel`, `pg_shseclabel` and `pg_seclabels` catalogs. Full and incremental backups preserve durable labels and their object and column identities.

- Added the PostgreSQL 18 encoding conversion catalog, including its default conversion pairs, their routines in `pg_proc`, and the `pg_encoding_to_char` and `pg_char_to_encoding` lookup functions.

- Added `pg_timezone_names`, `pg_timezone_abbrevs` and the `timezone_abbreviations` session setting. Time-zone conversion and both views use the same historical transitions and abbreviation definitions.

- Added `pg_catalog.pg_sequence` for reading SQL and AGE sequence definitions by their `pg_class` OIDs. The catalog exposes the integer type, start, increment, bounds, cache size and cycle flag.

- Added `pg_catalog.pg_collation` and `pg_collation_actual_version(oid)` for looking up built-in collations and the PostgreSQL 18 ICU locale inventory. The 870 installed ICU collations apply their locale-specific ordering, and the root collation uses Unihan radical-stroke order for Han characters. Custom ICU rules support resets, relations and Unicode sets in `optimize` and `suppressContractions` directives. Text comparison and hashing use the resulting weights, including after full and incremental restores.

- Exposed PostgreSQL 18 operators, access methods, operator classes and families through `pg_operator`, `pg_am`, `pg_opclass`, `pg_opfamily`, `pg_amop` and `pg_amproc`. These catalogs link operators to their operand types, strategy numbers and support functions in `pg_proc`. Indexes report their method through `pg_class.relam`, including IVF, HNSW and DiskANN.

- Exposed seven PostgreSQL 18 `pg_catalog` metadata and statistics relations: `pg_aggregate` (all 161 built-in aggregate entries), `pg_init_privs` (immutable `initdb` ACLs with dynamic bootstrap role rename rendering), `pg_group`, `pg_available_extensions`, `pg_available_extension_versions`, `pg_statistic` (superuser-only), and `pg_stats` (`security_barrier=true`, filtered by invoking-role column `SELECT` privileges without triggering lazy `ANALYZE`).

### Changed

- Native SQLite and SQLite Key/Value now allocate the transaction receipt and persist the changed row-version header in a single durable commit during updates, deletes and row locking.

- Rust types for common table expressions now use `CTE` throughout their names, including `CTEBody`, `CTEPlan` and `CTEScope`. Serialized query and plan formats retain their existing names and fields. The Rust function registry exposes the graph algorithms as `FunctionKind::GraphPageRank` and `FunctionKind::GraphHITS`.

- Stored row-policy predicates retain their PostgreSQL catalog node, relation OIDs and physical attribute numbers in table definition images.

- Rust privilege types and variants use the documented uppercase spelling of ACL throughout compound identifiers. Catalog serialization retains its existing names.

- In the Rust SQL API, use `RoleAttribute::CreateDatabase` for `CREATEDB`, `RoleAttribute::BypassRLS` for `BYPASSRLS` and `VirtualRelation::PgDatabaseRoleSetting` for `pg_db_role_setting`.

- Rust identifiers now use canonical capitalization for SQL and ICU collation, date-style and error variants. For example, use `RegexCollation::ICU`, `TemporalIntervalStyle::SQLStandard` and `QueryBuilderError::SQL`. The `uqa-sql` enums `TransformDirection` and `TransformRoutines` use `FromSQL` and `ToSQL`. Previously serialized routines decode with their original tags. Update Rust imports of the stored SQL visitor to `uqa_sql::catalog::stored_ast::StoredASTVisitor`.

- Redesigned memory backup image codecs (`UQAMEM01`, `UQAMTM01`, `UQACST01`, and `UQASMT01`) around Core's shared self-describing wire-typed tagged record framing (`uqa_core::image_io::tagged`), replacing `UQAMEM02` and fixed-layout headers, and decoupled memory import and restore from hardcoded catalog and table-metadata slot counts using critical/optional slot bits (`OPTIONAL_CATALOG_SLOT_BIT = 0x8000` and `OPTIONAL_TABLE_METADATA_SLOT_BIT = 0x80`). Full and incremental backups validate stored relation and column positions before publication. Memory backups also validate document positions against each table's captured allocation. Start a new full backup after upgrading the database. [Backup image format](docs/design/backup-image-format.md#self-describing-tagged-record-framing) · [Upgrading](docs/manual/reference/10-upgrading.md#075)
- Decoupled persistent extended column statistics (`avg_width`, `inherited`, `pg_stadistinct`, `distribution_row_count`, and `local_stats`) out of `_column_stats.mcv_frequencies` (which now stores only plain JSON arrays of numbers) into `_metadata` under `uqa.statistics.extensions.v1:<canonical_table>` bound to table `object_id`, mapped to the SQLite `"statistics"` cache-revision scope with automatic trigger upgrade and DDL lifecycle cleanup.

### Fixed

- Restored rollback and savepoint handling for heap tuple replacements on all four storage backends. Persistent SQL sessions retain their row and index caches across autonomous tuple-header writes and continue to observe concurrent SQL commits. redb now shares the database handle and its persistent identity across record and backup snapshots, reducing memory per snapshot.

- On macOS, database access now checks pending file replacement notifications immediately, avoiding a timed wait on every check of an unchanged path.

- `pg_get_viewdef` now preserves the output columns of table functions, including partial column aliases, grouped functions and ordinality.

- `COMMENT ON` resolves supported catalog targets, including tables and event triggers. Dropping a column removes its description and preserves comments on the table and its other columns.

- PL/pgSQL now identifies trigger handlers by their resolved return type. User-defined types named `trigger` or `event_trigger` work in ordinary functions, and direct handler calls follow PostgreSQL’s strict-argument and error behavior.

- Corrected the catalog tuple locations of `pg_stat_activity` and `pg_stat_ssl`, which overlapped the indexes of `pg_policy`.

- `GREATEST`, `LEAST`, and `NULLIF` compare text with the input collation selected by the SQL expression. A simple `CASE` uses the comparison collation of its base and each reached `WHEN` operand. Equal inputs keep their original spelling in `GREATEST` and `LEAST`.

- `ON CONFLICT` matches a unique expression index when its expression and the inference clause use equivalent explicit or inferred literal types or different qualifications for the same function.

- Retained lexical and hybrid queries use the document population, text index and saved scoring models visible when the statement began. A later change to the table or field model preserves the scores of the open query.

- `UPDATE` and `DELETE` use the union of indexed scalar predicates and report a storage inconsistency if an index points to a missing row.

- Repeated casts reuse parsed type names under matching scanner settings. Each session resolves the type against its own catalog and receives identifier-truncation notices when it parses the name.

- redb verifies committed and aborted transaction receipts with a read while their resolution lease is held. This removes a disk synchronization from completion, including row header updates.

- Large redb `UPDATE` and `DELETE` statements can synchronize multiple physical row headers in one disk write transaction. A reader or backup that observes a changed header can recover it after power loss.

- Local transaction participants release their registry storage and memory allowance when the last handle closes, even if the database stays open.

- Conditional rewrite rules preserve the original `FROM` clause's column names when reading `OLD` or `NEW`. An action can refer to a source table's unqualified `tableoid` after a full or incremental restore.

- Derived tables expand wildcards in their declared column order, including repeated input columns. Anonymous rows retain their field names, types and collations when the optimizer folds their values, including typed `NULL` fields.

- Nested queries in SQL-standard function bodies keep their definition-time relation bindings after schema privileges change.

- Prepared statements can cast an array of a domain to its base type's array. Constant folding uses the catalog that owns the domain.

- PL/pgSQL row triggers preserve decoded fields when copying `OLD` or `NEW` to a local record. An UPDATE trigger can return a record containing a `tsvector` column with its lexemes and positions intact.

- Eligible single-row joins preserve the surviving input tuple. The planner discards unused scalar expressions in the removed input and retains the privileges required by its column references.

- Physical SQLite transactions retain their catalog lease in the checked-out connection and share the database owner's memory budget across index writes.

- Storage providers that serialize identifier allocation now reserve physical tuple addresses during statement preparation and publish them with the row. Concurrent inserts keep distinct addresses when they commit in reverse order, including after deletion and reopen.

- Directly constructed SQLite storage supports row locks, updates and deletes. The physical lock owner and MultiXact members survive rollback, reopen and conversion to native SQLite storage. New rows cannot inherit an aborted row's lock. Conversion preserves the allocated positions of table and system catalog rows through full and incremental backups.

- Fixed type inference for `mode()` and `percentile_disc()` in expressions. Stored calls to `pg_typeof` and `pg_collation_for` preserve the argument type and explicit collation.

- PL/pgSQL simple `CASE` uses the evaluated operand type, and row triggers can return named composite values with dropped attributes. `UPDATE`, `DELETE` and text-search filters compare fields extracted from composite values using SQL operators.

- PL/pgSQL gives `OLD` and `NEW` the triggering relation's row type, including when either record is NULL or a statement trigger has no row. Fields of an absent record retain their declared types. Returning that record from a `BEFORE` or `INSTEAD OF` trigger suppresses the write. `RAISE` formats each placeholder with the argument's declared SQL type.

- `format`, `concat` and `concat_ws` use the SQL output function of each argument, including catalog identifiers and elements supplied by `VARIADIC`.

- Named PL/pgSQL record variables retain their field types on block entry and after assignment of NULL. Exception and trigger variables follow lexical scope when a nested block declares a variable with the same name.

- Fixed the choice of input for merged columns in `INNER JOIN ... USING`. When an integer matches a numeric value such as `1.00`, the merged numeric value retains its scale.

- Exposed the PostgreSQL 18 built-in aggregate signatures in `pg_proc` so that every `pg_aggregate.aggfnoid` resolves to its declared overload.

- Stored subqueries resolve table aliases and correlated references against their own query levels. Their catalog trees preserve physical attribute numbers, including gaps left by dropped columns, and the columns read from each table. `pg_get_expr` reconstructs explicit joins from those identities, including merged `USING` columns, join aliases and nested outer joins.

- Catalog expressions retain the selected aggregate overload, its owning query, and the argument, ordering and filter expressions needed by `pg_get_expr`.

- Range and multirange position operators use the overload selected for their operands in scalar expressions and quantified subqueries. Stored views and SQL routines retain that selection across reopen and incremental restore.

- Fixed comparisons between a row constructor and a subquery with multiple output columns, including `IN` and `NOT IN`. Membership compares corresponding fields and preserves SQL NULL results. Stored row comparisons retain the operator and collation for each pair of fields.

- Bit-string complement, AND, OR, XOR and shifts now evaluate the overload selected by the SQL catalog and preserve the bit length.
- Corrected `aclexplode` so repeated privileges retain a grant option attached to any occurrence.
- Column renames and refreshes now use the relation selected in the catalog, including its maintenance privileges. A successful rename returns the tag of the written ALTER command, including when `IF EXISTS` skips a missing relation. Materialized views also report PostgreSQL’s column privileges for system attributes such as `xmin` and `ctid`.

- Fixed PL/pgSQL functions declared `RETURNS void` to produce a non-null void result on an explicit or implicit return. Strict calls with a null argument still return SQL `NULL`.

- Fixed sorting and record comparisons for PostgreSQL’s noncollatable one-byte `"char"` type, including catalog queries used after restoring backups. Implemented PostgreSQL catalogs and views now expose their row identities in `pg_class` and `pg_type`. `pg_sequences.data_type` now returns a `regtype` OID. Use `data_type::text` to read its SQL name.

- Reduced query planning memory by removing the allocation for empty column lookup indexes.

- `GROUP BY` borrows unchanged query blocks through physical operator construction. A query whose grouping keys are already bound can build its aggregate without copying unused window definitions. When grouping changes an expression, the new plan retains its output names and charges its allocations to the statement's planning memory budget. Repeated set-returning grouping expressions share one input projection. Selecting an explicit grouping set copies only its active keys. The aggregate executor and its output operator share one typed row schema. Their allocations count against the same request budget.

- Sort, top-k and `FETCH ... WITH TIES` now charge ordering keys and operator metadata to the planning memory limit. Preparing hidden sort keys for aggregates and cursor queries avoids copying unrelated predicates and output expressions. A private sort run retains one field identity regardless of the number of values carried through a spill.

- Table functions in `FROM` and correlated `ROWS FROM` calls now charge result column names, invocation metadata, and pending row streams to the request. An unfetched function releases its callback and row source when closed. Built-in, SQL and host functions reject an oversized column alias before copying it, including when a callback supplies the column names at runtime.

- Native SELECT planning now charges the request for each boxed scalar projection and single-row demand operator, including projections for set-returning expressions and locking queries. The single-row operator borrows its input's ordering. Both operators release their charges when dropped, even when another reader retains the output schema.

- `pg_locks` now identifies the stored row version and the transaction blocking a row-lock request. Waiters follow savepoint release, rollback and backend exit, including across processes. Concurrent schema and privilege changes report the page and item offset of the affected namespace, relation or column. Full and incremental backups preserve these catalog positions.

- Relation locks now retain the OID of a renamed or private relation and expose PostgreSQL's per-backend fast-path slot and strong-lock partition behavior through `pg_locks`. The WebAssembly build uses process-local locks for its memory and SQLite databases.

- Casts and assignments to `name` preserve complete UTF-8 characters up to the PostgreSQL limit of 63 bytes.

- Fixed spurious stack-depth errors in shallow nested routine calls when AddressSanitizer checks stack use after return.
- Registered the PostgreSQL relation, column, composite type and array type identities for `pg_cast`, including catalog privilege lookups.
- AGE graph and label management functions return PostgreSQL `void`. A successful call displays an empty value and `IS NULL` returns false, including when the call is nested in a SQL expression.

- Fixed range and multirange union, difference and intersection for typed SQL operands, including user-defined range types and noncontiguous multirange results. Arithmetic preserves the stored endpoint type when a composite attribute changes type.
- Fixed full and incremental backup restoration for databases with user-defined range types. Restoration preserves generated constructors, renamed constructors and SQL replacements. A replaced constructor can be dropped under PostgreSQL’s dependency rules.

- Reduced compiler memory during native release links with ThinLTO so the C library can be built on 16 GiB ARM64 systems.
- Restored replay of queued `AFTER` row triggers, including deferred triggers and foreign-key cascades, for both in-memory and spilled events.
- `ANALYZE` and planner statistics now match PostgreSQL 18 for exact on-disk datum average widths under active `ProductionControl` memory and cancellation limits, Haas-Stokes `stadistinct` estimates, MCV significance pruning on partial samples, MCV-excluded residual histograms with `nvals - 1` ranks, `xid` MCV equality operator `352` without scalar histograms, ordinary inheritance local-plus-inherited populations, preserved distributions and selectivity (`non_null_fraction`, `IS NULL`/`IS NOT NULL`, and entropy) after empty-sample `ANALYZE`, and descendant `ACCESS SHARE` lock retries across concurrent renames.
- Native SQLite bulk inserts and `COPY FROM` on primary or unique B-tree keys seek matching private entries across batches in the same transaction, including when private records spill to disk.
- Cypher decodes AGE string escapes and evaluates `=~` with PostgreSQL advanced regular expressions under the `C` collation. Invalid escapes, patterns and operands preserve their SQL diagnostics.
- Graph label relations resolve to their catalog OIDs through `ag_catalog.ag_label`, `to_regclass` and `regclass` casts, including quoted names and search-path shadowing.

### Security

- The workspace and the standalone PostgreSQL parser now require `serde_json` 1.0.157 or later to address RUSTSEC-2026-0649 and RUSTSEC-2026-0650. Stored models retain the sign of floating-point zero on reload, and catalog readers follow the updated scalar rules. SQL casts to `json` and `jsonb` preserve user-defined object keys that coincide with the host serializer's field names.
- The ICU collation data generator now reads the official ICU 76.1 export with `zip` 9.9.0, resolving three advisories in its previous ZIP reader. The generated SQL collation tables are byte-for-byte identical.

## [0.7.0] - 2026-11-29

This release adds online full and incremental backup for all four embedded storage backends, user-defined SQL ranges and default privileges. It also improves PostgreSQL 18 compatibility, query planning, cursor execution and search. Before the first open with 0.7.0, close all processes using a persistent database and retain a consistent pre-upgrade copy. [Upgrade from 0.6.3](https://github.com/cognica-io/uqa-engine/blob/v0.7.0/docs/manual/reference/10-upgrading.md#070) · [Backup and restore](https://github.com/cognica-io/uqa-engine/blob/v0.7.0/docs/manual/reference/03-cli.md#back-up-and-restore-a-database)

### Changed

- Planner output pruning now charges the temporary typed expressions it creates for unused columns against the planning memory limit, including when the caller supplies the query plan. Pruning keeps the table and column privileges required by scalar subqueries in those outputs. A materialized CTE referenced only by a discarded output still reports planning-time errors. Its rows are read only when a surviving expression needs them.
- Graph traversal and centrality results share subgraph vertices, edges and names across postings. Rust callers can use `.into()` for these three `GraphPayload` fields.
- Scalar predicates in `UPDATE` and `DELETE` reuse the target table, its column definitions and its view of transaction-private changes across rows.

- Retained queries reuse the statement’s catalog and detach the tables selected by their views and deferred CTEs. Opening a transaction with an up-to-date catalog captures session state once. Transaction rollback retains immutable statement-cache roots. Updating one cached statement preserves the other statements and their execution plans. An implicit read selects rollback data when it first needs to write or supply a committed backup. Repeated catalog reads share table definitions and range descriptors within the same catalog revision and memory budget. Forward-only cursors stream FETCH and MOVE requests in bounded batches. A cursor promoted to holdable during a procedure retains the unread rows at their original positions.

- The Rust HTTP client reads successive rows from a streamed SQL response without copying the remaining rows after each frame.

- The Python binding reuses result column names, Decimal and JSON converters, and each aggregate group’s callback methods.

- Grouped aggregates retain only the state needed for each function. Ordered aggregates spill binary records and merge them in SQL order. Hash joins, DISTINCT and MERGE with eligible equality predicates use bounded disk indexes as their inputs grow. Compound hash joins evaluate strict keys in order, preserving collation and arithmetic errors before the first NULL key. MERGE preserves evaluation order for volatile, fallible and unhashable predicates.

- Prepared SQL expressions reuse numeric operand types, builtin signatures, and row and array descriptors across input rows. Scalar function callbacks receive the original argument payloads.
- Preserve prepared domain checks across unrelated catalog changes in other sessions. Generic plans track casts that resolve to a domain through the search path, including domains named like a built-in type. Adding a constraint to a previously unconstrained domain rebuilds plans that folded its cast. A prepared insert on a table created in the current transaction keeps its bound default when another session commits to an unrelated table.
- Match an explicit collation in an `ON CONFLICT` target to the corresponding key of a single unique index. Omitted collations leave the key unrestricted.

- B-tree index builds compare each key using its declared SQL type and collation, in memory and on disk. Inserts, updates and `ON CONFLICT` use the same equality for unique indexes, including partial and expression indexes. Foreign-key declarations check column collations, and referential actions preserve the parent's new spelling under nondeterministic equality.

- Recursive CTEs produce the rows their consumers request, share them across references, and support finite recursion beyond 1,024 generations.
- `unnest` resolves SQL routines alongside its built-in array, multirange and `tsvector` signatures in SELECT lists and FROM clauses.

- Browser package builds use Emscripten 7.0.0 and LLVM 18's libclang on Ubuntu. The PostgreSQL parser bindings build against this SDK's headers.

- `to_date` reads calendar templates across the PostgreSQL date range, including BC dates. Both `to_date` and `to_char` recognize ISO week dates and Julian days. `OVERLAPS` compares typed endpoints at their stored precision, handles reversed, instantaneous and partially unknown periods, and applies calendar intervals in the session time zone for `timestamptz` endpoints. Timestamp input without an explicit offset uses the session zone when converted to `timestamptz`, including in array literals, prepared statements and period endpoints. `timeofday()` displays the local time and abbreviation for the session zone.

- Nested document lookups borrow intermediate values. Posting unions merge sorted inputs in one pass, and retrieval models reuse their fusion weights across documents in a batch. WAND and Block-Max WAND score materialized and cursor inputs through the same loop. Materialized searches report a candidate upper bound and expose the exact count on request.

- SQLite and redb restore records and identifier watermarks in bounded private transactions. SQLite record format 70 writes each new version and its backup fingerprint together. MVCC reclamation and occurrence posting lookup read their SQLite metadata in batches. SQLite record snapshots wait for a concurrent rollback-journal writer when opening their read transaction, including when reopening a compressed database.

- Opening a native SQLite database skips historical deletions when checking B-tree indexes and restores an unchanged catalog once. An encrypted SQLite open derives the passphrase key once and reuses it across physical connections. Notification, relation-lock and serializable transaction state use separate keys derived from the database key.

- IVF tensor searches retain the best requested documents in bounded memory. Tensor score reduction selects positive zero when both zero signs occur and preserves negative zero when every element scores negative zero. HNSW releases upper-layer distances before the base search, and DiskANN tracks its frontier by node ID. Native SQLite exact vector searches reuse canonical vector norms across queries on the same snapshot.
- Native SQLite DiskANN maintenance now requires the original temporary-file allowance for both a change census and a rebuild, as do the Key/Value storage providers.

- Selective equality joins can probe a primary key or unique index with each outer row. A scalar subquery or a small positive `IN` subquery can also supply the keys for an indexed scan. Primary-key lookups stay selective before column statistics are collected, including in generic prepared plans.

- Creating a graph with many new catalog identities now reuses the native lock registry's SQLite rollback journal. Each identity is still visible to other processes as soon as its reservation succeeds.

- Lowercase and ASCII folding reuse owned ASCII token buffers. Character mappings share a scan for independent rules and skip absent rules in ordered cascades. Korean and Japanese tokenizers reuse released candidate buffers and keep sparse lattice positions compact. Token text, positions and original source offsets retain their existing semantics.

- Independent analyzer catalogs now charge their own memory budgets for encoded analyzer and dictionary images. Closing a catalog or abandoning a failed installation releases its reservations even while another catalog uses the same analyzer.

- `EXCEPT` and `EXCEPT ALL` now return an unmatched final left row when the remaining right values sort before it. This also fixes `NOT EXISTS` checks over those results. Set operations match columns by position when output labels repeat.
- A SQL cursor reuses the byte count of an unchanged physical row batch when buffering it for fetch. Renamed and repeated output columns retain their positions, and the destination schema still counts toward `work_mem`. [Cursor measurements](docs/design/performance.md#cursor-scan-instruction-counts-2026-11-21-utc)
- SQL now compares resolved `GROUP BY` columns by their input positions. In-memory scans select the row iterator once per page and fill the same projection buffer for each row. Both optimizations also apply to queries on a restored memory database. [Query measurements](docs/design/performance.md#grouping-and-in-memory-scan-instruction-counts-2026-11-20-utc) · [Controlled timing](docs/design/performance.md#controlled-analytical-results-after-grouped-column-and-scan-improvements-2026-11-20-utc)
- Ordinary in-memory queries now pass each page of projected rows directly to its visitor. Reads from a retained backup snapshot still check for cancellation during the page. [Q1 performance measurement](docs/design/performance.md#controlled-analytical-results-after-ordinary-memory-projection-2026-11-20-utc)
- Backup and restore preserve the application functions used by trigger predicates and rewrite rules. An insert after restore now fires the same trigger and writes the same values as on the source, including when a function shares its name with a builtin.
- Copy long deferred SQL and PL/pgSQL function bodies in chunks of at most 4,096 bytes during restore. The original source text remains available in `pg_proc`. Restore also checks long argument lists incrementally and preserves the original SQL diagnostic when a declaration has multiple errors. Restore copies scalar and set-returning type names, the saved search path, per-function settings and execution privileges in bounded steps before binding the routine.
- Restore can now pause while checking indexes, constraints, sequence references and the relations used by stored views and rules. The requested validation window now applies to both memory and persistent restores. It can also pause within a nested foreign-key type comparison or a rewrite rule's captured columns and scalar references. Large routine headers are copied incrementally, including long identifiers and repeated function settings. The SQL compiler can pause while lowering a single statement in a stored routine and while releasing per-row construction records before publishing the bound statement, including for a large `VALUES` list. Restored SQL functions resolve tables in their defining namespace and accept both omitted and explicit arguments. Stored SQL parameter defaults preserve their nested query references, input values, and domain types during restoration. Binding a large `IN` predicate or a composite cast can pause between operands or fields and reports the original SQL error at the failing position.
- The Rust SQL error variant `SQLError::Memory` carries the native allocation error and reports SQLSTATE `53200`. When a stored routine exceeds its memory budget during restore, the error includes the total bytes required and the configured limit.
- Cancelling a persistent restore reclaims its unpublished database files. A retry by restore ID finishes interrupted cleanup after the source archive has been removed.

- Restore persistent routine declarations from the captured catalog and publish their compiled bodies together after loading foreign tables and views. The [Rust restore API](docs/manual/reference/02-rust-engine-api.md#restore-a-backup) exposes writable destinations for full and standalone incremental backups. Memory, native SQLite, SQLite Key/Value and redb advertise restore support through `Engine::backup_capabilities().import`.

- Retain exact scalar reservation totals as children are constructed, replaced or transferred. Deep scalar footprint observation uses no recursive traversal or scratch allocation, including when reached through an enclosing query. Sequence name binding shares the scalar editor and preserves the selected resolver order. Immediate scalar copies preserve their existing shallow allowance, while suspended sequence edits and window copies retain admitted workspace without expanding enclosing poll frames.
- Share scalar-node input application and selected JSON path normalization between immediate and suspended routine input. Reuse the original parameter, nested ROW, function-binding, collation, constant and cast selection order through the existing scalar editor and constructors. Selected IN-list coercions, comparison construction and left-constant application also share their original sequence; parent slots and sibling ownership survive suspended child replacement, and discarded operands retire through the existing scalar state. Scalar-query reference remapping now uses the same bounded scalar editor, preserving the distinct pre-order index transfer and post-order occurrence-copy sequences without a separate recursive walk. Reuse existing type parsing, argument construction, call metadata publication and retirement; preserve named and variadic arguments, input collation, ordering and filter payloads through cancellation and memory admission failure.

- Share ROW expansion, constant replacement, COLLATE selection, result metadata and implicit casts between ordinary and suspended input components. Apply selected ROW fields at their original analysis addresses through the existing scalar editor, preserve child order and keep the original field buffer reservation until its payloads retire. Reuse existing scalar/type constructors and retirement, preserve independent shared type readers, and bound catalog-name formatting and collation inspection for deeply nested array/domain types. Share iterative SQL type-name parsing with suspended input, reusing type-identity whitespace and decimal scanning and Core's admitted UTF-8 copying step. Preserve catalog aliases, modifiers and diagnostics without recursive array parsing.

- Share generated scalar containers, call-binding replacement and selected IN-list construction between ordinary and suspended work. Move existing child payloads and reservations, retire replaced metadata through the existing owners, and preserve iterative cleanup after late CASE or binary-constructor admission failures.

- Share CTE traversal, derived-source descent, local source scalars and mutation fields across arena-aware edits and ordinary scalar transforms. Preserve child-query completion before parent occurrence copies and isolate CYCLE marker expressions in their own scalar-query scope.

- Preserve original query replacement owners in retained input-observation maps, and share layout, parameter-label and source-call installation across ordinary and native plans.

- Transfer query and source replacements through their original constructor owners. Preserve stationary query headers and incoming buffers, admit combined structural depth before installation, and retire discarded plans, descriptors and field records through the existing work owners.

- Retire row-schema fields and nested record, collation, relation and lateral metadata through the existing type, collection and tree owners. Ordinary row-schema destruction drops its shared reference, and the last reference releases the original fields and reservation. Query-layout replacement and discarded source observations retire those fields incrementally. Preserve shared readers and release admitted native metadata across work boundaries without allocating cleanup storage.

- Share routine parameter observation and projection-label preservation between ordinary and owned binding. Complete parameter replacement through the existing window normalizer so each window call retains its canonical definition's bound parameters. Captured input observations use opaque original-node identities, allowing their admitted values and metadata to transfer between tasks without moving the analyzed plan or exposing pointer access. Fixed analysis state also transfers without unused callback references, while ordinary input providers retain their existing threading contract. Scheduled SQL construction preserves each task's source/stored analysis mode across suspension and thread changes, restoring the invoking thread after every poll.

- Share admitted scalar traversal across window normalization, pre-order replacement, post-order analysis edits and retained sequence-name binding. Query and source scalar fields share their existing traversal with window normalization, including work checkpoints for empty containers. Fresh retained statements also reuse the complete query, CTE, source and mutation traversal for sequence names. Preserve original analysis identities, field and lookup order, catalog name buffers and constructor ownership; deep edits and failures retire without recursive stack growth. Stored query binding completes its relation pass before sequence lookup, shares ordered namespace selection and transfers admitted canonical names through Engine catalog adapters.

- Retire directly owned query, source, CTE and mutation metadata through the existing field, vector, type and function-binding cleanup states. Wide name/signature lists and deep column types release across work boundaries without cleanup allocations, preserving completed prefixes and independent reservations through cancellation and abandonment.

- Retain shared native literals through their existing value owner, including deep reads, rejected shared-header admission and later capture metadata failures. Transfer final shared value/type ownership into the existing stepped retirement states without copying or invalidating other readers. Keep constant-storage inputs owned through cancellation and memory failure while preserving the published resident or spilled prefix.

- Share the existing tree-retirement implementation across native values, SQL syntax and scalar ownership. Keep partial copies, decoded containers and completed private values with their original reservations through cancellation, denied admission and metadata errors, preventing recursive stack overflow when a deep copy fails. Ordinary and controlled value production use the existing iterative copier; native image encoding and nesting limits are unchanged.

- Resolve canonical window inheritance through one shared ordinary and resumable implementation. Reuse ordered-map admission and bounded name comparison, and keep completed specifications under iterative retirement through later failures and cancellation. Scalar publication and retirement share allocation-free metadata folding. Window-call replacement and normalization share admitted traversal with ordinary execution, preserving argument/FILTER ownership and iterative cancellation cleanup. Superseded scalar retirement advances through work boundaries using the same allocation-free algorithm as ordinary destruction. Mutable query/source/command normalization shares ordered child traversal and paired child slots; retained child owners reuse the original plan retirement context, and specification copying admits its own workspace. Final shared canonical definitions retire through the same specification and scalar cleanup states, preserving their leases through bounded work, cancellation and abandonment. Constructor records and remapping scratch reuse metadata folding and ordered-map removal across work boundaries. Discarded constructor-owned query trees and scalar roots use the existing retirement algorithms across work boundaries while their original leases remain live. Private scalar types, function signatures and composite descriptors now retire one wrapper or element per work step through their owning interfaces. Source-specific resource cleanup and complete bounded arena compaction remain in progress.

- Share analyzed scalar and window-specification copying between ready and suspended work, retaining original bindings, query positions and child allocation owners. Reuse payload producers, container admission and final publication; retire completed deep children through later metadata failures and window replacement without recursive destruction. Complete mutable normalization remains in progress.

- Reuse owned scoped relation binding for stored queries and table-function inlining. Preserve CTE visibility, source and mutation-target order, temporary-relation flags and original catalog diagnostics while transferring admitted canonical names into their existing source owners. Index lexical names through the existing binding map and remove the separate inlining traversal. Native relation binding now schedules the same visitor and source-field edits, shares inherited scopes without copying their names, and retains detached children through cancellation and failure. Borrowed identifier parsing and decoding reuse Core's existing implementations.

- Share enclosing query, VALUES, set-operation, query-block, JOIN/derived-source, CTE and complete INSERT/UPDATE/DELETE/MERGE assembly between ordinary controlled lowering and retained construction. The native statement input entry now uses these constructors and the existing scheduler directly, carries the supplied aggregate classifier through nested scopes and completes each query's canonical window normalization before observing later parent fields. Reuse existing field, query-arena, box and retirement owners; preserve field order, nested query slots, flags, RETURNING aliases, locking metadata, parameter pruning and first-error order. Completed native results retain their original field leases and admitted retirement workspace after source/input closure.

- Keep completed query, CTE, FROM and mutation prefixes in the existing plan-tree retirement owner while later fields are constructed. Reuse the vector and box constructors, preserve field and scalar-query order, and release failed or cancelled prefixes without recursive scalar destruction or cleanup allocations.

- Share retained FROM construction for tables, VALUES, table functions and function groups with ordinary controlled lowering. Reuse existing name, type and function-binding producers; preserve query order and retained row identity, and retire scalar prefixes through later metadata failures.
- Use the shared iterative scalar constructor for ordinary controlled SQL lowering, preventing stack overflow while constructing deeply nested expressions. Preserve original parameter pruning, query-arena order and typed cancellation, memory and subquery errors.
- Retain CTE SEARCH and CYCLE metadata through suspended text/scalar construction and later body failures. Preserve independent mark/default query scopes, field order and original diagnostics while retiring completed deep marks iteratively.
- Share retained construction for mutation targets, grouped assignment positions, ON CONFLICT actions and MERGE clauses. Preserve ordinary query-slot and target/value ordering while bounded name and scalar input can suspend; keep completed prefixes owned through later errors, cancellation and denied admission.
- Share retained construction for query grouping, ordering, DISTINCT ON, table-function arguments, optional scalar fields and complete projection/window-definition lists. Preserve query-slot order, owned names, inherited window slots and null-ordering flags, account for empty fields, and retire suspended or failed prefixes before returning their memory allowances.
- Retain scalar lowering, call metadata and native value production across bounded work windows with independent destination allowances. Preserve nested query slot order and suppress replaced parameter subtrees through the same private construction boundary. Retire deep mutable scalar trees and fold their ownership metadata without recursive stack growth or additional allocation. Share admitted SQL constructor scheduling between projected syntax and scalar input, applying the work limit to child submission and parent completion as well as payload steps. Retain aggregate and window discovery through the same work channel, including empty definitions and ordered catalog errors. Freeze and retire deep query constructor records without recursive calls or cleanup allocations. Retain iterative scalar ownership through the final cancellation check before immutable publication. Share retained plan-tree ownership and scalar retirement with native catalog input. Use one admitted row constructor for ordinary and suspended lowering, preserving movable cells and retiring partial or abandoned row buffers without recursive cleanup. Retain projection scalar owners through bounded alias construction and admit both field records before publication. Share window-definition construction across ordinary and retained input, preserving ordered query slots, frame options and partial-field ownership.
- Restore persistent model catalogs through retained ML-owned input. Preserve original JSON declarations, numeric conversions, selected snapshots and last-definition replacement while model construction, name comparison and publication resume under the restore allowance. Completed model handles keep their original weights after input retirement and later edits.
- Share intrinsic routine cost/row estimates, support identities, language, parameter-order, default and pseudo-type checks between ordinary declarations and private backup validation. Reject invalid captured source declarations before activation while preserving deferred bodies and input/output names. Reject domains over arrays as VARIADIC parameter types, while preserving arrays of domains, matching PostgreSQL 18.
- Restore persistent scoring parameters through bounded native catalog input. Preserve opaque names and values, selected snapshots and original allocation ownership; native image publication also resumes long-name comparisons. Failed or abandoned private input releases its read transaction without publishing a partial catalog.

- Validate captured routine defaults, original SQL-standard statements and independently retained plans against their selected row and parameter types before private backup activation. Reuse SQL expression and return-layout analysis without executing bodies, applying rewrites or advancing default sequences. Preserve deferred source compilation, renamed columns, typed mutation results and later rollback.

- Validate captured SQL-standard routine statement counts, statement kinds and parameter positions before private backup activation. Both stored syntax and independently retained plans must use the declared input slots; output-only procedure arguments do not add slots, and parameter defaults have no argument scope. Validate relation and selected type references in the original SQL-standard syntax independently of separately retained execution plans, including defaults and invocation metadata. Source SQL and PL/pgSQL bodies retain lazy compilation.

- Validate captured rewrite-rule OLD/NEW identities, referenced column positions and Boolean condition types before private backup activation. Reject incomplete bindings, invalid event sides, duplicate identities, external parameters and execution-only implicit row inputs. Analyze nested conditions and current table/view rows without executing expressions, and preserve unused historical column names, renamed Boolean domains and original routine identities. Require exact stored dependency summaries for rule syntax and captured conditions, preserving original relation, column and routine identities and rejecting missing or unrelated entries. Preserve DISTINCT ON output aliases and decoded quoted relation qualifiers through dependency capture, correlation and restoration.

- Keep encoded analyzer images prepared for persistent restoration privately owned. Ordinary readers of a shared compiled analyzer cannot acquire a restore candidate's allocations through the process cache; the candidate's allowance retires independently of those readers.

- Validate restored partition keys, stored bound types and sibling membership before private activation. Preserve renamed enum labels, later domain constraints, selected routine identities and detached partition conditions without reevaluating bounds. Hash-bound admission now determines overlap without modulus-sized iteration or signed remainder overflow. Physical domain output uses the original base layout, including partition-bound catalog rendering. LIST/RANGE declarations and restoration share the default B-tree capability check. Bound admission, sibling ordering, row routing and restoration preserve the selected range/multirange key type, including numeric equality across different spellings.

- Validate restored column, table, foreign-table and domain CHECK bindings in their original typed scopes before private activation, including Boolean input beneath COLLATE. Preserve named rows, domain VALUE, selected routine/type identities and NOT VALID state without evaluating constraints or scanning existing rows.

- Validate restored index keys and predicates against their original row layouts, routine bindings and native type identities before private candidate activation. Preserve stored expressions, renamed objects, legacy absent type metadata and later index enforcement across memory, native SQLite, SQLite Key/Value and redb.

- Preserve the indexed relation's named row type through declaration, planning and index evaluation. Accept boolean domains in partial-index predicates, including routine results, and whole-row arguments in index keys and predicates. Preserve whole-row and qualified-column references through table rename and schema movement by admitting the complete index generation before table mutation and publishing the index and table namespace transition together. Resource denial preserves the original catalog owners and SQLSTATE. Observe retained Boolean fields through the shared SQL condition evaluator, so unique partial indexes enforce the same rows after rename, rollback, reopen and restoration.

- Construct retained SQL routine parameter namespaces with bounded name comparison and type copying. Preserve visible and internal slots, duplicate-name ambiguity, empty relation namespaces and immutable ownership after cancellation or source retirement. Complete native routine body finalization remains in progress.

- Share inline and retained type-copy construction for routine restoration, with bounded name copying, constant-stack array/domain traversal and complete partial-output retirement.

- Share complete catalog read construction between ordinary Engine capture and retained input. Preserve immutable definition roots, prepared catalog handles, selected table metadata and temporary namespace identity through admitted membership/header construction.
- Share routine declaration validation between inline execution and retained input, admitting type names and yielding across every parameter visit without reading source bodies. Correct PostgreSQL diagnostic precedence for polymorphic and `internal` results, inferred output types and language-specific pseudo-types.
- Retain original table array-name metadata owners in catalog snapshots and construct table membership through shared inline and retained input. Preserve decoded identity order, replacement semantics, native key/node admission and source-independent metadata lifetime.
- Retain one immutable session search-path and role generation before producing catalog namespace inputs. Preserve setting, rollback and routine-configuration behavior while copying retained namespace names through bounded work with native admission and cancellation.

- Prepare stored routine placeholders through retained input, moving original declaration and name allocations into a private namespace. Preserve signature-sorted lookup, original finalization order, existing temporary routines and failure retirement. Readers keep their original routine identities when the compiled namespace replaces the placeholders.

- Canonicalize stored routine declarations through one retained physical-input, authority, syntax, schema-membership and signature-binding operation. Preserve original type-identity grammar, object/name/signature validation order, complete legacy-dispatch selection and native parameter/body allocations. Resolve native catalog type identities and usable namespaces with the original lookup and privilege order, without copying complete type descriptors. Failed candidates retire atomically.

- Resume native relation-name parsing, decoded identity construction and routine-signature normalization through retained work. Preserve original quoting, schema defaults, aliases, modifiers, array identity and diagnostics while retaining typed memory/cancellation failures and exact native output ownership.

- Complete typed routine catalog input through the original retained work channel. Move prepared legacy ACL buffers into outer declarations, preserve empty groups and migration flags, and validate all bodies before authority and object identities against the selected role generation.
- Reconstruct projected statements, routine declarations and native values through retained work without serializing and reparsing their generic input. Preserve typed diagnostics, numeric visitors, flattened fields and cancellation ownership, including logical nesting beyond the physical JSON limit.
- Resume physical, generic and raw-authority routine catalog input under its original work allowance, preserving repeated scalar projection, wrapper/version diagnostics, complete legacy ACL parsing and ordered role binding. Scalar input observes both cancellation owners after suspended work.
- Retain complete generic JSON documents through admitted input and output, preserving duplicate fields, numeric/raw scalar values and original diagnostics.
- Construct stored statements and routine declarations with admitted native ownership, preserving original defaults, legacy fields and nested statement depth.
- Construct stored query expressions, windows and data-modifying CTEs as admitted native SQL syntax, preserving selected bindings, positional defaults and assignment alternatives.

- Validate restored routine authority through shared grant-path and role-incarnation traversal. Retained validation admits scratch and resumes through work windows; ordinary validation no longer copies role names that it immediately discards.

- Preserve original analyzer descriptor syntax, typed-field diagnostics and byte-based locations through ordinary and retained input. Keep duplicate-key validation first, retain public numeric/raw JSON values, and retire admitted diagnostic payloads at the backup boundary.

- Preserve complete stored analyzer-binding envelope diagnostics through retained input, including missing/duplicate/unknown fields, positional forms, unit enums and numeric versions. Original error order, numeric spelling and source positions survive work suspension; error redaction releases admitted input names.

- Preserve raw analyzer descriptor spans and their original syntax diagnostics through bounded input. Strict enclosing names and fields retain their own string validation, while raw descriptors keep their original escape and nesting rules until revision validation.

- Preserve native GIN key and option diagnostics, including original type messages, byte-based positions and syntax/EOF classification. Retain memory and cancellation error types through field reconstruction; remove original scalar values at the backup error boundary. Other stored-owner diagnostic conversion remains in progress.

- Restore persistent GIN analyzer ownership through bounded native input on native SQLite, SQLite Key/Value and redb. Share ordinary validation order, retain selected exact revisions, publish complete private field generations and transfer admitted ownership directly to field reconstruction. Interrupted reconstruction retires its private transaction; later writes use independent admission.

- Validate complete stored index-key syntax, including query, window and command-CTE expressions, while retaining only ordinary column names. Preserve legacy struct sequences, generic numeric content, untagged alternatives, sorted analyzer options and Unicode trimming. GIN, named analyzer diagnostic JSON and type marker diagnostics retain their original parser observations; conversion of other stored owners remains in progress.

- Share ordered field analyzer installation between ordinary reopening and retained backup reconstruction. Preserve historical index/search revisions, exact column and name checks, legacy migrations and first physical failures; publish complete private field catalogs with independent later mutation ownership.

- Move persistent field binding and compatibility-label assembly into Execution. Preserve complete physical tuple order, canonical identity checks and interleaved label/GIN validation, while retained input transfers original admitted keys and exact revisions to the native field catalog.

- Restore complete named analyzer catalogs through retained physical input, exact stored revisions and native diagnostic comparison. Preserve provider result order and original validation boundaries, then publish paired runtime/image roots at the existing Engine stage with independent later mutation ownership.

- Share retained generic JSON validation between catalog markers and analyzer diagnostics. Compare saved analyzer configurations with the original native public fields, preserving omitted defaults, duplicate-key semantics, raw/numeric scalar representations and bounded work without another value tree.

- Retain field analyzer bindings and compatibility labels from one selected native SQLite, SQLite KV or redb catalog view. Bound physical reads, preserve original field bytes and the binding-before-label validation boundary, and retire both streams together on failure or cancellation.

- Resume stored analyzer and field revision preparation through the original work channel, preserving exact descriptor/resource validation, historical index/search sides, admitted names and complete paired catalog publication.

- Persistent system-relation authority restoration now retains independent table and column ACL tuples through complete physical input and original role/grant validation, adopts native buffers and preserves private transaction cleanup.

- Restore persistent database authority through admitted generic JSON field projection and the existing owner/ACL validation order. Preserve sorted last-value fields and installed numeric/raw scalar representations, and transfer native ACL buffers into the private Engine before routine restoration.

- Restore current built-in routine ACL records through retained physical input and shared native field/authority validation, transferring decoded buffers into the private Engine generation at its original position after routine placeholders. Preserve the selected transaction and independent later mutation allowance.

- Share ordinary and retained authority validation, preserving database endpoint order and built-in routine tuple, grant-path and role checks while allowing traversal to stop at work, memory and cancellation boundaries.

- Support ALTER DOMAIN SET/DROP DEFAULT through the existing domain transaction owner. Preserve explicit NULL defaults, copied inherited defaults, column overrides and rollback; removed defaults no longer revive a base domain default.

- Restore persistent domain definitions and exact OID claims through retained input, preserving marker precedence, native defaults and CHECK expressions, owner and constraint validation, private snapshots and later writable mutations. Keep the original delayed cross-catalog constraint validation before publication.
- Restore persistent enum, shell, range and composite catalogs through retained physical input, exact format and OID-claim validation, native type publication and the original session snapshot. Restore object comments in their original position between range and composite definitions, retaining admitted text and independent future mutation ownership.

- Resume borrowed JSON object projection through the existing input work channel, retaining duplicate-field order, original value ranges and admitted key ownership without copying values.
- Decode stored enum and shell type declarations with admitted native buffers, preserving immutable enum keys, float4 sort positions, role identities and optional ACLs before registry validation. Share ordered identity, OID, label and owner validation between ordinary loading and retained input, with admitted scratch and terminal cleanup. Move decoded buffers into immutable type roots without copying, preserving captured predecessors and independent later mutation allowances.

- Reconstruct stored graph catalog OIDs through retained native input, preserving label and relation identities, duplicate-map semantics and the selected persistent snapshot across bounded decoding.

- Reconstruct persistent sequence definitions, generation values, bound authority and recorded catalog OIDs through retained input on native SQLite, SQLite KV and redb, preserving validation order, the selected snapshot and subsequent sequence mutations.

- Reconstruct persistent graph catalogs through retained name, native label and identifier input, preserving selected membership, original allocation rules and terminal transaction cleanup without materializing ignored Key/Value payloads.

- Reconstruct legacy partition counters through retained native hierarchy input, validating the complete hierarchy before private counter publication. Include migrated durable child reservations so reopening SQLite KV or redb cannot restart a shared parent below those reservations.

- Validate complete persistent constraint catalogs through retained native input, preserving format and physical-row error order, cross-table identity uniqueness and terminal transaction cleanup.

- Observe legacy stored function dispatches, array-slice omissions and range predicates without copying or rewriting declarations during load-only validation. Initial-open migration shares the same selection rules.

- Decode stored foreign declarations under their original restore allowance, preserving current and legacy formats, SQL field semantics, option order and server-reference fences.

- Retain complete foreign-table records and independent ACL replacements through the shared catalog input lifecycle on native SQLite, SQLite KV and redb. Preserve physical and stable relation ordering, private snapshots and original validation of overwritten authority fields without copying arbitrary-precision numbers that are discarded.

- Resume native constraint identity and inherited-key validation between declaration slots and bounded name comparisons. Physical attribute validation uses the fixed PostgreSQL slot domain without allocating a temporary number vector or tree.

- Restore persistent schema catalogs through bounded provider input and shared authority validation, preserving original ordering, snapshot identities and subsequent writable grants. Cancellation deferral checks use the existing inline lock instead of allocating a platform mutex on their first call.

- Admit stored schema names, tuple identities and bound or named grants through the existing authority grammar, retaining original field/default rules and allocation ownership.

- Restore persistent role catalogs through bounded metadata selection, ordered identity validation and native publication while preserving their original snapshot and later writable authority.
- Retain stored role definitions and membership bindings under their original restore allowance, preserving incarnation identities, tuple revisions and existing declaration formats.

- Expose Engine/uqa-api restore, recovery and cancellation for memory, native SQLite, SQLite KV and redb. Persistent jobs validate a private database before installation and can open the published runtime in caller-sized catalog windows. Restore accepts application-registered SQL functions and rechecks them when recovering an unpublished prepared database. A restore can also use installed analyzer resources to resolve exact dictionary digests. Reopening a completed request preserves subsequent writes.

- Reconstruct memory backup catalogs, resources and evaluated table data into the ordinary Engine state, retaining original allocation ownership through validation, publication, later writes and repeated backup.

- Preserve stored query, routine, rule, scalar and table definitions across native input windows, including paired foreign-table metadata and authority, without SQL replay or rebinding.

- Resume native catalog metadata, authority, sequence, expression, trigger, index, comment and scoring input within retained byte/work windows, preserving existing encodings and terminal cleanup.

- Retain private native SQLite, SQLite KV and redb restore destinations through logical validation, preserving original cancellation, exact-request recovery and later published writes.

- Keep a verified archive component selected until native reconstruction explicitly completes, and decode table lifecycle metadata through the same bounded input grammar.

- Resume complete table data reconstruction without changing selected component identities, replaying completed input or publishing incomplete native owners.

- Preserve evaluated-index metadata, value ownership and comparison policy through cooperative reconstruction; enforce independent child cancellation before resumed input work.

- Resume evaluated vector reconstruction through native input, validation, spill and DiskANN preparation, preserving existing images, search results and writable capture ownership.

- Reconstruct evaluated text images and historical analyzer bindings through bounded native progress, preserving posting occurrences, counters, writable snapshots and terminal cleanup.

- Reconstruct native document images through bounded input and conversion progress, preserving tuple boundaries, shared field layouts and both cancellation owners through post-input work.

- Retain original table lookup names and map nodes through native registry publication, snapshots and runtime replacement; admit lookup/source nodes before binding capture updates and keep later mutation budgets independent of construction.

- Assemble native table state without copying retained definitions or physical handles; keep state, catalog and capture-source headers under their own allocation lifetimes through snapshots and later writes.

- Preserve integer-key mapping metadata through bounded reads, keeping original empty/present marker semantics, declared key types and transaction visibility.

- Read stored statistics maintenance and legacy document reservations through bounded metadata input, preserving relation identities, full-width counters, defaults and original cancellation.

- Reconstruct stored analyzer JSON through admitted native fields while preserving defaults, aliases, positional forms and duplicate handling; retire source text before canonical image publication.

- Publish admitted native analyzer configurations with their original owners and a canonical image, using bounded field/text progress and no complete intermediate JSON tree.

- Read persistent visible document maxima through retained key-only progress, including deleted slots, without collecting document identities or substituting autonomous allocator watermarks.

- Read exact persistent metadata records under caller-selected encoded record and memory limits, retaining original text through private rollback and source retirement.

- Restore persistent vector field catalogs through bounded input, retaining original keys and physical owners while preserving repeated-field selection.

- Keep original admitted vector field, map-node and physical-handle owners through writable collection replacement, removal and reinsertion, preserving existing memory captures.

- Retain canonical vector handle names, concrete allocations and shared SQLite cache state under their original reconstruction allowance while preserving subsequent writes and rollback.

- Prepare every stored table column declaration and its bound authority before physical hydration. Decode columns once, retire their JSON immediately and retain original physical fields until native table assembly.

- Keep admitted document and text-index handles in Engine table, snapshot and capture cells. Replacing a physical handle retires its own allocation allowance while retained tables keep their original handles alive.

- Retain persistent document and text-index handles with their original admitted names, lazy analyzer definitions and native allocation owners. Handle retirement returns its own allowance, while completed handles remain usable after input cancellation and exhaustion; later SQLite snapshots retain their ordinary provider policy.

- Resume stored table-authority validation across bounded work windows while preserving role incarnations, grant-path order and original allocation ownership.

- Restore independently retained table authority without copying ACL payloads, and decode current key names from separate relation, identity and constraint fields. Preserve load-only migration rejection and original resource diagnostics.

- Transfer retained persistent table definitions into independently owned fields without copying their buffers. Field visits use the original input work channel, and decoded JSON can retire separately from native table metadata.

- Admit stored table-authority name projection and grant-path validation under the original memory and cancellation controls while preserving existing validation order and diagnostics.

- Decode stored column statistics in Planner and retain their original payload allowance through immutable publication. Preserve legacy wide-value omission, paired frequencies, numeric representations and catalog diagnostic order.

- Retain stored-statistics controls across input steps, discard the complete unpublished generation on failure, and publish its exact retained footprint without scanning prior rows.

- Retain physical column-statistics rows in Storage and native SQLite under their original allowance and committed/private view, preserving encoded values while consuming one physical record per input step.

- Native constraint identity validation retains temporary object/OID claims under the original allowance and cancellation owners while preserving ordinary validation order and borrowed table syntax.
- Publish stored table constraints as independent native field owners, retaining their original payload allowances and exact capture footprints through current key-name restoration and publication without revisiting their entries. Failed construction retires every unpublished field.

- Publish stored column declarations directly into native immutable definitions, retaining their original payload allowances through shared snapshots, backup capture and later schema changes.

- Decode complete stored index definitions and restore index-owned constraint names under their original allowance and cancellation owners. Preserve legacy versions, current names, table incarnations and ordered local/inherited key structure; failed name input retires its entire prefix.

- Decode stored table constraints and hierarchy under their original allowance and cancellation owners. Preserve CHECK and key definitions, foreign-key families, dropped attributes, partition bounds and identity overrides without evaluating expressions or rebuilding catalog identities.

- Decode complete stored column declarations under their original allowance and cancellation owners. Retain defaults, generated expressions, checks, identity provenance, physical column identities and foreign-key metadata without evaluation or catalog rebinding.

- Decode stored schema expressions under their original memory allowance and both cancellation owners. Preserve scalar syntax, selected call bindings and native constants without execution; explicit admitted parent frames support deep input and failure cleanup.

- Decode stored SQL function bindings under their original allowance and both cancellation owners. Preserve selected routine identities, native dispatch, invocation types, composite/assignment metadata and deferred errors without rebinding names or executing routines.

- Preserve independent original and invoking cancellation during retained JSON value input, including tagged conversions, decimal parsing, array shape checks and final payload accounting. Completed values keep their existing ownership after either caller cancels.

- Decode stored SQL column types under the original memory allowance and cancellation owners, preserving complete type identities and existing JSON forms. Names and nested type nodes retain their admitted allocations through completion or failure.

- Assemble admitted persistent table catalogs from original definitions, owner bindings and ordered ACL replacements. Native SQLite, SQLite Key/Value and redb preserve existing ordering and error precedence; cancellation or failure retires incomplete catalogs without publication. Assembly preserves the original control context, and failed authority construction frees native values before releasing their allowance.

- Retain SQLite Key/Value and redb table definitions and independent ACL records from one catalog view. Known table fields preserve stream validation, flattened authority preserves ordered replacement, and unrelated metadata values are filtered before bounded reads.

- Decode projected authority JSON with sorted last-value object fields and integer classification, retaining admitted recipient, grantor, column and path allocations without copying discarded values.

- Project stored JSON object fields in sorted last-value order while retaining original value bytes, admitting decoded names and map nodes without building another value tree.

- Read native SQLite table definitions and independent ACL replacements from one retained catalog view, admitting decoded buffers before allocation and retiring both inputs on failure or cancellation.

- Decode stored named ACL paths with pre-admitted recipient, grantor and column buffers. SQL adopts the original named-authority map nodes without allocating replacement nodes; Rust `LegacyRelationSecurity` and `TableSecurity` column ACL constructors now use Core `OwnedMap`, with unchanged serialized data and migration rules.

- Decode independent ACL metadata keys under their original catalog allowance, preserving canonical relation/column spelling and error order without allocating a second serialized key.

- Decode independent relation ACL replacement tuples under the original record memory allowance, retaining their ordered path buffers and preserving stored field and revision validation order.

- Decode stored full-text and vector field declarations under the original memory allowance, preserving ordered names, duplicate entries, vector dimensions and stored JSON forms. Input failure releases partial fields before returning their allowance.

- Decode durable role identities and bound relation/column ACL JSON under the caller's memory allowance, preserving existing struct forms, numeric classifications, path order and duplicate-key behavior. Failed or cancelled input releases partial buffers.

- Preserve stored relation ACL map nodes and their original memory reservations when adopting authority into SQL, without reallocating column entries or changing the persisted format. Rust `BoundRelationSecurity::column_acls` constructors now use Core's `OwnedMap`.

- Retain persistent secondary-index definitions through the shared bounded catalog input owner. Original encoded fields, optional definitions, composite and legacy names, and private membership survive rollback and source retirement; returned fields retain their original allocation allowances.

- Retain persistent catalog text reads on one committed/private snapshot, including model, scoring, analyzer and path definitions. Each transition consumes one record slot, including deletions, and checks encoded key/value limits before owned payload admission.

- Resume native model input, validation and catalog adoption through the original byte/work windows, preserving exact weight bits, layer order, labels and original allocation ownership without retraining.

- Resume native graph and materialized-path input, validation and catalog adoption through the original input byte/work windows. Original evaluated values, membership, label identities, materialized pairs and allocation ownership survive source retirement and later mutation. Pending registry labels keep their original allowance through ordering and tag reads, including cancellation and abandonment.

- Restore resolved analyzer and field-binding images through the caller's byte and work windows, preserving original descriptors, dictionary bytes, user rules, index/search revisions and allocation ownership. Native named/field catalog publication retains both runtime and encoded roots, and capture images own copied descriptor/artifact bytes independently of imported executable revisions. Completed images use captured resources independently of live analyzer caches. Temporary dictionary-input storage retains its allowance until reconstruction retires the original vector.

- Compile native memory-backup capture adapters and their unit-test consumers under the same platform boundary as the local repository API, preserving strict browser WASM library/test builds and native transaction snapshots.

- Reuse canonical JSON string workspace and borrow ordered object traversal during dictionary loading, preserving the existing allocation ceilings and insertion-order JSON compatibility.

- Validate resolved analyzer configurations through retained borrowed fields, preserving exact canonical values and byte-limit diagnostics without complete pipeline copies.

- Retain analyzer descriptor syntax, canonical output, fingerprints, runtime profiles and native configuration construction across input steps. Original configuration images and descriptor values share native field constructors while preserving exact values, schema diagnostics and allocation ownership. Executable preparation, Storage image input and native catalog publication share the retained reconstruction.

- Retain Korean and Japanese dictionary frame decoding, native table/string construction, lexical completion and provenance validation through bounded work checkpoints. Ordinary loaders share the same constructors and preserve dictionary bytes, identities, validation order and token observations; Storage image input and native catalog publication use these constructors.

- Retain native value decoding, copying, JSON scanning and relation-name rendering across bounded input steps. Shared Core continuations preserve original bytes and allocation ownership, retire interrupted candidates and keep synchronous scalar decoding allocation-free.
- Validate legacy trigger targets through their exact stored schema/function name when an immutable function identity is absent. Original absent identity fields remain unchanged, and ambiguous or missing handlers reject before activation. Trigger activation consumes one event row even when the stored handler declaration includes `SETOF`.

- Validate selected trigger function signatures, result types and languages during native restoration without compiling deferred bodies. Ordinary creation, catalog projection and restoration share the trigger contract, including PostgreSQL-compatible `RETURNS SETOF trigger` declarations.

- Validate captured event registry ownership, trigger relation kinds and update columns, rule dependency relations/columns, and concrete action/condition references before private restoration. Native OLD/NEW scalar references, CTE visibility, quoted names and absent legacy dependency summaries retain their existing meaning; definitions are not rebound or executed.

- Include each supplied constraint-trigger OID and incarnation in the same restore validation namespace as table and domain constraints, even when the companion legacy field is absent. Trigger-row OIDs retain their separate catalog namespace, and missing legacy identity fields remain unchanged.

- Validate complete referencing-partition foreign-key families with the same borrowed definition comparison used for ordinary attachment. Missing members, conflicting targets/options and independent declaring owners reject before activation; attached names, catalog identities, eligible indexes and SET column subsets are preserved.

- Reject restored foreign keys with omitted derived constraints for their captured referenced partitions, or with extra derived rows on an inherited foreign-key copy. Validation compares the complete original partition tree without executing declarations or creating replacement rows.

- Reject duplicate supplied constraint catalog OIDs and incarnations across ordinary tables, foreign tables and domains before restore activation. Shared foreign-key enforcement families, distinct partition rows, separate catalog OID namespaces and original legacy metadata absence are preserved.

- Reject restored plain index keys and INCLUDE attributes that reference missing declared columns, including addressless legacy indexes. Undeclared document fields, exact quoted names and repeated included columns retain their existing behavior.

- Add SQL/Execution native predicates for captured named arguments of builtin sequence functions against the original relation namespace. Typed numeric OIDs, dash OID zero, native numeric spellings, explicit text casts, deferred routine bodies and same-named user functions retain their original behavior.

- Add SQL/Execution native predicates for live key/CHECK columns, original foreign-key indexes and captured referenced-partition edges before activation. Reordered target keys, repeated referencing/action columns, renamed indexes and NOT VALID declarations preserve their existing behavior without evaluating checks or callbacks. SQL owns the admitted dependency predicate.

- Add SQL/Execution native predicates for stored index table incarnations, constraint ownership and partition-parent identities. Missing or inconsistent references, duplicate addresses/physical keys and cyclic ancestry reject before private activation; original names, legacy addressless definitions and repeated included columns are preserved. Index metadata projection borrows expression payloads and admits copied physical keys under the restore allowance.

- Add SQL/Execution native rejection of missing declaration schemas and duplicate relation/type names, while preserving virtual system schemas, native graph namespaces, quoted identifiers, independently relocated multiranges and displaced array names. Indexes and sequences retain their separate namespace from scalar types.

- Add SQL/Execution native checks for concrete routine identities and original signatures in column/domain expressions, views, bound SQL bodies, trigger targets and rule actions without compiling deferred source bodies.

- Preserve imported graph handle reservations through transaction errors, panics, nesting and complete handle replacement. Native and mapped transaction boundaries retain the original allocation and restore the selected generation on failure.

- Add SQL/Execution native predicates for inherited/partition parent references and stable sequence ownership. Missing parents, ancestry cycles, replaced owner columns and missing implicit sequences reject without repairing metadata or allocating sequence values.

- Add SQL/Execution validation of concrete stored-view and bound SQL routine relation references, preserving CTE visibility and deferred source bodies without rebinding or evaluation.

- Add SQL/Execution checks for declared user types and relation row types against the selected type address space, rejecting missing definitions, physical-identity conflicts and recursive concrete memberships.

- Add SQL/Execution validation of role incarnations, owner-rooted ACL grant paths, column authority and retained memberships without changing native definitions.

- Add ordered native sequence metadata/authority input, verified repository-unit decoding and graph/model/path/analyzer membership adoption.

- Restored HNSW and DiskANN owners retain original decoded payload reservations while subsequent reads and writes use an independent destination allowance. Exhausting the completed input allowance no longer prevents ordinary vector mutations.

- Native field-analyzer input retains decoded names and independent historical index/search revisions; restored lazy defaults share their admitted configurations without resolving resources during input. Memory source publication can transfer future mutations to a destination allowance while retaining original nodes and child update identities.

- Native table data assembly joins writable document, evaluated text, vector and named value-index owners without reanalysis or rebuilding, retaining original decoded allocation ownership through later mutations.

- Native catalog snapshots preserve original image allocation ownership through transaction undo, statement snapshots and definition caches; later writes retain their ordinary destination ownership.

- Native memory source registration can admit its fixed allocation under the original input allowance. Failed registration preserves the unregistered source, and promoted readers retain its reservation through source retirement; vector and evaluated-index reconstruction use this ownership boundary, including exclusive vector adapters and IVF payload lifetime.

- Native SQL and Execution catalog image readers can assign a separate destination mutation budget while preserving original input reservations through retained generations, including paired foreign definitions and authority, secondary-index metadata and comments.

- Table authority images retain original ACL payloads and native map-node admission through shared catalog and privilege readers, rollback and Engine retirement.

- Native vector registration imports retain decoded field buffers and admit ordered membership before publication; later writes and captured snapshots preserve those original owners.

- Decoded memory documents can enter writable native storage while preserving tuple metadata and original payload admission through snapshots, physical query readers and source retirement.

- Evaluated memory text images can become writable native indexes without reanalysis. Original corpus and analyzer owners survive shared snapshots, subsequent mutations and source retirement.

- Decoded memory vector indexes retain their original allocation leases through live registration, writes, snapshots and retirement without a separate caller-owned reservation. Completed DiskANN owners separate input cancellation from subsequent reads, mutations and rebuilding while preserving the original memory allowance.

- Native table image import retains decoded field names, optional array names, constraints, definitions and unresolved analyzer settings with their original memory admission through shared catalog consumers.

- Table column, CHECK and partition definitions retain independent immutable generations and complete evaluated-literal ownership across committed memory capture, query readers and transaction rollback.

- Committed memory captures share immutable table field names, foreign and key constraints, row-array names and dropped-attribute metadata under independent capacity admission; publication and rollback preserve original generations.

- Committed memory captures share the original table analyzer configuration image while preserving deferred validation and resource loading.

- Committed memory captures retain original Planner statistics under independent cached-footprint admission without copying their distribution population.

- Stream original evaluated-index policies and value images from committed memory captures, including spilled keys, without reevaluation.

- Retain immutable named-index membership separately from evaluated child values. Live publication and rollback preserve exact child identities through name reuse, deletion and source retirement without scanning values when capturing the name root.

- Spilled evaluated-index captures retain native record roots and encrypted files without reading or copying the complete value population. Independent retention charges cached metadata footprints; bounded chunk preparation and output preserve exact evaluated bytes after source mutation or closure.

- Add bounded native image composition with retained catalog/resource/table-metadata adapters, exact field analyzer revisions and document/text/vector readers. Immutable successor selection preserves empty-term text documents and original cancellation after source retirement.

- Resident evaluated-index captures retain immutable native roots without visiting or copying their row population. Independent admission includes the complete cached payload footprint, and later updates preserve the selected values and existing predicate rules.

- Foreign catalog capture includes separately retained literal payloads in its independent memory allowance, both for native definitions and reconstructed images.

- Native rewrite-rule images preserve original SQL, bound conditions, OLD/NEW identities and dependency membership through independently retained event owners.

- Nested scalar type binding no longer retains unrelated constructor and call-coercion workspace across recursive argument descent, preventing default-thread stack overflow in collation-aware expressions.

- Reject saved query images whose DEFAULT positions exceed the original VALUES width, before rule rewriting can use those positions.

- Added native query and expression-plan images with bounded output and admitted reconstruction, including data-modifying CTEs, original stored metadata and query/window arena validation. Immutable owners retire deep complete and partial plans without recursive stack growth or further allocation.

- Require Apple Silicon ARM64 for macOS support and native release packages. macOS CI uses the self-hosted macOS 26 ARM64 runner; releases through 0.6.3 retain their original macOS x86_64 artifacts.
- Group C binding qualification into six Linux/macOS jobs instead of twenty-two, reusing Cargo dependencies while retaining all nine feature configurations per platform, both native sanitizer configurations and all four storage providers. On Linux the ordinary configurations share a Cargo target directory, and each native sanitizer configuration has its own 120-minute job.
- Keep self-hosted macOS Rust toolchains private to each worker and execute complete workspace and deterministic performance suites on their build workers, eliminating repeated test-archive downloads while retaining the full test selection and result artifacts.

- Share immutable stored-model catalog roots across transaction snapshots and memory captures. Captures admit cached model footprints without visiting layers or copying weights; detached image handles retain only their selected model after catalog closure, under the original memory allowance and cancellation.
- Share immutable scoring-parameter catalog roots across transaction snapshots and memory captures. Capture admits the complete retained footprint without copying the catalog; later updates preserve unrelated encoded payloads and exact rollback state.
- Qualify dependent PR stacks once after integration into a candidate targeting main. Intermediate stacked PRs no longer start duplicate platform matrices; existing validation commands and acceptance bounds remain unchanged.

### Added

- SQL clients can create a named range with `CREATE TYPE ... AS RANGE`. Its constructors, array types and explicit range-to-multirange cast share the declaration’s transaction.

- Add `ALTER DEFAULT PRIVILEGES` and `pg_default_acl` for database-wide and schema-specific creation privileges. Support `DROP OWNED BY` for role lists, transactional privilege cleanup and dependency-aware removal of owned objects and their defaults.

- Add full and incremental backup, verification, retention and restore to the standalone `usql backup` command and the interactive `\backup` command. [CLI reference](docs/manual/reference/03-cli.md)
- Expose online full and incremental backups in the native C, Python and Node.js bindings. Applications can open protected repositories, restore a child after retiring its parent, and resume a persistent restore by ID. [Native backup and restore](docs/manual/reference/08-bindings-and-extensions.md#native-backup-and-restore)

- Reconstruct native evaluated value indexes with original admitted values, exact historical comparison policy and named capture membership. Normal writes and later spill preserve retained inputs.

- Connect committed memory Engine catalogs, tables, evaluated data and resources to bounded full and incremental backup export.

- Add native durable comment, secondary-index metadata and scoring-parameter images preserving original addresses, definitions and exact encoded values through source replacement and Engine retirement. Reconstructed entries retain their payload allowances through native catalog clones and captured generations.

- Add bounded native foreign-table catalog images preserving original declarations, server references, option order and matching relation authority without contacting foreign data sources.

- Add native routine catalog images preserving original declarations, unexamined source bodies, separately bound SQL plans and execution authority. Restored definitions and shared bodies retain independent memory and cleanup ownership.

- Add bounded images for original stored SQL query, mutation and NOTIFY bodies, with separate bound SQL plan images. Reconstruction preserves original syntax, bindings and local window addresses under admitted ownership.

- Add bounded native stored-view images preserving original query bindings, authority revisions and evaluated materialized rows. Reconstructed immutable catalogs retain their query cleanup and memory ownership through capture and replacement.

- Add bounded native executable-scalar images preserving resolved types, selected calls, window clauses, collations and query-arena addresses. Admitted reconstruction owns deep-tree cleanup.

- Add bounded native column-statistics and statistics-maintenance images preserving complete distributions, floating-point frequency bits, original counters and sampled analysis identities without rerunning ANALYZE.

- Add bounded native table and column authority images preserving role incarnations, grantor paths, optional ACLs and independent tuple revisions. Admitted input reconstructs private authority without resolving names.

- Add bounded native images for table CHECKs, key and foreign-key constraints, inheritance and partition metadata, and dropped physical attributes. Admitted input preserves original identities, declaration order and bound expressions.

- Add bounded native column-definition images retaining physical attributes, missing values, bound defaults and generated expressions, foreign-reference identities and exact sequence provenance. Admitted input reconstructs private native columns without evaluation.

- Add native trigger catalog images preserving ordered relation membership, original function and constraint identities, enabled states, declaration metadata and bound WHEN expressions. Bounded output and admitted input retain source generations without firing triggers or resolving names.

- Add bounded native domain and scalar-definition images with admitted native reconstruction, retaining original defaults, constraints, authority, function bindings and evaluated literal metadata. Input retires deep partial trees on malformed data, denied memory, cancellation or unwinding.

- Add native function-binding images that preserve selected operations, argument and type metadata, collations and deferred diagnostics with bounded output and admitted reconstruction. Existing foreign-callback image bytes remain unchanged.

- Add resumable native domain-catalog validation with admitted identity scratch, bounded role-index construction and terminal cancellation or failure handling. Existing domain restoration shares the same predicates and validation order.

- Add native sequence metadata and authority images for memory backup assembly. Bounded readers retain original allocation generations, reserved positions, owners, persistence and grants after source retirement. Import validates matching membership and preserves admitted native ownership.

- Add native foreign-wrapper images that preserve original handler and validator identities, complete invocation and value bindings, and option order without executing callbacks. Bounded streaming and admitted reconstruction survive callback removal, name reuse and source closure.

- Add native composite and range catalog images that preserve dropped attributes, complete type modifiers and bindings, selected support OIDs and independently named multiranges. Bounded streaming and admitted private reconstruction retain original metadata after source closure without SQL replay.

- Add native enum, shell-type, foreign-server and graph catalog OID image codecs. Bounded readers preserve original identities, enum order keys and sort bits, ordered options, ACL paths and optional metadata; private import validates local structure and retains decoded memory through native clones and captures.

- Add repository-owned restore jobs that advance provider import and validation before publishing a new destination. Owned image readers retain archive leases across steps; failure, cancellation and unwinding close active work, and recovery uses the original durable request.

- Add native role, membership, schema, database, built-in routine and system relation authority image codecs for memory backup assembly. Bounded readers retain exact identities, revisions, bindings and ordered ACLs; import validates framing and native keys and retains decoded memory admission through catalog clones and captures.

- Add exact materialized path-index images for memory backups. Borrowed and owned readers stream original label sequences and evaluated vertex pairs with fixed state, preserving selected data after graph changes and source closure. Import validates complete framing and canonical order before publication and retains decoded memory admission through native clones and captures.

- Add resumable stored-model and analyzer image readers. Models retain bounded shape and numeric validation before output; analyzers borrow exact resolved descriptors and dictionary artifacts. Borrowed and independently owned readers preserve source cancellation and bytes after source closure, and synchronous output shares the same encoders.

- Read spilled HNSW image coordinates through fixed windows, allowing evaluated vectors larger than the invoking memory allowance without decoding complete records. Resident spill-map deletion now removes the selected tree key, preserving retained generations while eliminating scans across removed entries. Resumable HNSW preparation and output preserve node/layer order, structural diagnostics and tombstone reachability with bounded work and shared temporary-file admission. Borrowed, independently owned and synchronous readers use the same codec.

- Add resumable memory DiskANN image validation and output over retained sealed generations and canonical changes. Bounded preparation checks complete origin coverage before output; borrowed and owned readers preserve physical bytes, tensor bits and cancellation with fixed scratch, independently of live rebuilds and source retirement.

- Add resumable IVF image validation and output over frozen training generations. Preparation counts coordinate windows and empty membership boundaries, preserves absolute coordinate diagnostics and rejects invalid state before output; captured readers survive live retraining and source retirement without copying complete encoded images.

- Add resumable exact-vector image reads over retained tensor coordinates. Borrowed and independently owned readers preserve exact coordinate bits, tensor order and original cancellation with bounded output and admitted fixed scratch; synchronous output uses the same encoder.

- Add resumable memory graph image reads with bounded pre-output validation and exact progress counts. Readers preserve evaluated properties, memberships, label registries and allocation state while retaining both source and invoking cancellation; synchronous graph output shares the same encoder. Captured graphs can transfer their source into an independent movable reader that survives Engine closure and releases retained memory on completion or failure.

- Add public Rust persistent backup jobs through `Engine::begin_backup` and `uqa_api::backup`. Effective-role authorization and transaction admission precede capture; encrypted sources require repository protection or explicit plaintext export. Jobs retain independent provider cuts and expose bounded progress, cancellation, verification and publication. Native SQLite initialization now publishes its independent image source at the successful initialization transition.

- Add resumable evaluated-value, memory-document and evaluated text-index image readers. Reads retain their exact position, emit at most 16 KiB, borrow source payloads and preserve private tuple metadata, raw token keys, occurrence graph edges and historical field metadata; admitted cursor and numerical scratch ownership ends on completion, cancellation, failure or drop. Existing image writers share the same encoder. Repository capture accepts streams whose length is established at EOF, records exact final lengths and preserves declared-length checks and incremental reuse without pre-encoding source values.

- Add scheduled repository image capture with bounded source, payload, parent-inventory and verification steps. Jobs retain their original cancellation and memory controls, report actual work, release source/workspace ownership on failure and permit publication only after complete verification. Full and incremental preparation share this state machine.

- Expose the existing native SQLite, SQLite Key/Value and redb committed image streams through the common persistent-provider interface. The independently owned stream retains its original cut, cancellation and memory allowance after the provider or Engine closes; unsupported providers reject capture without opening a session.

- Retain materialized memory path indexes and their registration catalogs as immutable native generations. Captures admit cached complete footprints without copying label sequences or evaluated pairs; selected children preserve their original memory and cancellation controls after source closure. Failed registration admission preserves prior path definitions and materializations across all storage providers.

- Retain named and historical field analyzer catalogs as immutable native generations. Capture uses cached memory admission without copying complete registries, descriptors, dictionaries or table membership, and does not retain executable pipelines or decoded models. Temporary field bindings remain outside the durable encoded root; failed native publication preserves previous catalogs and stored definitions.

- Retain primary memory graph entities, membership and adjacency indexes, label definitions, allocation counters and tombstones in immutable native generations. Captures use cached footprints, selected changes share unrelated payloads, and failed admission preserves the complete graph and its identities. Imported graph generations retain their own allocation leases through cloning and source retirement. Native graph-resource membership retains cached image footprints and independently admitted child images through Engine publication, rollback and closure.

- Add bounded completed-backup listing, durable root retirement and repository garbage collection. Active readers, prepared images and incremental children retain their required objects after ancestor removal; collection authenticates complete inventories, revalidates concurrent publication and reclaims only inactive staging links and entirely unreferenced packs. Reports distinguish referenced ranges from retained whole-pack bytes.

- Add standalone copies of completed backup roots into independently protected repositories. Copies preserve exact logical image digests, verify both repositories' content, share a bounded encrypted workspace and recover prepared publication without the original repository or key. Copying under a new key leaves existing roots and keys intact.

- Avoid duplicate backup-source registration for memory savepoints and nested transaction frames. Their row, metadata and autonomous sequence undo remains intact; committed capture retains the outer original generation.

- Retain native domain, enum, composite, range, shell, schema-authority, role, membership, graph identity, foreign-wrapper, foreign-server, paired foreign-table definition/authority, index metadata, view, user routine, trigger, rewrite-rule, database authority, built-in routine authority and system relation authority catalogs as immutable generations with separately owned temporary definitions. Captured durable roots use cached memory admission and preserve exact definitions, namespace and role identities, revisions and grants through native DDL, rollback and closure without copying complete catalogs.
- Retain catalog comments in separate durable and temporary native generations. Changing one description shares unrelated text, source selection retains the durable root without scanning object catalogs, and capture admits its cached complete footprint. Failed native admission preserves original descriptions, eligibility and stored metadata. Physical refresh shares unchanged durable payloads and keeps session-owned temporary descriptions; fresh opens restore durable comments only. Object-address ordering and transactional rollback retain their existing behavior.

- Add complete incremental repository inventories that reuse unchanged immutable unit ranges, preserve changed/new/tombstone units and omit deleted units. Incremental capture can reuse certified bytes at the selected snapshot in memory, native SQLite, SQLite Key/Value and redb. redb record format 67 shares identical large values written in the same revision and keeps them available to pinned snapshots. The report counts certified reuse, actual source reads, bytes hashed and bytes written. Older revisions and unavailable fingerprints retain bounded content comparison.
- Retain the absolute memory catalog OID counter position with the selected transaction data and sequence cut, including reservations consumed by rolled-back definitions. Fresh counter construction preserves uninitialized state, wrapping and exhaustion; memory document counters retain their original transactional semantics.
- Retain complete sequence records and authority together with immutable native value history. Captures admit cached durable roots and match original object/definition generations without copying the catalog or rollback history. Sequence value operations admit native position and history successors before consuming cached values or changing persistent positions; failed admission preserves catalog, cache and session observations. Reserved cache endpoints, exact `setval` positions, private definition changes, rollback and closure retain their existing behavior.
- Register immutable transaction table, sequence, type, schema, view, routine, role, authority, foreign-table and event sources separately from private live state, together with their original graph/model/path/analyzer resources, scoring settings, index records, historical field-analyzer bindings and object-addressed comments. Selected captures exclude temporary data and definitions before output admission, retaining original identities, matching authority, syntax, table metadata and text/vector/value indexes through transaction completion and Engine closure under independent memory and cancellation controls.
- Select immutable memory capture source sets under independent admission. Unselected source writes and retirement consume no capture payload allowance; replacement selections preserve earlier cuts.
- Separate immutable memory transaction data from live table owners so retained generations survive rollback, replacement and closure without pinning later table contents.
- Exclude temporary views before allocating durable memory catalog images, preserving permanent and unlogged definitions under independent capture limits through rollback, replacement and Engine closure.
- Preserve admitted non-temporary memory table membership through creation, deletion, rename, rollback and Engine closure without retaining mutable table owners or copying the relation corpus at capture. Immutable map deletion preserves earlier roots with logarithmic allocation.

- Read captured memory sources through stable weak identities, including unchanged vector indexes, without borrowing current table/index membership. Retain selected images across source retirement and same-name replacement, admit weak source storage and release future mutable payloads on closure.

- Preserve memory routine and rewrite-rule generations with exact source/bound bodies, attributes, identities, OLD/NEW conditions and dependencies. Captures retain independent constants without compiling deferred bodies or invoking routines; rollback, replacement and closure preserve selected definitions.
- Preserve memory views and evaluated materialized-view rows through rollback, replacement and closure. Captures retain exact stored query bindings, authority and value representations without executing the query or retaining execution-only analysis owners.

- Preserve memory trigger definitions, bound routine identities, enable modes and constraint metadata through rollback, replacement and closure, with independently admitted WHEN literals and argument payloads.

- Retain resolved memory analyzer images and independent field bindings through replacement, rollback and closure. Captures preserve exact descriptor/dictionary bytes and historical index/search revisions without retaining compiled pipelines or source import allowances.

- Preserve materialized memory path indexes through graph changes, rollback, replacement and closure, retaining exact label sequences and evaluated vertex pairs under independent capture allowances.

- Retain memory foreign-wrapper, server and table definitions with exact handler and validator bindings, public identities, dropped attributes, constraints and option order. Captures own their default values independently and preserve selected definitions through rollback, replacement and closure without reading remote data.
- Retain sequence positions and identities, graph catalog OIDs, comments, index definitions and stored scoring parameters in memory captures, preserving original names, allocation generations and encoded payloads through mutation, rollback and closure.
- Preserve complete domain, enum, composite, range and shell type definitions in memory catalog captures, including exact OIDs, enum order keys, dropped attributes, support routine identities and independently owned default values.
- Retain system-relation, built-in routine and foreign-table authority in memory catalog captures, including absent/empty ACLs, grant paths and relation/column tuple revisions. Permission changes, rollback and same-name foreign-table replacement preserve the selected values.
- Preserve role incarnations, tuple revisions, attributes and complete membership grant paths in retained memory catalog generations. Role rename, same-name replacement, rollback and Engine closure keep the selected authority under independent capture limits.
- Preserve memory database, schema and sequence authority in captured catalog generations, including bound role incarnations, ACL absence and grant paths, exact qualified names and namespace tuple identities.
- Retain immutable memory graph and model images through catalog replacement, rollback and Engine closure, with explicit payload admission and original cancellation preserved by independently retained image handles.
- Preserve non-temporary memory table definitions, complete ACL identities, statistics, analyzer configuration and allocation state through captured generations. Metadata mutation, rollback and source closure retain the original values under the backup's own limits.
- Retain evaluated named value-index keys and their original eligibility state through memory Engine mutation, rollback and closure, with explicit capture limits and cancellation. Expressions are not reevaluated.
- Register actual non-temporary memory Engine documents, text and vector indexes in their owning capture domain. Preserve unread sources on final closure and exact vector identities through replacement, removal and rollback, including IVF query retraining; share table membership roots without copying rows or names.

- Preserve memory IVF state before every registered capture-domain mutation, including query-triggered retraining and probe changes. Export-only captures retain the original training state and controls after source closure.
- Add exact stored-model backup images preserving every supported layer, parameter bit, label and gating value. Controlled private reconstruction validates the complete model and retains decoded allocation ownership.
- Add exact analyzer-resource images that retain resolved descriptors and Korean/Japanese dictionary bytes without reopening files or consulting host caches during restore. Input validation, feature admission and retained encoded-resource memory remain explicit.
- Add fresh native SQLite image import with dependency-ordered physical rows, exact revision/namespace/watermark preservation, bounded row verification and recovery of uncertain history publication. Partial images remain unavailable.
- Add a bounded native SQLite image exporter preserving the stable data namespace, evaluated rows, committed revisions and autonomous watermarks in all four file modes. Capture reuses the initialized record owner without migrating the source or changing private transactions; notification delivery and unpublished/retired DiskANN payloads are excluded.
- Add fresh-file SQLite Key/Value image import for plain, encrypted, compressed and encrypted-compressed destinations. Bounded BLOB writes preserve captured records and allocator watermarks; incomplete images remain unavailable until full verification and the existing history-restoration transition complete. Repository restore adapters can open private provider paths through pinned directories, and SQLite recovery checks the exact image and target before resuming without replaying data.
- Add repository-owned restore intents, private target directories and atomic destination publication without replacement. Recovery retains the original history request, preserves later writes after a lost publication reply and can publish a prepared image after archive loss.
- Add bounded fresh-file redb image import with complete repository verification, preserved record revisions and identifier watermarks, incomplete-file admission rejection, and atomic replacement of transaction history.
- Connect complete provider image streams to protected shared packs and an encrypted, quota-bound inventory spool. redb and SQLite KV archives retain their captured bytes after source writes and source removal; publication uses the existing durable operation identity.
- Add a bounded repository image reader that streams authenticated units, verifies every complete object and global frame range, and exposes completion only after all checks succeed. Corruption, cancellation and incomplete unit reads release files and verification workspace immediately.
- Add online Key/Value image exporters for redb and SQLite KV. The versioned stream retains committed revisions, allocator watermarks and evaluated owner encodings, excludes notification delivery and unpublished/retired DiskANN payloads, and releases each physical read before returning.

- Add evaluated memory DiskANN images that retain sealed graphs, quantization, exact-side records and uncovered canonical changes without rebuilding. Export-only vector captures survive source mutation and closure; restored writers use independent future change identities.
- Add controlled evaluated memory vector images for exact, IVF and HNSW indexes, preserving tensor bits, trained state, graph topology and pending persistence without rebuilding indexes.
- Add evaluated memory graph images with controlled fresh reconstruction, preserving exact properties, named memberships, label allocation history and unused IDs. Derived graph indexes are validated and reconstructed by Graph.

- Add evaluated memory text-document image output and controlled reconstruction, preserving duplicate token graph edges, raw UTF-16 terms, original offsets, historical analyzer revisions and normalization lengths without reanalysis.

- Add a Common Storage memory-capture owner that preserves an immutable source before its first subsequent write, without walking sources at capture registration. Each cut retains its own allowance and terminal failure; a failed backup does not consume an ordinary source write.

- Add controlled memory-document snapshots that admit a retained generation without scanning or copying its rows. Snapshots preserve original cancellation and memory ownership through source replacement, clearing and closure; image output uses a separate bounded working allowance.

- Add versioned evaluated-value and memory-document image codecs for backup construction, preserving exact floating-point bits, opaque SQL datums, collection types, descriptor identities and tuple metadata. Large borrowed strings and binary payloads stream without another payload-sized allocation; decoded state remains under an explicit memory allowance.
- Add bounded committed-record reads and a streaming record/allocator cursor for backup image adapters. Physical scan windows include excluded keys in their limit, payload reads retain exact revisions across concurrent writes, and completion or failure immediately releases the captured cut.
- Add joint SQLite record and autonomous identifier snapshots with short read windows, cross-process retention and durable capture in both mappings and all four file modes.
- Add native local backup repositories with authenticated immutable packs, bounded full verification, durable publication, cancellation and prepared-image recovery.
- Add Common Storage backup image codecs with ordered streaming inventories, immutable root descriptors, bounded parsing and authenticated frames. These format primitives support the ongoing online/incremental backup implementation; they do not expose Engine capture or restore yet.
- Add joint redb record and autonomous identifier snapshots for backup image adapters. Retained metadata generations preserve allocation watermarks while later writes and bounded reads continue; redb record format 64 upgrades existing allocations atomically and requires updated database owners.

### Fixed

- Terminating a Node.js Worker with a pending notification receive now releases its listener and discards the pending result safely.

- Comparison predicates on values of the same declared range or multirange type now use their PostgreSQL catalog operator and match the ordering used by `ORDER BY`.

- Committing a forward-only `WITH HOLD` cursor preserves unread rows and sequence values after a partial fetch.

- A named zero-hop Cypher path now contains one vertex and zero relationships. Both the length and endpoints agree with Apache AGE.

- Store binary operator and fixed-function indexes in fixed process storage so the first SQL request observes the same heap allocation limits as later requests.
- Infer untyped parameters in `IS DISTINCT FROM` and `IS NOT DISTINCT FROM` from the equality operator’s operand types, including in `UPDATE` and `DELETE` predicates and their subqueries.

- Preserve expression collations in table rewrites, partition bounds, routine and prepared-statement arguments, table-function results, joined columns and scalar subqueries. Text comparisons and hashing report indeterminate collations when evaluated, and partial-index inference respects the predicate’s collation.

- SQL text functions and `string_agg` enforce PostgreSQL’s 1 GB allocation limit. Oversized requests report the diagnostic for the operation that crosses the limit, including the requested append size for string buffers.

- Resolve casts to `unknown` and polymorphic pseudo-types using the operand and catalog identity. Preserve domain and prepared result types and reject invalid stored column declarations.

- Prepared writes retain the domain defaults selected at preparation. Volatile defaults run for each affected row, and changes to a referenced table or default routine refresh the prepared statement.

- Support `ALTER SERVER` changes to a foreign server version and options. Existing foreign tables keep their server binding across option changes, rollback and reopen.

- Rust applications can combine `uqa-pg-regex` with versions of `url` and `idna_adapter` that use newer ICU4X 2.x releases. ICU regular expressions use PostgreSQL 18.4's bundled Unicode 16 tables for character classes and simple case mappings.
- Lock `parquet` 58.4.2 for RUSTSEC-2026-0595. A Parquet file written with encryption kept its bloom filters in plaintext. The workspace builds `parquet` without its `encryption` feature and writes no encrypted file, but the dependency policy refuses the advisory, which was published on November 23, 2026: `parquet` and the Arrow crates it requires (`arrow-array`, `arrow-buffer`, `arrow-data`, `arrow-ipc`, `arrow-schema`, `arrow-select`) move from 58.4.1 to 58.4.2.
- Answer a comparison on an indexed column from the durable index. A session answered only an equality from it, and built an accelerator of the whole column for its first range: 527 ms for 1,000 of 270,000 rows, and several seconds on a managed database, again in every session. The lookup keys of native SQLite mapping 18 order as their values do, and the index answers the interval of a lower and an upper bound, of `BETWEEN` and of a single bound in 11 ms, with the session's uncommitted rows. A range with an end that has no key, an index that holds a row or a bit string, an incomplete index, a historical snapshot and an interval beyond the session's memory allowance are answered by the accelerator as before. An earlier database has its keys written again when it is first opened, once, in time that follows its index postings; an older binary then rejects it.
- Scan one bounded range for a lower and an upper comparison of a column, whatever their strictness. `id > 4000 AND id <= 5000` became one posting list for each comparison, and each list held every row on its side of the column: on 270,000 rows such a predicate passed a 30-second deadline where `id BETWEEN 4001 AND 5000` took 0.27 seconds. The two comparisons now form one range with either bound strict, in either operand order, and beside the other predicates of a conjunction.
- Read only the appended records when a compressed SQLite connection observes another connection's commit. Every observed commit read every record of the container again and discarded every decoded chunk, so each commit cost the other connections time in proportion to the database: 60 to 100 ms at 260 MB with the file in the page cache and 1.6 to 4.5 s without it. A handle now resumes after its own authenticated commit, replaces only the chunks the new commits published, and reads the whole file again only after a compaction replaced it.
- Bound the memory of compressed SQLite connections. A connection retains at most 4 MiB of decoded unchanged chunks and publishes changed chunks once they exceed 16 MiB, instead of keeping every chunk it has read and every chunk a transaction changed; the rollback journal still restores an unfinished transaction. Compaction encodes live chunks one at a time instead of decoding the whole database into memory, and starts when stale records exceed the live records instead of rewriting any database larger than 4 MiB after every 8 MiB of updates.
- Open a database without reading its B-tree index entries or stepping over its deleted rows. Every open read the key of each live index entry to check that the entry's index exists, and asked each table for its greatest document identity by stepping back over every row deleted after it, one read for each. The time to open followed the entries and the deleted rows: 375 ms for 200,000 entries, 3.1 seconds for 1,800,000, and 3.7 seconds for a table whose 100,000 rows were all deleted, where an empty database takes 52 ms. The entries of one index are contiguous and belong to the same index, so the first of them now answers for the others, and the latest rows of a table end at its greatest identity. All three databases open in 52 to 55 ms. An entry of an index that does not exist is still rejected; the entries of such an index, which `TRUNCATE`, `DROP TABLE` and `DROP INDEX` leave stored, are still visited.
- Fix Windows error 87 when publishing a restored database. Restoring to a fresh directory now succeeds and preserves any existing destination.
- Preserve application function selection in views, materialized view refreshes, domain defaults and domain `CHECK` constraints when an application and a builtin share a name. Full and standalone incremental restores check the captured selection before publishing the destination.

- Retire obsolete source layouts when reanalyzing an owned query, including queries without a FROM clause. Complete layout observations replace both optional descriptors through the same installer as ordinary analysis, releasing superseded descriptor handles before publication.

- Preserve graph ownership when path index names contain double colons or meet at a colon. Distinct graph and index names retain their own reachability pairs across graph edits, repeatable reads, cold opens and backup restores. Creating a graph that could also match an older index name records the index's original graph in the same transaction.

- Restore persistent graph path indexes within the backup job's work and memory limits. A restore reads registrations from its selected transaction and installs them together, so cancellation can interrupt a large registry before publication.

- Make `pg_catalog.pg_shadow` queryable through the existing login-role projection, retaining its private table and column permissions, catalog identity and view locks.

- Include retained routine defaults and bound scalar literals in independent catalog capture limits, including restored owners and reused SQL bodies.

- Capture transaction rollback state after catalog admission, releasing obsolete cached analysis before replanning large statements and keeping rollback on the selected catalog view.

- Keep SQL call-selection workspace out of recursive argument-observation frames, preventing stack exhaustion when a prepared nested collated expression is analyzed again on an ordinary thread stack.

- Retire deeply nested native scalar expressions with constant stack and no traversal allocation, including cleanup after a retained resource unwinds. Native AST payloads move into execution plans without replacement boxes or declaration copies; Rust consumers borrow expression variants when inspecting their fields.

- Reclaim derived benchmark build output before controlled performance compilation exhausts disk space, preserving retained reference executables and measurement records.
- Let Cargo create the controlled benchmark target before recording its checkout. Cargo 1.100 can now reclaim that target when disk space runs low.

- Retire, copy and validate deeply nested native SQL types with constant stack. Range-subtype validation and array-OID projection visit each nested node once; failed catalog-image input, exhausted memory admission and cancellation release partial type chains without recursive destruction; array modifier removal preserves domain boundaries. Rust matches that extract payload fields must now borrow `ColumnType` because it implements `Drop`.

- Prevent backup temporary-file controls from increasing memory phrase-search cursor allocations, preserving the original cancellation and memory limits.

- Retain memory vector field identities in immutable generations so capture does not copy the complete field catalog. Failed native or source-publication admission preserves the existing indexes and selected identities. Publish matching durable table and child source identities through mutation and rollback so internal idle capture can retain completed roots without walking the table/vector corpus.

- Preserve encrypted compressed SQLite connection-pool growth after trusted-anchor admission and subsequent writes. Physical connections share authenticated publication state, including compaction and later synchronization failures, while explicit reopen retains exact external-anchor validation.

- Preserve backup preparation across unrelated repository publications while still rejecting concurrent removal of verified references. Retried retirement now synchronizes its cancellation marker before acknowledging success, including operations that never published a root.

- Group automatic regression selectors by package and test harness so discovery does not evaluate thousands of independent regular expressions for every listed test. Exact case identities, resource assertions and the discovery deadline remain enforced.

- Preserve SQLSTATE `53200` for sequence catalog admission failures through statement-effect classification and failed transaction initialization, including cleanup diagnostics.

- Resolve generated relation row-type arrays through their original element identity, preserving the owning relation's comment lifetime, role authority and type dependency diagnostics.

- Preserve original catalog roots and table membership when persistent catalog reload runs out of memory, and retain SQLSTATE `53200` through index, table and routine publication errors.
- Avoid premature stack-depth errors for valid recursive PL/pgSQL calls in unoptimized builds, including `fact(11)`. Interpreter activations retain their own heap storage while native stack and configured nesting limits remain enforced.
- Stream temporary value-index payloads through the exact evaluated-value codec instead of JSON and a complete intermediate buffer. Tag-shaped maps keep their type, and owned reads retain decoded payload admission through their final consumer.
- Retain immutable transaction and savepoint generations during error recovery instead of copying the complete table catalog. Table definitions share their existing immutable roots through capture and rollback; later DDL detaches only the changed definition.
- Share immutable stored-model owners across Engine catalog generations so publishing another model does not copy previously retained weights. Owned model results and transaction rollback keep their existing behavior.
- Validate stored deep models through borrowed layer views shared with runtime construction, avoiding complete weight copies while preserving shape checks and semantic diagnostics.
- Release snapshot-retention memory when the last handle using its allowance is dropped, including during concurrent capture or reclamation. Independent sessions retain their own lease charges, so background maintenance cannot keep a completed query's allowance occupied.

### Security

- Update the locked URL dependency to url 2.5.9 with form_urlencoded 1.2.3, incorporating the fix for RUSTSEC-2026-0592: `Url::origin()` of a `blob:` URL that nests further `blob:` URLs called itself without a bound and overflowed the stack, which ends the process. The Engine does not call `Url::origin()`; the dependency policy check refused the locked 2.5.8.
- Update Parquet and Arrow to 58.4.1 with Thrift 0.23.0, and DuckDB's build-time archive dependencies to tar 0.4.46 and zip 9.0.5, addressing excessive allocation and inconsistent archive-header parsing.
- Update the BEIR embedding dependency to sentence-transformers 6.0.0 to enforce `trust_remote_code=False` when loading local model directories. Preserve the pinned model revision and invalidate prepared embeddings produced with the previous dependency version.

## [0.6.3] - 2026-11-01

### Changed

- Document supported native and browser platforms and source builds, including direct Rust crate use and C/C++/Swift static-library integration on iOS and iPadOS.

### Fixed

- Reuse row metadata values within projected aggregate batches, avoiding repeated temporary value construction while preserving requested document IDs, scores, table OIDs, stored columns with the same names and row diagnostics.
- Reduce memory required by large multi-row `INSERT` statements by compacting scalar planning storage, retiring obsolete logical plans and choosing command spill runs from retained decoded-row memory. The unchanged 20,000-row analytical fixture fits the default 64 MiB session retention allowance on memory, native SQLite, SQLite Key/Value and redb, preserving quota errors and savepoint recovery.
- Preserve the invoking scope and deadline for nested SQL cursors. Trigger transition relations bind their current values and column types instead of reusing ordinary-table analysis; nested batch and cursor planning releases preliminary logical plans while preserving valid outer analysis.
- Report native planning storage for `EXPLAIN (MEMORY)` in TEXT, JSON, XML and YAML before execution, including prepared and supported utility paths. Measure exposed executable and resident constant allocations, preserve option visibility and avoid reading spilled values; see the [SQL contract](docs/manual/sql/README.md). Retain the implemented join-search, constant, analysis-cache, statistics and scalar ownership corrections without claiming a complete planning-memory cap.
- Handle active catalog-refresh failures inside the statement transaction owner. SQL, Simple Query, cursor and prepared execution now abort the current frame or savepoint on refresh failure and retain the normal transaction recovery path.
- Count standard, whitespace and letter-tokenizer emissions before reserving their output arrays, avoiding simultaneous old and replacement arrays under a tight shared allowance. Token terms, source spans, positions, cancellation and analyzer identities are unchanged.
- Spill large transaction-private writable tiers before command snapshots or savepoints retain them, leaving workspace for later producers under the same session allowance. Frozen views preserve their revisions and values; rollback and failed capture preserve logical state. Immediate record reads use the current owner without sealing a retained root, preserving bounded mutation membership and node lookups.
- Bound native SQLite text mutation staging with encrypted spill records instead of retaining every changed posting row in memory. Consecutive projections coalesce before encoding; complete row encodings reserve once and release consumed projection buffers before capture. Each mutation shares decoded private blocks within its fixed read view and releases them before publication. Indexed replacements preserve prefix deletion, cancellation, atomic publication and the existing session memory limit.

## [0.6.2] - 2026-10-27

### Added

- Add the embedded C ABI with `uqa_*` symbols, opaque handles, status returns and library-owned diagnostics. C11/C++17 applications can execute SQL messages, prepared statements, cursors and batches, bind typed values, register scalar/table/aggregate UDFs and use notices, notifications and cancellation on memory, native SQLite, SQLite Key/Value and redb. Native shared/static packages provide installed headers, CMake and pkg-config targets on Linux x86_64/aarch64, macOS x86_64/arm64 and Windows x86_64. Host logging remains declaration-only. See the [C API](docs/manual/reference/08-bindings-and-extensions.md#c-source-api) and [installed-consumer guide](crates/uqa-ffi/README.md#native-builds-and-installed-consumers).

### Changed

- License project-owned code under Apache 2.0 beginning with 0.6.2. Replace the AGPL base license and optional FOSS/noncommercial application exceptions in future distributions, retain third-party licenses and attribution, and preserve the terms of already published releases.
- Update the maintained SQLite driver to `uqa-rusqlite` 0.39.3 and `uqa-libsqlite3-sys` 0.37.3, bundling SQLCipher 4.19.0 / SQLite 3.53.4 with the official extension callback correction and subsequent upstream fixes. Complete crypto initialization before concurrent connections can open and register export through SQLite's existing connection initialization hook. Retain the Rust wrapper API, plain SQLite bundle, connection-local cache reclamation and existing UQA format requirements.
- Preserve the full PostgreSQL timestamp range with native microseconds since 2000-01-01 and retain TIMETZ offsets in seconds. Readers convert predecessor encodings; SQLite record format 67 and redb record format 63 exclude incompatible writers. See the [upgrade requirements](docs/manual/reference/10-upgrading.md#062).
- Share immutable named and anonymous composite metadata through SQL construction, controlled copies and result conversion. Rust `RecordValue` callers now use explicit positional values and borrowed field iteration instead of a mutable pair-vector dereference; see the [Rust API migration](docs/manual/reference/02-rust-engine-api.md#composite-value-metadata). SQL observations and persistent formats are preserved.

- Move owned cursor and columnar output values into their result columns without copying exclusive strings or compound payloads. Preserve shared scan owners, duplicate output positions, fragment projections and zero-column row counts while avoiding unused payload copies.

- Custom Rust `QueryPlan` constructors initialize `analyzed_output: None` and `analyzed_source: None`. Executable plans share positional output and input descriptors from statement analysis; serialized definitions omit them and resolve their next catalog scope normally. Custom `prune_query_outputs` callers also pass optional selected-routine and volatility catalogs for UNION-member boundaries.

- Custom Rust correlation and subquery adapters now supply the invoking routine catalog so declared TABLE and composite results preserve the selected function identity and full output schema.

- Rust constructors for `FromClause::Values`, `FromClause::Subquery`, `SourcePlan::Values` and `SourcePlan::Subquery` now supply a `lateral` flag belonging to that range item. Existing serialized nodes without the field still decode; legacy right-side permission on `Join::lateral` remains supported. `FromClause::Join` and `SourcePlan::Join` also supply `comma` to distinguish source lists from explicit joins.

- Rust column and qualified-wildcard AST/IR names use `ReferenceName`, retaining transient source positions while keeping name equality, hashing and serialized strings unchanged. Custom routine constructors supply `body_origin: None`; protocol diagnostic constructors also expose internal query and position fields.

### Fixed

- Decode PostgreSQL-epoch timestamps and second-resolution TIMETZ offsets in browser HTTP results. Preserve exact microseconds through epoch conversion at JavaScript's safe-integer boundaries and continue rejecting unsafe wire integers.
- Retain native parallel workers through Execution-owned pools shared by an engine family, honor the configured worker limit, and complete worker cleanup when the last external owner is dropped. Host callbacks retain their statement context, and nested work reuses the selected pool.
- Correct PostgreSQL 18.4 parser callback types and allocator cleanup through the maintained parser forks. Preserve the parser schema and public API while releasing thread-local caches on POSIX and Windows and supporting explicit parser exit followed by reuse.
- Release the shared deadline timer when its last token or scheduled action ends, joining thread cleanup instead of leaving a detached process-lifetime worker. Reuse the timer across a session's successive deadlines and release captured actions outside the deadline queue lock.
- Apply the invoking allocation allowance and cancellation to the private native XML parser and domain base input. Retain constraint metadata before callbacks, borrow the admitted domain value during checks, release failed input allocations and preserve native transaction recovery. Private parser symbols and allocator state remain separate from a host application's XML library.
- Preserve analyzed OID and XID identities during assignment, including the full unsigned 32-bit range, without interpreting their carriers as signed SQL integers.
- Implement PostgreSQL integer bitwise AND, OR, XOR, complement and shifts with selected 16/32/64-bit widths, mixed-input coercions and strict NULL behavior; preserve smallint shift promotion, stored expression identities and PostgreSQL parentheses when nested numeric expressions are rendered and reparsed.
- Preserve PostgreSQL strict constant-NULL arithmetic and concatenation behavior, including selected result types, volatile operand effects, child constant errors and generic prepared parameters. Keep positional integer aggregation available through retained arithmetic result metadata without erasing casts or changing selected widths. Preserve analyzed GROUP BY DISTINCT multiplicity before folding without changing stored view syntax or correlated input visibility, and keep independent enclosing values available through aggregate finalization and empty local inputs.
- Eliminate statically empty function scans before initializing their routines or argument functions, matching PostgreSQL for folded false/NULL inputs and eligible UNION ALL branches. Preserve relation permissions, runtime-empty and LIMIT 0 initialization, aggregate rows, set-operation boundaries and outer-join NULL extension.
- Reuse bound routine identity and argument conversion metadata within an unchanged native scope, including SQL body/output descriptions, PL/pgSQL declaration/assignment/return metadata, bound table/set-projection result declarations and immutable correlated ROWS FROM call inputs. Prepared procedural parameters preserve their selected types directly. Preserve live defaults, domain checks, privileges, function replacement, changed record/output schemas, row delivery and rollback. Retired routine bodies are released without waiting for expression metadata to expire.
- Reuse successful catalog-sensitive cast descriptions within an immutable native expression scope, avoiding repeated qualified type lookup while preserving live values, domain checks, session settings, schema changes and mutable custom hooks.
- Reuse complete SELECT privilege coverage for unchanged direct derived sources under the same catalog, namespace and role incarnation, avoiding repeated lineage analysis while retaining column denials, view/routine authority and changed-scope checks.

- Reuse successfully bound scalar-query descriptions within one clause-validation call and transfer fresh derived-source metadata into physical assembly. Avoid repeated grouping-alias and nested source analysis while preserving complete scope descriptors, routine selection and the original diagnostics.

- Collect eligible complete SQL results directly from stable decoded memory fields, avoiding temporary shared-row ownership while preserving pure predicates, positional/duplicate output values, exact scan accounting, cancellation and cleanup. Computed, locking, metadata and fallible-provider paths retain ordinary physical row delivery.

- Encode fragmented physical rows for spill in linear traversal order, avoiding repeated fragment searches while preserving serialized values, NULL slots and row-lock metadata.

- Prepare immutable stored-scan projection decisions once, avoiding repeated column checks per page and slot checks per row while preserving generated columns, tuple metadata, locking and rechecks.

- Inspect ordinary public SQL result values once for deferred Datum and enum carriers, avoiding duplicate recursive walks while preserving payload ownership, nested metadata and output-error order.

- Move only selected physical values into named SQL results. Avoid copying discarded fragmented payloads, release row-local aliases before donation, and copy repeated selected values only when their public output requires it.

- Preserve native producer batches for complete SQL results when both the consumer and producer preserve evaluation order, avoiding one pipeline pull and batch allocation per row on eligible paths. Computed projections, early-stop, cardinality and directional consumers retain their original evaluation, side-effect and error boundaries.

- Update ctutils to restore constant-time cryptographic operations, Tokio to fix AsyncFd I/O safety, and clipboard-win to the maintained non-yanked patch release. Existing dependency audit and licensing policies remain enforced.

- Read externally shared scan rows directly into columnar output, avoiding per-row projection sorting and failed ownership transfers while retaining payload donation from the final exclusive owner.

- Index exact in-memory document layouts and reuse selected-field mappings across pages of the same read handle. Compile only encountered layouts while preserving duplicate/missing fields, COW snapshots, clear/replacement and retained row lifetimes.

- Decode persistent selected fields directly into positional values for native SQLite and common Key/Value providers. Preserve missing fields, duplicate projections, nested values, diagnostic order, snapshots, rollback and reopening without rebuilding selected field-name maps.

- Preserve concurrent writes committed after automatic or explicit ANALYZE stages its sample. Final statistics publication rechecks sampled data generations under writer preparation, keeping durable pending work and savepoint rollback behavior.

- Stop nonblocking query inputs at the rows requested by LIMIT, EXISTS and cursors, preserving reached errors and sequence effects through filters, joins, LATERAL, projections, VALUES and UNION ALL. Nonrecursive read-only MATERIALIZED CTE consumers share one spill-bounded prefix and replay produced rows without re-evaluating their expressions; sort, aggregate and hash-build barriers retain their complete input requirements.

- Distinguish absent outer-join rows from present records whose fields are all NULL. Preserve whole-row values and COUNT through LEFT/RIGHT/FULL/LATERAL joins, aliases, correlation and physical spill without copying row payloads. Retain anonymous zero-column relation names through analysis, physical source qualification, stored views and prepared queries; reject excess column aliases for known descriptors while preserving UQA's runtime-discovered columns.

- Preserve whole-row operands in window evaluation, including present all-NULL records, partition and ordering keys, COUNT, lag/lead and frame functions. Retain the physical row lookup's namespace and types through in-memory and spilled execution, and use the selected scalar-subquery scope for declared window result types.

- Expand qualified relation stars inside ROW constructors in field order while preserving ordinary whole-row nesting, typed fields, collation and neighboring parameter/literal selections.

- Apply eligible predicates before derived-table, view and folded-CTE output evaluation, including correlated LATERAL inputs. Preserve evaluation order for volatile, scalar-subquery and inner-join qualifications over simple derived inputs. Keep independently scoped input aliases distinct through positional internal identities, including scalar-correlated qualifications, local/LATERAL shadows, stored-view reopening and exact quoted CTE declaration names. Preserve implicit output labels and PostgreSQL diagnostics for hidden enclosing columns. Resolve selected whole-row fields without demanding unrelated values, keep consumer ordering after qualification, and preserve SQL92 output aliases, ordinals and ambiguity diagnostics. Move independent scalar-query qualifications with their exclusively owned query slots, including whole-row and ordered consumers and eligible DISTINCT/group/window producers. Preserve volatile and set-returning effects, slicing, group/window boundaries, positional aliases and set-operation type conversions.

- Preserve each nonrecursive CTE's enclosing and preceding definitions across folding, materialization, prepared execution and stored-view reopening. Later same-name declarations no longer change its inputs or output types, and unavailable forward references retain PostgreSQL diagnostics.

- Propagate unused-output demand through joined and lateral sources and folded CTEs, preserving join keys, outer-join rows, positional aliases and CTE dependency order.

- Preserve PostgreSQL output demand through eligible UNION ALL members, including positional aliases, type-coercion barriers, ordering and unused aggregate values. Discarding an aggregate value keeps its group and empty-input row cardinality; GROUP BY output aliases remain demanded while local input names retain precedence over outputs and enclosing names do not. Preserve hidden recursive CYCLE fields when pruning every public working-table column.

- Preserve selected aggregate identities through SQL lowering, optimization and execution, including `pg_catalog` qualification and same-name user scalar functions. Resolve a bare function `*` as aggregate syntax with no value arguments, retaining whole-row arguments and PostgreSQL diagnostics for scalar misuse.

- Distinguish row-count demand from whole-row values when pruning unused direct derived-table and folded-CTE outputs, retaining aggregate filters, ordering and relation-name column shadowing.

- Preserve catalog attributes and table dependencies for legacy document indexes without stored key types, so an undeclared document schema no longer blocks catalog reads or unrelated table deletion.

- Evaluate LATERAL VALUES against the current outer row, preserving common column types, correlated subqueries, SQL routines and durable views across storage providers.

- Evaluate independent table-function and LATERAL inputs once per join, preserving unmatched RIGHT/FULL rows and volatile call counts. Empty INNER/LEFT/CROSS inputs do not start unnecessary right-side function calls. Reject forbidden RIGHT/FULL correlations during SQL analysis and retain enclosing-query values when a nested lateral input also reads the current row.

- Preserve quoted identifier identity when detecting correlated LATERAL inputs, scalar subqueries and EXISTS predicates, including differently cased CTE names.

- Preserve preceding FROM namespaces through nested explicit joins, including LATERAL items on a nested join's left side. Keep PostgreSQL ambiguity and unavailable-source diagnostics for queries and mutation sources, and retain the same scopes in prepared inputs, stored views and SQL routine binding. Preserve comma-separated FROM syntax in stored view definitions independently of explicit CROSS JOIN, and render existing unconditional inner-join definitions as CROSS JOIN.

- Retain builtin and selected user table-function output columns, WITH ORDINALITY, wildcard-derived fields, CTE and USING namespaces, stored view columns and positional alias tails during correlation analysis, so independent derived inputs do not repeat unmatched rows or volatile calls.

- Preserve PostgreSQL LATERAL reference error positions through SQL lowering, plan copies and stored-definition binding, including Unicode and multiple-statement requests. SQL function source errors retain creation-statement positions or the separate internal-query cursor when PostgreSQL cannot transpose them.

## [0.6.1] - 2026-10-22

### Added

- Added a released-package TPC-H comparison that validates an installed `usql` and a local PostgreSQL 18 server against the checked-in PostgreSQL 18 results and times both in alternating rounds. The 0.6.0 measurement and the latency regression since the 2026-08-09 snapshot, tracked in #1108, are recorded in the TPC-H benchmark README.

### Fixed

- Preserve private foreign-table definitions and ownership across concurrent catalog refresh, including creation, alteration, rename, deletion, recreation and transaction undo.

- Restore retained Unicode 17 analyzer descriptors with their original mappings, context properties and fingerprints alongside the pinned Unicode 16 profile, without rewriting existing indexes.

- Prepare immutable transaction records outside the statement-snapshot gate while preserving writer exclusion, conflict checks and atomic data/metadata publication.

- Avoid duplicate native commit verification payloads and redundant encrypted spill reads, and move file-pool WAL checkpoints to managed maintenance while retaining FULL commit synchronization.

- Merge stored and private row identities without repeatedly scanning replaced base rows, and avoid loading row payloads for identity-only projections. Private decoded blocks remain bounded and are released after their read batch.

- Avoid repeated read-ahead of mixed-width scan rows, repeated fragment searches during exact byte accounting and redundant compact text-group key work while preserving exact batch sizes, NULL distinctions and group identities.

- Remove redundant metadata from private transaction roots while preserving explicit spill thresholds across forks, savepoints and rollback.

- Reject distrusted emSign certificate chains by updating rustls-webpki and both bundled root-certificate packages to their patched releases.

- Bound complete text support in hybrid COPY with finite vector pools, preserving native calibration, exact score bits, selected generations and output-failure rollback.

- Share immutable memory-vector roots across read and rollback snapshots, retaining complete payload admission and independent writes without copying the vector corpus on capture.

- Bound exact retained-vector top-K selection by its requested candidate count while preserving tensor cosine scores, ties and the original read allowance.

- Bound complete text-search and relational-filter inputs before COPY output, including AND/OR/NOT, exact Bayesian text fusion, robust positive-evidence pooling, all-field scoring and inherited or partitioned tables. Preserve exact scores, table-local identities, NULL behavior, command visibility, statement snapshots, cancellation and committed tuple rechecks.

- Bound exact ANALYZE and cold memory-engine statistics collection with paged snapshots and spill-backed distribution input, preserving distinct/NULL counts, histogram boundaries, MCV frequencies and transaction publication.

- Bound scalar-filter index candidate capture and replay, preserving command masks, tuple rechecks, residual predicates and snapshot results without a complete posting or identity vector.

- Reuse fixed cast source metadata across physical rows while preserving live catalog resolution, routine execution, domain constraints and input schema changes.

- Reuse successful WHERE/HAVING subquery bindings within the same condition while preserving correlated scopes, declared types, collations, record metadata and PostgreSQL diagnostic order.

- Borrow unchanged execution query blocks instead of copying their complete expression and nested-plan payloads on every SELECT, derived-table or lateral invocation. Table-function identities, deferred DISTINCT slices and lateral grouping rewrites still use private mutable copies.

- Reuse builtin temporal cast type selection across rows while preserving live DateStyle, TimeZone, IntervalStyle, callbacks, precision and cancellation.

- Bound cold value-index restoration, evaluated-key capture and repeatable probes; publish cache changes atomically while preserving stored expression keys, exact physical ordering, independent snapshots, cancellation and storage errors. Ordered construction reuses completed subtree metadata instead of rereading it.

- Reuse validated immutable scan schema sizes between batches, avoiding repeated column-type serialization while preserving exact spill and lock-origin accounting.

- Preserve declared fusion signal order during optimization, including exact score bits, positional pooling parameters and the first failing signal.

- Add bounded, searchable value-index ownership over encrypted private-record snapshots, preserving exact key order, atomic roots and storage errors.

- Bound fallible index-comparison identities before row reads, preserving exclusions, private changes and typed page errors.

- Visit stored B-tree keys through one retained provider boundary, preserving snapshot visibility and first consumer errors without collecting the complete population.

- Bound partial and expression unique-index candidate capture, preserving equality, NULL distinction, staged masking and original failure order.

- Bound MERGE target identities and locked successor images while preserving target lock order, exact refreshed-row actions and original failure precedence.

- Bound initial constraint-validation identity capture before row evaluation, preserving selected/live visibility and original failure order without a whole-table identity vector.

- Share immutable CTE and scalar-subquery plans across binding and execution scopes while preserving independent lexical maps, mutable execution ownership and scalar-cache identities.

- Bound expanded scalar-projection output before COPY and query consumers, preserving input-batch error order, row positions, cancellation and directional cursor behavior.

- Materialize public SQL rows as each input batch arrives, reusing schema conversion and final output capacity without intermediate result vectors. Release completed physical inputs before the next pull while preserving positional metadata, compatibility labels and statement evaluation order.

- Bound deferred foreign-key parent keys with exact spill-backed membership while preserving cross-type comparison, validation order, cancellation and rollback.

- Bound PERIOD foreign-key parent ranges and lock identities with the existing spill owners while preserving range coverage, parent lock order and transaction results.

- Spill external-sort run descriptors sequentially instead of retaining one buffer and file owner per run, preserving comparison order and stable merge results.

- Bound referential candidate capture across native index probes, command overlays and selected snapshot fallbacks.

- Stream native equality candidates under the original snapshot and read allowance without collecting all matching identities.

- Spill referential target identities and prepared cascade images while preserving selection, lock rechecks and writer admission.

- Bound joined UPDATE identity capture, physical lock membership and prepared publication without moving snapshot or trigger boundaries.

- Retain complete view mutation inputs and pending OLD/NEW images in bounded spill owners without changing rule, trigger or assignment evaluation order.

- Bound projected ordered scan batches by work memory while preserving source order, metadata and NULL slots.

- Collect complete SQL results incrementally without retaining a second population of physical batches or cloning each spilled batch before positional output. Avoid recursive-copy overhead for fixed-width scalar values while preserving owned payloads and retained type metadata.

- Bound UNION, INTERSECT and EXCEPT output batches by bytes while preserving row order and duplicate multiplicities across batch boundaries.

- Retain wide lazy rule inputs and VALUES constants once through shared immutable handles, preserving demand order and typed observations.

- Bound command and statement AFTER-trigger event retention with ordered spill replay, preserving transition-table visibility and reentrant cascades.

- Resolve scalar-subquery correlation against retained CTE and trigger transition relation descriptors, preserving local aliases and genuine outer dependencies.

- Bound UPDATE tuple-lock deduplication with exact spill-backed physical identities while preserving first-target selection, partition distinctions, cancellation and typed memory errors.

- Stream scalar UPDATE and DELETE filter candidates through bounded identity pages and per-row projection, preserving indexed access, command snapshots and late-error rollback.

- Capture UPDATE and DELETE candidate identities through bounded snapshot pages before row effects; preserve frozen visibility, hierarchy order, tuple rechecks and typed resource errors.

- Share bounded MVCC blocks across frozen snapshot point reads, avoiding repeated file reads during DELETE identity membership checks while preserving visibility, cancellation and cache admission.

- Preserve spill-backed physical row membership when query work memory is smaller than one key, keeping mandatory run metadata and I/O scratch separately admitted instead of rejecting ordinary DELETE work.

- Bound DELETE qualification and root-row identity sets with encrypted ordered spill, preserving trigger selection, savepoint recovery and deferred PERIOD exclusions without complete identity-set copies.

- Bound trigger transition-image capture and materialization by row bytes, preserving raw OLD/NEW values, late relation-type lookup, row order, named-column projection, absent images and repeatable reads.

- Bound rewrite-rule matching, original-row suppression, required columns and local-to-original ordinal maps with compact uniform states and spill-backed selections, preserving event order, duplicate ordinals, suppression unions, lazy OLD/NEW projection and cancellation.

- Rewrite-rule view INSERT retains completed input values and their assignment types, plus proposed row images, in bounded spill owners instead of complete payload vectors.

- Bound completed SELECT inputs for INSERT rewrite rules without retaining every result row, preserving positional assignments, source errors and rule ordering.

- Bound original INSERT rewrite-rule candidates and their prepared identities by the configured work memory, preserving defaults, rule suppression, generated columns and publication order.

- Evaluate unrewritten view INSERT inputs and INSTEAD OF row triggers in PostgreSQL order, preserving prior sequence effects on source errors and bounding input and RETURNING retention.

- Share already folded builtin INSERT VALUES payloads through bounded storage so plan copies do not retain the complete payload set, preserving original types, collations, lazy evaluation and planning-time errors.

- Spill evaluated INSERT VALUES publication rows through the existing INSERT SELECT codec, preserving conflict handling, identity observations, RETURNING values and COPY rollback without retaining the complete prepared document set.

- Bound command-overlay spill writes by combined row/index bytes and spill evaluated UPDATE actions before publication, preserving original retention allowances, row/key atomicity, writer admission, AFTER-trigger order and rollback.

- Spill evaluated DELETE publication actions before writing and COPY delivery, sharing the existing MERGE codec while preserving original order, cancellation and statement rollback.

- Set-oriented rewrite-rule action inputs, UPDATE/DELETE candidates and prepared original event images use bounded encrypted spill storage, preserving original event ordinals, composite reads, complete source schemas, lock lineage, collations and transaction behavior.

- Borrow immutable scalar-query and CTE plans during nested privilege analysis instead of copying complete plan payloads, preserving lexical visibility, authorization subjects and error order.

- Reuse the types selected during GROUP BY, GROUPING SETS, DISTINCT ON and ORDER BY validation when checking comparison support, preserving expression-error precedence without resolving the same clause twice.

- Reuse selected builtin numeric operators within an immutable expression and input schema, preserving per-row conversions, result widths, invoking privileges, cancellation and memory ownership.

- Reject oversized `lpad`, `rpad` and `repeat` output before allocation using PostgreSQL's integer-count and text-size limits, preserving empty-fill, NULL and memory-allowance behavior.

- Keep rewrite-rule action output and captured current/OLD/NEW images in bounded spill storage, sharing the original source context without per-output copies while preserving assignment order, owner privileges, COPY failure rollback and durable results.

- Accumulate mutation RETURNING values in bounded spill batches, detach unselected OLD/NEW payloads and pass ordinary mutation output directly to COPY and modifying CTE consumers. Preserve output positions and statement rollback; public SQL results still materialize their requested rows.

- Deliver COPY SELECT rows through the bounded query spool and keep sink output and flush inside the statement transaction, preserving the selected rows and rolling back failed or cancelled mutating exports.

- Reuse resolved builtin numeric and eligible scalar row casts within their prepared expression and input schema, preserving real text precision, character modifiers, current callbacks, cancellation, memory admission, rounding and overflow diagnostics.

- Reuse compiled regular expressions by pattern, flags and collation in a bounded session cache. Charge retained state to its owning allowance, preserve invocation cancellation and scratch limits, and release memory on eviction and session destruction.

- Encode COPY TO text/CSV incrementally with admitted per-field scratch and bounded cancellation checks, preserving PostgreSQL bytes, duplicate output columns and partial-write failures without allocating a second complete output buffer.

- Remove the bundled SQLite process-wide page-cache memory-management mutex through the maintained rusqlite packages, preserving SQLCipher, connection-local cache release and database formats; direct Rust driver dependencies must use the maintained package identity.

- Reuse the result schema produced by ordered statement input analysis, avoiding a second complete binding pass while preserving output types, collations, anonymous-record fields and procedural dependency scopes.

- Reuse the source schema derived while binding executable FROM routines, avoiding another source-binding pass before query-block validation without changing privilege checks or physical source validation. Nested privilege analysis borrows outer column lineage instead of copying its maps at each level; authorization subjects and column checks remain unchanged. Correlated schemas retain their completed lookup indexes when attaching hidden virtual-column metadata.

- Preserve every comma-separated input of UPDATE FROM and DELETE USING so empty or missing later sources cannot cause unintended row changes. Retain source order, aliases and LATERAL dependencies through the shared SQL source-list compiler.

- Implement PostgreSQL’s binary `^@` text-prefix operator with native operator resolution, strict NULL and collation diagnostics, and retained CHECK/index/view identities. The shared `starts_with` kernel borrows text inputs and observes cancellation between bounded comparison chunks.

- Compare dates with timestamps using PostgreSQL midnight, timezone and infinity semantics through joins, membership predicates and stored queries. Preserve invoking TimeZone and DateStyle for casts inside filters, finite dates beyond timestamp range, and timestamp years such as 294000 through the integer Gregorian calendar. Node and browser HTTP output preserve the same calendar and temporal precision instead of host Date limits.

- Keep nested scalar-call optimization within ordinary thread stacks while preserving conditional evaluation, inlining, result types and collation metadata.

- Prevent native stack overflow while compiling, analyzing and binding ordinary nested SQL expressions; preserve operand order, selected types and collations.

- Prevent native stack overflow in Cypher expression parsing while preserving operator precedence, associativity and the existing depth limit.

- Correct factorial numeric range, bigint argument binding and PostgreSQL diagnostics, retaining exact results through 32177! with memory admission and cancellation.

- Fix GROUP BY output errors for constant and nested expressions over single-row VALUES and subqueries, including grouping sets, HAVING and ORDER BY.

- Preserve normal argument evaluation in `pg_typeof`, including volatile effects, errors, privileges, NULL and declared type identities through stored views and provider reopening.

- Check view and folded CTE routine privileges against the selected executable expressions before row production, including lateral and scalar correlation, `LIMIT 0`, `EXPLAIN`, and preceding sequence effects; retain materialized CTE and set-returning function requirements.

- Restrict combined set-operation ORDER BY to output names and positions, preserving PostgreSQL clause-analysis order, literal and ordinal diagnostics, hidden operand names, prepared values and stored views.

- Remove per-row and per-candidate type resolution from TPC-H-derived queries: builtin overload matching compares fixed type spellings, immutable literal casts convert once per execution, word-sized numeric arithmetic and comparison avoid arbitrary-precision temporaries, literal `ANY` and `ALL` membership uses the compiled predicate path, correlated subquery filters reach their scans with the outer row bound, builtin operator selections and parsed type-name spellings are retained, a statement whose date, time, timestamp or interval literals read the same under every DateStyle, IntervalStyle and transaction clock reuses its optimized plan across messages, row schema lookup maps hash with `ahash`, and column references keep the row slot they resolve to for rows of the same schema (#1108).

- Keep word-sized numeric coefficients without a heap allocation: a finite numeric that fits a machine word retains only its boxed representation, so sums, products, copies and parsed literals no longer allocate and free an arbitrary-precision limb vector for every value (#1118).

- Reject utility commands in SQL-standard function and procedure definitions with PostgreSQL diagnostics, preserving nested query and CALL analysis, statement error order, quoted bodies and transactional catalog state.

- Bind column dependencies inside SQL-standard `VALUES` bodies so unrelated view deletion and column changes retain their PostgreSQL behavior, including after reopening persistent stores.

- Keep persistent IVF and HNSW writers bound to their completed index definitions when another session commits during index creation, preventing canonical vectors from being written without the corresponding index metadata.

- Report malformed array input with PostgreSQL SQLSTATE, primary message and separate DETAIL; preserve dimension declarations, quoted elements, whitespace and empty-array normalization.

- Preserve explicitly requested schemaless document fields in streaming derived tables and CTEs instead of returning NULL after source projection.

- Reject primary keys over existing NO INHERIT or unvalidated NOT NULL constraints with PostgreSQL diagnostics, preserving original column metadata and written-order ALTER COLUMN TYPE analysis.

- Propagate primary-key NOT NULL requirements through ordinary inheritance, preserve existing child constraint identities, and match PostgreSQL ONLY checks, descendant locks, validation order and rollback.

## [0.6.0] - 2026-10-18

### Added

- Add the `uqa-pg-regex` crate, which builds PostgreSQL 18.4's Advanced Regular Expression engine from unchanged, checksummed PostgreSQL sources behind a safe Rust API with admitted memory, cancellation hooks, PostgreSQL's 2 MB stack budget on any thread and a call-frame bound in WebAssembly. It is distributed under the PostgreSQL, Spencer and Tcl licenses, whose notices ship with the Python, Node.js and browser WASM packages.

- Extend the Rust `usql` shell with query-buffer commands, variables and conditionals, script includes, native file COPY, printing formats, pager/editor integration, query cancellation and idle LISTEN notifications.

- Build standalone `usql` release archives for Linux, macOS and Windows on x86_64 and ARM64, with bundled Nori, Kuromoji, Arrow and DuckDB, SHA-256 checksums, user-directory installers and `cargo binstall` installation without compilation.

- Support PostgreSQL's six native range subtype-distance functions, preserving floating conversion order, temporal infinity values and numeric range diagnostics.

- Add a SQL-owned deterministic Unicode comparison primitive with admitted scratch and cancellation, preserving PostgreSQL's root collation options and byte tie-breaking for selected comparison consumers.

- Support transactional shell type declarations and completion as enums, domains or composite types while preserving OIDs, ownership, PostgreSQL diagnostics, savepoints and provider reopening.

- Store type and domain descriptions through `COMMENT`, `obj_description` and `pg_description`, preserving identity through type completion and lifecycle changes and removing descriptions of dropped types and their generated arrays.

- Support PostgreSQL `BIT` and `BIT VARYING` declarations, binary and hexadecimal literals, length-constrained assignment and casts, and exact comparison through arrays, composite fields, indexes and persistent storage. Packed values preserve leading zeroes, empty values and logical bit lengths across Rust, Python, Node.js and WASM consumers; see [bit strings](docs/manual/sql/01-data-types.md#bit-strings).

### Changed

- Require Rust 1.95 or newer for CLI and Python source builds so usql can use the upstream terminal reader correction; embedded Rust crates retain Rust 1.90 support. Prebuilt binaries and language packages do not require Rust.

- Evaluate regular expressions, case mapping, `LIKE` and `ILIKE` in stored definitions with PostgreSQL's semantics after upgrading: the first open derives PostgreSQL's input collations for views, CHECK constraints, defaults, domain constraints, rules and trigger conditions stored before this release, moving the rule catalog to format 4; expression and partial indexes and stored generated columns keep the keys and values computed earlier, so drop and recreate those that use case mapping, `LIKE`, `ILIKE` or regular expressions, as UQA has no `REINDEX`; rows written earlier are not revalidated; and stored defaults, generated columns, index expressions, trigger and rule conditions, partition keys and parameter defaults that call `regexp_matches` report PostgreSQL's set-valued function error when evaluated; see [Upgrading](docs/manual/reference/10-upgrading.md#060).

- Connect retained declared range input to catalog-aware casts and arrays, preserving endpoint and canonical invocation order, routine identity, lazy binary coercion and controlled value ownership. SQL range declarations and generated constructors remain separate work.

- Let internal SQL equality-key consumers share physical decoding, normalization and output under one memory allowance and both cancellation scopes, while retaining existing exact, hash, spill and reservation bytes.

- Upgrade persistent databases to SQLite record format 65 and redb record format 61 for declared range definitions, shell type identities and transactional descriptions, including packed bit values and their type descriptors. Close all owners, retain a pre-upgrade backup and update every owner together; see the [0.6.0 upgrade guide](docs/manual/reference/10-upgrading.md#060).

### Fixed

- Preserve non-ASCII identifiers in usql catalog-name patterns while folding ASCII as PostgreSQL psql does, so commands such as `\dt` keep finding the correct objects across compiler upgrades.

- Preserve Unicode 16 full lowercase, contextual sigma, whitespace tokenization and stored analyzer identities across compiler upgrades, including Rust 1.95, instead of mixing different Unicode versions in one analysis pipeline.
- Match browser WASM C exception handling to the active Rust compiler, preserving PostgreSQL parser and regular expression error recovery with both the Rust 1.90 and Rust 1.95 unwind ABIs.

- Consume complete buffered terminal input after `LISTEN` instead of stopping after the first character and waiting for more input, preserving asynchronous notification delivery and UTF-8 commands.

- Fix stack-depth errors for finite PL/pgSQL recursion in unoptimized builds by releasing query-construction scratch before row evaluation and keeping temporary SQL results off the common statement dispatcher, while preserving CONTEXT, cancellation and the existing frame-count and native stack limits.

- Preserve the declared retrieval score type during metadata-only query binding, so positive-evidence pooling and text/vector results compose through derived tables, joins, CTEs and UNION branches without an output descriptor mismatch.

- Reconstruct generated row DISTINCT comparisons and DISTINCT negation with PostgreSQL Boolean syntax and precedence in view, rule and trigger definitions, preserving ordinary quoted function calls.

- Share unchanged-snapshot reads for combined and split text occurrence records in native SQLite, SQLite Key/Value and redb, and retain ordered spill output for own-key replacements, removing per-cluster read admission and repeated spill rewrites during commit while preserving atomic snapshot publication.

- Evaluate `~`, `~*`, `!~`, `!~*`, `SIMILAR TO`, the `regexp_*` functions and the pattern forms of `substring` with PostgreSQL 18.4's own regular expression engine instead of translating patterns for the Rust `regex` crate. Match selection, back-references, lookahead and lookbehind constraints, word-boundary and class escapes, embedded options and directors, every flag including the basic syntax that `e` selects, character classes and case-insensitive matching under each input collation, `regexp_replace` escapes and PostgreSQL's error messages now agree with PostgreSQL 18. A compilation or search may use PostgreSQL's 2 MB stack budget and reports `regular expression is too complex` beyond it, its working memory is charged to the statement's allowance, and cancellation and `statement_timeout` interrupt it.

- Resolve the special date and time inputs `now`, `today`, `tomorrow` and `yesterday` in the `UNION ALL` branches of scroll cursors against the transaction start, as PostgreSQL and the rest of the statement do, instead of the wall clock.

- Return `regexp_matches` as PostgreSQL's set-returning function in `FROM`, `LATERAL`, `ROWS FROM`, `WITH ORDINALITY` and select lists, with one `text[]` row per match under `g`, PostgreSQL's advancement after empty matches, no rows for no match or a NULL argument, named arguments and its `pg_proc` identities, instead of one row holding the first match or NULL. `regexp_match`, `regexp_like`, `regexp_count`, `regexp_instr` and `regexp_substr` now validate every flag before rejecting `g` with PostgreSQL's global-option message, and `regexp_match` accepts its named arguments.

- Draw `regexp_split_to_table` pieces from the SQL regular-expression owner, so it accepts flags, rejects `g` with PostgreSQL's diagnostic and skips the degenerate empty matches PostgreSQL ignores, and add `regexp_split_to_array`, with named arguments and the `pg_proc` identities of both functions.

- Search the whole input from the start position in `regexp_count`, `regexp_instr`, `regexp_substr` and `regexp_replace`, advancing past each match as PostgreSQL does, so they find an empty match after a non-empty one and anchors see the text before the start. A pattern without subexpressions selects its whole match as subexpression 1, `regexp_replace` reports an invalid pattern before searching, and its four-argument text form gives PostgreSQL's hint for flags that begin with a digit.

- Resolve the regular-expression functions through their PostgreSQL 18 catalog signatures, so incompatible arguments report `42883` with PostgreSQL's signature, untyped parameters and named arguments follow the declared types and names, and CHECK constraints, defaults, generated columns, expression and partial indexes, domain constraints, `regprocedure` input and EXECUTE privileges accept the 23 scalar overloads on every provider. `information_schema.routines` derives result types and visibility as PostgreSQL does, reporting `ARRAY` for array results.

- Apply each call's input collation to `lower`, `upper`, `initcap`, `casefold`, `LIKE`, `ILIKE` and regular expressions as PostgreSQL 18 does: `C`, `POSIX` and `ucs_basic` map and classify ASCII letters only, `pg_c_utf8` uses simple Unicode mappings, `pg_unicode_fast` and the database default use full mappings with PostgreSQL's final-sigma rule, and `unicode` uses ICU root mappings and word boundaries, instead of applying root Unicode mappings under every collation and starting `initcap` words only after whitespace. Explicit `COLLATE` clauses and column collations select the provider in queries, DML, views, rules, defaults, CHECK constraints, generated columns, index expressions, trigger conditions, routine bodies and prepared statements and persist across reopening, conflicting implicit collations report `42P22` with PostgreSQL's message and hint, and `initcap` gains its `pg_proc` identity.

- Follow PostgreSQL 18 for set-returning functions: report `0A000` for calls in UPDATE, RETURNING, DML WHERE, ON CONFLICT, MERGE, trigger WHEN, rule WHERE, EXECUTE and CALL, add the LATERAL hint for CASE, COALESCE, aggregate and window arguments and `42804` for Boolean operands and row comparisons, expand a single `INSERT ... VALUES` row, expand set-returning window keys once below the window, also where the select list, `DISTINCT ON` or `ORDER BY` repeats the call, check column definition lists by result class, start functions in FROM only at their first row while checking EXECUTE at scan start, and report `22023` for a zero `generate_series` step. Views, routine bodies, rules and other definitions stored by earlier releases with such calls keep loading and run as stored. Generated DISTINCT comparisons preserve set expansion without treating their internal Boolean nodes as written Boolean operands. Scan initialization checks EXECUTE on argument routines, scalar functions reject surplus FROM aliases, and record column lists validate type names, duplicates and pseudo-types in PostgreSQL order. FROM analysis retains selected declarations and coerces unknown literal inputs before execution; scalar calls and eligible SQL set-function bodies, including aggregate, window, DISTINCT, CTE, set-operation and VALUES queries with correlated arguments, undergo planning while unfetched executable effects remain deferred. Caller attributes and routine relation names keep independent scopes. SQL and PL/pgSQL errors retain their original, ordered CONTEXT through inlining, nested calls, exception handling, Rust errors, the PostgreSQL wire protocol and usql. Input-collation migration refreshes stored window execution copies so later catalog reopen does not request a second migration.

- Apply `WHERE` predicates to `VALUES` lists in `FROM` and to the right relation of `LATERAL` joins and table functions, which previously returned every row once the planner placed the predicate on that source. This covers lists alone, joined with each other, tables and functions, and inside aggregates, subqueries, CTEs, set operations, views, SQL routines, prepared statements and `INSERT ... SELECT`. Unqualified columns of an unaliased `VALUES` list or subquery are no longer attributed to the only named relation beside it, which reported `42703` or ignored the predicate. A relation's own name in `WHERE` is its whole-row value, so `v = ROW(...)`, `v IS NULL`, `row_to_json(v)` and `(v).x` on `VALUES` lists, derived tables and aliased tables no longer read a missing column, and a predicate on an outer relation no longer filters a different relation of the same name inside a parenthesized join alias.

- Correct `usql` quoted-input validation, multiline syntax highlighting, live qualified-name completion, explicit timing/expanded settings, Unicode alignment, terminal-control escaping and PostgreSQL typed output. Catalog commands honor patterns and read relation ACLs and bundled PL/pgSQL extension metadata; `\dg` and `\da` inspect roles and aggregates, with UQA graphs and analyzers retained under their explicit commands.

- Evaluate the POSIX and SQL regular-expression forms of `substring`, including `SIMILAR ... ESCAPE` and `FROM ... FOR` with text arguments, by their resolved PostgreSQL signature instead of reporting `42804` or returning a positional slice for a pattern that parses as an integer, with PostgreSQL's NULL handling and planning-time translation errors for the SQL form. The `substring` and `substr` overloads now have PostgreSQL's catalog identities, so CHECK constraints, defaults, `regprocedure` input and routine privileges accept them instead of reporting an internal error.

- Match PostgreSQL routine lookup errors and notices for quoted names, including bare-name DROP, ALTER and GRANT, while preserving exact name and signature resolution.

- Match PostgreSQL multirange constructor errors for NULL members and multidimensional variadic arrays, preserving single-argument NULL results and valid normalization.

- Preserve catalog-vector casts to OID-alias and domain arrays, including zero-based bounds, empty dimensions, NULL and checked integer-to-OID conversion.

- Preserve PostgreSQL unsigned Julian DATE output when an owned retained composite field is reinterpreted after a same-width type change.

- Accept and format the full PostgreSQL finite date range without depending on the timestamp library's narrower calendar range, and reject out-of-range canonical date successors with the PostgreSQL diagnostic.

- Preserve `%TYPE` routine signatures and bound enum/domain parameter defaults during shell-type validation, including exact overload identities and persistent reopening.

- Interpret physical domain values through their base type when invoking selected B-tree support, preserving enum comparison state and avoiding invalid-Datum errors.

- Use selected record-field collations during comparison, including arrays and physical records, and preserve PostgreSQL ordering and delayed indeterminate-collation errors. Selected B-tree pattern support retains byte ordering and fixed-character padding semantics.

- Preserve selected field collations when constructing and retaining anonymous rows, including JSON and spill round trips, while continuing to read older row descriptors.

- Check cancellation while removing fixed-character padding for equality keys, sharing the same borrowed normalization used by SQL comparisons without changing successful key bytes.

- Read retained `int2vector` and `oidvector` composite fields through the shared SQL Datum codec, preserving stored and prepared values across domain rebinding and persistent reopening. Match PostgreSQL vector-header diagnostics while retaining bounded reads, memory ownership and cancellation.

- Preserve range and multirange equality through DISTINCT, grouping, scalar and multi-argument aggregate DISTINCT, MODE, joins, set operations, recursive UNION, IN/EXISTS, FETCH WITH TIES and window peers. Retain selected types in recursive SEARCH/CYCLE keys so numeric bounds compare by their SQL values across memory, spill and cached/streamed consumers. Keep one selected type domain across physical-row insertion and value lookup in reusable SQL sets. Release retained LIMIT scan state on close, including child cleanup errors.

- Report the selected B-tree operator class for range/list partition keys, including arrays, ranges, bit strings and OID aliases, through the shared SQL class metadata.

- Preserve declared range and multirange names in type metadata instead of treating them as built-in types. Retain stored type identities, catalog generations and physical value descriptors across provider refresh and rollback.

- Preserve PostgreSQL endpoint alignment when observing declared multirange physical values, including UUID and smallint bounds.

- Match PostgreSQL range-constructor flag diagnostics, quoted endpoint output and numeric multirange bound spelling, including large groups of equal bounds and typed constructors with empty members.

- Preserve the invoking memory owner when constructing anonymous rows without field metadata, preventing a panic while retaining cancellation and resource release.

- Encode built-in range and multirange constants in PostgreSQL catalog Datums, including arrays and retained composite fields. Preserve `pg_attrdef.adbin`, `pg_get_expr`, DEFAULT values, prepared observations and persistent reopening with bounded physical reads. Retained fields keep their physical range identity and bound-based comparison, grouping, joins and spill keys after composite attribute changes, with PostgreSQL diagnostics for missing or wrong-kind payload types.

- Read infinite interval endpoints without allocating a normalized input string. Preserve signs, case, whitespace, finite interval parsing and cancellation under the caller's memory allowance.

- Replace the yanked ZIP build dependency through maintained DuckDB bindings, retaining native DuckDB 1.5.5 and bundled Parquet support. Rust callers sharing DuckDB types must use the matching package alias; see the [0.6.0 upgrade guide](docs/manual/reference/10-upgrading.md#060).

- Reject B-tree key declarations whose selected SQL type has no default operator class, including domains, expressions and indexes affected by column type changes. Preserve PostgreSQL diagnostics, statement rollback, generic array/record classes and unordered included values.

- Restore compact dynamic value slots after bit-string and physical enum metadata additions. Retain indirect payload headers under the existing memory allowance without changing packed values, enum identity, comparisons or persistent formats.

- Read range bounds through their selected scalar input functions, preserving PostgreSQL integer spellings, overflow and temporal diagnostics. Validate complete range syntax before its bounds and retain member-by-member multirange error order, quoted inputs and separator checks.

- Restore ordinary debug WASM initialization and array/row SQL decoding by bounding catalog construction and parser message construction frames. Preserve catalog layouts, protobuf wire behavior, partial decoding errors and recursion limits.

- Preserve unmodified `bpchar` declarations without an implicit one-character limit and retain trailing `CHARACTER`/`bpchar` spaces in array and composite text output, including unique-constraint detail; scalar casts to `TEXT` still trim trailing spaces as PostgreSQL does.

- Compare built-in range and multirange fields through their selected subtype bounds in rows, records and arrays. Preserve the same equality classes in grouping, joins, exact spill keys, concurrent UNIQUE reservations, recursive queries, IN subqueries and foreign-key actions, including equal numeric bounds with different decimal scales, empty ranges and nested containers.

## [0.5.4] - 2026-10-15

### Changed

- Upgrade persistent databases to SQLite record format 62 and redb record format 58 for physical constraint catalog histories; native SQLite mapping 17 and coordination format 2 stay unchanged. Close all owners, retain a pre-upgrade backup and update every owner together. Custom versioned providers must forward committed-read boundaries and private changes; see the [0.5.4 upgrade guide](docs/manual/reference/10-upgrading.md#054).

- Make native foreign handlers independently opt-in through `arrow` and `duckdb`, both disabled by default. Keep the memory handler and its Rust APIs available in every build. Preserve foreign-table SQL declarations, catalog inspection, rollback and persistent reopening for omitted handlers; unavailable scans fail explicitly. Rust metadata inspection uses `foreign_server_definition` and `foreign_table_definition` independently of handler projections.

### Fixed

- Match Node.js and browser HTTP temporal output to PostgreSQL and native clients, including infinite dates, BC and extended years, `24:00`, whole-hour timezone offsets and mixed-sign intervals. Preserve exact Node.js timestamp/interval infinity carriers and browser safe-integer rejection.

- Preserve deferred foreign-key modes and pending events across physical constraint catalog publication, partition changes, renames, nested execution and savepoint rollback by retaining the independent enforcement identity.

- Publish inherited constraint counts and routine-dependent foreign-table changes atomically, repair physical constraint rows during legacy conversion and reject missing or unknown constraint formats when creating independent sessions.

- Reconstruct catalog expressions with the current IntervalStyle, PostgreSQL real-number precision and the selected array, JSONB, range and multirange containment operators. Preserve typed range-element CHECK constraints through persistent reopening.

- Rebind live DiskANN handles after index renames while preserving stored generations, subsequent writes and savepoint undo.

- Allocate retained catalog transaction identities only when a reader captures a boundary, avoiding a heap allocation in ordinary MVCC indexing transactions while preserving transaction-lifetime checks and existing Nori resource limits.

- Update the locked TLS dependency to rustls 0.23.46, incorporating the fixes for RUSTSEC-2026-0346, RUSTSEC-2026-0347, RUSTSEC-2026-0348 and RUSTSEC-2026-0349 in native HTTP clients and published binaries.

- Publish typed CHECK catalog expressions and reconstruct constraint/default/index/routine expressions with retained type, operator, collation and value metadata. Preserve domain identities, foreign-key delete column subsets and privilege-sensitive constraint information views. Accept foreign-table CHECK and NOT NULL constraint deletion through the existing transactional dependency path.

- Retain physical constraint catalog rows across concurrent DDL, REPEATABLE READ, SERIALIZABLE, savepoint rollback and held cursors. Publish ordinary, foreign, domain and trigger constraints atomically, preserving independent partition catalog identities. Complete SQL table/index changes and direct schema/constraint API publication inside their owning transactions so unrelated writers and no-op declarations do not replay unfinished catalog work. The all-owner storage upgrade initializes existing definitions without rewriting user rows.

- Restore role definitions and validate OID claims without first copying all selected metadata payloads, preserving snapshot boundaries and callback errors.

- Preserve PostgreSQL result type modifiers across unknown CASE inputs, selected constant or column arms and retained collation metadata, without changing returned values.

- Preserve plain projected column names in view definitions when analyzed expressions retain collation metadata, while keeping explicit COLLATE and renamed outputs.

- Report PostgreSQL `42704` when a retained expression names a deleted type, preserving the original type OID in the diagnostic.

- Preserve private regular and materialized views when another session publishes catalog changes during a fixed-isolation transaction. Retain view creation, replacement, rename, deletion, materialized rows and original owner identities through catalog refresh, commit, rollback and reopening.

- Reuse a current catalog view across object-ID reservations while preserving collision checks after private DDL, lock waits and rollback, including memory and temporary tables.

- Retain session-maintained catalogs and unrelated table stores across successful DDL statements and commits, preserving refresh after peer changes and rollback. Avoid discarded physical-index build plans during post-lock rechecks and inspect partition membership once per table instead of once per index.

- Read bound table identities directly for mutation row images and RETURNING, avoiding whole-catalog captures per row while preserving retained, partition and foreign-table identities. Check document existence through storage metadata before prepared writes, avoiding unnecessary payload copies. Prepare joined UPDATE predicates once per unchanged statement schema while preserving per-row volatile evaluation, source selection and lock-wait rechecks.

- Retain byte-identical native SQLite B-tree postings and their equality projections during publication, avoiding physical rewrites while preserving MVCC history, write conflicts, retry receipts and changes to SQL-equal stored representations.

- Bind generated columns to their declared row scope outside search_path and preserve typed catalog nodes. Match PostgreSQL stored generated-column dependency selection during UPDATE, preserving unrelated values and using destination expressions when rows move between partitions. Reuse typed expression plans during generated-column rewrites, including PostgreSQL constant planning for empty relations.

- Open each persistent table store once and reuse immutable index preparation when creating independent sessions, preserving validated row counts, analyzer bindings, selected vector indexes and independent transaction state. Resolve relation, array, index and constraint names from selected metadata; avoid unrelated table copies during unrestricted builtin routine checks while preserving retained catalog authority.

- Preserve another session's committed UNIQUE index rename when publishing a constraint-index rename after a name-lock wait.

- Select exact builtin scalar operators directly from their catalog signatures, avoiding unrelated overload allocation and repeated type-declaration parsing while preserving unknown, domain and polymorphic resolution.

- Deduplicate equivalent retained NULL expressions in `GROUP BY DISTINCT` while preserving explicit collation clauses, selected types and conflicting collation metadata.

- Retain resolved `JOIN USING` keys through nested and FULL joins, preserving hash execution, implicit key types and access to original input columns.

- Preserve contextual types for untyped string parameters during output analysis, restoring JSON function calls while retaining errors for explicitly typed incompatible inputs.

- Preserve original scalar inputs beside `RETURNING` wildcards during preparation, retain MERGE source-before-target column order and avoid ambiguous target references or lost prepared constants.

- Retain `merge_action()` as a row-dependent MERGE expression through parsing, preparation and optimization. Enforce RETURNING clause ancestry with PostgreSQL diagnostics and preserve each action through nested and prepared subqueries, while keeping ordinary quoted or qualified functions distinct.

- Preserve the catalog-selected binding of `CURRENT_SCHEMA` syntax, restoring its declared result type and use in queries, stored routines and role contexts.

- Restore spilled rows with their retained SQL schema after validating all physical bindings, preserving named relation types and record descriptors through grouping, windows, stored column changes and cursor reads.

- Preserve the unlimited length of catalog-qualified `bpchar`, avoiding premature one-character truncation in character casts, enum and date input, stored values and analytical query results.

- Print CHECK definitions with PostgreSQL variadic-array calls, typed cast parentheses and session string escaping, preserving domain values, current names and durable definitions.

- Dropping an ordinary or foreign column preserves CHECK constraints that do not depend on that attribute, including constant predicates and checks of another surviving column, with their original identities, flags and enforcement after rollback or reopening.
- Analyze and enforce CHECK predicates in their declared row scope, with actual composite identity, physical `tableoid`, PostgreSQL diagnostics and ordered catalog dependencies. Whole-row checks follow current columns and ordinary or quoted table renames; omitted fields remain SQL NULL during writes and validation, including after persistent reopening.

- Make foreign-table relation and row/array identities visible while binding defaults, before the server association. Retain in-progress declarations across catalog refreshes and restore all foreign row descriptors before validating persisted expressions, preserving rollback, independent sessions and reopened composite defaults.

- Declare a table and its row/array types before binding defaults and constraints, so references to its own identity resolve with PostgreSQL search-path behavior. Preserve rollback, cross-session publication and persistent defaults. Inherit untyped partition column options before selecting collations, avoiding an unresolved-type panic.

- Retain named relation types and stable whole-row or system attribute identities in SQL catalog expression nodes. Preserve exact PostgreSQL nodes and reconstructed SQL through declared column changes, quoted names and relation renames.

- Reject external input to `pg_node_tree` with PostgreSQL diagnostics while preserving NULLs and already typed catalog values. Reject its nonexistent array type and preserve admitted memory ownership through typed assignments.

- Expose PostgreSQL catalog signatures for `array_append`, `concat`, `concat_ws` and `pg_typeof`, including polymorphic and unconstrained inputs, wildcard variadic metadata, strictness, volatility and native source names. Preserve catalog row types through aliased and empty table scans and whole-row grouping so `pg_typeof` reports the named relation type.

- Preserve supplied routine arguments in typed catalog expression nodes: omitted defaults, named positions, concrete polymorphic types and explicit or expanded variadic calls. Retain unknown wildcard literals, selected collations and PostgreSQL reconstructed call syntax.

- Expose CHECK and domain constraint information views with PostgreSQL ownership and type-usage visibility, duplicate names, inherited and foreign constraints, exact expression text and transactional renames. Include declared virtual-relation columns in information-schema discovery using their existing relation and column privileges. Filter table and key constraint views by PostgreSQL role and column visibility, retain original key ordinals and database names, and expand `ALL(column-list)` without granting table privileges.

- Preserve native pattern operators independently of ordinary routines and callbacks, including PostgreSQL operand selection, bytea matching, character padding, strict escape evaluation, exact diagnostics and reconstructed views. Restore predecessor expressions once across retained catalogs, preserving secondary-session write exclusion and bounded matching resources. Retain exact typed catalog operators and nested helper routines, including stored operand conversions, collations and native versus ordinary call identity.

- Encode JSON extraction with the selected PostgreSQL catalog operator and operand casts. Preserve exact diagnostics and reconstructed coercion grouping, including binary-compatible domain inputs with length constraints.

- Preserve native concatenation identity independently of ordinary routines and host callbacks. Retain selected scalar/array inputs, typed enum/composite and session-aware text output, exact catalog nodes and executable view definitions across reopening, including atomic restoration of predecessor native views. Classify planned text/nonarray concatenation by its concrete text conversion, admitting immutable generated expressions while preserving session-dependent output and PostgreSQL diagnostic order. Treat named composite text conversion as stable.

- Preserve PostgreSQL JSON extraction syntax, result names, operand typing and original textual JSON bytes. Retain typed variadic path functions, empty and multidimensional paths, selected routine identities and executable view definitions through reopening; include implicit `pg_catalog` in routine candidate lookup.

- Distinguish omitted array slice endpoints from supplied NULLs, preserve PostgreSQL integer-bound analysis and upper-before-lower effects, and retain the distinction through stored definitions and reopening. Preserve unknown scalar parameters in array calls while retaining declared argument types and exact input diagnostics.

- Resolve routine array arguments independently of declared rank, including numeric and named element types; preserve PostgreSQL duplicate-signature checks, implicit element conversions and catalog output through reopening.

- Implement PostgreSQL Boolean tests (`IS [NOT] TRUE`, `IS [NOT] FALSE` and `IS [NOT] UNKNOWN`), preserving NULL semantics, operand typing, validation order, once-only effects, stored definitions and typed catalog nodes.

- Match analyzed `ON CONFLICT` expressions to their stored unique-index definitions, including partial indexes, while preserving explicit collations, casts, selected routines and PostgreSQL rejection diagnostics.

- Retain declared field collations in rule/trigger inputs, procedural parameter binding, OLD/NEW records, whole-record copies, VALUES execution, query INTO assignments, DML RETURNING and cursor/FOR results. Observe selected collations with PostgreSQL `pg_collation_for`, preserving typed NULLs, ordinary argument effects and runtime diagnostics. Preserve column positions and exact values across materialized query results, including repeated column names, empty outputs, subqueries and disk spill. Reconstruct analyzed character casts and the selected outer COLLATE in stored view definitions while retaining result metadata through persistence.

- Preserve PostgreSQL infinite date, timestamp and interval values through input/output, casts, arithmetic, comparisons, ranges, window frames, aggregates and persistent storage. Keep finite interval overflow and mixed-infinity diagnostics, validate range bounds before canonicalization, and preserve empty containment.

- Preserve named and anonymous composite field identity in the typed catalog expression codec, including dropped slots, attribute renames, selected types and collations, nested array reads and PostgreSQL unknown-field conversions. Encode standalone named composite constants with their retained tuple layout and preserve owned physical bytes through catalog reconstruction.

- Preserve array reads, slices and physical array constants in the typed catalog expression codec, including omitted and NULL bounds, integer assignment casts, dimensions, lower bounds, element modifiers, selected collations and domain/enum/composite identities across catalog changes. Share typed output through borrowed metadata while retaining live interval formatting.

- Apply PostgreSQL `IntervalStyle` to interval input and SQL output, including prepared casts, arrays, records, JSON, assignment, cursors and stored definitions. Preserve exact input fields, fractional carries, ISO 8601 forms, duplicate-field checks, mixed signs and overflow diagnostics, with unchanged stored carriers and comparisons and ordinary transaction-local settings.
- Apply session `TimeZone` to calendar months and days in timestamptz interval arithmetic and `RANGE` frames. Preserve daylight-saving transitions and elapsed hours separately, including prepared parameters, function settings and persistent definitions; Planner shares SQL operator volatility instead of folding session-dependent results.
- Preserve calendar and infinite-value semantics in `pg_sleep_for`, `pg_sleep_until` and `uuidv7(interval)`: prevent raw timestamp subtraction overflow, keep positive-infinity waits cancellable and retain PostgreSQL timestamp-bit wrapping for accepted UUID shifts.

- Select range and multirange element containment from both declared operand types, preserving PostgreSQL endpoints, NULLs, incompatible-type diagnostics and domain distinctions through stored expressions and persistent reopening.

- Preserve PostgreSQL ROW and record comparison operators through joins, DISTINCT predicates, ANY/ALL, CASE, NULLIF, GREATEST/LEAST and constant folding, including NULL fields, reached field errors, equality-only keys and FULL JOIN diagnostics. NULLIF retains its selected equality operand's result type; bare NULL comparisons test the outer value without requiring equality. Stored ROW comparisons keep their selected field operations, predicate grouping and actual type dependencies. Hash joins retain the statement value catalog for physical enum identities in direct, duplicate, computed and spilled keys.

- Preserve typed ROW field operators in exact document and transaction-overlay lookups, including equality-only fields and reached NULL-field errors. Retain B-tree ordering requirements and original frame masking.

- Apply PostgreSQL foreign-key actions when a referenced key changes its retained representation despite SQL equality, including numeric scale, signed zero, intervals and nested values. Preserve CASCADE, RESTRICT, SET NULL, SET DEFAULT, deferred parent events, child-side equality, unchanged-key behavior and rollback.

- Validate declared composite comparison capabilities before query execution, including empty inputs, nested types, exact PostgreSQL diagnostics and aggregate DISTINCT ordering requirements. Preserve lazy anonymous-record comparisons, equality-only DISTINCT and spilled grouping, and admitted field identities during ROW assignment to a composite.

- Preserve already typed values through view INSERT inputs, rewrite-rule OLD/NEW rows and RETURNING, and INSTEAD OF trigger results. Share SQL record validation for PostgreSQL trigger-result type and column-count details, retaining rollback and persistent behavior.

- Preserve parser-selected type namespaces, catalog identifiers and modifiers through casts and routine declarations. Keep bound type identities in introspection, scalar coercions, constant folding, prepared parameters and stored SQL, including shadowed builtin names, generated domain arrays and unary negation of qualified numeric types. Correct PostgreSQL internal `"char"` byte input, signed integer conversion, unsigned comparison, physical retention and text output, retaining already typed bytes through foreign-key actions, point updates and generated columns.

- Preserve PostgreSQL record field types and selected operators in array sorting, search, removal and replacement, including NULL fields, named composites, nested records, unsupported JSON equality and ordering, diagnostic operand order and array search start validation.

## [0.5.3] - 2026-10-11

### Added

- Preserve bounded HTTP SQL diagnostics across Rust, Python and Node.js clients, retain parser character positions and expose the failing member through `Engine::sql_batch_diagnosed` without changing atomic batch execution or replaying statements.

- Add PostgreSQL `get_byte(bytea, integer)` with unsigned byte output, exact bounds diagnostics, strict NULL behavior and catalog identity.

- Change composite attribute types with PostgreSQL declaration order, recursive storage-use checks, dependent expression rebuilding, prepared field diagnostics, retained tuple interpretation with fixed by-reference fields, alignment and dropped slots, deferred variable-width reads, retained JSON/JSONB output and physical JSONB comparisons, physical array element identity, catalog-dependent enum/domain/composite array decoding and output, header-only array properties, domain base layouts/output, nested tuple and array formation, original enum label OIDs with deferred catalog output, OID-aware scalar and nested enum comparisons, membership, selection and support functions with expression and session-type ordering state, consistent enum hash-aggregation keys, original stored constants across commit and reopen, and atomic rollback.

- Rename composite attributes while preserving field identities, nested values, stored SQL references, prepared selectors and transaction rollback.

- Remove composite attributes with PostgreSQL DROP ATTRIBUTE semantics, including mixed ADD/DROP order, stable surviving field identities, retained constructor effects, nested stored values and atomic rollback across all storage providers.

### Fixed

- Restore declared notification modules, type declarations and HTTP diagnostic helpers in the Node.js npm package so both public entry points load from a clean installation.

- Bound full-text occurrence commit spill reads with independent ordered-cursor and point-read caches, and reuse validated immutable commit metadata within the selected snapshots. Preserve encrypted spill, conflict checks and the original memory allowance.

- Restore legacy catalogs whose derived relation, row-type or RULE OIDs fall below the modern user range only when the complete identity tuple matches its original derivation. Preserve collision checks, recorded identities and migration rollback across persistent providers.

- Reuse HNSW candidate vectors between scoring and diversity selection, and retain exact query distances across hierarchy levels within bounded portions of the original memory allowance. Preserve floating-point bits, graph construction order, candidate ties and uncached results.

- Stream ordered HNSW vector restoration and vector-effect restaging into bulk spill files, assign generated write kinds directly, and reuse decoded selected vectors within the original allowance during diversity selection. Read private mutation conditions once and share authenticated entry blocks within an evaluated batch. Preserve unordered restoration, exact graph/search results, conflict preconditions, undo and failure atomicity.

- Preserve transaction-local document counts across unrelated maintenance commits by checking each table's last committed change against the observed snapshot, while retaining peer-row refresh, rollback and read-free own-commit adoption.

- Avoid unchanged HNSW adjacency writes and tentative connect/prune publications; skip vector comparisons when all validated neighbors fit, preserving final topology, reciprocal removals and canonical search results.

- Build unpublished spill maps with one charged block buffer and avoid rewriting already-pending HNSW identities, preserving atomic publication, complete persistence deltas and retained graphs.

- Reuse authenticated spill-map block prefixes, including partially populated tails, within the original memory allowance, and avoid decoding values for membership checks. Track each cached extent, refresh it only when a read reaches newly appended bytes, preserve immutable readers and clear cached blocks before failed append addresses can be reused.

- Retain certified IVF mutation candidates in Key/Value and native SQLite, derive ranked posting lists only on demand, and update only changed native assignments when centroids are unchanged. Read native vector revision summaries by field, stream unclassified revision scans, restage sorted spilled transaction writes without repeated merging, and append encrypted spill-map paths in one bounded write. Preserve undo, peer-write refresh, canonical results, encrypted spill and the original allowance.

- Separate spilled HNSW topology from canonical and normalized vector pages so validation and edge restoration do not decode or rewrite dense vectors, while preserving graph integrity, canonical scores, encrypted spill and the original allowance.

- Restrict unindexed scalar filters in retrieval intersections to selected candidate documents without changing KNN boundaries, payload merge order, column validation or error precedence.

- Seek cold native SQLite scalar and composite equality indexes directly across session refreshes instead of hydrating complete value indexes for constraint checks and result projection. Preserve complete index support, private writes, savepoints, fixed snapshots, typed comparisons and serializable observations; upgrade the physical equality projection and population certificates atomically through native mapping 17. Store canonical equality keys in an ordinary indexed provider table so integrity checks, VACUUM, REINDEX, backups and SQLCipher exports do not require connection-local UQA functions.

- Preserve represented composite fields when a later field extends beyond the retained tuple, and reject actual out-of-bounds reads with `XX001` while preserving lazy evaluation, rollback and reopening. Keep already-folded prepared view constants across representation-only descriptor projection, while retaining invalidation for actual definition changes.

- Reject DISTINCT, grouping, ordering and window keys whose declared types lack the required PostgreSQL comparison operators before optimization or execution, including output-column ordinals, empty inputs and unused window definitions. Preserve ordinary `void`/JSON outputs and UNION ALL, and include PostgreSQL's ordering-error hint.

- Reduce scalar filter overhead for same-type integer, floating-point and Boolean comparisons by resolving enum call state only when needed, preserving PostgreSQL coercions, NULLs, evaluation order, retained enum state and cancellation. Restore adjacent inclusive ranges in compiled projected predicates after PostgreSQL BETWEEN expansion, reading each needed range field once.

- Avoid discarded catalog captures during DDL and unnecessary snapshot copies during index-name restoration and partition key preparation, while preserving validation, identities, rollback and post-lock freshness.

- Preserve lazy OLD/NEW view expressions in RULE conditions, including CASE, COALESCE and nested scalar subqueries, without discarding required volatile projection effects or live whole-row fields. Retain analyzed constants and coercions in stored RULE conditions so enum definitions follow label renames and rollback.

- Reuse catalog inputs for scoped builtin permissions, scalar metadata, routine signatures and read-only view analysis; retain relation type descriptors, reuse validated index, constraint and trigger definitions for OID/name inquiries, borrow domain CHECK, RULE/view and routine definitions through retained addresses, and share dependency derivation across catalog aliases and object descriptions, with one concurrent cold initialization. Share stored-expression output metadata across deparsers while preserving caller-specific name visibility, skip unrequested column, generation, domain and routine-default expression output, and apply safe name predicates before unrelated column rows or stored defaults are reconstructed. Borrow selected view/foreign metadata and owned sequence definitions without complete collections. Preserve private DDL, role changes, rollback, portal generations and fresh dependency checks after DDL locks. OID-based constraint and trigger definitions no longer incorrectly require schema USAGE; rendered names retain invoking-role visibility. Include existing routine pseudo types in catalog output so trigger function definitions print their return type correctly.

- Check type OID collisions directly from retained identities instead of building every `pg_type` row, while preserving builtin and user-type reservations and fresh checks after catalog lock waits.

- Preserve a named record's actual tuple type through copying, storage and spill. Record output and field selection use that descriptor, and equality and ordering validate each reached field's type with PostgreSQL's NULL and short-circuit rules. Composite-to-record identity casts leave retained bytes unread.

- Preserve resolved text types when propagating NULL and string constants from derived SELECT, VALUES and view outputs; keep bare untyped `pg_typeof` arguments unknown.

- Preserve retained enum comparison semantics through external sorting, Top-K, DISTINCT and FETCH WITH TIES, including disk-spilled keys. UNION, INTERSECT and EXCEPT group enum identities without reading labels, preserving NULLs and ALL multiplicities. Window partition and peer boundaries use the same identity equality, preserving ranks and peer frames. Aggregate MIN/MAX, ordered and DISTINCT inputs, mode and discrete percentile retain enum catalog and comparison state across groups, window frames and spill merging. Recognize matching array and row constructors in DISTINCT ON ordering.

- Preserve enum catalog and comparison state in budgeted built-in calls, admitting selected values and enum ranges before allocation and releasing partial results on quota failure or cancellation.

- Preserve PostgreSQL BETWEEN operand coercions, strict-NULL folding and volatile/subquery evaluation counts, while keeping simple inclusive ranges on their existing access path. Normalize predecessor view and stored schema expressions during initial restoration and optimize executable copies so NULL simplification and independent subquery initialization also apply after reopening. Plan rule WHERE conditions before evaluation, while preserving scalar and CHECK NULL semantics. Eligible volatile views and derived tables now stop evaluating rows when a parent LIMIT has enough results.

- Avoid unnecessary maintenance-thread wakeups when opening sessions, committing statistics changes or updating DiskANN policy, and skip idle statistics table passes until committed state changes or pending statistics reach their refresh deadline.

- Reuse the retained query catalog for scalar type resolution instead of recapturing all table metadata for each row, preserving the selected domain identity across later catalog changes.

- Apply binary substring positions and retained bytea scalar operations to raw bytes, preserving result types, bounds, encoding, hashes, lengths, NULL behavior and PostgreSQL planning/runtime error order.

- Retain catalog-dependent composite and enum input casts during grouping analysis, including their array forms, instead of evaluating them through builtin-only conversion.

- Protect original composite constant metadata from older writers with SQLite record format 61 and redb record format 57; preserve record history, receipts and sequence durability during the upgrade.

- Preserve PostgreSQL named ROW constructor folding and argument-type checks across prepared execution, composite attribute changes and rollback, before evaluating argument effects.

- Name expression-index field selections after the selected attribute instead of an internal dispatch label.

- Resolve PostgreSQL `regcollation` names, numeric OIDs and arrays with the correct input diagnostics, lookup behavior, catalog type metadata and durable stored values.

- Support view column renames through the existing relation lifecycle while preserving stored row-type values and dependencies; retain PostgreSQL expression-index parentheses and avoid reparsing prepared queries when only stored field names or index names change. Dropping an absent column default preserves analyzed inputs.

- Record composite field dependencies in views, checks, indexes, SQL-standard routines, rules and triggers so RESTRICT protects their definitions and CASCADE removes dependent objects, including definitions restored from existing databases.

- Preserve prepared composite values, ROW constructors and field identities across attribute removal, re-addition and rollback, including PostgreSQL cached scalar results and current-catalog reanalysis.

## [0.5.2] - 2026-10-08

### Fixed

- Apply the selected SQL operand casts consistently to index candidate selection and residual predicates, preserving mixed numeric comparisons across scans, indexes, column aliases, parameters and persistent reopening.

- Resolve partitioned INSERT conflict arbiters from the target relation, preserving named parent constraints, child-only unique indexes for targetless DO NOTHING and physical row identity across partitions.

- Initialize the user catalog OID counter independently of reserved bootstrap namespaces while retaining persisted user-object claims and creation order.

- Preserve enum label identities when storing IN-list conditions, including trigger definitions after label renames, and accept peer-only RANGE window frames for types without offset arithmetic.

- Allow borrowed record scans without additional cursor workspace when a transaction has no private changes, preserving exhausted read allowances and cancellation.

- Preserve computed integer ordering keys as values after constant folding, including custom plans in SQL routines, instead of reinterpreting them as output-column positions.

- Restore separately persisted HNSW edges with one bounded source-node buffer, avoiding per-edge rewrites of spilled vectors while preserving topology validation and memory limits.

- Retain HNSW indexes for SQL replacements whose canonical vector bits and ordinals are unchanged, while preserving ordinary row publication and actual vector changes.

- Exclude native vector field conflict guards from catalog registry invalidation, including private transaction views and upgrades of existing cache triggers.

- Preserve statically selected graph dependencies after SQL literal coercion, so cursor snapshots do not decode unrelated graph entities.

- Preserve the recorded OIDs of private sequences when a callback refreshes committed catalog state, so bound `nextval` calls continue resolving the same sequence under REPEATABLE READ and SERIALIZABLE.

- Synchronize native SQLite WAL sequence-value logs at the consuming transaction boundary, including values obtained from another session's cache, instead of forcing FULL synchronization for each logged block. Preserve autonomous visibility, rollback, exact retry, generation lifetimes and sequence allocation; retain FULL publication on other storage paths. SQLite record format 60 adds the durable-prefix certificate and atomically upgrades predecessor metadata.

- SQLite managed transaction completion validates its exact durable receipt without a second physical acknowledgement commit. Ordinary writes retain FULL publication, retry ownership, manual acknowledgement and SSI recovery semantics.

- Reclaim SQL key-reservation identities after requests, waiters and held grants finish instead of retaining every historical digest for the database lifetime. Preserve native release, savepoint ownership and existing permanent table/key identifiers.

- Reject incompatible live SQLite storage owners before record initialization and retain owner admission through native catalog restoration, preventing upgrades from bypassing pre-table row locks. Current owners remain compatible, and process death releases admission through the existing owner leases.

- Compare complete cross-process row and key identities, including wait edges, instead of conflating hash collisions. Retain native pins by relation and keep temporary dependency admission separate from relation-registry lifetime locks.

- Retain successfully staged HNSW graphs across own writes on memory, SQLite and redb instead of reconstructing every generation. Certify private and uncontended autocommit boundaries, while preserving refresh after concurrent commits, undo, canonical validation and the original memory allowance.

- Batch already evaluated UNIQUE and PRIMARY KEY reservations under one shared claim-table arbitration per bounded group. Keep single-key acquisition, contention order, snapshot refresh and savepoint release semantics.

- Reuse ordinary statement analysis across data-only commits when the selected snapshot, definitions and parameter types still permit it. Re-optimize against current data on every invocation, preserving fresh parameter values, temporal input lifetimes, rollback and schema diagnostics.

- Reuse completed data-commit receipts for session cache adoption on native SQLite, SQLite Key/Value and redb, avoiding an extra read transaction and catalog-generation scan after a data-only commit. Preserve refresh after intervening commits, definition changes, rollback and uncertain completion.

- Store SQLite MVCC version payloads by stable physical address, with keyed metadata for historical reads and reclamation, reducing WAL write amplification when a commit changes several record families. Initial open atomically converts SQLite record format 58 and earlier to the addressed layout now retained by format 60 while preserving histories, receipts, snapshots and FULL synchronization.

- Retain parsed SQL and structural plans across data-only changes while invalidating executable access paths. Persistent and explicit-transaction statements still lower and optimize under their selected snapshot, preserving live data, rollback and schema checks.

- Share SQLite managed transaction allocation commits through a bounded reserve of already durable receipts, preserving receipt quotas, per-call memory and cancellation checks, process-loss recovery and SERIALIZABLE publication ordering.

- Publish automatic ANALYZE samples while concurrent row writes continue, retaining changes after the sample for the next refresh. Reject obsolete samples after a newer ANALYZE, column changes or relation replacement across native SQLite, SQLite Key/Value and redb.
- Reuse custom/generic executable plans inside SQL-language and PL/pgSQL routine bodies, including static cursor sources, with the existing `plan_cache_mode` policy. Preserve per-call arguments, live data, input-constant lifetimes, catalog invalidation and result checks without repeating analysis and optimization of a reusable plan.

- Retain PL/pgSQL record-field parameter types across executions. Report PostgreSQL’s `42804` diagnostic when an evaluated field changes type, preserve unevaluated CASE branches and compatible typmod changes, and accept fresh types after plan invalidation.

## [0.5.1] - 2026-10-07

### Fixed

- Initialize CREATE TABLE AS column identities and attribute slots through ordinary schema publication, preserving valid catalogs after relation-name waits, across sessions and on persistent reopen.
- Probe complete composite UNIQUE tuples during mutation checks instead of reading all rows sharing the leading key. Preserve partial predicates, NULL semantics, command-local changes and rollback; initial open repairs missing tuple postings atomically, and SQLite record format 58 and redb record format 56 exclude older writers.
- Prepare operator-join predicates in each input relation’s own scope, restoring unified-search examples across language bindings while retaining constant-error ordering and namespace checks.
- Reduce nested routine execution stack frames so shallow recursion succeeds in development builds without weakening the native stack guard or recursive-error recovery.
- Preserve legacy key constraint names when initial analyzer restoration saves a table before its owned index registry is converted. Databases combining predecessor column keys and full-text fields now reopen with their constraints, documents and search index intact; converted catalogs continue to store key names only on owned indexes.

## [0.5.0] - 2026-10-07

### Added

- Add PostgreSQL composite attributes with ordered validation, stable attribute identities and NULL extension of existing nested values, stored expressions and prepared constants. Preserve atomic rollback and initial-only conversion of predecessor constructors across supported storage providers.

- Support mutable EXECUTE privileges for builtin catalog routines, including schema-wide targets, aggregate/window identities, grant dependencies, transaction rollback and persistent reopening. Retain analyzed function identities through constant planning, preserve column authorization when pruning unused outputs, and check surviving calls before row production or argument side effects.
- Reconstruct PostgreSQL routine definitions with `pg_get_functiondef`, preserving stored source, SQL bodies, argument modes, set results, attributes and configuration without executing the routine. Allow equivalent inferred/explicit result declarations during replacement, preserve PostgreSQL result-change diagnostics, and retain host callback precedence during builtin preparation.

- Implement PostgreSQL domain constraint addition, removal and validation, including NOT VALID checks, dependent stored values, catalog identities and transactional restoration across all storage providers.
- Support PostgreSQL 18 configuration definitions, custom parameter placeholders, `set_config`, `SHOW ALL`, `client_min_messages` and startup values restored by `RESET`.
- Implement `statement_timeout`, `lock_timeout`, `idle_in_transaction_session_timeout`, `idle_session_timeout`, `transaction_timeout`, and the `pg_sleep` functions. Report the cancellation reason and preserve permanent session termination through `Engine::session_termination`.
- Expose `Engine::set_query_memory_limit` for host-controlled query workspace limits below SQL `work_mem`'s 64 kB minimum.
- Add enum types: `CREATE TYPE ... AS ENUM`, `ALTER TYPE ... ADD VALUE [IF NOT EXISTS] [BEFORE | AFTER]`, `RENAME VALUE` and `DROP TYPE`, `pg_type` and `pg_enum` projection with PostgreSQL's sort positions, unknown-literal input, text casts, comparisons, the `enum_*` routines, arrays and JSON output, the uncommitted-label rule (`55P04`), and enum partition keys; labels reach the Python, Node.js and WASM boundaries through the catalog.
- Add standalone composite types: `CREATE TYPE ... AS (...)` with a generated array type, composite values as named records with position-wise coercion, `record_in` and `record_out`, field selection and assignment, nested composites and composite arrays, catalog and `information_schema` projections, and `DROP TYPE ... CASCADE` of an attribute's type.
- Add the type object lifecycle: `ALTER TYPE | DOMAIN ... RENAME TO | SET SCHEMA | OWNER TO`, `GRANT | REVOKE USAGE ON TYPE | DOMAIN` with `typacl`, `has_type_privilege`, `aclexplode`, `pg_depend` and `pg_shdepend` derived from the catalog, `pg_get_constraintdef`, `pg_get_function_arguments`, `pg_get_function_identity_arguments`, `pg_get_function_result` and `pg_get_function_sqlbody`, and `DROP TYPE | DOMAIN` and `DROP ROLE` details in PostgreSQL's order.

### Changed

- Replace repeated native row/key claim header and slot I/O with bounded shared file mappings on supported local filesystems. Preserve exact lock conflicts, cross-process publication, interrupted-writer recovery, bounded fallback and post-reservation snapshot freshness.

- Reuse native SQLite file identity while supported local filesystem watches report no path or mount change, avoiding a pathname lookup on every connection checkout. Preserve immediate replacement rejection, including ancestor renames, and direct checks on unsupported filesystems.

- Avoid repeated historical reads of newly inserted native SQLite records during COMMIT and skip unrelated spilled values during original-row and retired-owner validation, preserving conflict checks, physical-key ownership, atomic publication and receipt retry.

- Read unchanged native SQLite rows sequentially in retained snapshots and resolve historical values only for newer row versions, preserving private changes, deleted rows, pagination and selected BLOB hydration.

- Stream native GIN document keys with memory bounded by one document’s indexed fields instead of retaining and sorting the entire corpus; preserve exact counts, private snapshots and ordered key pagination.

- Read consecutive native SQLite index results through one bounded document cursor instead of resolving each row separately. Preserve missing rows, private changes, historical snapshots, selected BLOB hydration and early cancellation. GIN corpus counts traverse document identities without fetching every field length or retaining a distinct-document set; count-only result presence can use the latest committed document projection.
- Carry anonymous SQL rows in `RowValue` so their field type identities survive storage and copying. Rust callers constructing `Value::Row` from a vector use `Value::Row(values.into())`; existing serialized rows remain readable.

- Use scalar indexes for row-independent parameter expressions such as `qty = $1 + 1`, including reversed comparisons, ranges and membership bounds. Evaluate each execution's parameters while preserving NULL behavior, comparison errors and CASE branch selection.
- Probe exact field indexes before stored-row scans when private changes are present. Mask replaced or deleted identities, preserve private matches and explicit NULL fields, and retain typed comparison errors and serializable read dependencies.
- Stream native SQLite private document and B-tree merges through retained spill entries, and reuse selected private readers for requested-ID projections in native SQLite and common Key/Value storage, including SQLite Key/Value and redb. Sparse requests seek spill blocks instead of scanning gaps; presence reads avoid private payloads, and stopped value callbacks do not load later payloads. Preserve input order, duplicates, fixed views, savepoint undo and callback reentry.
- Use the default NEON ChaCha20 backend on supported ARM64 targets for encrypted temporary files and compressed SQLite containers, preserving ciphertext formats and key and stream-buffer zeroization.
- Maintain native SQLite transaction cache revisions by changed record family and owner, so catalog refresh after a large write does not rescan every private row. Revision summaries spill under the same memory allowance and preserve savepoints and retained reads.
- Default `search_path` to `"$user", public`, preserve its assigned text and empty paths, and make `Engine::set_search_path` return a `Result`. `QueryCancelled` now carries a `CancellationReason` instead of being a unit struct; see the [0.5.0 upgrade notes](docs/manual/reference/10-upgrading.md#050).
- Store type references by OID identity in routine signatures, casts, typed constants and view plans, and enum constants by label identity, so that names follow renames; deparse stored definitions through the catalog with search-path visibility; compile string-bodied routines at first use in each session, as PostgreSQL's function cache does.
- Run `CREATE TABLE` in `DefineRelation`'s order: `MergeAttributes`, `transformColumnDefinition` and `PARTITION OF` column options with PostgreSQL's diagnostics and notices, CHECK constraints named and merged in written order, defaults and generation expressions cooked as `cookDefault` cooks them, and the OIDs of the relation, its defaults, constraints and indexes allocated where `heap_create_with_catalog` and `DefineRelation` allocate them.

### Fixed

- Compile SQLite path watching only on supported native targets, restoring browser WASM builds while preserving direct file-identity checks and replacement rejection on other targets.

- Use scalar index candidates through table aliases, column aliases and join inputs, and reconcile indexed equality reads with cached command keys instead of scanning every staged row. Retain fixed query views, private replacements, tombstones and serializable predicate observations.

- Let point UPDATE modify a row staged by an enclosing command, and honor staged replacements and tombstones in integer-key reads. Preserve nested-trigger effects when the outer batch publishes.

- Cache staged UNIQUE expression keys so batch checks do not reevaluate every preceding row. Preserve partial predicates, composite and NULL keys, nested triggers, encrypted spill and statement rollback across all storage providers.

- Use child indexes for foreign-key parent checks and referential actions, avoiding reads of unrelated child payloads while preserving private writes, latest-committed references and partition behavior. Deleting a NULL parent key now leaves NULL child keys unchanged, matching PostgreSQL.

- Render stored partition key expressions with their current type and enum-label metadata during bound validation and catalog projection, preserving partition creation, diagnostics, rename and durable reopen.

- Reject set-valued operands in individual IN comparisons before rewriting, while preserving PostgreSQL scalar-array expansion and ordered analysis errors.
- Preserve PL/pgSQL RAISE diagnostic options for SQLSTATE, message, detail and hint, including typed output, ordered effects, NULL and duplicate diagnostics and bare rethrow.

- Support SQL foreign-data wrapper declarations and deletion, exact validator signatures, native handler aliases, ordered options, transactional callbacks, durable identities and foreign catalog projection. Preserve dependency-aware RESTRICT/CASCADE and missing-reference behavior across rollback and reopen.

- Support foreign-column DROP through both ALTER FOREIGN TABLE and ALTER TABLE, preserving PostgreSQL notices, dependency checks, CASCADE, atomic multi-column changes, rollback and durable attribute slots.

- Preserve PostgreSQL relation attribute numbers and dropped slots across column deletion, addition, rename, type changes, rollback and persistent reopening. Keep catalog constraints, indexes, column privileges and stored definitions bound to the surviving columns.

- Preserve PostgreSQL grouped subquery assignments in UPDATE, ON CONFLICT and MERGE, including positional values, original-row correlation, statement-scoped volatile evaluation, NULLs, constraints, stored bodies and second-row cardinality errors.

- Initialize builtin namespace records consistently in memory and persistent catalogs, allowing user relations in `information_schema` and `ag_catalog` to survive creation, rename and reopen while preserving existing schema grants and identities.

- Preserve temporary foreign definitions, generated sequences and privileges through creation, catalog refresh, rename and rollback; keep their metadata and dependent temporary-view reference rewrites out of durable storage, retain role dependencies across sessions, and remove session-owned memory rows on `DISCARD TEMP`.

- Create session-local materialized views in `pg_temp`, including names resolved through `search_path`, and preserve their private rows and population state through refresh, rollback and rename without writing them to the durable catalog.

- Restore generated-column rejection of host callbacks without declared SQL return types, including nested calls, explicit casts and branches eliminated by planning. Explicitly qualified builtin calls remain valid.

- Register the PostgreSQL builtin identities and catalog attributes of array dimension, bound and cardinality functions. Bind their polymorphic array and integer dimension signatures consistently, preserving concrete array types and PostgreSQL input diagnostics while enforcing EXECUTE privileges on direct and stored calls.

- Validate CREATE TABLE foreign keys in written order, preserving repeated column REFERENCES, constraint naming and catalog order. Match PostgreSQL key diagnostics and defer generated sequence ownership until after table constraints; retain the correct owner for explicitly named cross-schema identity sequences and require an owned sequence for identity DEFAULT values.

- Preserve stored role-constant dependency checks after input conversion and partition-key optimization, and match PostgreSQL routine declaration error ordering and CHECK diagnostics.

- Resolve named array-transform calls alongside user overloads during preparation and stored binding, preserving argument positions and declared Boolean option types. Reconstruct stored named calls with PostgreSQL argument notation.

- Preserve wildcard syntax while binding SQL-standard routine parameters, including stored-column rename and deletion, and omit redundant casts of parameters whose declared type already matches the selected argument.
- Honor the session DateStyle order for numeric date inputs, including arrays, domains and ranges; normalize partial settings and aliases with PostgreSQL diagnostics, preserve prepared and stored input values, and carry the active order through transactions, cursors and parallel execution. Short BC years retain their written era. Stored domain-array inputs execute their checks once, and interval input retains its declared fields.
- Resolve scalar element types for multidimensional ANY/ALL and polymorphic array functions, accept catalog vectors as anyarray inputs, and retain array-domain conversions in stored comparisons.
- Preserve PostgreSQL IN-list analysis and selected OID-alias conversions in stored definitions. Keep array versus individual comparisons, volatile evaluation counts, independent scalar-subquery initialization, current versus enclosing row scopes and existing index/key access. Correct result-type derivation for correlated scalar subqueries in stored views, including qualified columns after rename and reopen.
- Select and retain the common element type and array concatenation overload of `||`, including scalar append/prepend and typed NULL elements. Preserve selected conversions in stored definitions, PostgreSQL operator/input/dimension diagnostics, lower bounds and domain-array reconstruction.
- Correct multidimensional array text input and casts to use the scalar element type for every leaf, including declarations with repeated array brackets. Preserve actual dimensions, lower bounds, numeric modifiers and PostgreSQL input diagnostics across assignment and reopen.
- Preserve analyzed operator and common-type conversions in stored definitions, including numeric arithmetic/comparison inputs, CASE result casts, domain-to-base relabels and array coercions. Cross-type operators retain their independently selected operand types. Keep implicit array conversions distinct from explicit constructor casts through SQL syntax, scalar IR and persistent reopening; retain original values, types, lazy evaluation and input diagnostics. Preserve expression equality for inherited CHECKs, conflict-index inference and grouping when identical conversions have different display origins. Apply parameter-default assignment conversions and domain checks during SQL function inlining instead of treating declaration metadata as an already converted value.

- Check generated expressions, index expressions and predicates, and partition keys for immutability after SQL planning. Preserve original stored calls and dependencies while allowing eligible SQL function inlining, discarded arguments and lazy branches; retain PostgreSQL error order, VIRTUAL restrictions, argument cast volatility and constant partition-key rejection. Reuse common SQL analysis instead of a separate generated-expression type checker. Preserve unrelated stored generated values when backfilling or rewriting another column, reject invalid common array/temporal signatures, render renamed partition-key functions by their retained identity, and merge inherited CHECK constraints containing the same analyzed integer constant without erasing integer-width differences.
- Prepare each PL/pgSQL expression and static statement at its first reached execution, preserving independent branch settings, live variables, ordered block defaults, polymorphic/trigger specializations and recursive reuse. Retry failed initial analysis, retain successful preparation across execution errors, and reanalyze invalidated inputs from the retained syntax without changing string escapes or repeating lexical warnings.
- Match PostgreSQL SQL-function caller-plan lifetimes: retain selected arguments and result coercions through safe inlining, preserve custom/generic scanner behavior and notices, and keep static inspection separate from actual invocation. Retain successfully analyzed SQL body inputs across calls, including enum identities after label rename, while reanalyzing changed dependencies and concrete parameter types. Correct strict constant-NULL privilege behavior and reject DISCARD ALL inside implicit multi-statement transaction blocks before changing session state.
- Apply GRANT and REVOKE across user-defined functions and procedures in named schemas with PostgreSQL target order, namespace privileges, atomic ACL publication and durable identities. Correct the permission error for a grant attempted without EXECUTE or grant-option authority, including NOINHERIT role membership.
- Honor PostgreSQL string scanner settings at SQL-message boundaries, including legacy backslash escapes, prepared literals and routine-local settings during compilation and dynamic SQL execution. Preserve original parser SQLSTATE, DETAIL, HINT and warnings, including warnings before errors and current notice filtering on cache hits. Ordinary statement caches reanalyze session-dependent input values while preserving reusable immutable inputs and PREPARE's separate lifetime.
- Preserve the separate integer `generate_series` signatures and selected result type in stored SQL bodies, views and `ROWS FROM`. Correct legacy two-argument builtin bindings before catalog restoration, preserving user identities and later search-path shadows. Expose the four implemented overloads and their planner support metadata in `pg_proc`.
- Restore `pg_get_function_sqlbody` output for built-in SQL routines from their existing typed catalog bodies. Preserve selected routine identities when reconstructing SQL bodies, views, defaults and generated expressions under search-path shadows.
- Correct finite `EXTRACT` and `date_part` values, exact numeric microseconds, symbolic interval epoch, BC calendar fields, invoking-session time zones and TIMETZ offsets. Preserve the selected source type, result type, NULL handling and PostgreSQL unit diagnostics through prepared and stored expressions. Restore all twelve routine identities and the SQL date wrapper; built-in routine metadata reports its actual language and exposes source text only to the owner or enabled roles. The missing `pg_language` catalog and its row descriptors now support routine-language joins with consistent stored SQL/PLpgSQL identities.
- Correct finite `date_trunc` interval and timestamp behavior: preserve symbolic interval fields, truncate signed values correctly, follow BC calendar boundaries and PostgreSQL unit aliases, and distinguish unsupported units from unknown-unit diagnostics. Stored defaults, generated columns, views and prepared expressions use the same scalar behavior. Timestamp input and truncation results enforce the PostgreSQL Julian lower bound; timestamptz input checks its final instant after applying the UTC offset. Timestamptz truncation honors explicit and session time zones, historical offsets and DST transitions; TimeZone settings validate and normalize named, numeric and interval forms, and generated expressions use the selected overload's volatility. Typed date/timestamp casts to timestamptz interpret local time in the invoking session zone, including prepared and default expressions. Date-only timestamp inputs accept PostgreSQL's adjacent numeric offsets and retain exact displacement and BC-calendar diagnostics.

- Restore PostgreSQL catalog identities for the five clock routines, text lower/upper overloads, eleven mod/power/pow/sqrt/cbrt overloads and seven truncation/interval-normalization overloads, including regproc/regprocedure input and output, catalog metadata, stored references and search-path shadowing.

- Match PostgreSQL's action-specific ALTER TABLE errors on regular and materialized views, including the local relation name and DETAIL. Resolve the target and ownership before validating declarations, preserve written action order, and skip invalid type modifiers when IF EXISTS or IF NOT EXISTS skips the declaration. Keep missing-column and USING errors ahead of target type modifiers and retain ordinary-table key validation.
- Preserve named WINDOW declarations and selected OVER references in stored view definitions, including quoted names, inheritance, equivalent inline definitions and unused declarations. Analyze each definition's literal inputs once, retain its dependencies, and preserve prepared values and legacy expanded definitions across reopen. Correct window passes over projected rows so nested views and multiple sorts retain the actual physical row layout in memory and spill.
- Analyze CREATE VIEW literal inputs before output aliases and target checks, retaining definition-time conversions across execution and reopen while leaving runtime expressions deferred. Failed replacement preserves the previous view.

- Resolve ordinary WITHIN GROUP calls with both direct and ordering arguments, preserving PostgreSQL overload selection, modifier diagnostics, FILTER order and implicit-input effects. Retain ordered-set syntax and function identity in stored definitions, restore legacy expressions and accept typed prepared percentile fractions. Preserve EXTRACT keyword syntax independently of explicit extract function calls in stored catalog definitions and executable SQL reconstruction.
- Read unknown domain-array literals through catalog-aware input functions and retain their converted values before optimization. Preserve element constraints, array bounds, prepared input lifetime and single evaluation of input-function effects through DEFAULT, CHECK and USING. Retain default source types during assignment and preserve scalar-domain runtime checks, including NULL.
- Store sequence-function column defaults as regclass OID constants and retain selected argument coercions. Preserve sequence identity through rename and reopen, explicit text late binding, user-defined overloads and PostgreSQL's definition-time versus execution-time errors for ordinary and foreign tables.
- Analyze ordinary SQL literal inputs before optimization in PostgreSQL's relation, expression and clause order, including UPDATE RETURNING and window specifications. Retain catalog-only cursor references without capturing unscanned table rows.
- Validate SQL source-body literal inputs and return layouts in PostgreSQL order without executing the body. Preserve failed replacements and typed row descriptors through CASE, materialization, spill and routine returns; resolve relation row types for routine signatures.

- Analyze routine parameter defaults in PostgreSQL declaration order, including unknown input conversion and delayed call-time evaluation. Preserve NULL defaults, polymorphic default types, creation-time constants and durable bindings; reject removal or type changes of existing defaults during routine replacement.
- Match PostgreSQL materialized-view creation order for source analysis, target collisions, column lists and schema/type privileges; report IF NOT EXISTS notices and skip source evaluation for existing targets. Unpopulated materialized-view errors use the relation's unqualified name and include the REFRESH hint, including through stored views and after reopen.
- Preserve foreign-server catalog identity, owning role and TYPE/VERSION metadata through transactions, refresh and reopen; prevent dangling owners after DROP ROLE, and match PostgreSQL server creation diagnostics and notices. Implement DROP SERVER ownership, IF EXISTS notices, RESTRICT/CASCADE dependency deletion and replacement revalidation after waits. Foreign tables retain their original server references through concurrent deletion and same-name recreation. Upgrade old rows once while preserving connection options; see the [upgrade guide](docs/manual/reference/10-upgrading.md#foreign-server-identities-and-owners).
- Restore stored SQL-standard routine relation bindings without requiring the rollback caller to have access to their schemas, preserving the original statement error. New routine definitions retain their namespace permission checks.

- Report PostgreSQL `22023` diagnostics for invalid NUMERIC precision, scale and modifier counts in declarations and casts; validate cast types even for NULL inputs, empty results and unselected CASE branches.
- Preserve PostgreSQL foreign-table declaration order and diagnostics across type lookup, constraint attributes, forbidden keys and EXCLUDE. Retain table-level NOT NULL constraints and their names through transactions and reopen, keep namespace and IF NOT EXISTS checks ahead of definition analysis, and report PostgreSQL's unsupported-utility error in SQL-standard routine bodies while preserving quoted bodies.
- Expose relation row types and generated arrays through `pg_type`, `regtype` and `format_type`, preserving catalog identities, generated names and search-path shadowing across rename, schema movement, rollback and reopen. Move indexes and owned sequences with their table. Reject extra dimensions on generated array names with PostgreSQL's `42704` error.
- Evaluate multi-column type rewrites from original typed rows and propagate changes once through inheritance and partition hierarchies. Preserve dropped-column inputs, generated values, callback effects, constraints, indexes and rollback across all storage providers; spill retained rows and callback identities under the statement allowance.
- Preserve prepared input constants and reanalyze original syntax after changes to selected catalog dependencies or the effective namespace. Match PostgreSQL's DDL rollback behavior, identical routine replacement, enum label identity and sequence OID diagnostics; refresh domain checks without rereading unrelated inputs.
- Analyze `ALTER COLUMN TYPE USING` before the target and new type, including on empty tables. Preserve PostgreSQL's inherited and partition-key rejection, generated-column and identity-sequence diagnostics, assignment errors, constant-planning errors and lazy conditional evaluation.
- Check an added column's target before its type and clauses: a directly targeted partition reports `42809`, duplicate and system-column names report `42701`, and `IF NOT EXISTS` skips an existing ordinary column with PostgreSQL's notice. Preserve recursive additions and statement and savepoint rollback.
- Release the selected role catalog guard before describing DROP ROLE dependencies, preventing a fixed-snapshot catalog refresh from deadlocking while preserving dependency errors and role tuple identity checks.
- Release SQLite coordination descriptors when their last transport or lease closes, without waiting for another database open; preserve live aliases, snapshot readers and serializable participants.
- Read spilled record metadata without loading its payload, and reuse exact transaction-local requirements instead of rereading endpoint and membership revisions for every graph edge. Keep requirement keys and lookup nodes within the original session allowance, preserve savepoint undo and external observed revisions, and retain conflict validation at command refresh and commit.
- Evaluate retrieval predicates in table UPDATE through their document support instead of the unsupported scalar-call path. Preserve boolean conditions, CTE scope, nested-write conflicts and lock-wait rechecks, and infer text query parameters for `text_match`.
- Reclaim the cross-process row-change journal before the oldest live snapshot instead of retaining every update for the database lifetime. Preserve update chains, key reuse and logical change numbers across reclamation; release dead processes' retained history through operating-system liveness locks.
- Preserve writes made by nested VOLATILE routines when INSERT, UPDATE, DELETE and MERGE publish prepared rows, including primary-key and partition movement. Make preceding UPDATE FROM rows visible to later callbacks, keep original RETURNING images, and restore enclosing command rows and exact-key caches through nested exception and savepoint rollback.
- Include staged command rows in indexed UPDATE and DELETE candidates, including equality, range and NULL predicates; newer replacements and deletions mask stored index entries.
- Preserve PostgreSQL SQLSTATE `53200` when a text-index build or analyzer rebuild exhausts its allowance, including GIN removal rebuilds, without duplicating the operation prefix. Keep typed cancellation and statement rollback through the same adapters.
- Spill retained DiskANN population inputs and ordered IVF/HNSW transaction inputs so vector transactions can exceed the session allowance across native SQLite, SQLite Key/Value and redb. Preserve fingerprints, counts, conflicts, refresh and savepoint undo; DiskANN validation and header replacement seek exact field ranges instead of rescanning unrelated origins.
- Stream individual private spill entries through a charged 1 KiB buffer when complete read blocks cannot fit; preserve lookup/cursor bounds and record metadata while allowing native HNSW deletion/rebuild publication under its unchanged session allowance.
- Reuse resident record prefixes when evaluated MVCC batches spill, share their memory allowance across record groups, and avoid unnecessary cursor allocations and spilled-run handle overhead.
- Admit retained HNSW mutation inputs before constructing a derived graph, so an oversized input fails without first building a graph that cannot be published.
- Release completed IVF reconstruction scratch before later resident preparation; stream native SQLite, SQLite Key/Value, redb and shared commit-time IVF vectors/assignments through encrypted temporary roots, and spill tensor-score reduction under the unchanged session allowance. Preserve centroids, cosine payloads, retained readers and transaction undo; see the [preservation argument](docs/plans/0017-native-ivf-bounded-storage.md).
- Synchronize deadline cancellation with handle cleanup so a dequeued timer cannot cancel the next statement after its original handle is dropped; retain explicit cancellation and permanent session termination.
- Validate PRIMARY KEY, UNIQUE and partitioned unique-index declarations with PostgreSQL's column requirements, duplicate-declaration handling, creation order and index-build diagnostics.
- Check immediate foreign keys after the statement writes its rows, and order referential actions with AFTER triggers in one statement queue. Preserve statement-trigger sharing and reject rows already modified by triggered commands with SQLSTATE `27000`; expose `pg_trigger_depth()`.
- Finish unreferenced data-modifying CTEs after the main query in reverse definition order, defer their AFTER events to the complete statement, and preserve command-level repeated-row handling.
- Validate SQL and PL/pgSQL routine bodies under `check_function_bodies`, check declared result types, and defer string-body analysis when validation is disabled. Preserve SQL-standard body validation and reopen of deferred bodies.
- Compare complete relation identities when coordinating locks within and between processes, preventing unrelated relations with colliding hashes from blocking each other or creating false deadlocks. Retain native slots through holder and waiter lifetimes and reject stale wait metadata when slots are reused.
- Route `INSERT`, `UPDATE`, `DELETE` and `MERGE` through automatically updatable views onto an underlying view's `INSTEAD OF` trigger, count the rows a suppressed trigger lets through, and report non-updatable views with `view_query_is_auto_updatable`'s DETAIL and HINT.
- Check `CREATE FUNCTION` and `CREATE PROCEDURE` attributes as PostgreSQL does (repeated and procedure-only attributes, `SET`, `COST`, `ROWS`, `SUPPORT`, `PARALLEL` and the language), and place new relations in the namespace and with the persistence `RangeVarGetCreationNamespace` and `RangeVarAdjustRelationPersistence` assign.
- Select common types as `select_common_type` does for `IN` lists, `CASE` and same-category operands, cast OID aliases to `name`, `varchar` and `char` through their output functions, and draw every catalog OID from one database counter in creation order, unchanged by reopening.
- Create a new table's NOT NULL constraints as `AddRelationNotNullConstraints` does: after the CHECK constraints, one per column from the column clauses, table constraints and PRIMARY KEY columns in declaration order and then from the parents, with PostgreSQL's `42601`, `42703`, `0A000`, `42804`, `42710` and `23505` diagnostics, inherited names kept unless the table holds them, every constraint validated, and the OIDs PostgreSQL allocates.
- Report a common type conflict with its construct as `select_common_type` and `coerce_to_common_type` do (`UNION types integer and date cannot be matched`, `42846` `CASE/WHEN could not convert type regtype to regclass`), resolve inputs that are all `unknown` to `text` in set operations and `CASE`, and read an `unknown` literal with the selected type's input function when the statement is analyzed, so `CASE WHEN true THEN 1 ELSE 'x' END` and `1 IN (1, 'x')` report `22P02` as PostgreSQL does.
- Read `regclass` and `regclass[]` literals in column defaults, generation expressions, CHECK constraints, domain defaults, views and prepared statements when the statement is analyzed, as `regclassin` does: a missing relation reports `42P01` at definition, stored constants carry the relation OID and print by its current name, `EXECUTE` resolves a prepared statement's names again, digit strings are OIDs with `oidin`'s `22P02` and `22003` for every OID alias type, malformed names report `42602` `invalid name syntax`, lookup failures name the parsed components, `to_regclass` returns NULL for those inputs, and casts of string literals to `regclass[]`, `regproc[]`, `regprocedure[]` and `regnamespace[]` read each element.
- Read `regtype`, `regproc`, `regprocedure` and `regnamespace` literals in column defaults, generation expressions, CHECK constraints, domain defaults, views and prepared statements when the statement is analyzed, as their input functions do: a missing type, function or schema and an ambiguous function name report `42704`, `42883`, `3F000` and `42725` at definition, stored constants carry the object OID, print with the output functions' canonical names and follow renames, `DROP TYPE`, `DROP FUNCTION` and `DROP SCHEMA` report the dependent defaults, constraints and views, prepared statements keep the OIDs at `EXECUTE`, and every statement checks its `reg*` literals before it runs.
- Resolve comparisons on `oid` and its alias types through the `oid` operators as `oper_select_candidate` does: alias operands are relabeled to `oid`, integer operands cast and `unknown` literals read by `oidin` (`22P02` for a name), CHECK constraints and views store and print the relabels (`(a)::oid <> ('t'::regclass)::oid`), `BETWEEN`, `IS DISTINCT FROM`, `NULLIF`, `CASE` tests and `= ANY` relabel the same way, `max` and `min` of an alias column return `oid`, rows of alias columns hold OIDs, and `oidin` reads text as `strtoul` with base 0.
- Select operators with `unknown` operands as `oper_select_candidate` and `func_select_candidate` do: an `unknown` literal is read by the operand type the selected operator declares (`1 + '1'` stores `(a + 1)`, `1.5 + 'x'` and `true = 'x'` report `22P02`), the last heuristic assumes the known operand's type after a category conflict (`time '10:00' + '1 hour'` selects `time + interval`), `-'1'` and `'1' + '2'` report `42725` `operator is not unique` with PostgreSQL's hint, `1 || 2` reports `42883` since `||` needs a text operand, an array pair, a `bytea` pair or a `jsonb` pair, the `unknown` operand of `||` takes the typed operand's type (`'x'::bytea || 'y'` joins bytes), stored expressions print the read constants, a domain's default is stored in `pg_type.typdefaultbin`, and `numeric field overflow` reports PostgreSQL's DETAIL.
- Rename schemas with `ALTER SCHEMA ... RENAME TO` as `RenameSchema` does: the namespace keeps its OID, owner and privileges, every relation, routine and type it holds follows under the new name with the definitions that name them rewritten, `regnamespace` and `regclass` constants print the new name, and a missing schema, a taken or reserved name and a non-owner report `3F000`, `42P06`, `42939` with PostgreSQL's DETAIL and `42501`.
- Read date and time text with PostgreSQL's input functions: the special values `now`, `today`, `tomorrow`, `yesterday`, `epoch` and `allballs` resolve against the transaction start so `'now'::timestamp = now()::timestamp` holds across transaction boundaries in a Simple Query message, temporal comparisons and range bounds use that same clock, and `DEFAULT 'now'` stores the creation time; compact, slash, dot and month-day-year dates, `am` and `pm`, the sixtieth second and offsets with seconds are accepted, the diagnostics are `22007` `invalid input syntax`, `22008` `date/time field value out of range` with the `DateStyle` hint, `22009` `time zone displacement out of range`, `22023` for an unknown zone and `22015` `interval field value out of range` instead of `42804`, a generation expression selects the operator for `ts + '1 day'` as `oper_select_candidate` does, `time + date` and `timetz + date` produce timestamps, a value of another type has no cast to a temporal type (`42846`), years print without a sign past 9999 and with `BC` before the common era, a written cast of a literal in a stored expression prints as the constant the input function read with `format_type`'s spelling (`'11:00:00'::time(3) without time zone`, `'\x79'::bytea`), and the `~`, `~*`, `!~` and `!~*` operators name their output `?column?` and print as operators.

## [0.4.9] - 2026-10-03

This release bounds HNSW and transaction retention with encrypted temporary storage and corrects PostgreSQL 18 sequence, foreign-key, transaction and diagnostic behavior. Native SQLite mapping advances from 13 to 14, and persistent sequence definitions and values are stored separately. Stop every database owner, retain a closed pre-upgrade backup and update all owners together. Rust persistence and HNSW adapters and consumers of Rust/Python notices need API updates; see the [0.4.9 upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.4.9/docs/manual/reference/10-upgrading.md).

### Changed

- Store sequence values independently of catalog definitions, avoiding catalog refreshes when reserved values are published. Native SQLite migrates retained sequence revisions to mapping format 14; SQLite Key/Value and redb migrate sequence definitions and value records on open. Earlier binaries cannot consume the upgraded sequence representation.
- Preserve PostgreSQL notice levels, SQLSTATEs, messages, details and hints through Rust, Python, Node.js, WASM, the PostgreSQL server and `usql`. Rust returns `SQLNotice` values and Python returns dictionaries instead of pairs; Node.js and WASM notice objects gain the diagnostic fields.

### Fixed

- Spill private transaction changes and prepared publication records to encrypted temporary files under the existing session allowance. Preserve savepoints and conflict preconditions, stream SQLite/redb publication and release decoded run caches when reading ends.
- Keep HNSW graph construction, restoration, mutation generations, publication and search workspaces bounded by their retention allowance using encrypted temporary storage across memory, native SQLite, standalone SQLite, SQLite Key/Value and redb. Preserve graph topology, canonical scores, retained snapshots and transaction rollback while streaming provider inputs and persistence deltas; see the [Rust API changes](https://github.com/cognica-io/uqa-engine/blob/v0.4.9/docs/manual/reference/10-upgrading.md).
- Keep committed sequence allocation outside transactions that change sequence names, ownership or privileges, preventing duplicate values, allocation conflicts and rollback to values already issued by another session. Preserve transactional allocation for newly created or restarted sequence generations.
- Match PostgreSQL foreign-key behavior across ordinary inheritance and partitioned tables: restrict referential actions to the declaring relation, propagate and validate partition constraints, preserve derived constraint identities and deferrability, and reject dropping, truncating or detaching referenced partitions when required.
- Validate table rewrites against the affected rows and validated constraints, including referencing foreign keys. Check unique keys across the complete rewritten result so values moved by `USING` do not conflict with rows being replaced, and preserve PostgreSQL index-build diagnostics.
- Treat a repeated SQL `BEGIN` as a warning without opening another transaction frame; the first `COMMIT` commits the block. Report PostgreSQL warnings for `SET LOCAL` and `SET TRANSACTION` outside transaction blocks while preserving explicit Rust nested frames.
- Keep error details and hints separate from primary messages, preserve referenced-side diagnostics for deferred foreign-key failures, and follow PostgreSQL partition-attachment validation order.

## [0.4.8] - 2026-10-03

This release improves embedded reads and writes and corrects PostgreSQL 18 identity, input and diagnostic behavior. SQLite databases advance to record format 55, and cooperating processes use new row-lock and sequence sidecars. Stop all database owners, retain a closed pre-upgrade backup and update every owner together; see the [0.4.8 upgrade guide](docs/manual/reference/10-upgrading.md).

### Added

- Answer eligible relational queries from B-tree key and included-column postings without fetching documents, controlled by `enable_indexonlyscan`. Support `INCLUDE` on PRIMARY KEY and UNIQUE constraints with PostgreSQL column validation, naming, catalog output and rename/drop dependencies.
- Honor identity sequence declarations and ALTER COLUMN identity actions, including sequence options, generated mode, restart and removal. Adding serial or identity columns creates the sequence and populates existing rows.

### Changed

- Reduce embedded query work with projected native reads, retained decoded scalar columns, shared graph scans, bounded top-K and window storage, HNSW visited bitmaps and generation-checked exact-vector reuse. Reduce repeated snapshot, catalog, index, trigger and commit preparation during writes while retaining transaction visibility and resource ownership.
- Advance SQLite main records from format 54 to 55 with atomic, validated migration of version metadata; native SQLite mapping 13, redb main records 53 and SQL catalog 49 remain unchanged. Older SQLite binaries reject the new record format.
- Coordinate row claims through `.uqa-row-claims` and sequence positions through `.uqa-sequences` beside the database. Update all cooperating processes together; orderly close retains exact sequence continuation, while an unclean final close may skip reserved values.
- Coalesce statistics maintenance counts between durable refresh thresholds. Stored change counts can be a lower bound between publications; the existing stale-age limit still schedules refreshes. SQLite commit connections use a temporary page-cache allowance bounded at 256 MiB and release it after commit.

### Fixed

- Match PostgreSQL 18 identity writes for `OVERRIDING SYSTEM VALUE`, `OVERRIDING USER VALUE`, explicit NULL, DEFAULT, COPY and GENERATED ALWAYS diagnostics. Reject non-DEFAULT writes to generated columns before row execution, including empty sources.
- Preserve distinct rows when a serial or identity column is not the primary key, and handle negative or large integer keys without colliding with generated document identities. Repair legacy key mappings on open and evaluate `_doc_id` and `_meta.doc_id` filters against the correct row identity.
- Keep the statement's row-trigger definitions stable across trigger creation or deletion inside a trigger, while applying the replication role at each firing.
- Match PostgreSQL integer text prefixes, underscores and range errors; parse BYTEA assignment and COPY input through the binary input rules and preserve PostgreSQL hex, escape and base64 behavior in `encode` and `decode`.
- Match PostgreSQL NOT NULL, CHECK and partition violation messages, constraint ordering and permission-filtered row details. Keep their row details and COPY diagnostic hints separate from the primary message.
- Preserve private row/count/index visibility and rollback state while reusing committed caches; reject stale automatic-statistics publication and retain committed notification outcomes when background delivery fails.
- Avoid repeated operand-tree type inference during non-integer scalar arithmetic and comparisons while preserving exact NUMERIC results, REAL precision, integer overflow checks and SQL NULL behavior.
- Avoid full native document scans for maximum-ID lookups, repeated catalog restoration for unchanged committed/private command views, per-key SQLite metadata statements and unchanged maintenance metadata reads. Preserve pinned visibility, savepoint undo, serializable observations, resource limits and existing maintenance deadlines.
- Restore named analyzer bindings on document tables without requiring declared SQL columns. Declared SQL tables retain TEXT-column and physical FTS validation, and missing field bindings remain rejected.
- Release notification test resources on the supported Node.js 16 runtime, including assertion failures and cancellation, so the HTTP compatibility suite completes without requiring newer test-context hooks.

## [0.4.7] - 2026-09-29

### Fixed

- Preserve default document-API full-text field registrations during catalog migration and reopen, including registered fields with non-text column types. Existing string-only indexing and stored values remain unchanged; explicit analyzer assignments and SQL GIN definitions retain their column validation.
- Migrate legacy Python graph-name aliases into the native graph catalog without reclassifying catalog entities as standalone graphs, and accept historical FTS accelerator column declarations while preserving canonical binary keys and rejecting incompatible stored values. Failed conversions retain the complete source state.

## [0.4.6] - 2026-09-28

### Fixed

- Preserve PostgreSQL 18 overload selection when procedures compete with functions: rank all visible signatures before reporting a selected procedure as `42809`, including scalar and table calls, named-argument diagnostics and the `CALL` hint.
- Restore the existing Nori allocation limits across analysis, phrase matching and persistent indexing by compacting shared memory allowances, keeping candidate-scoring statistics inline and reusing retained redb snapshot identities; preserve parent budgets, score calculations and retained-resource lifetimes.

## [0.4.5] - 2026-09-28

### Added

- Add native DiskANN vector indexes for memory, native SQLite (including encrypted and compressed databases), SQLite Key/Value and redb. Bounded graph navigation and product quantization select candidates while complete-tensor reranking preserves canonical cosine scores and the existing probability-conversion contract. Indexes participate in transactions, retained snapshots, rollback and reopen; TEXT/JSON EXPLAIN and EXPLAIN ANALYZE expose selected generations, estimates and actual query work. Rust, Python, Node.js and Browser WASM examples cover configuration, typed parameters, scores and persistence. See the [SQL and score contract](docs/manual/sql/02-ddl.md#diskann-vector-indexes).
- Add independently owned SQL notification subscriptions in Rust, Python, Node.js and Browser WASM, retaining the original database and selected role with bounded queues and explicit cleanup. Add authenticated HTTP/SSE clients with exact sequences, cancellation, typed failures and visible resynchronization across reconnects; stateless SQL hosts reject LISTEN/UNLISTEN without changing transactional NOTIFY.
- Resolve catalog owner names with PostgreSQL-compatible `pg_get_userbyid(oid)`, including NULL, missing OIDs, role rename/deletion and its stable `name` return type.

### Changed

- Advance SQLite main record format to 54, native SQLite mapping to 13 and redb main record format to 53; catalog format remains 49. Atomic upgrades preserve data, history, receipts and identifiers while excluding incompatible readers and writers. Update database-owning processes together and retain a closed pre-upgrade backup. See the [0.4.5 upgrade guide](docs/manual/reference/10-upgrading.md#045-vector-indexes-and-storage-formats).

### Fixed

- Include the vector benchmark fixtures, manifests and source attribution in the Python source distribution so its included Rust benchmarks have all required inputs.
- Release owned notification listener leases and join final recovery without waiting for another SQLite registry writer. Closed handles no longer retain their original provider; independent listeners preserve their delivery and recovery boundaries.
- Match PostgreSQL 18's `42P17` diagnostic when a generated expression calls a non-immutable function.

## [0.4.0] - 2026-09-25

This release delivers shared MVCC for overlapping SQL writers, PostgreSQL comparison/catalog/assignment corrections, retained-resource fixes, and committed notification recovery. It includes breaking low-level Rust API changes and one-way persistent-format upgrades. Update packages and database-owning processes together; retain a closed pre-upgrade backup and follow the [0.4.0 upgrade guide](docs/manual/reference/10-upgrading.md).

### Added

- Support overlapping logical write transactions through Engine SQL on native SQLite, SQLite Key/Value and redb. Independent sessions can commit unrelated writes while another write transaction remains open; shared MVCC merges evaluated document, full-text, vector, graph and catalog changes before short atomic provider publication. READ COMMITTED refreshes each command, while REPEATABLE READ and SERIALIZABLE retain their transaction views and conflict tracking. Rust, Python, Node.js, browser WASM and PostgreSQL TCP APIs use the same transaction contract.
- Add managed commit-receipt ownership, explicit terminal acknowledgement and bounded reclamation. Preserve live owners, unresolved outcomes and serializable dependencies; the default database-wide limit is 65,536 entries and exhaustion reports SQLSTATE `53400`. See the [receipt retention contract](docs/manual/reference/10-upgrading.md#040-mvcc-writer-compatibility).
- Add explicit restoration of closed SQLite backups through `DatabaseRestore` and `ManagedConnection::open_restored`, including encrypted and compressed variants. Restoration preserves stored data addresses and allocation watermarks while replacing transaction-history identity; interrupted restoration resumes only the original persisted request. See the [backup restoration contract](docs/manual/reference/10-upgrading.md#040-sqlite-backup-restoration).

### Changed

- Encrypt only the populated prefix of temporary spill blocks and authenticate its length and block position, avoiding full-block cryptography for short records while preserving bounded workspace and interrupted-write recovery. Coalesce encrypted DISTINCT and hash-join bucket reads through one bounded probe buffer and publish adjacent fields through Storage's complete vectored writes, also shared by indexed spill records. Exact key comparison, malformed-record rejection and partial-append rollback remain covered by owner tests.
- Run Linux and macOS workspace tests from one reusable build per platform across eight shards, with individual results and a five-minute failing timeout. Split independent catalog, callback, container, role deletion, publication, vector and file-mode scenarios into named cases, omit unused container setup tables, and remove busy polling from lock-observation helpers without reducing assertions or provider coverage. Repeated catalog reads retain the same session across both isolation levels for each provider. Optimize Argon2's dependency code in the test profile while retaining its full encryption parameters and workspace debug checks. Recapture the 60-case prepared-plan oracle with 1,000 rows instead of 10,000 after PostgreSQL confirms identical plan choices and counters; expose its four TCP transcripts independently and include the active SQL in read failures.

- Advance SQLite main record format to 48, redb main record format to 47 and native SQLite mapping format to 9; catalog format remains 49. Atomic upgrades preserve records, identities, histories and identifier allocations, while preserving existing receipt capacity, acknowledgement and ownership; predecessors without ownership retain their receipts as manually owned outcomes. Reopened and retained incompatible readers and writers are rejected. Restore a pre-upgrade backup to return to an earlier format. See the [writer compatibility contract](docs/manual/reference/10-upgrading.md#040-mvcc-writer-compatibility).

- Keep produced and retained query values under their original memory and cancellation allowance through defaults, generated expressions, row/page construction and callback handoff. Selected analyzer/catalog generations, text-index nodes and vector collections retain their owners until the final reader releases them; failed production preserves previously admitted results and the original error.
- Share immutable memory document/text-index snapshots and retain versioned provider views without copying the entire corpus. Controlled identity and field readers keep bounded pages alive through consumers; custom providers must forward the [controlled read and compound operation contracts](docs/manual/reference/10-upgrading.md#040-rust-keyvalue-compound-operations).
- Return `Budgeted<RetainedAnalyzedField>` from `analyze_index_field_budgeted`, with Core-owned term nodes. Ordinary `AnalyzedField` keeps its existing carrier. See the [Rust source upgrade](docs/manual/reference/10-upgrading.md#040-retained-text-analysis-owners).
- Retain durable namespace OIDs and incarnations through ACL/owner changes, undo and reopen, while recreation gets a new identity. Coordinate schema creation names, lifetime binding, catalog tuple changes and relation-creation dependencies across native SQLite, SQLite Key/Value and redb; preserve PostgreSQL committed-update errors and rollback outcomes, including unchanged ACL commands. Schema security format 2 and common record format 31 fence incompatible predecessors.
- Preserve private schema creation, deletion, ACLs and ownership when direct catalog reads refresh a fixed transaction snapshot after a peer commit. Namespace authority overlays exact private records, including deletions, while unrelated committed schemas stay current.
- Persist ordinary relation and column ACL tuples independently across native SQLite, SQLite Key/Value and redb. GRANT/REVOKE now coordinate catalog tuple updates, preserve independent column commits and combine private ACL changes with fresh authority under fixed data snapshots. Record format 30 rejects writers that cannot read these tuples; definition lifecycle operations compact, move and remove the records atomically.
- Routed bound native SQLite occurrence indexes through common logical sessions, including retained cursors, source rebuilds and scorer-versioned block maxima. Mapping format 4 normalizes legacy skip/block-max tables; source and column changes invalidate derived accelerators and reject late competing builds.
- Routed bound native SQLite exact, IVF and HNSW vector APIs through common logical sessions. Canonical tensors and index metadata publish atomically, retained snapshots survive rollback and lifecycle changes, and HNSW caches distinguish committed and private graph generations. Existing IVF assignments and HNSW topology reopen without rebuilding.
- Routed native SQLite catalog cache generations through retained committed/private snapshots, including savepoint restoration, independent writers and bounded changed-key projections.
- Routed bound native SQLite graph catalog mutations, snapshot replacement/removal and path-index definitions/pairs through common logical transactions and shared cache validation. Mapping format 3 atomically adds versioned graph-to-path ownership while preserving predecessor histories and receipts.
- Added versioned native SQLite graph lookup entries for label, adjacency and membership reads, and routed native catalog graph reads and named-graph hydration through one retained logical snapshot. The development native adapter atomically upgrades mapping format 1 to 2 while preserving source history, original commit boundaries and receipts.
- Routed redb Key/Value, catalog and backend sessions through common logical transactions with pinned reads, private savepoints, bounded retention and durable commit receipts. Independent direct Key/Value writers can commit concurrently.
- Added an atomic, one-way redb record-format upgrade that rejects released 0.3.6 writers after migration. The default private session allowance is 64 MiB and can be configured with `RedbStorage::open_with_options`. See the [0.4.0 upgrade contract](docs/manual/reference/10-upgrading.md#040-redb-record-format).
- Routed SQLite Key/Value sessions and their connection clones through the same logical transactions, including SQLCipher and compressed variants. Independent direct writers retain private changes without holding SQLite's physical writer. Legacy Key/Value files migrate atomically and reject released 0.3.6 writers. See the [SQLite upgrade contract](docs/manual/reference/10-upgrading.md#040-sqlite-keyvalue-record-format).

### Fixed

- Validate index expressions, predicates, options and declarations before an existing relation name can skip `CREATE INDEX IF NOT EXISTS`. Valid skips preserve the original index without scanning rows or rebuilding physical vector state; invalid declarations retain PostgreSQL diagnostics and transaction rollback.
- Make added text columns visible before constraint-name refresh and validate newly backfilled UNIQUE keys atomically. SQLite, SQLite Key/Value and redb preserve defaults through reopen; duplicate-producing additions return PostgreSQL 23505 and DETAIL, and failed statements or savepoint rollback leave no column, analyzer or index residue.
- Keep compressed SQLite chunk reads bound to the opened physical file when another writer compacts and replaces the pathname. Initial unlocked header reads retain their original data, and the next shared-lock refresh observes the new committed generation, with unchanged encryption authentication and storage formats.
- Recover committed NOTIFY payloads and LISTEN/UNLISTEN changes when a sender disappears before the notification registry finishes. Preserve original sender identity, commit order, read-only behavior and unresolved commit resources; surviving listeners recover without callback replay or duplicate queue publication. Indeterminate commits release the registry writer while preserving their original publication reservation, allowing independent recovery and listener progress; resumption honors session cancellation without losing the original effects. Registry schema 2 fences older notification writers. SQLite Key/Value now forwards its encryption credential to auxiliary notification files.
- Preserve decimal and typed literal identity in grouped expressions, including numeric scale, type modifiers, parameter slots and catalog-resolved domain/OID casts. Validate ungrouped inputs before constant folding or empty-input execution, bind equivalent casts to the same group value, preserve computed HAVING keys and missing grouping-set NULLs, and retain positional ordering with duplicate output labels. Ordinary/prepared queries and stored-view rename/reopen use the same SQL analysis.
- Keep unbound SQLite inverted-index snapshots fixed after source replacement, deletion, rollback and closure. Capture occurrence rows, legacy-format presence, analyzer revisions and field-specific skip/block-max data through one physical read boundary under the original retention allowance; nested readers preserve that captured data and release it with the final owner.
- Remove duplicate memory-index position buffers and reverse-term nodes, share document metadata and field counters with their existing owners, and move staged posting nodes during batch publication. Preserve complete token graphs, atomic mutation, retained snapshots and exact memory admission while restoring the existing Nori allocation contract.
- Release local MVCC participant and receipt registry capacity when the final owner drops, including failed lease admission and redb commit/rollback with retained readers. Completed transactions no longer retain an empty 48-byte lease buffer, and local payloads share the participant allocation.
- Reuse the Key/Value reader's analysis scratch allowance, preserve it through token projection, and move staged term keys after borrowed reverse-vocabulary encoding. Keep document metadata, postings and counters atomic without duplicate term buffers.
- Reuse unique private-record tree nodes within atomic MVCC batches. Core reserves each complete insertion before mutation and copies only paths still shared by a snapshot or savepoint, preserving failure atomicity and the original retained allowance.
- Preserve array element and slice assignment targets across INSERT, UPDATE, ON CONFLICT, MERGE, updatable views and stored routines/rules. PostgreSQL bounds, repeated partial writes, domains, original-row expression evaluation, generated values, constraint failures, renames and durable reopen share the same bounded mutation path. Reject partial assignments to untyped callback-view columns before RHS or trigger effects instead of treating them as whole-column writes.
- Report PostgreSQL unique-key violation DETAIL using catalog expression syntax, default B-tree input type output and the invoking role's table/column SELECT permissions. Array access in stored index definitions retains subscript and slice syntax instead of internal function labels.

- Preserve PostgreSQL `int2vector` and `oidvector` identity, array-type OIDs, bounds and atomic outer-array elements through base/domain casts, UNNEST, compatible-array functions and storage. Ordered aggregates, DISTINCT, extrema and B-tree keys propagate comparison errors; UPDATE retains index entries only when all indexed inputs keep their stored representations, including expression, predicate and included-column dependencies. Existing-row schema validation still checks other rows, including during partition attachment. Initial restoration normalizes predecessor carriers and validates rebuilt indexes atomically without repeating domain checks; failed validation rolls back the conversion. Fixes [#123](https://github.com/cognica-io/uqa-engine/issues/123).
- Match PostgreSQL's `0A000`, primary message and separate DETAIL when a virtual generated column calls a user-defined function, including CREATE and ALTER paths; preserve the fields through the PostgreSQL protocol.
- Compile restored routines against the already captured catalog and namespace view, preventing recursive catalog refresh from waiting on its own registry lock during rollback.
- Retain empty graph snapshots without constructing a temporary database. Necessary detached graph snapshots use fresh 256-bit SQLCipher raw keys without repeating password derivation.
- Retain exclusive relation locks while routine and sequence cascades remove dependent columns, defaults and checks, preventing concurrent statistics publication from invalidating their private removals. Advance the storage write view after dependent lock waits.
- Count SQL-equal values together in `mode()` and retain the first group in the requested order when frequencies tie. Signed zero, equivalent intervals, JSONB spellings and NaN use Core equality in both memory and spilled execution. Fixes [#145](https://github.com/cognica-io/uqa-engine/issues/145).
- Order JSONB zero between negative and positive numbers, including fractions, exponents and nested values. Comparisons and ordered index keys follow independently captured PostgreSQL results; join hashes use semantic JSONB equality while persisted equality keys remain stable. Fixes [#122](https://github.com/cognica-io/uqa-engine/issues/122).
- Preserve PostgreSQL TIME day endpoints and TIMETZ timezone tie-breaking in comparisons, equality keys, grouping and indexes. Independently captured PostgreSQL results replace the former incorrect equality expectations; predecessor reservation aliases remain available during upgrades. Fixes [#121](https://github.com/cognica-io/uqa-engine/issues/121).
- Resolve `GROUP BY` input columns before output aliases, including grouping sets, prepared queries and stored views. Retain PostgreSQL ambiguity and aggregate/window context errors. Fixes [#139](https://github.com/cognica-io/uqa-engine/issues/139).
- Preserve NaN and both infinities as typed floating-point values through JSON-backed document/index storage and reopen, including nested values. Older binaries are rejected before accessing the new format. Existing NULL records cannot recover float information already lost. Fixes [#138](https://github.com/cognica-io/uqa-engine/issues/138).
- Restore transitive Core equality and ordering across integers, binary floats and exact decimals, and align canonical and join hash keys, DECIMAL index boundaries and aggregate extrema with that ordering. SQL comparisons retain PostgreSQL's selected operand conversions, including rounding at the integer/float precision boundary. Preserve predecessor numeric key reservations when processes share a database. Fixes [#120](https://github.com/cognica-io/uqa-engine/issues/120).
- Resolve bound `pg_catalog.pg_sequence_parameters`, `pg_sequence_last_value` and `pg_get_sequence_data` calls through the existing catalog handlers. Preserve `oid`/`regclass` signatures, scalar/table record results, user-function shadowing and privilege revocation/regrant behavior; classify sequence parameters as stable and physical sequence values as volatile. Fixes [#126](https://github.com/cognica-io/uqa-engine/issues/126).
- Let automatic statistics yield when a serialized custom backend's writer is held, releasing maintenance relation locks and retaining durable pending work. Internal catalog readers no longer prolong background maintenance ownership.
- Preserve transactional statistics through commit, rollback and savepoints, including read-only ANALYZE. Independent maintenance counters merge without replacing unrelated committed changes.
- Preserve selected user routines and registered callbacks when their names match catalog functions. Execute bound catalog calls by their retained identity and preserve binding errors before catalog interception.
- Preserve numeric operator identity, declared operand widths, PostgreSQL errors and output labels through stored definitions and execution. Resolve ordinary numeric functions with the shared search-path-aware signature registry. Common record format 40 fences incompatible stored-expression writers.
- Retain a separate durable incarnation and public OID for each domain CHECK and NOT NULL constraint. Reserve addresses against table, foreign-table and trigger constraints; finalize legacy conversion against the complete catalog and reject corrupt current identities. Domain format 3 and common record format 39 fence incompatible writers.
- Reserve domain and relation row-type names across concurrent creation and rename, preserving PostgreSQL duplicate diagnostics, transaction/savepoint undo and independent sequence/index names.
- Keep automatic constraint and index names within PostgreSQL’s 63-byte identifier limit, including collision suffixes and UTF-8 boundaries. Preserve quoted case, spaces, punctuation and repeated key labels when assigning unnamed indexes.
- Choose automatic constraint names from the complete schema namespace across ordinary/foreign tables, domains and constraint triggers while keeping explicit duplicate checks local to their owner. Carry parent-selected names through recursive CHECK and NOT NULL additions. Preserve every column CHECK declaration, including its name, enforcement and inheritance attributes, during CREATE TABLE and ADD COLUMN.
- Preserve constraint ownership when cascading domain or schema deletion through indexed domain columns. Remove column-owned key indexes and foreign keys through the column lifecycle while retaining direct expression and predicate dependencies, savepoint undo and reopen behavior.
- Persist independent domain definitions and OID claims so concurrent transactions creating or dropping different domains can commit without overwriting one shared registry. Preserve private changes and peer commits through catalog refresh, savepoint undo and reopen; convert earlier domain catalogs atomically and fence incompatible development writers.
- Bind legacy unqualified foreign-key targets before converting their stored index identities. Resolve against the complete stored table catalog, reject ambiguous or dangling targets before conversion writes, and keep the canonical target after later same-name table creation.
- Coordinate CHECK, NOT NULL, foreign-key, key and constraint-trigger names within their owning table across SQLite and redb. Preserve concurrent index renames through constraint and relation-name waits, distinguish pre-existing duplicates from conflicting commits, and avoid trigger constraint names when assigning automatic column and key names. Keep explicit PRIMARY KEY and UNIQUE declarations, including names and NULLS NOT DISTINCT, when adding a column.
- Coordinate concurrent relation creation and rename through schema-local name reservations across SQLite and redb. A competitor waits for commit or rollback and reports PostgreSQL catalog uniqueness SQLSTATE `23505` after a conflicting commit, including for conditional creation and implicit indexes; fixed data snapshots remain unchanged.
- Keep internal fixed snapshots, current-catalog readers and retrieval rechecks from registering automatic-statistics clients. Public sibling sessions retain their own maintenance client lease; internal readers no longer restart background work after application clients release it.

- Preserve foreign-key catalog identities through column, table and constraint renames while keeping partition copies independent. Retain deferred modes and queued checks across local renames, and validate all converted rows before initial restoration writes. Common record format 33 excludes writers that cannot preserve those identities.

- Preserve NOT NULL constraint OIDs through table, column and constraint renames, allocate a new identity after removal/recreation, and share inherited rename locking and diagnostics with CHECK constraints. Initial catalog conversion preserves predecessor OIDs and rolls back with restoration failures; common record format 32 excludes writers that cannot retain the identity.

- Retain AccessExclusive on foreign-key references and every removed partition clone or CASCADE referrer. Follow original relation and constraint identities through waits and name reuse, preserve refreshed metadata, and rebuild DROP INDEX dependencies after its parent lock wait. Savepoint rollback restores the removed constraints and releases their locks.

- Remove inherited NOT NULL constraints through the same origin-aware traversal as CHECK constraints, preserve local and multiply inherited definitions, and make retained ONLY children local. Retain original child identities and per-level locks through waits, restore removals at savepoints, and reject removal beneath primary keys and identity columns with PostgreSQL diagnostics.

- Validate inheritable NOT NULL constraints on descendants before marking the parent valid, match child constraints by column, and reject ONLY validation while children require validation. Retain foreign-key reference RowShare locks and inheritance descendant AccessShare locks, preserving original identities through waits and releasing acquisitions at savepoint rollback.

- Retain RowExclusive sequence locks through the outer transaction for nextval, currval, lastval and setval, including cached values and savepoint rollback. Recheck definitions and authority after waits while preserving the original object identity and ordinary query snapshot. Direct calls release implicit locks, and value execution reuses an active query transaction without reentering its statement gate.

- Select ALTER TABLE locks by action and retain secondary targets for foreign-key addition, inheritance changes, inheritable additions, CHECK validation/rename and partition attachment. Foreign-key addition and trigger mode changes allow readers; CHECK validation allows writers. Recheck explicit secondary names after waits, retain inherited child identities through rename, and enforce parent ownership for INHERIT.

- Rebind ordinary ALTER TABLE targets and current authority after definition-lock waits, including name removal, search-path fallback and relation-kind replacement. Table renames require source-schema CREATE or current database TEMP. Historical table owner syntax now reaches regular and materialized views, and missing table/schema errors preserve PostgreSQL SQLSTATEs.

- Apply actual-owner, system-catalog and source-schema CREATE checks before view, materialized-view and foreign-table ALTER kind errors. Recheck authority after relation waits, preserve temporary-view TEMP requirements, and defer foreign-table write admission until definition binding succeeds.

- Check the actual relation owner before ALTER SEQUENCE reports the requested kind, and require source-schema CREATE for sequence renames before and after lock waits. Temporary sequence renames honor current database TEMP authority; pinned system catalogs retain their protection.

- Coordinate sequence definition, persistence, name and DROP operations with PostgreSQL relation lock modes and retained destination namespaces. Recheck replaced names, relation kinds, owner/CREATE authority and destination collisions after waits; retain locks for unchanged schema moves and preserve rollback/savepoint behavior.

- Expose live SQL and PL/pgSQL cursor declarations in `pg_catalog.pg_cursors`, preserving original SQL, statement start time and declared options through FETCH, hold materialization and transaction cleanup. Keep metadata visible while its executor is detached, isolate sessions, and skip occupied names when allocating unnamed cursors.

- Select default cursor scrollability from native backward-scan support, including outer ordering over windows, target sets and `UNION ALL`, reused window ordering, and deferred versus materialized CTEs. For example, `SELECT 1` and an inlined constant CTE default to forward-only; explicit `SCROLL` retains the existing materialization behavior. Expand streaming target sets at the correct side of sorting and apply output slicing after expansion, including `WITH TIES`.

- Compact eligible current SQLite MVCC records into bounded lossless runs while preserving exact keys, values, revisions, snapshots and conditional-write conflicts. Split and restore individual predecessors atomically on later writes. Development record format 29 adds guarded run storage; redb retains its existing physical layout.
- Reclaim obsolete MVCC history while retaining live snapshots across SQLite sessions and native processes, and across redb adapters. Preserve deletion conflicts and every commit receipt; compact SQLite head tombstones without duplicating their keys in history, and restore deleted revisions before later replacements. Share native file coordination primitives below execution. Development record format 28 rejects readers and writers that do not register snapshot leases.

- Preserve PostgreSQL target order during multi-role deletion: wait and remove memberships before resolving later targets, check initial CREATEROLE once, and perform dependency checks and tuple deletion in target order. Retain statement/savepoint atomicity and original identities. Reuse transitive ADMIN authority for role alteration, rename and deletion independently of INHERIT/SET options.

- Reject special role specifiers in DROP ROLE after checking CREATEROLE authority, matching PostgreSQL 18 error and notice order. Preserve quoted uppercase role names and reject invalid multi-target deletions without publishing partial removals.

- Prevent SECURITY DEFINER code from dropping its caller’s selected role. Keep effective, outer-selected and session identity protection distinct, with PostgreSQL 18 error precedence and session-user diagnostics.

- Implement SQL role renaming with retained OIDs, incarnations, memberships, ownership and ACLs. Preserve selected sessions and SECURITY DEFINER authority through name reuse, including bootstrap-role renaming. Bind ACL recipients and new owners before waits so peer renames cannot retarget publication. Coordinate tuple and destination-name conflicts with transaction/savepoint undo; development record format 27 excludes incompatible writers.

- Serialize competing role attribute changes and deletion against the originally selected definition tuple, including identical attribute assignments. Match PostgreSQL 18 commit, rollback and savepoint outcomes without blocking independent membership publication. Initial restoration atomically initializes legacy tuple revisions; current missing revisions fail without repair. Role catalog format 3 and development record format 26 exclude preceding writers.
- Retain routine owner, EXECUTE grantee and grantor incarnations through invocation, ownership changes, catalog snapshots, refresh, undo and reopen. SECURITY DEFINER uses the original owner identity, and replacement role names acquire no stored authority. Initial restoration converts legacy authority atomically while preserving both historical owner EXECUTE meanings; malformed current references never rebind. Preserve private routine metadata during committed refresh. Development record format 25 excludes preceding writers.
- Retain domain owner OIDs and incarnations through snapshots, undo and reopen, and prevent DROP ROLE while owned domains remain. Preserve private domain creations and deletions during committed catalog refresh. Initial restoration converts legacy owner names atomically; malformed current references never rebind. Execution owns domain catalog encoding and publication. Development record format 24 excludes preceding writers.
- Wait through physical SQLite record-writer contention without replaying evaluated writes. Autonomous sequence reservations, document identity allocation and logical publication observe execution cancellation; a busy COMMIT retains its staged transaction while waiting. Rollback cleanup and ordinary sibling sessions retain independent cancellation. Custom versioned storage wrappers must forward the new [write cancellation contract](docs/manual/reference/10-upgrading.md#040-storage-write-cancellation).
- Retain table, view, materialized-view and foreign-table owner/ACL role incarnations through catalog snapshots, refresh, undo and reopen. Initial restoration converts legacy names atomically; malformed current identities never rebind to replacement roles. Include column ACLs in table refresh fingerprints so unrelated catalog publication preserves private grants. Development record format 22 excludes prior writers.
- Read sequence definitions, ACLs, roles and memberships from one retained provider snapshot for value functions and introspection, preserving private and temporary state. Concurrent grants and membership revocations no longer mix new sequence metadata with stale authorization. Direct Rust value calls refresh command metadata outside active SQL callbacks. Ordinary transaction data snapshots remain fixed under REPEATABLE READ and SERIALIZABLE.
- Preserve private sequence creation, alteration, ownership, ACLs, rename and deletion when unrelated commits refresh a fixed transaction's catalog. Nested host queries can still resolve sequences created by their own transaction, and temporary entries stay local to their session.
- Keep public Rust sequence inspection from replacing live sequence metadata without its matching role catalog. Snapshot, name-list and state reads retain committed values, private definitions and temporary entries while preserving ordinary transaction data visibility and retained query catalogs.
- Retain sequence owners, ACL grantees and grantors by role OID and incarnation through creation, GRANT/REVOKE, owner transfer, snapshots and dependency checks. Initial open validates the complete sequence catalog before converting legacy names; failed later restoration rolls back conversion, while refresh and secondary sessions reject unconverted or corrupt authority. SQLite and Key/Value codecs distinguish identities from legacy names without fallback. Common record format 23 fences preceding sequence writers; native mapping 8 and catalog version 49 are unchanged.
- Keep live sequence definition and dependency refresh consistent with its role and membership catalog after peer commits. Reuse execution's complete snapshot read before installing state, preserving private role grants, temporary ownership, savepoint undo and autonomous sequence values.
- Keep sequence privilege inquiry on coherent role, membership and sequence ACL snapshots, retaining explicit role identities through name resolution. Validate privileges before target lookup and honor PUBLIC grants for `public` and absent role OIDs, matching PostgreSQL 18 error precedence.
- Honor owner self-revocation of ordinary table, column and sequence privileges while retaining implicit grant options and ownership authority. Sequence parameter inspection and materialized-view refresh require their ordinary privileges even for the owner; denied sequence operations preserve cached reservations.
- Retain explicit role identities in table and column privilege inquiries, apply PUBLIC grants to the `public` subject and absent role OIDs, and reject invalid privilege strings before missing-OID or invalid-attribute `NULL` results while preserving named-object error precedence. Sequence targets share one detached authority snapshot for OID binding and all requested privileges, including current role memberships and private or temporary ACLs. Explicit subjects see newly committed roles without replacing the transaction's ordinary data snapshot.
- Preserve quoted role names in object grants, grantor paths and owner transfers. A role named `"PUBLIC"` has independent privileges from the PUBLIC recipient, and quoted session-keyword names remain literal through rollback, refresh and reopen. Typed ACL and statement encodings retain legacy meanings; development record format 21 excludes incompatible writers. See the [0.4.0 role catalog upgrade notes](docs/manual/reference/10-upgrading.md#040-role-catalog-records).
- Merge independent native SQLite HNSW document writers through the common vector journal and resolver. Preserve serial node allocation, topology and compaction, retained snapshots, savepoint undo and atomic publication retries. Share IVF/HNSW native codecs, staging and document/lifecycle guards. Native mapping format 7 upgrades formats 1–6 atomically, retaining existing row encodings and family 49 guard histories; older writers reject the new marker.

- Merge independent SQLite Key/Value and redb HNSW document writers using the same input journal, conflict validation and receipt-safe resolution as IVF. Preserve exact serial graph topology through node allocation and compaction, retain document/lifecycle conflicts and reject incomplete persisted tensors. Bound graph reconstruction and JSON buffers; upgrade development MVCC formats 1/2/3 atomically to format 4 without rewriting histories or receipts.
- Bound native SQLite and Key/Value HNSW candidate preparation and explicit reconstruction under the caller’s memory and cancellation allowance. Preserve serial graph topology, node allocation, compaction and incremental deltas while keeping failed candidates separate from the source. Reject incomplete canonical tensor ordinals during reconstruction.
- Merge independent native SQLite, SQLite Key/Value and redb writers sharing one IVF index, preserving ordered training changes, tensors, snapshots and savepoint undo. Retain conflicts for overlapping documents and index lifecycle changes, reject mismatched canonical inputs, and resolve publication retries with the original receipt identity. Development MVCC record format 4 upgrades formats 1/2/3, and native mapping format 6 adds IVF guards with an atomic upgrade from mappings 1–5. Both preserve existing source histories and IVF row encodings.
- Preserve bound native SQLite IVF centroids and deletion counters through ordinary document changes, and retrain at the common storage threshold. Native and Key/Value IVF mutations now share bounded, cancellable candidate preparation. Reject missing or inconsistent native IVF generations instead of silently using exact search; explicit initialization rebuilds from canonical tensors.

- Merge independent native SQLite, SQLite Key/Value and redb occurrence writes sharing posting clusters and field totals. Preserve same-document and structural conflicts, invalidate late accelerator builds, and retain bounded preparation, savepoints and receipt-based retry without replaying analysis or scoring. Development MVCC record format 2 upgrades prior metadata atomically and rejects older writers afterward; native mapping format 5 adds document/structural guards with an atomic predecessor upgrade.
- Validate bound native SQLite catalogs on their retained committed/private view during Engine restoration. Reject inconsistent schema, relation, definition and index references without reading raw physical rows; B-tree validation uses bounded key pages without loading entry payloads.
- Keep bounded common occurrence cursors on their original snapshot across cluster pages, and aggregate cross-field term frequencies on one view. Deterministic interleavings verify that later replacements cannot mix new frequencies into an older result.
- Preserve common Key/Value occurrence snapshots and compound reads across later writes, rollback and independent commits. Posting data, source metadata and statistics share one read boundary; mutations retain their original write preconditions without replay. SQLite Key/Value and redb snapshots retain MVCC owners without copying the index corpus.
- Preserve common Key/Value vector generations across rollback and independent commits. IVF and HNSW share compound read/evaluation and cache identity handling; exact snapshots retain their original tensors and memory reservation instead of following the live session. All three snapshot kinds reject mutation after their original handles close. Failed operations preserve earlier private writes without replaying evaluation. SQLite Key/Value and redb share this implementation; custom vector providers must implement the [compound operation contract](docs/manual/reference/10-upgrading.md#040-rust-keyvalue-compound-operations).
- Prevent SQLite HNSW searches from reusing discarded graphs after rollback or same-revision index recreation. Cache selection, candidate evaluation and persistence now share one physical view; intervening rebuilds cannot publish an obsolete candidate.
- Preserve embedded NUL characters in metadata-derived cache names and atomically repair the known prior triggers. Native conversion and reopen now reject missing or changed catalog cache tracking.
- Preserve graph path-cache validity across overlapping development SQLite Key/Value and redb transactions: merge source invalidations, include late graph dependencies, reject stale builds and preserve caches reassigned to another graph. Savepoints and receipt-based commit retry retain these effects without repeating graph evaluation.
- Reject duplicate sequence incarnations during native SQLite record conversion and competing live definition generations at commit, including aliases created concurrently by independent sessions. Native sequence catalog and value operations now share the selected logical session.
- Preserve data when the SQLite catalog column-rename API receives the same source and destination name. Move or remove B-tree repair markers with their column so renamed and deleted fields do not leave stale repair requests; preserve an existing destination B-tree without mixing in discarded source postings, including when SQLite foreign-key cascades are disabled.
- Preserve and resolve uncertain logical commits through Engine without replaying SQL preparation or Rust callbacks. Typed storage outcomes retain their transaction identity across later failures; matching receipts complete session publication, and rollback cannot report success for already committed data. `Engine::pending_commit` exposes retained resolution state.
- Roll back a retained storage transaction before refreshing Engine caches after a failed commit. If rollback also fails, preserve the failed Engine frame and locks until storage cleanup succeeds instead of exposing private catalog or graph state as committed.
- Reject persistent catalog/backend pairs from different reported transaction contexts before Engine restoration or sibling attachment, including separate sessions over the same file. Native SQLite, SQLite Key/Value and redb expose the shared affinity contract; custom wrappers must forward it as described in the [Rust upgrade notes](docs/manual/reference/10-upgrading.md#040-rust-session-affinity).

### Security

- Protect spill/conflict/retry temporary data with per-file authenticated encryption or independent ephemeral SQLCipher keys, and unlink files when their last owner releases them. Interrupted block replacement preserves the prior ciphertext. Process death may leave ciphertext without its ephemeral key; automatic orphan scavenging is not included.

## [0.3.8] - 2026-09-20

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.3.8/docs/manual/reference/10-upgrading.md) for package updates and corrected JSON extraction behavior.

### Fixed

- Preserved JSON and JSONB input types through `->` and `#>` extraction, including comparisons on empty tables, bound parameters and generated columns. Text extraction with `->>` and `#>>` continues to return text, and JSON equality remains rejected.
- Distinguished present JSON null from missing keys and SQL NULL, preserved text object-key versus integer array-index overloads, and decoded path operands as PostgreSQL text arrays, including quoted keys and NULL path elements. SQL rendering retains all four extraction operators and their result types.

## [0.3.7] - 2026-09-18

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.3.7/docs/manual/reference/10-upgrading.md) for package updates, concurrent writer coordination and encrypted notification sidecar requirements.

### Fixed

- Prevented independent sessions and processes from assigning the same generated physical document identity and silently overwriting successful inserts with distinct TEXT or composite primary keys. Reserved candidates and committed-state rechecks preserve VALUES and INSERT ... SELECT rows through RETURNING, multi-row statements, fixed snapshots, rollback and database reopen.
- Encrypted cross-process notification channels, payloads and registry state with the database credential for encrypted SQLite and compressed-encrypted providers. Pooled registry connections preserve encryption and concurrent initialization; incompatible plaintext or differently keyed sidecars fail without replacing their history.
- Updated the Node.js build tool's `js-yaml` dependency to address unbounded CPU use while processing empty merge sources.

## [0.3.6] - 2026-09-15

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.3.6/docs/manual/reference/10-upgrading.md) for package updates and operator-tree optimizer compatibility.

### Fixed

- Preserved vector-threshold intersection scores, document support, and invalid-threshold errors by removing the operator-tree threshold merge. Identical and nearby query vectors retain their separate score contributions, including inside nested operators.

### Deprecated

- Deprecated `uqa_planner::TreeOptimizerConfig::enable_merge_vector_thresholds`. The field remains source-compatible but is ignored for either value; vector-threshold predicates always preserve their separate score and validation semantics.

## [0.3.5] - 2026-09-15

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.3.5/docs/manual/reference/10-upgrading.md) for Japanese analysis, package features and Rust analyzer configuration changes.

### Added

- Added native Lucene 10.5.1 Kuromoji analysis with NORMAL/SEARCH/EXTENDED tokenization, N-best paths, Japanese user dictionaries, six morphology attributes, base-form/POS/stopword/reading/number filters, small-kana conversion, completion and independent normalization. The protected `kuromoji` and `kuromoji_completion` analyzers are available through SQL and all bindings without a JVM or runtime dictionary download.
- Added the independent `uqa-kuromoji-data` package with the complete pinned Japanese dictionary and upstream notices. Rust applications select `nori` and `kuromoji` independently; the CLI and official Python, Node.js and Browser WASM distributions include both languages by default.
- Added dictionary-independent CJK width and Japanese iteration-mark character filters with corrected source offsets, memory limits and cancellation. Immutable Japanese revisions preserve diagnostics, phrase graphs, highlighting and independent index/search bindings through transactions, sibling sessions, backups and reopen.

### Changed

- Shared dictionary codecs, resources, Unicode profiles, bounded lattice traversal, numeric composition and source-coordinate ownership between Nori and Kuromoji in `uqa-analysis`, preserving Korean dictionary bytes and retained descriptor identities.
- Added optional explicit normalization to Rust `Analyzer` values and typed language profile selection to `SimpleLowercaseConfig`. Existing Rust struct literals need the changes described in the upgrade guide; existing generic/Nori serialized configurations and stored revisions remain compatible.

### Fixed

- Updated `rustls` to 0.23.45 and `rustls-webpki` to 0.103.15 for [RUSTSEC-2026-0285](https://rustsec.org/advisories/RUSTSEC-2026-0285.html), which corrects TLS 1.3 handshake encryption-level validation.
- Restored declared text argument inference for parameterized analyzer table functions, including `INSERT ... SELECT analysis FROM analyze_text($1, $2)`.
- Verified release-file digests across artifact transfers before registry publication and complete dictionary/notice inventories in native and WASM packages, including split WASM data segments.

## [0.3.0] - 2026-09-14

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.3.0/docs/manual/reference/10-upgrading.md) for Rust API and SQLite provider changes, feature selection, and persistent analyzer/index migration.

### Added

- Added native Korean Nori analysis with the embedded dictionary, user-rule compilation, decompound modes, morphological attributes, POS and reading filters, simple lowercase normalization, and optional exact-decimal Korean number composition. Rust exposes the optional `nori` feature; official Python, Node.js, and browser WASM packages include the dictionary and upstream notices without a JVM runtime dependency.
- Added lossless token graphs, canonical term keys, original source offsets, and independent normalization lengths across memory, SQLite, and redb indexes. Quoted full-text phrases follow connected graph paths; analyzer-aware highlighting renders matches at original source spans. SQLite schema 48 and legacy key-value positional indexes rebuild from original documents under restored analyzer revisions in the initial catalog transaction.
- Added rich token inspection and normalization across SQL and language bindings, with explicit resource limits and cancellation through analysis, graph matching, highlighting, and result materialization.
- Persisted exact named analyzer descriptors and independent index/search bindings, including resolved synonym files, owner validation, transactional source migration, and restoration across sessions and reopen.

- Added a versioned pre-commit hook that validates staged crate dependencies and transitive ownership boundaries, with the same policy enforced in CI.

- Added cost-based custom/generic prepared-plan selection and `plan_cache_mode`, with typed parameter specialization, five initial custom plans, planning-cost-aware reuse, and per-session usage counters.
- Added ordered prepared-parameter inference, preparation-time schema and expression validation, fixed result-descriptor checks during replanning, and session-local `pg_prepared_statements` metadata retaining the original SQL text.
- Added an unpublished PostgreSQL TCP server crate with independent authenticated-role sessions, explicit trust policy, Simple Query results, cancellation, notifications, and protocol 3.0/3.2 negotiation.
- Added data-modifying CTEs for INSERT, UPDATE, DELETE, and MERGE, with typed RETURNING results, statement snapshot sharing, and execution of unreferenced commands. PostgreSQL 18 differential fixtures cover command results, state changes, and diagnostics on memory and SQLite engines.
- Added `Engine::sql_simple_query` for ordered per-statement results and `SQLResult::command_tag` for PostgreSQL command completion. Complete-message parsing, implicit transaction segments, deferred commit errors, and callback failures preserve the transaction's actual outcome.
- Added domain declarations with defaults, named CHECK and NOT NULL constraints, nested domains, domain arrays, catalog identities, transactional rollback, and SQLite persistence. PostgreSQL differential cases verify conversion errors, assignment versus explicit-cast behavior, preservation of already typed values, and constraint-function effects.

### Fixed

- Preserved copy-on-write memory index snapshots and durable analyzer/occurrence state through transaction rollback, savepoints, concurrent sessions, backups, and reopen. Analysis and retrieval failures release their retained allowance and publish no partial index replacement.
- Preserved both analyzer revisions before rewriting documents during a column rename, preventing existing rows from being reindexed with the table default. Dropping the last explicit GIN analyzer owner now rebuilds with the default when another GIN retains the field.

- Moved Cypher default-label requirement analysis and diagnostics from Engine into graph, preserving catalog reads, vertex-before-edge errors, and the existing graph transaction boundaries.
- Move pure scored-input and persisted-relation-reference tests to their implementation crates, consolidate Engine state tests under one unit-test tree, and move public model-training scenarios to the existing integration harness; remove obsolete test-only source directories and the event type reexport module.
- Removed the planner dependency on the graph runtime by moving the shared RPQ AST, parser, and seven original parser tests into Core. Graph retains the same public syntax exports, and the commit hook forbids reintroducing the dependency.
- Moved creation-namespace selection, schema creation privileges, and index-target visibility out of Engine. Table, CTAS, view, sequence, domain, routine, foreign-table, index, and key-constraint consumers share native namespace inputs while preserving live guards, deferred writer retry, and error order.
- Moved table-to-training-data conversion and JSON/table training orchestration into execution, removed whole-training Engine callbacks, and relocated the original pure label and IVF-catalog validation tests to their owning crates. Engine retains generated-column reads and model persistence transactions.
- Implemented `CREATE SCHEMA AUTHORIZATION` with named and session-role owners, omitted schema names, PostgreSQL authorization and duplicate-schema checks, and durable transaction behavior. Schema owner transfer now checks database `CREATE` on the invoking role.
- Moved ordinary-table DROP dependency checks, inheritance/partition targets, and CASCADE scheduling into SQL and execution, retaining table generations, guard lifetimes, original transaction boundaries, and physical publication order.
- Moved sequence value diagnostics into SQL and value resolution, cache consumption, reservation, and publication scheduling into execution, retaining actual Engine session guards, transaction history, and physical session ownership.
- Moved initial-open sequence migrations, durable-row validation, and temporary-preserving restoration into execution, retaining allocator behavior, serialized metadata, read guards, and ordered registry publication.
- Moved sequence DROP execution into native dependency consumers and removed Engine command callbacks, retaining owner preflight, recursive cascade order, rollback, and stable-identity cache cleanup.
- Moved sequence expression and owner-dependency analysis out of Engine, preserving actual metadata guard lifetimes and ordered CHECK, default, generated-column, and provenance removal.
- Moved legacy sequence-owner inference to SQL and initial-open migration, loaded-owner validation, and attachment publication to execution. Stable owner identities now live in Core with existing storage imports and serialized fields preserved.
- Moved table-owner transfer into native execution, preserving sequence-before-table persistence, complete schema capture, ACL rewrites, rollback, and retained table generations. Removed Engine’s table-security implementation and whole-command owner callback.
- Moved table and foreign-table access checks, maintenance authorization, and foreign security persistence into native execution; view access rules now live in SQL while Engine retains actual catalog guards and table generations.

- Opened compressed SQLite lock sidecars with read-only access for read-only connections, preserving cross-process lock coordination without requiring write permissions or creating lock paths.
- Moved SQL models, static schemas, type and routine analysis, prepared parameter inference, catalog definitions, and query binding into `uqa-sql`, with narrow engine adapters and execution-owned row buffers. Low-level physical schema operations now use `uqa_execution::RowSchemaExecution`.

- Preserved `SET LOCAL` and `SET ... DEFAULT` through compilation and execution. Local values restore at transaction completion and follow savepoint rollback; default assignments retain the PostgreSQL SET command tag.
- Corrected rare-value selectivity using the probability left after common values and NULLs, without overriding known frequencies with an entropy floor. Domain parameters retain their identities and integer widths in custom and generic plans, and domain errors use catalog-visible type names.
- Released unwritten compressed SQLite readers before waiting for writer ownership or snapshot publication. Automatic statistics publication no longer deadlocks an application COMMIT, and catalog writer fences retain savepoint behavior while refreshing committed data.
- Removed unused rewrite-rule inputs before constant planning and preserved PostgreSQL completion counts from the last unconditional INSTEAD action of the original command kind. Rule RETURNING errors retain separate primary and hint fields over TCP.
- Preserved declared empty SQL schemas through column deletion, rollback, catalog refresh, and reopen while deferring native document and table-function fields until their runtime descriptors are available.
- Propagated immutable constant-expression errors from planning with their original SQLSTATEs and declared result types. Semantic analysis precedes folding, prepared arguments bind before body planning, and zero-parameter SQL EXECUTE ignores supplied argument expressions. Runtime COALESCE stops after its first non-NULL value; stored views and routines retain logical definitions until execution.
- Deferred prepared-body optimization until execution and resolved binary operators through PostgreSQL catalog signatures. Invalid typed NULL casts and operator combinations fail during preparation; quoted `"char"` retains its internal single-byte type identity.
- Fixed stored SQL-standard routine source aliases shifting or invalidating catalog refresh after an unread column is deleted. Table input columns, nested join aliases, and expanded projections retain their creation-time shape through added columns, old-name reuse, renames, rollback, refresh, and reopen. Sequence regclass constants in generated columns bind the original object, and sequence cascades remove dependent readers while preserving unrelated routines and aliases; legacy definitions migrate during initial open.
- Fixed column renames leaving SQL-standard function and procedure bodies bound to old column names and breaking subsequent SQLite catalog refresh. Renames now retain query and DML bindings, aliases, CTE and result names, unrelated parameters, and exact column identity after old-name reuse, including rollback, sibling-engine refresh, and reopen. Missing and duplicate rename targets report PostgreSQL column SQLSTATEs.
- Fixed column deletion ignoring SQL-standard routine dependencies and breaking SQLite catalog refresh. RESTRICT protects stored readers and CASCADE follows generated columns, views, owned sequences, routines, and domains while retaining unrelated rows and routines. Stored MERGE write-only targets keep their column identity after deletion, skip retired writes and their evaluation, retain expression and non-DEFAULT domain coercion dependencies, and never retarget recreated names; rollback, shared-catalog refresh, legacy definition migration, and reopen are covered.
- Fixed relation deletion leaving SQL-standard routines bound to removed tables, views, or sequences, including function/view cycles and dependencies reached through domains or generated columns. Cascades preserve unrelated objects and late-bound bodies; constant regclass references, typed routine arguments, and defaults retain exact relation identity through rename and reopen without treating integer OID conversions as stored dependencies. Fixed stored join-plan restoration reentering the transaction lock during rollback and preserved bound routine result types when converting regclass values to text.
- Implemented DROP DOMAIN with owner and schema-owner authorization, RESTRICT, multi-target atomicity, and cascades through derived domains, columns, indexes, views, and SQL-standard query and DML routines. Added schema ownership transfer with ACL preservation, excluded inaccessible namespaces from current schema/type lookup, and accepted domain casts in stored generated expressions. Domain deletion preserves unrelated data and participates in rollback, catalog refresh, and reopen.
- Implemented ordinary schema deletion with owner checks, PostgreSQL RESTRICT and missing-schema errors, atomic multi-target CASCADE, and dependencies across tables, views, sequences, routines, and domains. Cascades preserve unrelated columns and referencing tables; dropped public schemas stay absent after reopening. Zero-column tables accept DEFAULT VALUES, and INSERT validates RETURNING references and width errors.

- Preserved SQL current date/time expression types, precision, labels, and built-in identity. Statement and transaction clocks now remain stable through nested execution, Simple Query batches, savepoints, and rollback; `transaction_timestamp()` is available, and one-argument `age` subtracts its argument from the transaction's midnight in the correct direction. A 90-case PostgreSQL 18.4 fixture verifies result descriptors and clock relationships on memory, SQLite, and forced-spill execution.
- Corrected REAL input rounding, arithmetic, mixed numeric promotion, character output, and SUM accumulation across grouped, ordered, window, and spilled execution. Shared floating conversion and arithmetic now report PostgreSQL overflow, underflow, invalid-input, and division diagnostics while retaining NaN, infinity, subnormals, and signed zero. Storage predicates preserve declared column types, and cast projection labels retain their PostgreSQL names. A 133-case PostgreSQL 18.4 fixture verifies memory, SQLite, and forced-spill execution.
- Preserved SQL PREPARE parameter declarations through compilation and execution, including typed NULLs, assignment conversions, domain arrays, exact argument errors, and constant validation before volatile argument effects. Prepared definitions survive transaction and savepoint rollback; DISCARD PLANS invalidates plans without removing definitions. Corrected transactional DISCARD variants, nontransactional sequence-state discard, and domain-array regtype output.
- Connected the native PL/pgSQL parser to an immutable engine catalog snapshot so user-defined scalar declarations retain their initial values and declaration constraints. Updated the pinned PostgreSQL 18 parser chain with catalog type callbacks, resolved datum OIDs, and structured type-name preservation; quoted domains, domain arrays, and information-schema domains keep their identity in stored routines and anonymous blocks.
- Preserved declared types when binding PL/pgSQL variables and record fields, applied domain constraints at field assignment, and validated trigger return records by position without repeating domain checks. Domain and domain-array catalog rows retain their creating role as owner. Implicit domain coercions in routine parameters, local variables, and returns include constraint-function effects when selecting the statement transaction mode.
- Preserved time and timestamp precision and interval field restrictions through casts, assignments, arrays, function-source declarations, result descriptors, catalog metadata, and SQLite reopen. Rounding retains end-of-day time values and PostgreSQL's signed timestamp behavior; CASE result modifiers follow surviving constant branches without imposing declaration limits during common-type coercion.
- Corrected compressed SQLite writer reservations so existing and new readers remain available until a writer requests exclusive access; pending writers block new readers, and other processes can detect live rollback-journal reservations. This prevents spurious writer-promotion failures during concurrent background statistics and VACUUM FULL.
- Preserved MERGE CTE scope in automatic-view rewrites, privilege analysis, and stored SQL routines; ran statement-level BEFORE triggers before source evaluation while retaining the original statement snapshot. Invalid MERGE expressions are rejected before trigger effects.
- Kept quoted rewrite-rule column names case-sensitive and returned unqualified output labels for schema-qualified function calls.
- Matched PostgreSQL duplicate-key and foreign-key diagnostics, including schema-qualified and temporary relations, and preserved inline foreign-key deferrability when compiling column constraints.
- Updated bound SQL-standard routine bodies when a referenced relation is renamed, preserving execution, exact routine dependencies, and SQLite reopen behavior for data-modifying CTEs.

### Changed

- Low-level Rust lexical query terms now use `TokenTermKey`; existing string constructors remain available. Native lexical scoring belongs to `uqa-scoring`, and analysis, storage, planning, and execution retain their owning crate interfaces.
- Operator-tree planning accepts immutable index candidates and no longer retains storage index managers; low-level Rust callers migrate from `with_index_manager` to `with_index_candidates`.

- Moved concrete SQLite catalogs, connections, indexes, transactions, compressed storage, and graph persistence into `uqa-storage-sqlite`. Rust imports of `uqa_storage::SQLite*`, `uqa_storage::sqlite::*`, and `uqa_graph::SQLiteGraphStore` now use `uqa_storage_sqlite`; shared storage errors preserve the typed provider error through `StorageBackendError::Backend`. Database formats and engine SQL behavior are unchanged.
- Made `IndexManager::new()` independent of SQLite and moved block-max SQLite persistence to the provider's `SQLiteBlockMaxPersistence` extension trait. Provider conformance tests and SQLite persistence benchmarks also belong to the provider crate; the commit hook prevents common storage and graph crates from regaining provider dependencies in any dependency kind.
- `ScalarExpr::TypedLiteral` retains optional resolved type and parameter-origin metadata; `Statement::SetVariable` and `CommandPlan::SetVariable` retain local and default flags. Older serialized plans remain readable.
- Added structured `SQLError::Diagnostic` fields and persisted `TableConstraintSet::columns_declared` metadata for declared SQL schemas.
- Unified optimizer APIs now return `OptimizerResult` with `OptimizerError::Expression` and `OptimizerError::JoinGraph`, preserving the distinction between SQL expression failures and join-graph failures.
- Rust `Statement::Prepare` and `CommandPlan::Prepare` now retain `parameter_types`; existing serialized declarations without this field remain readable.
- `REGTYPE` values, including `pg_typeof`, now retain catalog OIDs in the integer carrier so comparisons and catalog lookups use type identity. Cast to text or use `sql::format_postgres_text` for the visible type name. `SQLResult::kind` distinguishes row descriptors from commands, including zero-column queries.
- Rust ASTs and plans now expose the bodies of common table expressions, including data-modifying statements. Match the query or command variant when traversing WITH definitions. The SELECT-only serialized `query` representation remains readable in existing catalogs.

## [0.2.3] - 2026-09-09

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.2.3/docs/manual/reference/10-upgrading.md) for Rust graph API changes, custom storage requirements, automatic statistics, and persistent catalog migration.

### Fixed

- Rejected excessively nested Cypher expressions and deep operator chains with parse errors before parser recursion or expression-tree cleanup can exhaust the stack. Wide lists and independent expressions retain their existing behavior.
- Removed the complete resident graph and reachability-index replicas from persistent engines. Startup, new sessions, catalog refresh, and graph handle cloning now retain only metadata and session-bound storage handles; point, label, and adjacency reads use indexed durable records. Graph mutations use storage checkpoints, fixed transactions combine physical snapshots with changed identities, and cursors preserve their declaration-time graph view without hydrating a complete graph in RAM. SQLite catalog version 46 adds durable path-index data and invalidation; legacy key-value graph access indexes migrate atomically at initial open.
- Bounded sampled statistics by value size as well as row count. Oversized text and binary values no longer become full-payload histogram or MCV copies; non-null counts remain represented in distinctness estimates, row and NULL counts are preserved, and legacy oversized statistics are bounded during reopen and automatically replaced without requiring another write.
- Reused unchanged SQLite table definitions, physical handles, and decoded statistics across data-only and automatic-statistics commits. Transactional, per-table cache revisions preserve snapshot and rollback visibility, refresh only changed dependencies, and share decoded committed statistics across independent sessions without a database-wide load lock. SQLite catalog version 44 installs durable invalidation tracking atomically.
- Preserved staged document-ID reservations when deferred transaction snapshots refresh for key-lock rechecks or writer promotion after a concurrent statistics or catalog commit, preventing INSERT/COPY from reusing IDs and overwriting earlier rows in the same statement or transaction.
- Replaced synchronous full-table statistics collection during persistent query planning with automatic database-level background maintenance. Committed-change thresholds and dirty-age scheduling use durable counters, preserve existing estimates during refresh, survive restart, and respect rollback. Bounded projected samples avoid unrelated BLOB payloads; explicit full refresh persists through the ANALYZE transaction path and histogram construction avoids redundant payload copies.
- Shared immutable catalog registries and table definitions across statement snapshots and new sessions from a stable committed parent, while retaining independent physical storage handles, copy-on-write mutations, transaction isolation, and temporary-object visibility.
- Pinned external catalog refresh to one read snapshot so concurrent commits cannot mix catalog generations or deadlock recursive rule/trigger validation during reopen.

### Changed

- Rust graph callbacks now receive `GraphStoreHandle`, and `GraphStore` reads return owned, fallible results. Custom graph stores implement paged identity access, edge memberships, and atomic mutation checkpoints; custom catalogs implement direct graph access and durable path-index data. See the [graph API upgrade notes](https://github.com/cognica-io/uqa-engine/blob/v0.2.3/docs/manual/reference/10-upgrading.md#rust-graph-api-and-custom-catalogs) before updating an embedded application or storage provider.

## [0.2.2] - 2026-09-06

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.2.2/docs/manual/reference/10-upgrading.md) for package updates, SQL constraint behavior, Rust AST changes, and CHECK catalog migration.

### Added

- Added a checksum-pinned inventory and official-driver harness for all 354 PostgreSQL 18.4 core and isolation tests, complete ownership accounting, strict result and provenance checks, and the full PostgreSQL reference run in pre-merge CI. UQA execution of this corpus remains part of the compatibility work.

### Fixed

- Fixed recursive `ALTER TABLE` authorization before merging existing child columns and constraints, with PostgreSQL inheritance-edge traversal, unchanged-definition boundaries, and failure-atomic rollback.
- Preserved PostgreSQL 18 NO INHERIT metadata for `ONLY SET NOT NULL` on ordinary inheritance parents, rejected forbidden recursive and partition-parent changes with matching SQLSTATEs, retained local NOT NULL metadata when merging nullable inherited columns, projected NOT NULL inheritance counts from direct parent constraints, and preserved constraint identity, row validation, rollback, and durable reopen behavior.
- Recorded NOT NULL local origin independently from inheritance counts, preserving local declarations and inherited names through recursive changes, parent removal, partition attachment and detachment, validation, rollback, and reopen; prevented NO INHERIT constraints from being copied to new descendants.
- Merged equivalent inherited and local CHECK constraints, retained their independent local origin and direct-parent counts, and excluded NO INHERIT checks from descendants. Recursive additions, validation, removal, and renaming now follow PostgreSQL inheritance boundaries, preserve constraint identity, and roll back atomically; adding a column propagates its CHECK independently from existing child-column merges.

### Changed

- Added `ColumnDef.not_null_is_local` to the public Rust SQL AST. Applications constructing column definitions directly must initialize the field; older serialized definitions retain the previous local-origin projection without a NOT NULL metadata migration.
- Added `ColumnDef.check_is_local`, `ColumnDef.check_object_id`, `TableCheck.is_local`, and `TableCheck.object_id` to the Rust SQL AST. Initial catalog open assigns missing CHECK identities; legacy definitions retain their previous local-origin projection because their declaration history was not stored.
- The generated README files for `uqa`, `uqa-engine`, `uqa-client`, `uqa-api`, and `uqa-cli` link to `main` for development versions and the exact version tag for releases.

## [0.2.1] - 2026-09-06

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.2.1/docs/manual/reference/10-upgrading.md) for package updates and the Python CLI fix.

### Fixed

- Fixed the Python-installed `usql` entry point so interactive startup and SQL script execution use Python's command-line arguments instead of treating the console launcher or interpreter options as SQL input.

## [0.2.0] - 2026-09-05

See the [upgrade guide](https://github.com/cognica-io/uqa-engine/blob/v0.2.0/docs/manual/reference/10-upgrading.md) for package versions, custom Rust storage API changes, and persistent database migration.

### Added

- Added cross-relation operator joins for text, vector, graph, hybrid, and cross-paradigm retrieval, with equivalent executed examples in Rust, Python, Node.js, and Browser WASM.
- Added PostgreSQL 18 ordinary-table ownership and relation ACLs, database and schema privilege inquiry and enforcement, creation and temporary-object authorization, and schema-qualified index identities.
- Expanded PL/pgSQL with array `FOREACH`, query and cursor `FOR` loops, assertions, dynamic cursor opening and movement, and result cursors for DML, `CALL`, and `MERGE`; aligned scroll-cursor volatile evaluation, first-fetch command execution, and `UNION ALL` traversal with PostgreSQL 18.
- Added bounded notification queue accounting, PostgreSQL `void` results for `pg_notify`, and committed notification delivery between native processes opening the same file-backed database, including polling, waiting, listener cursors, and process-liveness cleanup.
- Added PostgreSQL view definition reconstruction with `pg_get_viewdef`, stable relation and row-type identities across view and foreign-table renames, standalone unique-index enforcement, and index definition reconstruction with `pg_get_indexdef`.
- Made the Node.js `HttpEngine`, streaming reader, and SQL parameter helpers independent of native addons, with a pure JavaScript HTTP implementation, lazy embedded-engine loading, a dedicated `/http` package entry point, exact int64 and binary conversion, bounded CLI lookup and responses, stream cancellation, and offline package-installation tests on Node.js 16 and newer.
- Implemented immutable scalar B-tree expression keys with typed binding, composite unique enforcement, partial and expression `ON CONFLICT` inference through aliases and views, atomic build and mutation behavior, routine and column dependencies, creation-time index attribute names and types, `pg_get_indexdef` and `pg_index` expression metadata, and durable SQLite, SQLite key-value, and redb postings with rollback recovery. Added PostgreSQL `format_type(oid, integer)` for represented catalog types and checked-in PostgreSQL 18.4 oracle coverage.
- Extended PostgreSQL 18 routine dependency ownership to user-routine calls in trigger `WHEN` conditions, including exact overload binding at trigger publication, replacement dependency updates, routine rename and old-name recreation isolation, RESTRICT, trigger-granular CASCADE that retains the relation and trigger execution function, transactional initial-open migration, validation-only reloads, durable reopen, and checked-in PostgreSQL 18.4 oracle evidence.
- Extended PostgreSQL 18 routine dependency ownership to column defaults and column- or table-level CHECK constraints, including exact overload binding at every schema publication boundary, routine rename and old-name recreation isolation, RESTRICT, expression-granular CASCADE that retains the table and column, atomic dependency replacement, transactional initial-open migration, validation-only reloads, durable reopen, and checked-in PostgreSQL 18.4 oracle evidence.
- Extended PostgreSQL 18 routine dependency ownership to SQL-standard `INSERT`, `UPDATE`, `DELETE`, and `MERGE` bodies and parameter defaults across SQL-standard, SQL string, and PL/pgSQL body forms, including creation-path binding, exact rename and old-name recreation isolation, atomic dependency replacement, transitive RESTRICT and CASCADE, transactional initial-open migration, validation-only reloads, two-stage routine and stored-view restoration, durable reopen, and a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 `ALTER FUNCTION`, `ALTER PROCEDURE`, and `ALTER ROUTINE ... RENAME TO` with persistent routine object identities, stable `pg_proc` OIDs and information-schema specific names, exact overload and kind selection, transaction rollback, bound-dependent rewrites for SQL-standard bodies, scalar and table-function views, generated columns, rules, and triggers, dynamic SQL string and PL/pgSQL body behavior, old-name recreation isolation, transactional initial catalog migration, validation-only reloads, durable reopen coverage, and a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 `LISTEN`, `UNLISTEN`, and `NOTIFY` with transactional subscriptions, commit-delayed delivery, rollback and savepoint behavior, transaction-wide duplicate collapse, read-only and `DISCARD ALL` semantics, same-process session and durable-database coordination, payload limits, a public notification drain API, and durable unconditional rewrite-rule `NOTIFY` actions with zero-row and multi-row statement cardinality, exact conditional-rule errors, and a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 scalar `OLD` and `NEW` rewrite-rule whole-row composites and creation-bound action-target `RETURNING` stars, including live event-row shape, catalog-backed local-name shadowing, command-specific event and action image namespaces, set-oriented execution, system-attribute visibility, rename and drop dependencies, durable reopen, and a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 rewrite-rule action `RETURNING` event-row namespaces and creation-time `OLD.*`/`NEW.*` expansion, including action-image alias precedence, exact namespace errors, set-oriented cardinality, rename and drop dependencies, durable reopen, added-column row-width failure atomicity, and a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 creation-time rewrite-rule action-row expansion for `OLD.*` and `NEW.*` in multi-row `VALUES` actions, `SELECT` target lists, and `ROW` constructors, including declaration order, event-side validation, nested alias shadowing, query-scope restrictions, added-column stability, rename and drop dependencies, durable reopen, and a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 rewrite-rule condition subqueries with constant, correlated, scalar, `IN`, external-relation, local-shadowing, and correlated-CTE forms across INSERT, UPDATE, and DELETE OLD/NEW rows; creation-time bound relations and routines; INSERT action-time state; rule-owner relation and invoker routine privileges; scalar-cardinality atomicity; exact event-column projection, rename, dependency, reopen, and valid `pg_get_ruledef` SQL; and a checked-in PostgreSQL 18.4 oracle.
- Verified PostgreSQL 18 rewrite-rule privilege subjects for user-defined function calls in conditions and actions, `nextval`, `currval`, `lastval`, `setval`, action-target sequence defaults, and direct sequence relation scans, including owner transfer and failure atomicity, with a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 foreign-table trigger definitions with ordinary row and statement forms, exact unsupported constraint, transition, and INSTEAD OF boundaries, target and function privileges, owner-derived ALTER and DROP authority, `ALTER FOREIGN TABLE` enable modes, `pg_trigger`, `relhastriggers`, function and relation dependency cleanup, and transaction, rollback, cross-engine refresh, and durable-reopen coverage, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 table and view trigger authorization with target `TRIGGER` checks before function lookup, trigger-function `EXECUTE` checks before return-type and duplicate-name validation, inherited-owner lifecycle authority, relation-owner-derived DROP and ALTER checks, missing-trigger `IF EXISTS` behavior, creation-time-only function authorization, and transaction, ownership-transfer, cross-engine, and durable-reopen coverage, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 standalone-index ownership by deriving every index owner from its table, requiring inherited table ownership before schema `CREATE` and definition checks, permitting the table owner or containing-schema owner to `DROP INDEX`, preflighting every multi-target drop, and preserving owner changes through transaction rollback, cross-engine refresh, and durable reopen, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 foreign-table relation and column ACLs with NULL defaults, all eight table-shaped privileges, `PUBLIC`, independent rooted grant-option paths, dependent `RESTRICT` and `CASCADE`, implicit owner rights, role dependencies, owner-transfer rewriting, `ALL TABLES IN SCHEMA`, name/OID privilege inquiry, exact direct, joined, definer-view, and security-invoker SELECT enforcement, `pg_class.relacl`, `pg_attribute.attacl`, information-schema visibility and read-only metadata, transaction, savepoint, cross-engine refresh, explicit SQLite and key-value migration, corruption rejection, and durable reopen behavior, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 foreign-table role ownership with creating-role defaults, inherited owner authority, owner-or-containing-schema-owner DROP, direct and historical `OWNER TO` spellings, target-role SET and schema-CREATE checks with superuser bypass, target foreign-server privilege independence, dependent-role protection, dependent-view `RESTRICT` and recursive `CASCADE`, `pg_class.relowner`, read-only rejection, transaction and savepoint rollback, cross-engine refresh, explicit SQLite and key-value migration, invalid-owner rejection, and durable reopen, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 regular-view and materialized-view relation and column ACLs with NULL defaults, all table-shaped privileges, `PUBLIC`, membership-aware rooted grant-option paths, dependent revoke, implicit owner rights, role dependencies, owner-transfer rewriting, replacement preservation, `ALL TABLES IN SCHEMA`, exact query and DML enforcement through nested automatic and trigger paths, regular-view definer and `security_invoker` privilege subjects, delegated materialized-view `MAINTAIN` with owner-context refresh, all name/OID `has_table_privilege` and `has_column_privilege` forms, `pg_class.relacl`, `pg_attribute.attacl`, information-schema visibility, transaction, savepoint, temporary, cross-engine, SQLite and key-value migration, corruption rejection, and durable reopen behavior, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 regular-view and materialized-view role ownership with creating-role defaults, inherited owner authority for ALTER, replacement, refresh, and direct DROP, containing-schema owner DROP authority, SET-authorized `OWNER TO` with target-schema `CREATE` enforcement and superuser bypass, dependent-role protection, exact `pg_class`, `pg_views`, and `pg_matviews` projection, transaction and savepoint rollback, temporary lifecycle, cross-engine refresh, durable catalog migration and reopen, and stable relation identity, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 ordinary-table column `SELECT`, `INSERT`, `UPDATE`, and `REFERENCES` ACLs with durable NULL and empty `attacl` state, independent grant-option paths and dependent revoke, exact query and DML column lineage including correlated and joined sources and system columns, `COPY`, foreign keys, `MERGE`, column rename and drop, owner transfer and role dependencies, all twelve `has_column_privilege` overloads including sequence and attnum behavior, `information_schema.columns`, `column_privileges`, and `role_column_grants`, transaction and savepoint rollback, cross-engine refresh, SQLite and key-value migration, and durable reopen, verified by a checked-in PostgreSQL 18.4 oracle.
- Implemented PostgreSQL 18 sequence `USAGE`, `SELECT`, and `UPDATE` ACLs with historical `ON TABLE` and `ALL SEQUENCES IN SCHEMA` targets, `PUBLIC`, grant options, membership-aware independent grantor paths, dependency-aware `RESTRICT` and `CASCADE`, owner self-revocation and transfer rewriting, value-function enforcement, all six name/OID `has_sequence_privilege` overloads, `pg_class.relacl`, role dependencies, read-only and resolution precedence, transaction and savepoint rollback, temporary lifecycle, durable catalog migration, cross-engine refresh, and reopen behavior, verified against PostgreSQL 18.4.
- Implemented PostgreSQL 18 sequence role ownership with creating-role defaults, membership-aware ALTER and DROP checks, SET-authorized direct and historical `OWNER TO`, dependent-role protection, serial and identity transfer rejection, `pg_class.relowner` and `pg_sequences.sequenceowner`, stable relation identity and definition state, transaction and savepoint rollback, temporary lifecycle, durable catalog migration, and reopen behavior, verified against PostgreSQL 18.4.
- Implemented PostgreSQL 18 `ALTER SEQUENCE ... RENAME TO` and `ALTER SEQUENCE ... SET SCHEMA`, including historical `ALTER TABLE` spellings, stable `regclass` and `pg_class` OIDs, preserved current- and sibling-session cache blocks, `currval`, and `lastval`, rewritten column-default and stored-view dependencies, serial and identity ownership metadata, exact temporary, collision, relation-kind, missing-schema, owned-sequence, and read-only errors, transaction and savepoint rollback, durable reopen, and numeric `regclass` calls, verified by the 275-case transaction-state oracle and a two-session PostgreSQL 18.4 transcript.
- Implemented PostgreSQL 18 `ALTER SEQUENCE ... SET LOGGED|UNLOGGED`, including the historical `ALTER TABLE` spelling for sequence targets, with exact no-op and changed cache behavior, serial and identity ownership, temporary and relation-kind errors, read-only precedence, transaction and savepoint rollback, durable reopen, cross-session invalidation, and `pg_class.relpersistence`, verified by the 252-case transaction-state oracle and a two-session PostgreSQL 18.4 transcript.
- Implemented hard text-to-`regnamespace` casts with catalog OID identity, direct comparison to OID catalog columns, catalog-aware output, and PostgreSQL 18 missing-schema, malformed-name, malformed-OID, and overflow SQLSTATEs.
- Implemented PostgreSQL 18 sequence `OWNED BY table.column` and `OWNED BY NONE` with stable table and column identities, serial automatic and identity internal dependencies, owner rename and drop lifecycle, transitive `RESTRICT` and `CASCADE`, `TRUNCATE` restart behavior, transaction and savepoint rollback, durable catalog migration, and `pg_get_serial_sequence`, verified by the 233-case transaction-state oracle.
- Implemented PostgreSQL 18 sequence `CACHE` for `CREATE SEQUENCE` and `ALTER SEQUENCE` with bounded durable reservations, session-local consumption and abandonment, definition-change and caller-`setval` invalidation, read-only and rollback behavior, persistent catalog migration, and `pg_sequences` metadata, verified by the 196-case transaction-state oracle.
- Implemented PostgreSQL 18 sequence `AS smallint|integer|bigint`, direction-sensitive default and explicit minimum and maximum bounds, `CYCLE` and `NO CYCLE`, bound exhaustion, matching `ALTER SEQUENCE`, durable catalog migration, and definition-owned transaction and savepoint rollback while preserving session `currval` and `lastval`, verified by the 188-case transaction-state oracle.
- Implemented PostgreSQL 18 SQL `DROP SEQUENCE` with multi-target atomic validation, `IF EXISTS`, exact relation-kind and dependency errors, `RESTRICT` and `CASCADE` for column defaults and recursive view dependencies, serial ownership direction, transactional and savepoint rollback, read-only rejection, durable reopen, and session-state identity, verified by the 166-case transaction-state oracle.
- Implemented PostgreSQL 18 `lastval()` with exact session selection, `setval` interaction, rollback and exception persistence, `DISCARD SEQUENCES`, durable sequence-lifecycle identity, `pg_proc` metadata, and simple-query transaction behavior, verified by the 149-case transaction-state oracle.
- Implemented PostgreSQL 18 three-argument `setval(regclass, bigint, boolean)` with exact called-state, `currval`, strict NULL, default-bound, relation-kind, read-only transaction, failed-statement, PL/pgSQL exception, rollback, savepoint, persistent reopen, `pg_sequences`, and function-signature behavior, verified by the 139-case transaction-state oracle.
- Implemented PostgreSQL 18 PL/pgSQL `COMMIT` and `ROLLBACK` with `AND CHAIN` and `AND NO CHAIN` for standalone procedures and anonymous blocks, including direct nested invocation, fresh transaction segments, retained local variables and chained characteristics, exact atomic-context errors, query-loop holdability, command-loop rejection, cursor cleanup, durable reopen behavior, and a 114-case stateful oracle.
- Verified PostgreSQL 18 `RETURNING` current, `OLD`, and `NEW` row images across ordinary and partitioned `INSERT`, `UPDATE`, `DELETE`, `ON CONFLICT`, and every `MERGE` mutation action, including BEFORE-trigger mutation and suppression, immutable original old images, non-retroactive AFTER-trigger writes, generated values, cross-leaf movement, and physical `tableoid` identities in the live stateful oracle.
- Implemented PostgreSQL 18 `to_regproc(text)`, `to_regprocedure(text)`, `to_regclass(text)`, `to_regnamespace(text)`, `to_regrole(text)`, and `to_regtype(text)` with native identifier-string and type-name parsing, numeric and zero OID forms, qualification and search-path semantics, routine overload handling, durable scalar and array `regrole` OID storage, PostgreSQL's stored scalar-constant dependency restriction and input-error precedence, soft and hard input behavior, exact SQLSTATEs and return aliases, and matching `pg_type`, `pg_proc`, and `information_schema.routines` metadata.
- Implemented PostgreSQL 18 `MERGE` through automatically updatable nested single-source projection views and direct or nested `INSTEAD OF` view-trigger paths, including target predicates, writable-column mapping, `INSERT`, `UPDATE`, and `DELETE`, source, target, `OLD`, and `NEW` `RETURNING`, action-path selection, statement-trigger ordering, trigger suppression, repeated candidates, post-trigger check options, base defaults and triggers, exact relation-kind and updatability errors, and a 609-case stateful PostgreSQL 18.4 oracle.
- Implemented durable PostgreSQL 18 role memberships with per-grantor `ADMIN`, `INHERIT`, and `SET` options, dependency-aware grant and revoke, transitive role assumption and privilege inheritance, `pg_auth_members`, CREATEROLE delegation limits, membership-aware routine ownership, non-owner routine ACL delegation with independent grantor paths and dependency-aware revoke, SECURITY INVOKER and DEFINER role context, all six name/OID `pg_has_role` overloads, `regrole` OID storage and stored-constant dependency behavior, and a 182-case stateful PostgreSQL 18.4 oracle.
- Implemented scalar PostgreSQL 18 `regprocedure` exact-signature input and search-path-aware output for user functions, procedures, and built-ins, including the OID carrier, `pg_type` identities, four scalar I/O `pg_proc` rows, and exact missing-overload errors.

### Changed

- Changed custom Rust `DocumentStore` implementations to persist typed `StoredDocument` records with separate `DocumentMetadata`, and changed `PersistentStorageBackend` B-tree methods to use `ValueIndexKey` so column accelerators and named SQL indexes have distinct physical identities. These storage trait changes require custom implementations to be updated for 0.2.0.
- Refactored the Rust workspace around explicit engine capabilities and subsystem ownership, with repository checks enforcing dependency boundaries, source-file limits, and consolidated integration-test harnesses.

### Fixed

- Made generated Rust crate README links point to the matching GitHub release tag, including release notes, upgrade guidance, licensing, and directory links.
- Kept native cross-process notification worker state out of Browser WASM builds while retaining the in-process notification queue.
- Deferred `CREATE TABLE IF NOT EXISTS` and `CREATE FOREIGN TABLE IF NOT EXISTS` definition analysis until after namespace authorization and shared relation-name collision checks, so existing targets now skip invalid or unsupported types, columns, constraints, hierarchy, typed-table sources, options, tablespaces, foreign servers, and implicit sequence creation with PostgreSQL 18.4 notice and error ordering.
- Retained each foreign table's complete SQL column and CHECK schema as its sole durable runtime definition instead of reconstructing it from the lossy FDW name/type projection, with stable table and column object identities, versioned initial-open migration, atomic validation and publication, catalog visibility, exact routine and sequence rename and DROP dependencies, owned `SERIAL` and identity sequences, PostgreSQL-style implicit sequence name clipping and collision suffixes, `pg_get_serial_sequence`, owner transfer, rollback and reopen coverage, relation-kind notices, and fail-closed unsupported key declarations.
- Separated tuple `xmin` from the user document namespace with a required typed storage-record contract, eager SQLite and key-value migration of legacy sentinel fields, schema-aware preservation of user `xmin` collisions, and metadata-safe scans, command overlays, portal snapshots, row-lock rechecks, OLD/NEW `RETURNING`, schema rewrites, and `VACUUM FULL`.
- Accepted PostgreSQL 18 `INSERT DEFAULT VALUES` as one input row so direct inserts and rewrite-rule actions apply defaults, serial or identity generation, event cardinality, and `RETURNING` instead of rejecting the parser's source-less AST.
- Made `DROP TABLE ... CASCADE` remove the complete transitive dependent-view closure without requiring ownership of those dependent views, while preserving owner-error precedence for direct view drops.
- Corrected implicit `smallserial`/`serial2`, `serial`/`serial4`, and `bigserial`/`serial8` backing sequences to use PostgreSQL's `smallint`, `integer`, and `bigint` types, and made `information_schema.sequences` expose exact type, precision, bounds, start, increment, and cycle metadata while excluding internal identity sequences, filtering rows by owner inheritance or sequence privileges, and hiding other sessions' temporary sequences from both sequence catalog views across durable reopen.
- Promoted legacy column-only `PRIMARY KEY` and `UNIQUE` flags into named durable table-key constraints during initial catalog restore, preventing a later catalog query, transaction commit, or unrelated `DROP TABLE` from failing because an upgraded persistent table exposed an anonymous constraint.
- Corrected stateful PostgreSQL 18 oracle schema substitution inside string literals so catalog assertions inspect the intended schema instead of a quoted placeholder.
- Rejected unauthorized routine replacement and explicit routine drops before mutation, required a SET-enabled path for ownership transfer, and prevented `SECURITY DEFINER` calls from changing the effective session role.
- Kept null-accepting predicates on the null-extended side of an outer join above the join instead of pushing them into a source scan and manufacturing false unmatched rows.

## [0.1.12] - 2026-08-30

### Added

- Implemented PostgreSQL 18 partition-moving `UPDATE` trigger behavior, including source `DELETE` and destination `INSERT` row lifecycles, destination suppression and mutation, root update transition rows, `UPDATE FROM`, and the distinct empty transition sets used by partition-moving `MERGE` actions.
- Implemented the superuser-only PostgreSQL 18 `session_replication_role` setting for `origin`, `local`, and `replica`, including trigger and rewrite-rule enable modes and replica-mode suppression of foreign-key checks and referential actions.
- Implemented durable PostgreSQL 18 `INSTEAD OF` row triggers on views for `INSERT`, `UPDATE`, and `DELETE`, including row chaining, suppression, statement timing, statement-start snapshots, `RETURNING`, catalog lifecycle, and durable reopen.

### Fixed

- Reduced encrypted request-session startup latency by sharing the storage pool's stable data-version monitor and by avoiding open-only catalog migrations after the persistent engine has already initialized them, while retaining catalog refresh after concurrent storage changes.
- Made npm publication tolerate packages that the registry has accepted but is still processing, and extended verification to wait for installability within a bounded deadline.

## [0.1.11] - 2026-08-30

### Added

- Implemented PostgreSQL 18 `REFERENCING OLD TABLE` and `REFERENCING NEW TABLE` transition relations for typed `AFTER` row and statement triggers across multi-row and zero-row `INSERT`, `UPDATE`, and `DELETE`, `INSERT SELECT`, `ON CONFLICT`, `UPDATE FROM`, `MERGE`, partition and inheritance descendants, direct and recursive foreign-key actions, catalog deparsing, nested-routine isolation, persistence guards, and a 136-case PostgreSQL 18.4 stateful oracle.

### Fixed

- Matched PostgreSQL 18 trigger-queue transition-set boundaries for recursive chain and branching cascades, including coalesced sets, split waves, and trailing empty statement-trigger invocations.
- Preserved statement-global AFTER ROW event ordering and cascade-parent relationships when multi-row `ON CONFLICT DO UPDATE` combines independently prepared cascade trees.

## [0.1.10] - 2026-08-30

### Added

- Implemented PostgreSQL 18 constraint triggers with `AFTER ROW` execution, optional `FROM` dependencies, immediate and deferred modes, captured row images, retroactive `SET CONSTRAINTS` firing, savepoint and outer-commit lifecycle, queued-event cancellation, independent trigger and constraint renames and OIDs, trigger-owned `pg_constraint` rows, partition clone identities, catalog deparsing, and a 63-case PostgreSQL 18.4 stateful oracle.

### Fixed

- Prevented durable rewrite-rule catalog restoration from recursively entering transaction snapshots or registry refresh while statically validating stored view actions.
- Assigned deterministic object identities to legacy stored trigger metadata so trigger catalog OIDs remain stable across rename and reopen after an upgrade.

## [0.1.9] - 2026-08-30

### Fixed

- Matched PostgreSQL 18 transaction and maintenance behavior for fixed repeatable-read and serializable snapshots across writer promotion, declaration-time and incremental SQL cursor execution, holdable-cursor commit rewind and deferred-constraint revalidation, read-only `ANALYZE` and `VACUUM`, targeted `VACUUM FULL`, and schemaless system `xmin` refreshes.

## [0.1.8] - 2026-08-29

### Added

- Implemented PostgreSQL 18 `SET CONSTRAINTS` for deferrable foreign keys, including persistent transaction-wide `ALL` state, schema and exact search-path name resolution, duplicate-name fanout, durable constraint-object identities, exact constraint-bound row events, retroactive `IMMEDIATE` validation, selective multi-constraint checks, savepoints, SQL routines, dynamic PL/pgSQL, reentrant host callbacks, PostgreSQL simple-query transaction-control semantics, cross-session constraint replacement and table-rename lifecycle, allocated `pg_temp` lifetime, PostgreSQL SQLSTATEs including pending trigger-event changes, and top-level outside-transaction warning followed by normal name and deferrability resolution.

### Fixed

- Matched PostgreSQL 18 deferred-trigger lifecycle behavior by creating child-side events only for inserts and foreign-key-value changes, recording parent-side key-change events even when no child currently matches, following queued events across row-identity rewrites, identifying the exact physical partition that fired each event, retaining already queued checks across later deferrability changes, firing former-deferrable events for `SET CONSTRAINTS ALL IMMEDIATE`, resetting a named mode when disabled foreign-key triggers are recreated while retaining an `ALL` mode, preserving full view, schema-expression, and foreign-key `2BP01` RESTRICT dependency precedence before pending-event checks while blocking event-sensitive ALTER, DROP, and TRUNCATE operations including referenced-parent trigger removal with `55006`, canonicalizing legacy hierarchy parents before synchronizing partition-inherited foreign-key identities during reopen, propagating partition-root foreign-key drops while rejecting direct inherited-clone drops, preventing deleted clones from rebinding pending checks to a still-live parent relation, continuing simple-query atomic segments after a pre-existing transaction closes, and validating deferred foreign keys exactly once before temporary-table `ON COMMIT` actions can remove their events.
- Made live crates.io release dispatches fail when registry credentials are absent, retry crates.io rate limits, and record the live or dry-run outcome in release notes instead of silently falling back to dry-run.

## [0.1.7] - 2026-08-28

### Added

- Implemented PostgreSQL 18 recursive CTE `SEARCH` and `CYCLE`, including depth- and breadth-first sequence values, cycle marks and paths, generated-column scope, path-aware `UNION` distinctness, iteration-wide recursive-term semantics, validation ordering, and durable stored plans; implemented `MATERIALIZED` and `NOT MATERIALIZED` folding policy and completed the related CTE/catalog row-lock validation matrix.
- Added context-aware PostgreSQL authentication sequencing, exact extended-query binary format resolution, bounded layered cancellation keys, malformed-peer coverage, and a pinned psycopg, pgx, and node-postgres PostgreSQL 18.4 client matrix covering prepared reuse, COPY, transaction recovery, and pooling.
- Implemented the PostgreSQL 18 named CHECK, foreign-key, and `NOT NULL` constraint lifecycle, including `NOT VALID`, atomic validation and enforcement transitions, initially-deferred foreign-key commit checks, savepoint rollback, dependency-aware drops, catalog persistence, OID-backed `regclass` inspection, and comma-separated `ALTER TABLE` atomicity.
- Implemented PostgreSQL 18 `FETCH FIRST ... WITH TIES` across query blocks, set operations, CTEs, aggregation, windows, distinct processing, row locking, and ranked retrieval, including complete multi-key and NULL peer boundaries.
- Implemented PostgreSQL 18 `ESCAPE` semantics for `LIKE`, `ILIKE`, and `SIMILAR TO`, including the default backslash, disabled and NULL escapes, runtime escape expressions, Unicode escape characters, and matching SQLSTATEs.
- Implemented PostgreSQL 18 `GROUP BY DISTINCT`, including duplicate elimination after `GROUPING SETS`, `ROLLUP`, and `CUBE` expansion using analyzed column, cast, type, and operator identity while preserving structurally distinct expressions and `GROUP BY ALL` multiplicity.
- Implemented PostgreSQL 18 table-function `WITH ORDINALITY`, including one-based `bigint` counters, positional and partial column aliases, multi-column functions, and per-invocation reset for LATERAL execution.
- Implemented PostgreSQL 18 named `WINDOW` clauses, including reusable definitions, left-to-right partition and ordering inheritance, legal ordering and frame extension, direct framed references, and matching definition errors.
- Implemented PostgreSQL 18 aliases on parenthesized JOIN expressions, including final-output column aliases, input-name hiding, outer JOIN and LATERAL visibility, ambiguity and alias-count errors, optimization boundaries, and row-lock targeting.
- Implemented PostgreSQL 18 column-name lists for `CREATE TABLE AS`, including positional and partial renaming, quoted identifier preservation, exact declared output types, duplicate and system-column validation, and durable reopen behavior.
- Implemented PostgreSQL 18 `CREATE TABLE AS ... WITH NO DATA`, including static query analysis without execution, exact output schemas, vector and tensor field metadata, `IF NOT EXISTS` validation order, and durable reopen behavior.
- Implemented PostgreSQL 18 `SELECT ... INTO` for ordinary durable tables with CTAS-equivalent type identity, validation order, transactionality, and persistence.
- Implemented PostgreSQL 18 `CREATE VIEW` column-name lists with positional and partial aliases, quoted identifier preservation, static creation-time analysis, durable fixed output names, duplicate and width errors, and `CREATE OR REPLACE VIEW` row-type compatibility checks.
- Implemented PostgreSQL 18 temporary and unlogged table, view, sequence, CTAS, and `SELECT INTO` persistence; temporary `pg_temp` lookup, backend-isolated storage, dependency-safe `ON COMMIT` and `DISCARD TEMP` lifecycle; materialized-view snapshots and refresh; view reloptions; durable catalog metadata; and relation-kind SQLSTATEs.
- Implemented PostgreSQL 18 polymorphic and `VARIADIC` routine resolution for represented scalar and array types across SQL, PL/pgSQL, `CALL`, `TABLE`, `SETOF`, generated columns, stored views, user `pg_proc` metadata, volatility/null-input ALTER lifecycle, and bounded routine CASCADE dependencies.
- Extended PostgreSQL 18 routine dependency handling to exact SQL-standard query-body bindings, dependent functions and procedures, transitive and multi-target CASCADE graphs, durable reopen, dynamic string-body behavior, and cascade notices.
- Implemented PostgreSQL 18 routine ownership, roles, EXECUTE ACLs, security-definer execution, routine-local configuration, planner-support metadata, and session portals for bound `refcursor` values across routine calls, savepoints, and transaction boundaries.
- Implemented PostgreSQL 18 built-in ranges and multiranges, canonical text and operator behavior, polymorphic range routines, `WITHOUT OVERLAPS` keys, aggregate `PERIOD` foreign-key coverage, atomic type rewrites, catalog identity, and durable reopen behavior.
- Implemented durable PostgreSQL 18 `BEFORE` and `AFTER` row and statement triggers for `INSERT`, `UPDATE`, `DELETE`, and `TRUNCATE`, including generated-row images, referential actions, `ON CONFLICT`, `MERGE`, partition clones, lifecycle operations, dependencies, and catalog deparsing.
- Implemented durable PostgreSQL 18 table rewrite rules for `INSERT`, `UPDATE`, and `DELETE`, including OLD/NEW row sets, ordered `ALSO` and `INSTEAD` actions, DML `RETURNING` providers, lifecycle operations, recursion and scope checks, and `pg_rewrite`/`pg_rules` catalogs.
- Implemented PostgreSQL 18 MERGE full-join candidate semantics, including `WHEN NOT MATCHED BY SOURCE` UPDATE, DELETE, and `DO NOTHING`, written-order action selection, candidate-specific name visibility, repeated-target cardinality errors, and complete INSERT, UPDATE, DELETE, and `DO NOTHING` RETURNING behavior with source columns, old/new row images, `merge_action()`, and source-before-target star expansion.
- Made the PyPI `uqa` package install the `usql` console command backed by the same Rust CLI implementation as the standalone `uqa-cli` binary.
- Added npm trusted publishing for the `@cognica-io/uqa` Node.js and `@cognica-io/uqa-wasm` browser packages, with six platform-constrained native addons published under the `@cognica-io` organization and selected through exact-version optional dependencies.

### Fixed

- Matched Apache AGE on PostgreSQL 18 for dependency-based `drop_label`: removable default and user label relations now disappear durably, vertex-label drops preserve incident edge rows and dangling endpoint ids, same-kind inherited labels and stored views retain `DROP ... RESTRICT`, graph rename and cascading drop preserve their view semantics, direct `DROP TABLE` remains protected, label relations are selectable, and missing-default graph accesses fail safely instead of crashing.
- Prevented recursive catalog synchronization from deadlocking persistent-engine reopen while vector indexes are rebound, including unlogged vector tables.
- Made the Python source distribution include every manifest-declared benchmark source so pip can build a wheel from the sdist instead of failing during Cargo metadata validation.
- Made `usql` preserve SQL-standard `BEGIN ATOMIC ... END` routine bodies as one statement by using the pinned PostgreSQL 18 scanner for lexical boundaries.
- Made scalar and array `regproc`, `regclass`, `regnamespace`, and `regtype` values use PostgreSQL 18 catalog-aware text output in explicit casts, `usql`, and `COPY TO`, including `0` as `-`, unresolved OIDs as decimal text, visible-name qualification, built-in type aliases, NULL preservation, exact virtual-catalog `regclass` OIDs, and exact `nextval`/`currval`/`setval` `pg_proc` identities.
- Matched PostgreSQL 18 SQLSTATE `42701` for duplicate columns in recursive CTE `SEARCH` and `CYCLE` lists.

## [0.1.6] - 2026-08-21

### Added

- Implemented PostgreSQL 18 `SELECT` row-locking clauses (`FOR UPDATE`, `FOR NO KEY UPDATE`, `FOR SHARE`, `FOR KEY SHARE`, `OF`, `NOWAIT`, and `SKIP LOCKED`), including join and view targets, wait and skip policies, savepoint release, and matching `UPDATE`/`DELETE` row locks.
- Added the `uqa` facade package, which re-exports the embedded `uqa-engine` API and core `Value` type as the primary Rust dependency.

### Changed

- Prepared every public Rust workspace package for crates.io, imported the PostgreSQL 18 parser pin as `uqa-pg-query`, and kept the Python, Node.js, and Browser WASM binding crates off crates.io.
- Renamed the product and canonical GitHub repository to UQA Engine and `uqa-engine`, updated documentation, legal notices, release metadata, examples, generated crate files, the research PDF, and the repository-local agent skill, kept `uqa-engine` as the engine package, and added `uqa` as the user-facing facade package.

## [0.1.5] - 2026-08-17

### Added

- Added one-shot local and Cloud project-name initialization to the Rust, Python, and Node.js `HttpEngine` bindings through the installed `uqa` CLI, including optional Cloud organization selection and explicit nonstandard CLI paths while preserving URL/token and environment constructors.

### Security

- Launched CLI discovery without a shell or token-bearing arguments, removed any ambient `UQA_TOKEN` from the child environment, bounded stdout and stderr at 64 KiB and execution at 30 seconds, cleared captured credential buffers, and kept CLI diagnostics out of public errors.

## [0.1.4] - 2026-08-16

### Added

- Added the `uqa-client` crate, a common asynchronous SQL Engine contract, and direct authenticated `HttpEngine` bindings for Rust, Python, Node.js, and browsers, including materialized SQL, atomic batches, request metadata, and bounded NDJSON streaming against the shared local and Cloud UQA data-plane API.
- Added the Apache AGE catalog surface: `ag_catalog.ag_graph` and `ag_catalog.ag_label` (bare names resolve through `search_path`), the `agtype`, `graphid`, `label_id`, and `label_kind` types in `pg_type`, one `pg_namespace` / `information_schema.schemata` entry per graph plus `ag_catalog`, and label relations and label sequences mirrored into `pg_class`, `pg_attribute`, `pg_sequences`, `information_schema.tables`, and `information_schema.columns`.
- Added `LOAD` as a session statement that loads Apache AGE as a no-op through every `$libdir` spelling and fails for other libraries with PostgreSQL's missing-file error.
- Added AGE graph and label management: `graph_exists`, `create_vlabel`, `create_elabel`, `drop_label`, and `alter_graph`, with AGE's Unicode identifier validation, messages, and SQLSTATEs, and recorded the vertex or edge kind of every graph label so `ag_label.kind` and AGE's label-kind conflicts are exact.
- Added the PostgreSQL 18 `regnamespace` type across parsing, casts, catalogs, foreign tables, and the CLI.

### Changed

- Made the Browser WASM build select a Python 3.10-or-newer interpreter explicitly when an older system Python appears first on `PATH`.
- Made Node.js HTTP requests run on the asynchronous Tokio runtime instead of occupying the four-thread libuv worker pool, so independent local and Cloud queries can make network progress concurrently.
- Made `create_graph` and `drop_graph` raise Apache AGE's messages and SQLSTATEs (`22023`, `3F000`, `42P06`, `2BP01`) instead of generic unsupported-feature errors, validate graph names with AGE's rules (3 to 63 bytes with Unicode identifier characters, dots, and dashes), and reserve the graph namespace so `create_graph`, `CREATE SCHEMA`, and `alter_graph ... RENAME` reject name collisions and `DROP SCHEMA ... CASCADE` drops a graph namespace.

### Fixed

- Made HTTP bindings reject nested non-finite parameters, preserve bytes and adversarial JSON keys, format extended dates and mixed-sign intervals exactly, accept IPv6 loopback nodes, validate the complete NDJSON body after a terminal frame, and consume large browser frames without quadratic copying.
- Kept native Node.js builds from overwriting the committed version-checking loader and declared the Python HTTP surface in the shipped type stub.

## [0.1.3] - 2026-08-16

### Added

- Added the PostgreSQL 18 baseline with a revision-pinned PostgreSQL 18 parser chain, `pg18` fixtures and differential probes, `18.0-uqa` session metadata, protocol 3.2 primitives, and exact 22-query PostgreSQL 18.4 TPC-H-derived results.
- Added PostgreSQL 18 behavior for qualified joins, DML old/new `RETURNING` row images, constraint metadata, identified functions and casts, database locale catalogs, generated columns, and the implemented PL/pgSQL datum-slot and bound-cursor surface.

### Changed

- Replaced flattened relational column names with structured `(qualifier, column)` identities across planning and execution, kept lateral and correlated rows physical until their final consumer, and made spill format version 1 persist structured identities and declared schemas without a legacy reader.
- Preserved declared row types across scans, projections, joins, aggregates, CTEs, DML, cursors, foreign tables, generated columns, and schema rewrites instead of reconstructing types from materialized values.
- Matched PostgreSQL 18 `to_hex` overload selection and SQLSTATE behavior across queries, defaults, constraints, `ALTER TABLE ... USING`, and DML, rejected row-dependent default expressions, and reported failed check constraints as `check_violation`.
- Preserved PostgreSQL 18 `regclass` identity through parsing, type resolution, casts, foreign-table boundaries, schema expressions, and `pg_catalog.pg_type`, including the canonical OID, array OID, and I/O routines.

### Performance

- Replaced dynamic per-slot lookup in direct scored aggregation with a concrete projected-row representation, retaining structured metadata while removing the PostgreSQL 18 migration's analytical-query regression and accelerating cursor result scans.

## [0.1.2] - 2026-08-13

### Added

- Added scalar, table, and aggregate host-language SQL callbacks to the Node.js and Browser WASM bindings, including synchronous result enforcement, error propagation, optimizer safety options, derived-session lifetime management, and callback re-entry protection.
- Added matching unified-search, vector-KNN, graph/Cypher, storage/transaction, and extensibility programs for Rust, Python, Node.js, and Browser WASM, plus a browser runner and CI execution of every scenario.
- Added generated Node.js and handwritten Browser WASM callback types covering table result shapes, per-group aggregate state, volatility, and engine mutation declarations.

### Changed

- Extended Python callback registration with the same volatility and engine-mutation options exposed by the JavaScript bindings.
- Made Python and Node.js `close()` idempotently release each binding object's native engine reference so persistent files can be removed immediately after all related sessions close.
- Reorganized standalone Rust examples under `examples/rust` and made `examples/README.md` the authoritative language and platform parity matrix.
- Updated the manual, repository README, `llms.txt`, and UQA Engine skill with callback contracts, threading and reverse-dispatch constraints, lifecycle rules, and executable example parity requirements.

## [0.1.1] - 2026-08-12

### Added

- Added a compact `llms.txt` discovery map, a root `AGENTS.md` entry point, and one repository UQA Engine skill shared by Codex and Claude Code.
- Added a CI gate that compiles every manual SQL fence and executes explicitly classified examples in document order.
- Added a deterministic all-22-query TPC-H-derived scale-factor `0.001` fixture, exact PostgreSQL 17.10 result gate, package-scoped release timing runner, and live differential script.
- Added a machine-checked integration-harness coverage contract so test sources cannot silently become unregistered or duplicate Cargo targets.
- Added a backend-neutral clustered posting codec, score-only lazy cursors, and automatic atomic migration of existing SQLite and Key/Value/redb full-text indexes.

### Changed

- Aligned the licensing and contribution guides on copyrightable code and documentation, contributor-agreement scope, and the currently mergeable contribution paths.
- Standardized analyzer, operator-join, graph, and Cypher documentation around syntax, argument, result, effect, error, and example contracts.
- Consolidated integration sources into domain harnesses so workspace builds and tests share linker work while retaining direct module filtering.
- Replaced map-backed relational rows with positional `RowSchema` mappings and shared-fragment `PhysicalRow` composition across scans, projections, joins, aggregates, subqueries, spill boundaries, and result collection.
- Streamed eligible single-consumer derived-table projections into their parent operators while retaining materialization for blocking, repeatable, or volatile shapes.

### Fixed

- Made `fts_index_stats(table)` reject an unknown relation instead of silently returning statistics for every indexed table.

### Performance

- Added compiled projected predicates and aggregate inputs, borrowed canonical group keys, group arenas, reusable accumulator templates, lazy decimal SUM promotion, and once-per-query aggregate output and HAVING compilation.
- Decorrelated supported immutable `EXISTS` predicates into collision-safe borrowed-key hash probes and collected direct inner keys without projected-row materialization.
- Added borrowed-slot hashing for unique-key inner equijoins with exact collision verification and encoded spill fallback when `work_mem` is exceeded.
- Replaced one physical posting value per `(term, doc_id)` with 65,536-document term clusters, split score columns from positions, and connected exhaustive scoring plus WAND/BMW directly to 128-entry lazy score blocks.
- Removed per-query Bayesian catalog validation after the first execution-epoch lookup, resolved evidence parameters once per field, loaded multi-term block bounds in bulk, merged exhaustive term cursors without per-document maps, reused HNSW revisions, and ran independent fusion signals on the shared parallel executor.
- Stopped single-table and facet retrieval plans from rematerializing search-only text and vector fields after their predicates had already been consumed, then applied an exact tie-preserving score cutoff before document reads for score-first SQL limits; three unchanged persistent-SQL SciFact reruns had median text and hybrid latencies of 0.82 ms and 3.62 ms versus the 20.13 ms and 56.49 ms pre-pass baselines with identical rankings and relevance metrics.
- Reduced the local TPC-H-derived Q20-excluded sum of per-query release medians from 45.917 ms to 14.184 ms while retaining exact PostgreSQL results; this development snapshot is documented as local directional evidence rather than an audited TPC-H score.

## [0.1.0] - 2026-08-07

Initial preproduction release of UQA Engine.

### Added

- **Unified query runtime:** PostgreSQL 18-compatible SQL, full-text retrieval, vector search, graph queries, ranking, fusion, and machine-learning operators execute through one embeddable Rust engine.
- **Explicit query carriers:** `DocSet` owns document-support Boolean algebra, `Relation<K>` owns finite-support semiring combination, `PostingList` owns decorated posting storage, `RankedView` owns score order and top-K, and generalized postings preserve join-tuple identity.
- **Typed score domains:** raw BM25 scores, evidence logits, prior logits, and posterior probabilities use distinct public types so invalid mathematical combinations are visible at API boundaries.
- **Unified planning:** statements compile to `UnifiedPlan`, pass through the plan-native optimizer, and execute through `UnifiedPlanExecutor`; specialized retrieval paths remain explicit children of the shared plan.
- **Relational SQL:** schemas, `search_path`, DDL, DML, constraints, referential actions, MERGE, CTAS, recursive CTEs, set operations, subqueries, LATERAL joins, grouping sets, window frames, sequences, views, prepared statements, JSON/JSONB, arrays, temporal values, numeric values, `BYTEA`, and virtual PostgreSQL catalog views.
- **Subquery composition:** retrieval predicates compose with `IN`, `NOT IN`, `EXISTS`, and scalar subqueries in the same WHERE clause, and correlated subqueries resolve outer references written against either the outer table name or an alias.
- **Physical execution:** pull-based row batches, columnar result batches, bounded materialization, external sorting, spillable aggregation, disk-backed set operations, bounded hash joins, and streaming `sql_cursor` and `sql_columnar` APIs.
- **Join planning:** statistics-aware cardinality and cost estimation, DPccp inner-join enumeration, hash and nested-loop strategies, and explicit preservation of outer and lateral boundaries.
- **Text retrieval:** analyzers and filters, persistent GIN-style inverted indexes, BM25, query-level Bayesian BM25, multi-field search, highlighting, facets, staged retrieval, and score-aware SQL predicates.
- **Exact text top-K:** WAND and Block-Max WAND physical plans preserve duplicate query terms, field-scoped statistics, monotone Bayesian finalization, persisted bound fingerprints, and exhaustive top-K equivalence.
- **Vector and tensor retrieval:** vector and tensor SQL types, KNN predicates, distinct persistent IVF and HNSW physical indexes, calibrated vector matching, candidate-K provenance, and one-result-per-row tensor scoring.
- **HNSW duplicate-vector connectivity:** layer-zero pruning preserves a bounded deterministic backbone, so large groups of identical or near-identical vectors cannot isolate the entry point or produce a graph that fails persistence validation.
- **Legacy HNSW index compatibility:** SQLite catalog migration v20 recognizes historical `hnsw` rows whose durable metadata is IVF and records their actual physical index kind, so persistent-HNSW restore accepts valid pre-HNSW databases.
- **Fusion contracts:** exact Bayesian evidence fusion applies one prior to signed likelihood-ratio evidence, while robust positive-evidence pooling is separately named and documented as a ranking heuristic.
- **Calibration:** persisted scoring parameters, query-length scaling, model provenance, unsupervised score transforms, labeled reliability metrics, ECE, Brier score, log loss, bootstrap confidence intervals, threshold transfer, and candidate-K stability checks.
- **Graph runtime:** memory and SQLite graph stores, named graphs, Cypher reads and mutations, Apache AGE-compatible `agtype` values, graph pattern matching, RPQ automata, centrality, message passing, embeddings, path indexes, temporal traversal, and versioned deltas.
- **Graph carrier contracts:** graph payload support is validated, overlap behavior uses explicit policies, and the versioned Phi codec preserves graph context without claiming an isomorphism between arbitrary graphs and document sets.
- **Cross-paradigm joins:** relational, text-similarity, vector-similarity, hybrid, graph-driven, and generalized tuple-preserving join operators.
- **Persistent catalogs:** schemas, documents, constraints, postings, scalar and vector indexes, tensors, analyzers, graphs, scoring parameters, models, routines, views, sequences, foreign definitions, and statistics restore through shared catalog and backend boundaries.
- **Storage abstraction:** in-memory stores, relational SQLite stores, backend-neutral key/value contracts, a physical SQLite key/value backend, atomic batches, ordered prefix scans, range deletion, and reusable persistent-engine construction.
- **Backend-neutral sessions:** `PersistentStorageProvider` creates catalog and physical backend handles bound to one session, so `Engine::new_session` serves every backend rather than depending on a hidden SQLite connection.
- **Pure-Rust redb storage:** `uqa-storage-redb` implements ordered byte keys, atomic batches, MVCC read sessions, explicit write transactions, committed generation tracking, reopen, and SQL-compatible savepoints through a transaction-local undo journal.
- **Reusable storage conformance:** third-party `KeyValueStore` implementations can run shared ordering, cursor, batch, transaction, savepoint, read-only, and session-isolation checks.
- **Persistent index lifecycle:** B-tree, inverted, vector, tensor, graph, and block-max metadata remain synchronized across insert, update, delete, truncate, schema changes, transactions, rollback, and reopen.
- **Encrypted storage:** SQLCipher-backed catalogs, authenticated compressed containers using zstd or LZ4, automatic format detection, wrong-key rejection, and an external trusted-anchor contract for whole-file rollback detection.
- **Transaction and session isolation:** each logical session owns transaction affinity, variables, search path, prepared plans, cancellation, sequence state, statement cache, and statement serialization while published generations coordinate shared state.
- **SQL routines:** SQL-language and PL/pgSQL functions and procedures, `DO`, `CALL`, control flow, dynamic execution, diagnostics, exception handling, notices, set-returning routines, catalog persistence, and guarded recursion.
- **Runtime extensions:** embedders can register Rust scalar, table, and aggregate functions with explicit properties for transaction classification and optimization safety.
- **Foreign data wrappers:** foreign server and table contracts, predicate/projection/limit pushdown, and DuckDB, Arrow IPC, and in-memory handlers.
- **Machine learning:** serializable model specifications, analytical training, CPU inference for dense, convolutional, recurrent, graph, pooling, normalization, dropout, softmax, and attention layers, plus an optional Apple MLX backend.
- **Developer APIs:** the embedded `Engine`, fluent `QueryBuilder`, structured SQL parameters and results, graph and calibration helpers, and profiling APIs for text-search candidate, scoring, skip, and latency measurements.
- **Language bindings:** Python bindings through pyo3, asynchronous Node.js bindings with generated TypeScript declarations, and browser WASM bindings with SQLite persistence on IndexedDB.
- **Command-line shell:** `usql` supports in-memory and persistent databases, SQLCipher and compressed containers, one-shot and script execution, multiline editing, durable history, completion, highlighting, introspection, timing, output control, and Python-catalog migration.
- **PostgreSQL wire codec:** a network-independent PostgreSQL v3 protocol crate decodes frontend traffic and encodes authentication, row, command, notice, error, and ready-for-query messages.
- **Compatibility validation:** PostgreSQL 17 differential probes, Apache AGE container-captured fixtures, SQL golden files, storage reopen tests, transaction tests, graph codec properties, algebraic carrier laws, and randomized optimizer and top-K differential tests.
- **Performance evidence:** Criterion suites cover storage, SQL, planning, scoring, fusion, operators, graph, retrieval, calibration, and analytical execution, with provenance manifests and ratio-based regression gates for published baselines.
- **Rust baseline:** the workspace toolchain and declared minimum supported Rust version are Rust 1.90.
- **Workspace policy:** crate dependency budgets, public-repository hygiene, Rust source-header checks, file-size gates, formatting, Clippy, workspace tests, release builds, documentation checks, dependency audits, and benchmark compilation are enforced by repository scripts and CI.
- **Licensing policy:** AGPL-3.0-only remains the open-source base, with optional FOSS and noncommercial application exceptions, separate commercial licensing, and a contributor-rights policy that preserves the public core.
