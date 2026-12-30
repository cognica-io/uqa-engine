# Transactions, Sessions, and Routines

UQA Engine implements SQL transaction control, savepoints, prepared statements, session variables, SQL-language routines, and a tested PL/pgSQL subset.

## Transaction control

```sql
BEGIN;
UPDATE accounts SET balance = balance - 10 WHERE account_id = 1;
UPDATE accounts SET balance = balance + 10 WHERE account_id = 2;
COMMIT;
```

`START TRANSACTION` is accepted as the explicit begin form. `ROLLBACK` discards the active transaction. A `BEGIN` inside a transaction block, or inside one of its savepoints, warns with `25001`, `there is already a transaction in progress`, and changes nothing, so the first `COMMIT` commits the whole block; a `COMMIT` or `ROLLBACK` outside a block warns with `25P01`, `there is no transaction in progress`.

A statement that fails inside an explicit transaction aborts the transaction as in PostgreSQL 18: every later statement, including typed engine mutations and failing savepoint commands, reports `25P02` until `ROLLBACK` or `ROLLBACK TO SAVEPOINT` ends the aborted state, and `COMMIT` of an aborted transaction rolls back. A failure inside a nested frame, which `Engine::begin` inside a transaction and PL/pgSQL exception blocks open, aborts only that frame; the enclosing frames keep their writes and row locks.

`BEGIN` and `START TRANSACTION` accept `ISOLATION LEVEL`, `READ ONLY` or `READ WRITE`, and `DEFERRABLE` or `NOT DEFERRABLE` characteristics. `SET TRANSACTION` changes the active transaction subject to PostgreSQL's first-snapshot and savepoint restrictions, `SET SESSION CHARACTERISTICS AS TRANSACTION` changes later transaction defaults, and `COMMIT AND CHAIN` or `ROLLBACK AND CHAIN` starts the next transaction with the current characteristics. Read-only transactions reject permanent-relation DML, every DDL command including temporary-object DDL, and `TRUNCATE` with `25006`; they allow DML against an existing temporary relation, `nextval` and `setval` on an existing temporary sequence, `ANALYZE`, every `LOCK TABLE` mode, and session-local effects. The four isolation-level names and transaction settings are retained and exposed, but the complete PostgreSQL concurrent-isolation anomaly matrix and imported snapshots remain compatibility bugs.

On native SQLite, SQLite Key/Value and redb, SERIALIZABLE SQL selects its first data snapshot and registers its original transaction participant before binding the first snapshot-bearing statement. Session defaults also apply to implicit statements. BEGIN, SET TRANSACTION, SHOW and savepoints alone do not select that snapshot. SERIALIZABLE READ ONLY DEFERRABLE waits for the overlapping writers needed to establish a safe snapshot; an unsafe candidate is replaced before the statement executes. Cancellation reports `57014` through normal transaction-error recovery. A safe snapshot retains its selected data even when newer catalog definitions become visible after the wait. Read-only temporary DML and ANALYZE keep their existing permissions. The [completed concurrent-storage plan](../../plans/0008-concurrent-storage-transactions.md#merge-closure-ledger) records provider isolation and direct API acceptance; the full PostgreSQL upstream isolation corpus remains a separate [compatibility gate](09-compatibility.md).

## Prepared transactions

Use a prepared transaction when a coordinator must decide whether to commit after the issuing session has released the transaction. Configure `max_prepared_transactions` at database startup. The default is zero. A SQL `SET` command cannot change this limit. The [Rust API](../reference/02-rust-engine-api.md#construct-an-engine) configures both new and restored databases.

| Statement | Effect |
| --- | --- |
| `PREPARE TRANSACTION 'gid'` | Detach the current transaction, keep its locks and end the session's transaction block. Other sessions cannot see its writes yet. |
| `COMMIT PREPARED 'gid'` | Publish the prepared writes and release the locks. |
| `ROLLBACK PREPARED 'gid'` | Discard the prepared writes and release the locks. |

Choose a unique identifier shorter than 200 bytes. Run each finish command outside a transaction block in the same database, as the preparing role or a superuser.

`pg_catalog.pg_prepared_xacts` lists the transaction ID (`transaction xid`), identifier (`gid text`), prepare time (`prepared timestamptz`), role (`owner name`) and database (`database name`). A prepared transaction has no session PID. Its rows in `pg_locks` have a null `pid`, and `pg_blocking_pids` returns zero for a prepared blocker.

Preparing fails if the transaction accessed temporary objects, created a holdable cursor or used `LISTEN`, `UNLISTEN` or `NOTIFY` (`0A000`). Disabled preparation raises `55000`, a duplicate identifier raises `42710` and an exhausted capacity raises `53200`. Finishing an unknown transaction raises `42704`. A different role without superuser privileges receives `42501`.

For example, with a positive limit, submit the following commands separately. The pending row is visible to the coordinator through `pg_prepared_xacts`. The insert becomes visible to readers after the commit.

```sql
CREATE TABLE deliveries(id integer PRIMARY KEY);
BEGIN;
INSERT INTO deliveries VALUES (1);
PREPARE TRANSACTION 'delivery-1';
SELECT transaction, gid, prepared, owner, database FROM pg_catalog.pg_prepared_xacts;
COMMIT PREPARED 'delivery-1';
SELECT * FROM deliveries;
```

Pending transactions survive closing and reopening a persistent database. With native SQLite and SQLite Key/Value storage, a session in another process can inspect and finish the transaction even after the preparing process exits. Full and incremental backups retain pending transactions, including their locks. Open or restore the database with capacity for all pending transactions. A coordinator must finish each transaction to release its locks.

## Explicit table locks

```text
LOCK [TABLE] [ONLY] name [*] [, ...] [IN lockmode MODE] [NOWAIT]
```

`name` is a relation identifier. Modes are `ACCESS SHARE`, `ROW SHARE`, `ROW EXCLUSIVE`, `SHARE UPDATE EXCLUSIVE`, `SHARE`, `SHARE ROW EXCLUSIVE`, `EXCLUSIVE` and `ACCESS EXCLUSIVE`; omitting the mode selects `ACCESS EXCLUSIVE`. Targets are acquired in their written order. `ONLY` excludes descendants; otherwise inheritance and partition descendants are included. Locking a view also locks its referenced tables and views recursively, preserving each stored source's `ONLY` scope.

The command returns no rows and the completion tag `LOCK TABLE`. Acquired locks remain until transaction end; rolling back a savepoint releases acquisitions made after that savepoint while preserving earlier modes. A transaction's own modes do not conflict with each other. `NOWAIT` reports `55P03` when another transaction holds a conflicting mode, and ordinary SQL statement-error rollback applies. Blocking requests participate in cancellation (`57014`) and deadlock detection (`40P01`), and a wait for a relation or row lock that outlasts the session's `lock_timeout` reports `55P03`, `canceling statement due to lock timeout`; each wait is timed separately from the moment it begins, as PostgreSQL times each lock acquisition attempt.

`LOCK TABLE` alone outside a transaction reports `25P01`. An explicit transaction, a multi-statement Simple Query transaction or a routine's transaction can retain the lock. All modes are permitted in read-only transactions. Locking alone does not fix the first data snapshot of a `REPEATABLE READ` transaction.

Relation-wide `MAINTAIN`, `UPDATE`, `DELETE` or `TRUNCATE` privileges permit every mode. `INSERT` permits `ACCESS SHARE`, `ROW SHARE` and `ROW EXCLUSIVE`; `SELECT` permits only `ACCESS SHARE`. Column-only grants do not authorize explicit table locks. Missing privileges report `42501`. Descendants use the parent's authorization; view sources use the view owner's privileges unless that view has `security_invoker=true`, in which case the invoking role is checked. Sequences, indexes, foreign tables and materialized views are invalid direct targets (`42809`).

System catalogs participate in the same transaction and savepoint lock lifetime. Catalog queries retain `ACCESS SHARE` on the selected relation and the catalog relations referenced by a system view; explicit `LOCK` recursively applies the requested mode to those references. Bootstrap public `SELECT` permits `ACCESS SHARE` on PostgreSQL catalog views, including `pg_user` and `pg_stats`, whose private source catalogs are checked as the view owner. Direct access to lock `pg_authid`, `pg_shadow` or `pg_statistic` requires their own privileges. The bootstrap public `UPDATE` privilege on `pg_settings` permits every explicit lock mode.

```sql execute
CREATE TABLE lock_example (id INTEGER PRIMARY KEY);
BEGIN;
LOCK TABLE lock_example IN SHARE ROW EXCLUSIVE MODE NOWAIT;
INSERT INTO lock_example VALUES (1);
COMMIT;
```

### Observing lock waits

A tuple's `xmax` can hold a single transaction ID or the ID of a lock group (a PostgreSQL MultiXact). For a known group ID, `pg_catalog.pg_get_multixact_members(xid)` returns one row per recorded member, with columns `xid` and `mode`. Group membership remains readable after the participating transactions finish and across full and incremental restore. Use `pg_catalog.pg_locks` to see which transactions currently hold or await locks.

`pg_catalog.pg_locks` and `pg_catalog.pg_lock_status()` expose the same 16 columns. For relation, object, transaction ID and virtual transaction locks, `pid` identifies the backend and `mode` gives the lock mode. An outstanding request has `granted = false` and a `waitstart` timestamp. To find what holds up a relation lock, query from another session while the request is waiting.

```sql execute
SELECT pid, relation, mode, waitstart, pg_blocking_pids(pid) AS blockers
FROM pg_catalog.pg_locks
WHERE locktype = 'relation' AND NOT granted;
```

`pg_blocking_pids(integer)` returns the PIDs of conflicting holders and earlier queued requests that prevent the backend from proceeding. It returns an empty array for a backend with no blockers or an unknown PID. A restored database starts with fresh sessions and an empty lock queue.

`pg_catalog.pg_wait_events` lists the built-in wait event types, names and descriptions. The same definitions are available from `pg_catalog.pg_get_wait_events()`. For example, look up the meaning of a transaction ID wait with this query.

```sql execute
SELECT description
FROM pg_catalog.pg_wait_events
WHERE type = 'Lock' AND name = 'transactionid';
```

For a relation lock, `relation` contains the OID the owner locked. Another session can see this OID even while the owner's table creation or rename is uncommitted. Reusing a table name gives the replacement its own OID. The `fastpath` column tells whether a weak lock occupies a backend's fast-path slot. When its group of 16 slots is full, new modes use the shared lock table. A strong request transfers existing fast-path grants on the requested relation. New fast-path grants in the same hash partition resume when the last strong request is cancelled or its lock is released.

When sessions contend for a stored row, the first waiter can hold a `tuple` lock while waiting for a `ShareLock` on the transaction ID that locked the row. Later incompatible waiters queue on that tuple's relation, page and item offset. A schema change identifies its row in `pg_namespace`. Concurrent grants on a table, view or foreign table identify its row in `pg_class`, and column grants identify the column in `pg_attribute`. The first waiter and later waiters report the same page and item offset for a given row version. A row locked under a savepoint can show the subtransaction's ID. Releasing the savepoint moves the wait to its parent. Rolling it back releases the row marks acquired within it.

### Observing sessions

`pg_catalog.pg_stat_activity` shows the login role, current or last SQL command, transaction state and wait of a database session. For SQLite native and SQLite Key/Value databases, it includes sessions in other processes that have opened the same database. The following query selects the session running the query.

```sql execute
SELECT usename, state, query_start, wait_event_type, wait_event
FROM pg_catalog.pg_stat_activity
WHERE pid = pg_backend_pid();
```

A role can inspect its own sessions and sessions whose login role it inherits. Superusers and roles that inherit `pg_read_all_stats` can see all sessions. Other readers see the login and application name, a null state and the query text `<insufficient privilege>`.

`pg_catalog.pg_aios` shows file reads and writes in progress for the current database. The `pid` column identifies the SQL session and is null for a request made outside a SQL session. Use `io_id` with `io_generation` to distinguish successive requests that use the same slot. Sessions in different processes can see each other's requests against the same database. A request disappears when it finishes or its process exits. The `off` and `length` columns give the byte offset and requested byte count in the physical file named in `target_desc`, including a SQLite WAL or rollback journal. For compressed SQLite databases these are offsets and lengths in the compressed container. A database with no active file requests returns no rows. Members who inherit `pg_read_all_stats` have access by default. Reading the view requires `SELECT` on the view and `EXECUTE` on `pg_catalog.pg_get_aios()`.

Join `pg_catalog.pg_stat_ssl` or `pg_catalog.pg_stat_gssapi` on `pid` to inspect the security properties supplied by the connection manager. For a local connection, `client_port` is `-1`, `client_addr` is null, and the SSL and GSS encryption flags are false.

The first activity query in a transaction captures the session list, command text and state for subsequent reads. Wait events remain live. Call `pg_catalog.pg_stat_clear_snapshot()` to see new or disconnected sessions and updated commands within the same transaction. A new transaction reads a fresh snapshot.

`pg_catalog.pg_stat_progress_copy` exposes one row per active COPY in the backend statistics snapshot. For `FROM STDIN` and `TO STDOUT`, the type is `PIPE` and the total byte count is zero because the stream length is unknown. `bytes_processed` counts received input bytes or bytes in completed output records. `tuples_processed` counts inserted or emitted rows. Ordinary COPY input updates it when a batch reaches 1,000 rows or 65,535 encoded record bytes, and when input ends. A row trigger that runs before insertion or a volatile default that needs earlier rows can make the count advance one row at a time. A table COPY reports the table OID in `relid`. A query COPY reports zero. The session's login role, roles that inherit its privileges, superusers and roles with `pg_read_all_stats` can see the details. Other roles can see the PID and database.

```sql execute
SELECT pid, datname, relid, command, bytes_processed, tuples_processed
FROM pg_catalog.pg_stat_progress_copy;
```

`pg_catalog.pg_stat_progress_analyze` shows the table and phase of a running `ANALYZE`. A row appears after the command locks its target and disappears when the command finishes or is cancelled. An ordinary inheritance parent is sampled first on its own. While the command waits for a child, it reports `acquiring inherited sample rows` and retains the block counts from the local sample. A partitioned parent proceeds directly to the inherited sample. The block counters describe the relation being sampled, and the child counters cover the tables that have storage. The same session privileges and statistics snapshot rules as for COPY apply.

During `computing extended statistics`, `ext_stats_total` counts the statistics objects on the target table and `ext_stats_computed` counts the objects computed for the current sample. A disabled object or an object missing a required column can leave the computed count below the total.

`pg_stats.correlation` measures how closely the physical order of sampled rows follows the column's sort order. An ascending sample gives 1 and a descending sample with distinct values gives −1. Equal values keep their sample order. For an ordered column with at least two retained non-null values, the corresponding `pg_statistic` slot has kind 3 and records the less-than operator and its collation. Local and inherited samples have separate coefficients.

During `computing statistics`, a full-table `ANALYZE` evaluates index expressions on its local sample. For a partial index, only rows that satisfy its predicate contribute. The resulting distributions appear under the index name in `pg_stats` and under the index OID in `pg_statistic`. Naming individual table columns in `ANALYZE` preserves the index’s expression distributions. After `ALTER TABLE index_name RENAME COLUMN old_name TO new_name`, `pg_stats` shows the existing distribution under the new column name.

```sql execute
SELECT pid, relid, phase, sample_blks_scanned, sample_blks_total,
       child_tables_done, child_tables_total, current_child_table_relid
FROM pg_catalog.pg_stat_progress_analyze;
```

`pg_catalog.pg_stat_progress_vacuum` shows the relation being processed by an ordinary `VACUUM`. During the heap scan, `heap_blks_scanned` counts visited blocks, including blocks occupied only by deleted or rolled-back row versions. `heap_blks_total` gives the size of the relation in blocks. From the start of that scan, `max_dead_tuple_bytes` reports the running session’s `maintenance_work_mem` in bytes, including for a table with no indexes. The first heap pass also prunes obsolete row versions. Once heap cleanup finishes, `heap_blks_vacuumed` reaches that total, including when the table has no indexes. When an indexed heap has dead line pointers, `num_dead_item_ids` counts the tuple locations collected for the current index pass and `dead_tuple_bytes` gives the memory occupied by that list. Each completed pass increments `index_vacuum_count`. VACUUM then frees the recorded locations. If the list fills, VACUUM processes it before it resumes the heap scan. During final index cleanup, `indexes_total` counts the table’s declared indexes, including constraint indexes. Each index advances `indexes_processed` when its cleanup finishes, even when two indexes share a column. Both counters return to zero after index cleanup. Cancelling while `VACUUM` waits to publish the table’s row count preserves the previous count. The progress row disappears on completion or cancellation. Other sessions can see the backend and database. The same privileges that expose COPY progress also expose the relation, phase and counters.

Use `VACUUM (INDEX_CLEANUP ON) table_name` to collect obsolete entries from the table’s stored B-tree indexes, including expression indexes. `INDEX_CLEANUP OFF` defers index cleanup while still processing the heap. When an insert or update rolls back, VACUUM can remove its abandoned tuple header. On an indexed table, its location stays reserved until VACUUM finishes cleaning every index. A row inserted in a released savepoint still belongs to the running transaction. An open cursor or a transaction holding an older snapshot keeps the committed row versions it can still read. After the last such snapshot is released, VACUUM can reclaim the versions retired by a committed update or delete.

```sql execute
SELECT pid, relid, phase, heap_blks_total, heap_blks_scanned, heap_blks_vacuumed
FROM pg_catalog.pg_stat_progress_vacuum;
```

`pg_catalog.pg_stat_progress_cluster` shows the table being rewritten by `CLUSTER` or `VACUUM FULL`. The sequential scan reports heap blocks and tuples read. During a sort, `heap_tuples_written` advances as rows take their positions in the replacement heap. A sequential scan leaves `cluster_index_relid` at zero, including when the sort follows an index definition. During the rebuild, `index_rebuild_count` counts completed indexes. The row disappears when the rewrite finishes, fails or is cancelled. Other sessions see the same privilege restrictions as for COPY progress.

```sql execute
SELECT pid, relid, command, phase, heap_tuples_scanned, heap_tuples_written,
       heap_blks_total, heap_blks_scanned, index_rebuild_count
FROM pg_catalog.pg_stat_progress_cluster;
```

`pg_catalog.pg_stat_progress_create_index` shows the target table and current phase of `CREATE INDEX` and `REINDEX`. For an ordinary creation, `index_relid` is zero. For an ordinary rebuild, it is the OID of the index currently being rebuilt. `CREATE INDEX CONCURRENTLY` reports the new index. `REINDEX CONCURRENTLY` reports the original index during the first writer wait and the replacement during its scan. The wait phases report the number of transactions to wait for in `lockers_total`, the number that finished in `lockers_done` and the current blocker in `current_locker_pid`. A table with several indexes reports them one at a time. During the heap scan, `blocks_total` and `blocks_done` refer to the table currently being scanned. During B-tree loading, `tuples_total` and `tuples_done` count keys admitted by the index predicate, including keys with SQL null attributes. `relid` remains the root table throughout a partitioned build. The partition total includes indirect descendants. Attaching an existing partitioned index advances the completed count once and reuses its subtree. Progress uses the observing transaction's statistics snapshot. Call `pg_stat_clear_snapshot()` to read current progress again within the same transaction.

```sql execute
SELECT pid, relid, command, phase, blocks_done, blocks_total,
       tuples_done, tuples_total, partitions_done, partitions_total
FROM pg_catalog.pg_stat_progress_create_index;
```

`pg_catalog.pg_stat_progress_basebackup` shows one row for each active full or incremental backup. Use its PID to find the sender in `pg_stat_activity`. While the repository receives the database image, `backup_streamed` counts bytes written to new repository objects, including the inventory. An incremental backup can reuse objects from its parent. The streaming capture does not precompute a byte estimate, so `backup_total` is null. The image occupies one stream, and `tablespaces_streamed` reaches one when the last object has been written. Publication, cancellation, failure during capture and dropping a job remove its row. The login that started the capture and roles with `pg_read_all_stats` can see its counters.

```sql execute
SELECT pid, phase, backup_total, backup_streamed, tablespaces_total, tablespaces_streamed
FROM pg_catalog.pg_stat_progress_basebackup;
```

`backend_xmin` reports the oldest transaction ID covered by the session's active or retained snapshots. At `READ COMMITTED` it returns to null between statements once the last cursor releases its snapshot. At `REPEATABLE READ` and `SERIALIZABLE` the session retains its first accepted snapshot until the transaction ends. A `SERIALIZABLE READ ONLY DEFERRABLE` session reports `IPC` and `SafeSnapshot` while it waits for concurrent writers. Its `backend_xmin` follows the snapshot being considered, even while its own `backend_xid` is null.

### Tracking function calls

Set `track_functions` to `pl` to collect PL/pgSQL calls or to `all` to include executed SQL functions. The default is `none`. A superuser or a role with `SET` on the parameter can change it. For example, `GRANT SET ON PARAMETER track_functions TO analyst` delegates that permission. Inlined SQL functions and strict functions that return early on null input do not enter the routine.

`pg_catalog.pg_stat_xact_user_functions` shows calls the current session has yet to report. `pg_catalog.pg_stat_user_functions` shows published counters shared by sessions of the same open database in one process. Other processes maintain independent counters, even when they open the same database file. Both views return one row per tracked overload with statistics.

| Column | Type | Meaning |
| --- | --- | --- |
| `funcid` | `oid` | The overload's `pg_proc` OID. Use `regprocedure` with the argument types to select an overload. |
| `schemaname` | `name` | Schema containing the routine |
| `funcname` | `name` | Routine name |
| `calls` | `bigint` | Successful returns, including each recursive return |
| `total_time` | `double precision` | Milliseconds including tracked callees. Overlapping recursive intervals count once. |
| `self_time` | `double precision` | Milliseconds excluding time charged to tracked callees |

For one overload, `pg_stat_get_function_calls(oid)`, `pg_stat_get_function_total_time(oid)` and `pg_stat_get_function_self_time(oid)` return the corresponding published columns. Use `pg_stat_get_xact_function_calls(oid)`, `pg_stat_get_xact_function_total_time(oid)` and `pg_stat_get_xact_function_self_time(oid)` for pending values. Each returns null when the requested entry is absent.

The session reports completed calls when it becomes idle outside a transaction, normally at most once per second, and when it closes. `pg_stat_force_next_flush()` requests publication at the next such idle point. A procedure can commit or roll back and keep running. Its pending counts stay local until control returns to the client outside a transaction. Rolling back a data change leaves completed calls intact. If an outer routine raises an error, successful inner calls still count.

With the default `stats_fetch_consistency = 'cache'`, repeated reads of the same published function counters use the first result in the transaction. Choose `none` for a new read each time, or `snapshot` to capture the published counters together on first access. `pg_stat_get_snapshot_timestamp()` returns the capture time of a complete snapshot and otherwise returns null. Call `pg_stat_clear_snapshot()` to release the current snapshot or cached results.

`pg_stat_reset_single_function_counters(oid)` clears the published counts and times for one function. By default only superusers can execute it. The owner can grant `EXECUTE` to other roles. A reset leaves pending calls and existing readers' snapshots intact. Renaming a function or replacing its body preserves its counters. A committed drop retires them. Full and incremental backups preserve functions, stored queries and grants. Restored databases collect their own runtime statistics.

```sql execute
SET track_functions = 'pl';
CREATE FUNCTION doubled(i integer) RETURNS integer LANGUAGE plpgsql AS $$
BEGIN
    RETURN i * 2;
END;
$$;
BEGIN;
SELECT doubled(6);
SELECT funcname, calls FROM pg_catalog.pg_stat_xact_user_functions
WHERE funcid = 'doubled(integer)'::regprocedure;
SELECT pg_catalog.pg_stat_force_next_flush();
COMMIT;
SELECT funcname, calls, total_time, self_time FROM pg_catalog.pg_stat_user_functions
WHERE funcid = 'doubled(integer)'::regprocedure;
DROP FUNCTION doubled(integer);
RESET track_functions;
```

### Tracking table changes

Use the following functions to inspect table writes and maintenance.

| Function | Result |
| --- | --- |
| `pg_stat_get_xact_tuples_inserted(oid)` | `bigint` |
| `pg_stat_get_xact_tuples_updated(oid)` | `bigint` |
| `pg_stat_get_xact_tuples_hot_updated(oid)` | `bigint` |
| `pg_stat_get_live_tuples(oid)` | `bigint` |
| `pg_stat_get_analyze_count(oid)` | `bigint` |
| `pg_stat_force_next_flush()` | `void` |
| `pg_stat_reset_single_table_counters(oid)` | `void` |

Cast a table name to `regclass` to resolve it to its OID. An unqualified name follows the search path. Use a schema-qualified name such as `'sales.inventory'::regclass` to select a specific table.

With `track_counts` enabled, the transaction counters include writes by the current session. Published insert, update and delete counts include attempts that rolled back. Live and dead tuple estimates reflect the outcome. `pg_stat_force_next_flush()` requests a flush at the next opportunity after the transaction ends.

When a session reports a committed `TRUNCATE`, the old population is cleared. Another write to that table committed by the same session before the flush can replace the pending reset. Rolling back `TRUNCATE` restores the earlier population. A full `ANALYZE` refreshes the estimates and resets the count of changes since analysis. `VACUUM` updates the estimates and resets the number of inserts since vacuum. Each manual or automatic maintenance run contributes its elapsed time rounded up to whole milliseconds.

`pg_stat_reset_single_table_counters(oid)` clears the published counters for one relation. By default only superusers can call it. A role with an explicit `EXECUTE` grant can also call it. Full and incremental restores preserve stored queries that read counters. Each restored database starts collecting its own statistics.

```sql
CREATE TABLE inventory (id integer PRIMARY KEY, units integer);
BEGIN;
INSERT INTO inventory VALUES (1, 10);
UPDATE inventory SET units = units + 1 WHERE id = 1;
SELECT pg_stat_get_xact_tuples_inserted('inventory'::regclass) AS inserted,
       pg_stat_get_xact_tuples_updated('inventory'::regclass) AS updated,
       pg_stat_get_xact_tuples_hot_updated('inventory'::regclass) AS heap_only;
SELECT pg_stat_force_next_flush();
COMMIT;
ANALYZE inventory;
SELECT pg_stat_get_live_tuples('inventory'::regclass) AS live,
       pg_stat_get_analyze_count('inventory'::regclass) AS analyses;
DROP TABLE inventory;
```

The first query reports one insert, one update and one heap-only update. An update is heap-only when its new tuple remains on the same page and all indexed inputs are unchanged. These inputs include columns used in index expressions, predicates and included columns. An update that moves the row to another page increments `pg_stat_get_tuples_newpage_updated`.

### Reading table and index activity

Use `pg_stat_user_tables` to compare sequential and indexed reads and `pg_stat_user_indexes` to see which index supplied a row. The `pg_stat_all_tables` and `pg_stat_all_indexes` views include system relations. The `pg_stat_sys_tables` and `pg_stat_sys_indexes` views select system relations. The corresponding `pg_stat_xact_all_tables`, `pg_stat_xact_sys_tables` and `pg_stat_xact_user_tables` views report work the current session has yet to publish.

Each table view returns one row per table or materialized view, including graph label tables. Each index view returns one row per index. The schema and relation identifiers match `pg_class`.

| Views | Columns | SQL type |
|---|---|---|
| All | `relid` | `oid` |
| All | `schemaname`, `relname` | `name` |
| All | `idx_scan`, `idx_tup_fetch` | `bigint` |
| Index | `indexrelid`, `indexrelname` | `oid`, `name`, respectively |
| Index | `idx_tup_read` | `bigint` |
| Table, including transaction views | `seq_scan`, `seq_tup_read`, `n_tup_ins`, `n_tup_upd`, `n_tup_del`, `n_tup_hot_upd`, `n_tup_newpage_upd` | `bigint` |
| Cumulative table and index | `last_idx_scan` | `timestamp with time zone` |
| Cumulative table | `last_seq_scan`, `last_vacuum`, `last_autovacuum`, `last_analyze`, `last_autoanalyze` | `timestamp with time zone` |
| Cumulative table | `n_live_tup`, `n_dead_tup`, `n_mod_since_analyze`, `n_ins_since_vacuum`, `vacuum_count`, `autovacuum_count`, `analyze_count`, `autoanalyze_count` | `bigint` |
| Cumulative table | `total_vacuum_time`, `total_autovacuum_time`, `total_analyze_time`, `total_autoanalyze_time` | `double precision` in milliseconds |

A sequential scan counts visible tuples before filtering. A primary key lookup increments the scan count even when it finds no row. In a simple index scan, `idx_tup_read` counts entries and `idx_tup_fetch` counts live rows retrieved by identity. An indexed column cache can supply the values for such a row. In a bitmap scan each contributing index counts its own entries, and the table counts the distinct heap rows visited. A `LIMIT` can stop those visits after the bitmap is complete. A table without indexes has NULL index totals. Scan timestamps use the most recent transaction stop time for the published counts. A scan time is NULL until the first scan is reported.

Scan counts survive rollback. Resetting the table clears its own statistics. To reset an index, pass its `indexrelid` to `pg_stat_reset_single_table_counters`. Renaming an index preserves its history. Committing its removal retires that history.

```sql
CREATE TABLE activity_sample (id integer PRIMARY KEY, units integer);
INSERT INTO activity_sample VALUES (1, 5), (2, 8);
BEGIN;
SELECT units FROM activity_sample WHERE id = 2;
SELECT idx_scan, idx_tup_fetch FROM pg_catalog.pg_stat_xact_user_tables
WHERE relid = 'activity_sample'::regclass;
SELECT pg_catalog.pg_stat_force_next_flush();
COMMIT;
SELECT indexrelname, idx_scan, idx_tup_read, idx_tup_fetch
FROM pg_catalog.pg_stat_user_indexes WHERE relid = 'activity_sample'::regclass;
DROP TABLE activity_sample;
```

### Reading relation I/O statistics

`pg_statio_user_tables` reports heap and index block activity for user tables. `pg_statio_user_indexes` breaks down the index totals. `pg_statio_user_sequences` reports reads of shared sequence positions. Replace `user` with `sys` for system objects or `all` for both groups.

```sql
CREATE SEQUENCE io_sample CACHE 2;
SELECT nextval('io_sample');
SELECT nextval('io_sample');
SELECT pg_catalog.pg_stat_force_next_flush();
SELECT relname, blks_hit, blks_read
FROM pg_catalog.pg_statio_user_sequences
WHERE relid = 'io_sample'::regclass;
DROP SEQUENCE io_sample;
```

The first call reserves a block of values from the shared sequence position. The next call consumes a value from the session reservation. It requires no further access to the shared position. `currval` and `lastval` read session state.

For a DiskANN index, `idx_blks_read` counts logical graph pages supplied by the provider and `idx_blks_hit` counts pages served from the index cache. `pg_stat_get_blocks_fetched(oid)` returns their sum and `pg_stat_get_blocks_hit(oid)` returns the hits. The counts describe page requests at the storage interface. A provider may satisfy a read from its own cache. Operations with no attributable page observations contribute no blocks. Table rows and index entries are counted separately in the activity views. Unavailable TOAST relations and empty index groups have NULL totals.

Full and incremental backups capture the same sequence state at a given snapshot. An in-memory database records the current position. A persistent database records the durable reservation, which can run ahead of the live position kept on the host. After restore, `nextval` can skip unused values in that reservation. Resolving an unrelated prepared transaction leaves this position unchanged.

Restores retain index definitions. Restored databases start collecting their own statistics on first use.

### Reading database statistics

Query `pg_stat_database` for connections, completed transactions, tuple activity and temporary file use. Query `pg_stat_database_conflicts` for recovery cancellations by cause. To read an individual counter, pass the database OID to its accessor, such as `pg_stat_get_db_xact_commit(datid)`. A NULL argument returns NULL. For an unknown OID, numeric accessors return zero and timestamp accessors return NULL.

Each view returns one row per database with `datid` of type `oid` and `datname` of type `name`. The extra row in `pg_stat_database` represents shared objects and has OID zero, a NULL name and zero connections. `numbackends` is an `integer`. Counts and byte totals are `bigint`. Durations are `double precision` milliseconds. `checksum_last_failure` and `stats_reset` are `timestamp with time zone` values and remain NULL until the corresponding event.

`numbackends` uses the same activity snapshot as `pg_stat_activity`. Transaction totals count completed outer transactions. Tuple activity includes operations rolled back to a savepoint or at the end of a transaction. Temporary file usage is charged to the session that created the file when its last handle closes. The byte count includes encryption and framing. Database block totals use the page requests recorded for individual relations. Operations without an attributable measurement leave the corresponding counter unchanged.

`pg_stat_force_next_flush()` requests publication at transaction completion. If the session has only transaction outcomes and elapsed time to report, it consumes the request and carries those totals forward. The totals become visible with the next report of activity or when the session closes. To reread published activity in the same transaction, call `pg_stat_clear_snapshot()`.

`pg_stat_reset()` resets the current database's published counters, including table, index, sequence and function statistics. A single-object reset updates the database reset timestamp and leaves the database totals intact. Calling `pg_stat_reset()` without `EXECUTE` privilege raises SQLSTATE `42501`.

Full and incremental backups preserve stored queries and grants on statistics functions. Each restored database collects its own runtime statistics.

```sql execute
SELECT datname, numbackends, xact_commit, xact_rollback,
       tup_inserted, tup_updated, tup_deleted, temp_files, temp_bytes
FROM pg_catalog.pg_stat_database
WHERE datname = current_database();
```

### Reading server and backend statistics

Query `pg_stat_io` for I/O grouped by backend type, object and context. Use `pg_stat_wal` for server-wide WAL activity. To inspect one backend, pass its integer process ID to `pg_stat_get_backend_io(pid)` or `pg_stat_get_backend_wal(pid)`. Use `pg_backend_pid()` for the current session.

The I/O functions return one row per applicable group. The WAL functions return a record with `wal_records`, `wal_fpi`, `wal_bytes`, `wal_buffers_full` and `stats_reset`. In both reports, counts are `bigint`, byte totals are `numeric`, and the reset time is a `timestamp with time zone`. I/O times are `double precision` milliseconds. A NULL operation field means the operation does not apply to that group. Zero means no work has been recorded since the last reset.

For a DiskANN query, `read_bytes` counts the uncompressed pages supplied to the graph reader. With `track_io_timing` enabled, `read_time` measures milliseconds spent fetching those pages, excluding the caller's validation and copy work. The operating system or storage backend can serve those requests from a cache. The graph cache counts each new admission in `pg_stat_bgwriter.buffers_alloc` and each displaced entry in `pg_stat_io.evictions`. A pinned page can outlive its cache entry. A shared sequence reservation contributes a hit. Later values taken from that reservation require no additional I/O.

For file-backed SQLite databases, `pg_stat_checkpointer` reports requests from the WAL hook and completed passive checkpoints. Multiple requests can share a checkpoint. A reader can delay completion. SQLite reports cumulative progress through the log. It provides no separate write and sync times or per-call count of newly written buffers, so those counters receive no observations.

`pg_stat_wal` and `pg_stat_get_backend_wal(pid)` report WAL records, full-page images and bytes. SQLite frames and redb commits do not identify PostgreSQL WAL records. `pg_stat_archiver`, `pg_stat_bgwriter`, `pg_stat_slru` and `pg_stat_recovery_prefetch` report their respective activity groups. A database with no corresponding activity retains the initial counters and NULL event details. Recovery prefetch always reads the current state.

A caller with execution privileges can reset one group with `pg_stat_reset_shared(target)`. The targets are `archiver`, `bgwriter`, `checkpointer`, `io`, `recovery_prefetch`, `slru` and `wal`. A NULL target resets all seven. Use `pg_stat_reset_slru(name)` for one SLRU group and `pg_stat_reset_backend_stats(pid)` for an individual backend's I/O and WAL counters. Backend and shared resets are independent. To refresh a cached observation in the same transaction, call `pg_stat_clear_snapshot()`.

Full and incremental restores retain stored views and privileges. Each restored database and each new backend collect their own observations.

Reset functions require `EXECUTE` privilege. A missing privilege raises SQLSTATE `42501`. An unknown or incorrectly capitalized shared target raises `22023`. `pg_stat_reset_slru` matches the `name` column of `pg_stat_slru` exactly, resets `other` for an unknown name and resets all groups for NULL. For a NULL or unknown PID, the I/O function returns no rows, the WAL function returns NULL and the backend reset changes no counters.

```sql execute
SELECT object, context, reads, read_bytes, read_time, hits
FROM pg_catalog.pg_stat_get_backend_io(pg_backend_pid())
WHERE object = 'relation'
ORDER BY context;
```

### Inspecting session memory

`pg_catalog.pg_backend_memory_contexts` shows memory owned by the current database session. Each row identifies a context, its position in the tree and its used, free and total bytes. The last element of `path` identifies the context within that snapshot. Drop the last element to find its parent in the same snapshot.

```sql execute
SELECT name, level, used_bytes, free_bytes, total_bytes
FROM pg_catalog.pg_backend_memory_contexts
WHERE level = 1;
```

A prepared statement retains a `CachedPlanSource` until it is deallocated. A cached generic plan has its own `CachedPlan` context. An open cursor appears under `TopPortalContext` with its name in `ident`. During `FETCH`, its `ExecutorState` appears beneath the named portal. At commit, a `WITH HOLD` cursor releases that executor and retains its rows in a `PortalHoldContext` under `TopPortalContext`. Closing the cursor releases those rows.

A transaction owns a `TopTransactionContext`. Each active savepoint has a nested `CurTransactionContext` for the state it needs to roll back. Releasing a savepoint removes its context. Rolling back to a savepoint removes its descendants.

The view and `pg_catalog.pg_get_backend_memory_contexts()` are available by default to roles that inherit `pg_read_all_stats`. Full and incremental backups preserve grants on both objects. A restored connection reports its own session memory.

### Inspecting shared memory

`pg_catalog.pg_shmem_allocations` reports the byte offset and size of each named allocation in the database's shared mapping. The row named `<anonymous>` accounts for allocated bytes outside those regions. The row with a null name gives the offset and size of the unused space. A database without a shared mapping reports zero bytes in both rows.

```sql execute
SELECT name, off, size, allocated_size
FROM pg_catalog.pg_shmem_allocations
ORDER BY off NULLS LAST;
```

Use `pg_catalog.pg_numa_available()` to check whether the host supports NUMA queries. On a supported host, `pg_catalog.pg_shmem_allocations_numa` reports the number of bytes on each node for each named allocation. A null node accounts for pages with no assigned node. Page counts include partially covered pages. By default, members who inherit `pg_read_all_stats` can read both views. Reading a view requires `SELECT` on the view and `EXECUTE` on its underlying function.

## Savepoints

```sql
BEGIN;
INSERT INTO audit_log (message) VALUES ('begin import');
SAVEPOINT optional_rows;
INSERT INTO optional_data (id) VALUES (1);
ROLLBACK TO SAVEPOINT optional_rows;
RELEASE SAVEPOINT optional_rows;
COMMIT;
```

Rolling back to a savepoint keeps the transaction active and discards changes after that point. Releasing removes the savepoint marker without committing the outer transaction.

## Asynchronous notifications

### Syntax

```text
LISTEN channel;
NOTIFY channel [, 'payload'];
UNLISTEN channel;
UNLISTEN *;
SELECT pg_notify(channel, payload);
SELECT pg_backend_pid();
SELECT * FROM pg_listening_channels();
SELECT pg_notification_queue_usage();
```

### Arguments

The command form takes an SQL identifier as its channel. `pg_notify` accepts text expressions; a NULL payload becomes the empty string, while a NULL or empty channel is invalid. Channel names must be shorter than 64 UTF-8 bytes, and payloads must be shorter than 8,000 UTF-8 bytes.

### Result and effects

`LISTEN`, `UNLISTEN`, and `NOTIFY` return no rows and are legal in read-only transactions. `LISTEN` and `UNLISTEN` change the current session's subscriptions only when the outer transaction commits, while rollback restores the prior subscription set. `NOTIFY` queues delivery until that same boundary; rollback or savepoint rollback removes the affected pending messages, and identical channel-and-payload pairs in one transaction collapse to the first occurrence while distinct payloads retain order. A transaction that both subscribes and sends uses its final subscription set when its messages commit. That final set also filters messages received while the listener transaction was open, without retracting messages that were already queued before the transaction began.

Committed messages append once to a bounded database-scoped queue and reach subscribed `Engine::new_session()` sessions and independently opened engines through per-session cursors. Native processes opening the same file-backed database coordinate through a versioned sidecar queue, database-wide backend-process identifier allocation, process-liveness leases, and loopback wake hints. Opaque storage identities and targets without native process coordination retain the in-process queue and process-local identifier allocation.

File-backed notification effects commit atomically with the main data through a bounded publication record. A surviving listener recovers the original sender identifier, messages and committed subscription changes if the sender disappears before the sidecar publication or wake signal finishes. Recovery does not depend on the listener's SQL snapshot and does not deliver historical messages to a session that only subscribes afterwards. A failure after the main commit reports that the transaction committed and notification completion awaits recovery, including a delivery failure of the process's background poll between the publication and the committing session's own delivery; it does not undo the data. This is publication recovery, not an application-level acknowledgement or replay guarantee after all listeners disappear.

An indeterminate commit retains its original evaluated notification effects for later COMMIT/ROLLBACK resolution. Other sessions can recover a committed main transaction and receive its notifications before the sender resolves its receipt. An alive, still-uncommitted attempt preserves publication order: later publishers honor cancellation and the existing bounded registry wait, while ordinary listener polling and transaction completion remain available.

`Engine::poll_sql_notifications()` imports committed cross-process messages without draining them, `Engine::wait_for_sql_notifications(timeout)` blocks until a message is ready or the timeout expires, and `Engine::take_sql_notifications()` drains `SQLNotification` values containing `process_id`, `channel`, and `payload`. Polling, waiting, or draining while that session has an open transaction does not expose newly received messages; commit or rollback makes them available. `DISCARD ALL` removes every subscription.

`pg_backend_pid()` returns the positive identifier used in `SQLNotification::process_id`. `pg_listening_channels()` returns the current committed subscriptions. `pg_notify` follows the same transactional queue path as `NOTIFY` and returns PostgreSQL's non-null, zero-width `void` pseudo-value; `void` renders as an empty field but has no equality or ordering operator and cannot be a stored relation column. `pg_notification_queue_usage()` returns the fraction of the PostgreSQL-sized 8 GiB page queue retained by listener cursors.

An open transaction in a subscribed session retains its queue cursor so messages remain available under the transaction's final subscription set. Queue entries are reclaimed after every live listener advances past them; a commit that would overrun the bounded queue fails atomically, and a sender receives PostgreSQL-compatible throttled warnings once an old listener transaction keeps at least half of the queue occupied.

An embedding server can translate each drained `SQLNotification` to the existing `uqa-pg-wire` `NotificationResponse` codec. UQA Engine does not itself own a client socket or automatically forward messages on one.

### Errors

A payload of 8,000 bytes or more reports SQLSTATE `22023` as `payload string too long`; a channel of 64 bytes or more reports `22023` as `channel name too long`, and an empty channel reports `22023` as `channel name cannot be empty`. Automatic forwarding by an embedding PostgreSQL server remains outside the engine API.

### Example

```sql execute
LISTEN manual_events;
NOTIFY manual_events, 'ready';
UNLISTEN manual_events;
```

## Session isolation

Every `Engine::new_session()` has independent transaction state, parameters, prepared statements, statement cache, sequence session state, notification subscriptions and receive queue, open portals, effective role, random seed, notices, and cancellation token. Sessions share durable catalog and row state, the database-scoped notification coordinator, and runtime function registries.

Do not use one session concurrently as if it were multiple transaction contexts. Create a session per independent SQL conversation.

## Prepared statements

```sql
PREPARE find_task (text) AS
SELECT task_id, title
FROM tasks
WHERE state = $1
ORDER BY task_id;

EXECUTE find_task('open');
DEALLOCATE find_task;
```

`PREPARE name (type, ...) AS statement` declares positional value parameters. `EXECUTE name (expression, ...)` requires the statement's parameter count when the statement has parameters and applies SQL assignment conversions to declared types. For a statement with no parameters, SQL EXECUTE ignores any supplied argument expressions without analyzing or evaluating them. Those types survive every execution, including `NULL` values, and determine overload selection and result metadata. Declaration modifiers are validated but do not impose parameter length, precision, or scale limits; domain declarations retain their own constraints. Scalar and array domain conversions preserve PostgreSQL's distinction between input conversion and runtime constraint checks.

Declared catalog parameter types are resolved by their original identities at execution, before argument conversion. Dropping a declared type causes `XX000` with its original OID, including when its parameter is unused and receives NULL; an array reports its own type OID. Renaming a type preserves its identity, and a replacement with the same name does not restore the removed declaration. Rolling back a removal restores the original type for subsequent execution. Host prepared statements use the same declaration binding.

The type list is optional. An omitted type or an explicit `unknown` is inferred from the parameter's expression or assignment context, including casts, operators, routine arguments, Boolean predicates, arrays, CTEs, set operations, and DML target columns. A bare output parameter defaults to `text`. Inference follows occurrence order: `SELECT $1::integer, $1` determines an integer parameter, while `SELECT $1, $1::integer` reports `42P08` because the earlier unresolved output occurrence conflicts with the later integer deduction. Unresolved parameter slots report `42P18`.

Preparation binds relation and column references, validates expression types, and records the result schema without executing the statement. Query optimization is deferred until execution. After catalog invalidation, replanning must preserve the result column names, type identities, and type modifiers; a changed result descriptor reports `0A000` with `cached plan must not change result type`.

Host preparation of EXPLAIN analyzes the contained query or data-modifying statement, including assignment targets, CTEs, subqueries, RETURNING and array subscripts. Parameters retain the contained statement's inferred types and input-error order. CREATE TABLE AS and DECLARE query inputs receive the same analysis directly and inside EXPLAIN. Preparing EXPLAIN ANALYZE does not execute its body; an input-analysis failure aborts the active transaction or savepoint through the ordinary prepared-request boundary.

EXPLAIN retains prepared view and folded CTE inputs for physical descriptions, native cost estimates and optional ANALYZE execution. A named view's estimates follow its executable query and lexical CTE scope. ANALYZE executes the retained input once and preserves volatile output effects even when an outer projection does not return those columns. Without ANALYZE, the described plan is not executed; EXPLAIN EXECUTE still evaluates its supplied arguments during planning.

With COSTS enabled, `Node Estimates` describes the native query and source costs captured during the root estimate's traversal. TEXT indents children; JSON, XML and YAML supply zero-based `Node ID` and `Parent Node ID` fields, with the root at zero and every parent preceding its children. A `Named Query` node identifies a named source backed by a retained executable query, including a view or folded CTE, and its children describe that selected input. Shared CTE producers are charged once in their defining query. Each node reports estimated startup cost, total cost and rows. Costs are displayed with two decimal places. A retained query output descriptor supplies `Plan Width`. For a projection of table fields with local `ANALYZE` statistics, the planner sums the measured widths of the projected fields in output order. Both the scan and its immediate query report that width. A source with neither an output descriptor nor a measured projection omits the width. CTE names retain their lexical visibility, including shadowing and repeated references, and child costs describe one invocation before an enclosing consumer applies its multiplicity. These identifiers belong to the captured estimates and are not runtime operator identities. COSTS FALSE omits this section and does not collect its statistics.

EXPLAIN ANALYZE reports the root execution's actual rows and loops. With TIMING enabled, startup measures production of the first delivered row and total measures the completed invocation, excluding result materialization and requested output serialization. An executed empty result has one loop; CREATE TABLE AS and materialized-view sources requested WITH NO DATA have zero loops. TIMING FALSE omits the node's time fields and does not read its measurement clock. SUMMARY independently controls statement planning and execution times. Relation destinations retain ordinary borrowed-storage collection, row demand and error cleanup while measuring their source.

With BUFFERS enabled, ANALYZE reports the root plan's actual temporary-file reads and writes as `Temp Read Blocks` and `Temp Written Blocks` in JSON, XML and YAML, including zero totals. TEXT prints positive counts under `Buffers: temp`. Counts come from completed native temporary-file block operations; the file producer determines its block width. Reopened readers and partial-block replacements contribute their actual operations. Failed publication does not count as a completed write. Result destinations and serialization are outside the root plan's observation; an enclosing query still includes its nested calls' complete work. Without ANALYZE, executable plans report zero execution totals in the structured formats. BUFFERS FALSE omits these fields.

This instrumentation covers UQA-owned temporary block files on Memory, native SQLite, SQLite Key/Value and redb. It excludes the providers' internal page caches, SQLite private temporary indexes and WAL generation. Shared/local page and WAL counters are unavailable and omitted; a zero temporary-file count means no measured block operations, not that every underlying provider performed no I/O. The same coverage applies to Planning, Serialization and Node Executions.

BUFFERS also supplies a separate `Planning` group for native optimization and physical descriptions, including EXPLAIN EXECUTE parameter evaluation and prepared-plan selection. Planning closes before ANALYZE begins. Requested SERIALIZE measures each row's conversion separately under `Serialization`, including catalog lookups performed by that conversion; relation destinations retain zero serialization work. JSON, XML and YAML include the requested zero block totals, while TEXT omits empty buffer groups. These groups do not require SUMMARY or operator TIMING. Their structured I/O time fields use the final `track_io_timing` setting, including changes made while evaluating EXECUTE arguments or running the explained query.

The Boolean session parameter `track_io_timing` defaults to `off` and requires superuser authority to change. When enabled at an I/O operation's start, it measures the physical read or write independently of EXPLAIN TIMING. JSON, XML and YAML include `Temp I/O Read Time` and `Temp I/O Write Time` in milliseconds when the setting is enabled at rendering; TEXT prints positive measured durations under `I/O Timings: temp`. The live setting follows SET, SET LOCAL, startup values, function-local settings, RESET and transaction or savepoint restoration. Nested execution and worker requests share their invoking session's setting; unrelated sessions keep their own counters and clock policy.

For direct table reads, `EXPLAIN` shows the selected `Seq Scan`, `Index Scan` or `Index Only Scan` in TEXT, JSON, XML and YAML. The scan identifies the table and any selected index. `VERBOSE` includes the schema and lists target expressions under `Output`. A direct scan uses the range's column names. Sorting can add input expressions that the query does not return, and row locking adds the tuple identifier. An index lookup shows its `Index Cond` and a sequential scan with a predicate shows its `Filter`. A limit or row lock appears above the scan. Plain `EXPLAIN` selects a plan without reading its results.

When choosing between a sequential scan and an index, the planner considers the measured table size, column distribution and requested row count. An index built on a populated table can change the row and page estimates. A sequential scan may cost less than even a unique index lookup on a small table.

With `ANALYZE`, a reader that can project indexed columns also reports `Index-only Rows` and `Heap Fetches` in `Node Executions`. These count row identities served by index entries and by fetching the underlying document, respectively. An empty lookup counts zero of each. A cold index after reopen can require a document read even when the plan calls for an index-only scan. The counters measure reads before later filters and do not imply a physical disk access.

`Node Executions` reports constructed native source and query-pipeline instances during ANALYZE. Each record has a local `Execution ID`, `Node Type`, average `Actual Rows` per loop and `Actual Loops`; TIMING additionally supplies average startup and total milliseconds. A consumed empty instance has one loop, while an instance that is never pulled has zero. Successful rewind starts a new loop. Timings cover the instance's open, pull, rewind and close operations, including its upstream input and excluding downstream aggregate or result collection; construction before publication is outside that instance's clock. A record is a runtime instance, so repeated lateral construction produces separate records. Its identifier does not reference `Node Estimates`.

With BUFFERS, each native execution record also reports its actual temporary-file block reads and writes over those operations, including upstream work and excluding downstream handoffs. These counts and physical I/O durations are totals across loops; they are not divided by the loop count. Nested instances can observe the same upstream work, so adding their counts does not produce the root total. Parallel instances retain separate counters, and retained cursor inputs attach each pull to its current FETCH request. Completed invocation captures retain no mutable execution records and cannot attribute later work or failures to an enclosing invocation. The `track_io_timing` visibility rules apply independently of operator TIMING.

Retained cursor work belongs to the invocation that requests each FETCH, including when the cursor was opened before ANALYZE. Nested invocations contribute to their active ancestors, and completing an explanation freezes its records even if a cursor remains open. Record storage and retained measurement adapters use the existing read allowance and cancellation owners. A rejected or incomplete measurement fails the explanation while preserving the original execution or cleanup error.

Preparation also reads unknown literals through their selected input functions. For example, `'now'::timestamptz` retains the preparation transaction's timestamp, an enum literal retains its label identity, and a `regclass` literal retains the resolved relation OID. Typed text conversions and executable calls remain runtime operations. Parameter conversions and scalar-domain coercion constraints are checked during execution. An unknown domain-array literal instead runs element-domain input checks during preparation and retains the accepted array; repeated EXECUTE does not repeat those input checks. Adding or removing a domain CHECK rebuilds runtime coercion checks without rereading retained array constants or unrelated prepared inputs.

`plan_cache_mode` controls planning at execution time. Its default `auto` uses custom plans for the first five parameterized executions, then compares the generic execution cost with the average custom cost, including planning work. Statistics and available index access influence this comparison: a selective parameter can keep using custom plans after the fifth execution. `force_generic_plan` reuses a parameter-independent plan; `force_custom_plan` plans for the current bound values. Statements with no parameters use generic plans in every mode. Parameter specialization preserves declared types, including typed NULLs and domain identities.

A strict arithmetic operator with a constant NULL input simplifies to NULL of its selected result type, so a volatile sibling such as `nextval` is not executed. Child constant expressions are simplified first: `NULL::integer + (1 / 0)` still reports division by zero. This planning rule does not skip evaluation merely because a row value or generic-plan parameter is NULL at runtime. Non-strict operators, including array concatenation, retain their own NULL and effect behavior.

`generic_plans` and `custom_plans` count plans selected for execution, including executions that later fail. Argument or planning failures do not increment them. Changing `plan_cache_mode` takes effect on the next EXECUTE without preparing the statement again.

```sql execute
SET plan_cache_mode = force_custom_plan;
PREPARE manual_custom_plan(integer) AS SELECT $1 + 1 AS result;
EXECUTE manual_custom_plan(4);
SET plan_cache_mode = force_generic_plan;
EXECUTE manual_custom_plan(9);
SELECT generic_plans, custom_plans
FROM pg_prepared_statements WHERE name = 'manual_custom_plan';
DEALLOCATE manual_custom_plan;
RESET plan_cache_mode;
```

Prepared definitions belong to the session and survive transaction and savepoint rollback. `DEALLOCATE` remains effective after rollback. Changes to a referenced relation or selected routine, namespace catalog changes, an effective search-path change, and `DISCARD PLANS` cause the next execution to analyze the original statement again, including its input literals, while preserving declared parameter types and the original result descriptor. Replacing a referenced routine with identical text still invalidates it. Data-only writes and unrelated relation or routine DDL preserve analyzed inputs. Local catalog changes also invalidate affected definitions when the change is rolled back; an uncommitted change rolled back by another session does not. A statement whose dependency disappeared can fail without preventing unrelated queries or cleanup.

A generic plan can fold a cast through a domain whose entire base chain has no constraints. Adding a constraint to that chain requires a new generic plan. A plan that kept a runtime domain check can keep evaluating it after a constraint is dropped.

Duplicate prepared names report `42P05`; missing names report `26000`. An incorrect argument count reports `42601`, and an incompatible typed argument reports `42804`. Input conversion and domain constraints retain their specific SQLSTATEs. Subqueries, aggregates, and window functions are rejected as `EXECUTE` arguments before executable argument effects. For statements with parameters, names, types, constant inputs, and constant-expression failures are checked before volatile executable arguments, preserving sequence effects and domain conversion order. Argument binding finishes before the prepared body is planned: an argument error takes precedence over an immutable error such as division by zero in the body. A failed body plan does not increment its plan-use counter.

```sql execute
PREPARE manual_typed_parameter (bigint) AS
SELECT pg_typeof($1)::text AS parameter_type, $1 AS value;
EXECUTE manual_typed_parameter(7);
EXECUTE manual_typed_parameter(NULL);
DEALLOCATE manual_typed_parameter;
```

`pg_catalog.pg_prepared_statements` exposes the current session's named definitions. Its columns are `name text`, `statement text`, `prepare_time timestamptz`, `parameter_types regtype[]`, `result_types regtype[]`, `from_sql boolean`, `generic_plans bigint`, and `custom_plans bigint`. SQL-created entries retain the exact client query string, including the complete message when several statements are submitted together. A command without a result descriptor has a NULL `result_types`; a zero-column query has an empty array. Deallocation immediately removes the row, and another session cannot see it. The view is read-only: INSERT, UPDATE, DELETE, and mutating MERGE actions fail with SQLSTATE `55000`, including during PREPARE and inside data-modifying CTEs, after expression and parameter validation.

```sql execute
PREPARE manual_inferred_parameter AS SELECT $1 + 1 AS incremented;
SELECT parameter_types::text, result_types::text, from_sql
FROM pg_prepared_statements WHERE name = 'manual_inferred_parameter';
EXECUTE manual_inferred_parameter(41);
DEALLOCATE manual_inferred_parameter;
```

The [compatibility ledger](09-compatibility.md) tracks the remaining preparation and function-signature matrix, plan-selection behavior, and Extended Query execution work.

## SET and SHOW

`SET [SESSION] name TO value` changes a session value; transaction rollback undoes it. `SET LOCAL name TO value` applies through the current transaction and restores the preceding session value at its end. Outside a transaction block, `SET LOCAL` and `SET TRANSACTION` warn with `25P01`, `SET LOCAL can only be used in transaction blocks`, and last only for their own statement; a multi-statement query runs in an implicit block and a function in its caller's transaction, so neither warns there. Savepoint rollback restores both the active value and any pending local restoration. A later session SET supersedes a preceding local assignment. `SET name TO DEFAULT` restores the default while reporting a SET completion tag; RESET reports RESET. The current-transaction settings `transaction_isolation`, `transaction_read_only`, and `transaction_deferrable` cannot be reset and report `0A000`. `plan_cache_mode` accepts case-insensitive complete enum values, rejects other values with `22023`, and exposes its current value, source, allowed values, and default through `pg_settings`.

The `timezone_abbreviations` setting accepts the case-sensitive names `Default`, `Australia` and `India`. Abbreviations defined by the session time zone take precedence. In a UTC session, `IST` denotes UTC+02:00 with `Default` and UTC+05:30 with `India`. A session in `Asia/Kolkata` reads `IST` as UTC+05:30 with either set.

Parameters follow PostgreSQL 18's definitions: each has a type, a context that decides who may change it, and the category, descriptions, bounds and boot value that `pg_settings` reports. Names are case-insensitive, `SHOW` names its column after the canonical spelling (`SHOW timezone` returns a `TimeZone` column), and a former name such as `sort_mem` refers to `work_mem`. A Boolean accepts `parse_bool`'s spellings (a prefix of `true`, `false`, `yes` or `no`, two or more letters of `on` or `off`, `1` or `0`) and shows `on` or `off`. An enumerated value is matched case-insensitively, including hidden aliases such as `debug` for `debug2`, and shows its canonical name. An integer reads C `strtol` and `strtod` syntax, including octal and hexadecimal forms and fractions, with an optional unit (`us`, `ms`, `s`, `min`, `h`, `d` for times and `B`, `kB`, `MB`, `GB`, `TB` for memory) that rounds a fraction to the next smaller unit; it is kept in its base unit and shown in the greatest unit that divides it, so `SET work_mem = 65536` shows `64MB` and `pg_settings.setting` reports `65536` with unit `kB`. Invalid values report `22023` with PostgreSQL's messages and hints: `parameter "name" requires a Boolean value`, `invalid value for parameter "name": "value"` with the valid units, the available values or `Value exceeds integer range.`, and `63 kB is outside the valid range for parameter "work_mem" (64 kB .. 2147483647 kB)`. Only a list parameter (`search_path`, `DateStyle`) takes several `SET` arguments, joined with `, `; any other reports `SET name takes only one argument`. A preset parameter reports `55P02`, `parameter "name" cannot be changed`, and a superuser parameter such as `session_replication_role` reports `42501` for other roles. A name parameter (`application_name`, `client_encoding`, `default_tablespace`, `default_table_access_method`) longer than an identifier is truncated after a `42622` notice, and `application_name` writes bytes outside printable ASCII as `\xNN`.

A name of two or more identifiers separated by dots that no parameter defines becomes a custom placeholder holding text, as PostgreSQL's custom parameters do: `SET myapp.tenant = 'a'` and `set_config('myapp.tenant', 'a', false)` create it, `current_setting('myapp.tenant')` reads it, and it keeps the spelling it was created with. A placeholder outlives the transaction that created it, so after a rolled-back `SET` it reads as an empty string, and `RESET` of a custom name creates an empty one. An invalid custom name reports `42602` with PostgreSQL's detail, and a single-part name that nothing defines reports `42704`. The parameters a library defines appear when the session loads it: `plpgsql.check_asserts` is a placeholder until the session first uses PL/pgSQL (a `DO` block, a PL/pgSQL routine's creation or call, or `LOAD 'plpgsql'`); loading converts a placeholder of a defined parameter into its setting and removes any other placeholder under the `plpgsql` prefix with a `42602` warning, after which the prefix is reserved.

`set_config(setting_name text, new_value text, is_local boolean)` assigns a setting as `SET` or, when `is_local` is true, as `SET LOCAL` does, and returns the new value as `SHOW` reports it. A NULL name reports `22004`, `SET requires parameter name`; a NULL value restores the reset value; a NULL `is_local` assigns for the session. A local assignment outside a transaction block lasts until its statement ends, without a warning. The function is VOLATILE and parallel unsafe.

`TimeZone` accepts an IANA zone name or POSIX rule and normalizes the name shown by `SHOW`. A numeric value gives hours east of UTC, while the offset in a POSIX rule has the opposite sign: `SET TIME ZONE '5.5'` shows `<+05:30>-05:30`. `SET TIME ZONE INTERVAL '02:30'` also uses the SQL sign and discards fractional seconds; month and day fields are rejected with `22023` and the corresponding detail. Invalid names and offsets report `22023` without changing the previous setting. `SET LOCAL`, savepoint rollback and routine configuration restore the same retained session setting used by two-argument timestamptz `date_trunc`.

`SHOW ALL` returns the name, setting and description of every parameter that `pg_settings` lists, in case-insensitive name order; the authorization parameters, `is_superuser`, `default_with_oids` and placeholders are hidden from both. `pg_settings.source` reports `default`, `client` for a setting the client gave at startup, `session` after a `SET`, and `override` for a transaction characteristic the transaction did not assign; `reset_val` reports the value `RESET` restores, which is the client's startup value where it gave one, and `boot_val` PostgreSQL's boot value. The engine starts `client_encoding` and `server_encoding` at `UTF8`, `TimeZone` at `UTC` and `work_mem` at `64MB`.

`search_path` keeps the text it was set to, as PostgreSQL does: `SET search_path = a, 'My S'` shows `a, "My S"`, `set_config` keeps its text as given, and the default is `"$user", public`. The list is split as an identifier list, downcasing unquoted names; invalid syntax reports `22023` with the detail `List syntax is invalid.`. Name resolution reads `$user` as the current role's name, skips schemas that do not exist or that the role may not use, and finds no schema to create in when none remains: with an empty path, unqualified `CREATE TABLE` reports `3F000`, `no schema has been selected to create in`, unqualified relations are not found, and `current_schema()` returns NULL.

When `pg_temp` is the first usable entry, `CURRENT_SCHEMA`, `current_schema()` and `current_schemas(boolean)` create the session's temporary namespace on first use. This requires the database's `TEMPORARY` privilege. Setting the path or calling `pg_my_temp_schema()` alone leaves allocation pending. A later `pg_temp` entry is skipped until the namespace exists. Rolling back past its creation removes the session's reference to it.

`statement_timeout` cancels a statement that runs longer than its limit with `57014`, `canceling statement due to statement timeout`: the limit applies to each top-level statement separately, including each statement of a multi-statement query, from the moment it starts and through its lock waits, and not to the statements a routine runs. `lock_timeout` limits each wait for a relation or row lock and reports `55P03`, `canceling statement due to lock timeout`. Both take milliseconds or a time unit and `0` disables them. A cancellation, whether a client's cancel request, `Engine::cancel` or a statement timeout, is reported once: a PL/pgSQL handler that names `query_canceled` catches it and the statement continues, while `WHEN OTHERS` does not catch it; a lock timeout is an ordinary `lock_not_available` error that `WHEN OTHERS` catches. `idle_in_transaction_session_timeout`, `idle_session_timeout` and `transaction_timeout` terminate the session as PostgreSQL terminates the backend: a session that stays idle between statements in an open transaction block longer than the first, idle outside a transaction longer than the second, or in one transaction, explicit or the implicit transaction of a single statement, longer than the third, has its transaction rolled back at once, which releases its locks and lets waiting sessions continue, and every later statement of the session reports `25P03`, `terminating connection due to idle-in-transaction timeout`, `57P05`, `terminating connection due to idle-session timeout`, or `25P04`, `terminating connection due to transaction timeout`. Session termination also removes temporary objects and their dependents after rollback. No exception handler catches a termination, and resetting the session's cancellation does not undo it; `Engine::session_termination` reports it, and the PostgreSQL server sends it at `FATAL` and closes the connection, including when a client set a timeout at startup and stays idle. A session is idle while no operation of its own runs; a session timeout set at startup applies from then on.

`pg_sleep(double precision)`, `pg_sleep_for(interval)` and `pg_sleep_until(timestamp with time zone)` sleep for the requested time and end at once when the statement is canceled or times out; a zero, negative or NaN duration returns at once. `pg_sleep_for` applies calendar months and days in the invoking `TimeZone` before subtracting a fresh clock reading. Both temporal wrappers subtract numeric epoch values before converting the duration to double precision. Positive infinity waits until cancellation or timeout; negative infinity returns immediately, and NULL arguments return NULL without entering a wait.

`client_min_messages` withholds a notice below its level as the notice is raised, as PostgreSQL decides when it reports one: the default `notice` withholds `RAISE DEBUG` and `RAISE LOG`, `INFO` always reaches the client, and a routine with `SET client_min_messages = warning` silences only the notices raised while it runs. `default_tablespace` accepts the empty string, `pg_default` and `pg_global`; `default_table_access_method` accepts `heap`, reports `55000` for an index access method and `22023` for an unknown one; `default_with_oids` accepts only `false`. `xmloption` and `row_security` take their PostgreSQL values.

`standard_conforming_strings` defaults to `on`: ordinary single-quoted strings keep backslashes literally, while `E'...'` interprets escapes. With `off`, ordinary strings interpret escapes too; `escape_string_warning = on` reports PostgreSQL warnings for those legacy escapes. `backslash_quote` accepts `on`, `off` or the default `safe_encoding`; in UTF-8, `safe_encoding` permits escaped quotes, while `off` rejects them with `22P06` and the original HINT. Scanner settings are captured for each complete SQL message, so a `SET` inside that message affects parsing only in a later message. Prepared literals keep their parsed values; routine source bodies use the settings at body compilation, including their own `SET` clauses. Dynamic `EXECUTE`, `OPEN ... FOR EXECUTE` and `FOR ... IN EXECUTE` parse their generated SQL with the settings active at that execution. Cached statements retain the same lexical settings and replay parser notices through the current `client_min_messages` filter. Syntax errors retain the parser's original SQLSTATE, primary message, DETAIL and HINT, including warnings raised before the error.

| Setting | Default or behavior |
| --- | --- |
| `search_path` | `"$user", public` |
| `server_version`, `server_version_num` | Preset `18.0-uqa` and `180000` |
| `server_encoding`, `client_encoding` | `UTF8` |
| `DateStyle`, `TimeZone` | `ISO, MDY` and `UTC` |
| `work_mem` | `64MB` |
| `statement_timeout`, `lock_timeout` | `0`, no limit |
| `idle_in_transaction_session_timeout`, `idle_session_timeout`, `transaction_timeout` | `0`, no limit |
| `client_min_messages` | `notice` |
| `check_function_bodies` | `on`; `off` stores routine bodies given as strings without examining them, as described in [Body validation](#body-validation) |
| `plpgsql.variable_conflict` | Superuser setting, `error`, `use_variable` or `use_column`, defined once the session loads PL/pgSQL, as described in [Variable names in statements](#variable-names-in-statements) |
| `plan_cache_mode` | `auto`, `force_generic_plan`, or `force_custom_plan` |
| `enable_indexonlyscan` | `on`; `off` makes every query read its rows instead of [index entries](02-ddl.md#relational-b-tree-indexes) |
| `default_transaction_isolation`, `default_transaction_read_only`, `default_transaction_deferrable` | Transaction defaults `read committed`, `off`, `off` |
| `transaction_isolation`, `transaction_read_only`, `transaction_deferrable` | The current transaction's values |
| `session_replication_role` | Superuser setting, `origin` |
| `application_name`, `default_tablespace`, `default_table_access_method` | Empty, empty and `heap` |
| `backslash_quote` | `safe_encoding` |
| `standard_conforming_strings`, `escape_string_warning`, `row_security`, `xmloption`, `default_with_oids` | `on`, `on`, `on`, `content`, `off` |
| `integer_datetimes`, `in_hot_standby`, `is_superuser` | Preset values; `is_superuser` follows the session or `SET ROLE` role |

```sql
SET search_path TO application, public;
SHOW search_path;
SELECT set_config('application_name', 'reporting', false);
SHOW ALL;
```

`current_setting(setting_name text [, missing_ok boolean])` reads a setting by its case-insensitive text name and returns the current `text` value, as `SHOW` does. The call reads the active session and transaction without changing them; prepared calls read the current value each time they execute. Both overloads are strict and STABLE and are also available through `pg_catalog.current_setting`.

A NULL argument returns NULL. An unknown setting reports `42704` unless `missing_ok` is true, in which case the result is NULL. Other lookup errors are preserved. An incompatible argument type or arity reports `42883`.

```sql execute
SET application_name TO 'manual-settings';
SELECT current_setting('application_name') AS application;
SELECT current_setting('missing_manual_setting', true) AS absent;
RESET application_name;
```

`SET ROLE name` changes `current_user` for the session while preserving `session_user`; `RESET ROLE`, `SET ROLE NONE`, and `SET ROLE TO DEFAULT` restore the session identity. Quoted or string-literal role names preserve case, so `SET ROLE "NONE"` and `SET ROLE 'default'` select those named roles; a missing role reports `22023`. The embedded connection starts as the durable bootstrap superuser role `uqa`, so it may assume any defined role. A non-superuser session may assume a directly or transitively granted role only through membership edges whose `SET` option is true. A successful `SET ROLE` executed by a `SECURITY INVOKER` routine remains visible to the session, while an error restores the prior identity and any `SET ROLE` attempted inside a `SECURITY DEFINER` context fails with `42501`, including through a nested invoker.

`SET SESSION AUTHORIZATION name` changes both `session_user` and `current_user` and clears an explicit role selection. `RESET SESSION AUTHORIZATION` and `SET SESSION AUTHORIZATION DEFAULT` restore the originally authenticated identity. Selecting a different identity requires the originally authenticated role's current superuser attribute; a later promotion or demotion takes effect without reopening the session. Both authorization parameters support `SET LOCAL`, transaction rollback and savepoint restoration. `SHOW role` reports the explicit selection or `none`, and `SHOW session_authorization` reports the selected session-authorization name.

Sessions retain role OIDs and creation identities independently of names. Dropping a selected role and creating another with the same name does not transfer the replacement's attributes, memberships or ACL rights to the existing session. PUBLIC privileges still apply. `CURRENT_USER` or `SESSION_USER` reports `42704` when its retained role no longer exists; reset operations restore the retained identity without looking up a replacement by name. An explicit role-name privilege inquiry resolves the currently named role.

`DISCARD ALL` resets the implemented session state and is rejected with `25001` inside an explicit transaction or the implicit transaction block of a multi-statement Simple Query message. `DISCARD PLANS`, `DISCARD SEQUENCES`, and `DISCARD TEMP` also work inside transaction blocks. `PLANS` preserves prepared definitions while invalidating their executable plans and retained SQL routine input analysis. `SEQUENCES` clears reserved values, `currval()`, and `lastval()` state; rollback does not restore the discarded session values. `TEMP` removes the session's temporary objects, including types and routines, and cascades through their dependents while retaining the temporary namespaces. A permanent table column, view or routine that depends on a temporary type is removed too; unrelated columns and rows remain. Removal and its catalog effects follow transaction rollback, including in a read-only transaction, whose read-only characteristic stays unchanged.

`LOAD 'age'` (also `age.so`, `$libdir/age`, and `$libdir/age.so`) succeeds without side effects because the Apache AGE surface is embedded; any other library name fails as `could not access file "$libdir/name": No such file or directory` (`58P01`). See [Graph SQL and Cypher](07-graph.md) for the AGE session bootstrap.

### Inspecting server configuration

Query each view with `SELECT * FROM pg_catalog.view_name`. The corresponding functions take no arguments and return the same columns as their views. The function for `pg_file_settings` is `pg_show_all_file_settings()`. The other functions have the same names as their views.

| View | Columns in result order |
| --- | --- |
| `pg_config` | `name text`, `setting text` |
| `pg_file_settings` | `sourcefile text`, `sourceline integer`, `seqno integer`, `name text`, `setting text`, `applied boolean`, `error text` |
| `pg_hba_file_rules` | `rule_number integer`, `file_name text`, `line_number integer`, `type text`, `database text[]`, `user_name text[]`, `address text`, `netmask text`, `auth_method text`, `options text[]`, `error text` |
| `pg_ident_file_mappings` | `map_number integer`, `file_name text`, `line_number integer`, `map_name text`, `sys_name text`, `pg_username text`, `error text` |

Use `pg_catalog.pg_config` to inspect the build and installation. The `VERSION` row identifies the UQA Engine build. The compiler, flags and link inputs describe the native SQL components. Installation paths come from the embedding application. A setting with no corresponding build option or registered path is NULL.

`pg_catalog.pg_file_settings` lists assignments in file order, including nested files and overrides. Order by `seqno` to follow the expansion. An overridden assignment has `applied = false` and no error. A syntax error or an unknown parameter prevents application of the whole file. An invalid value affects its own assignment. The view reports whether the file entries can be applied. Use `pg_settings` to see effective session values.

`pg_catalog.pg_hba_file_rules` reports client authentication rules. `pg_catalog.pg_ident_file_mappings` reports user name mappings. Inspect `file_name`, `line_number` and `error` to locate a malformed record. A row with an error has no rule or mapping number. These views and `pg_file_settings` start empty in an embedded engine. The [host supplies the files](../reference/02-rust-engine-api.md#publish-server-configuration) for inspection. Publishing a snapshot leaves authentication and effective settings unchanged.

File contents can contain credentials. Access starts with the catalog owner. Granting `EXECUTE` on a function lets a role read its records directly, even without `SELECT` on the view. A query through a view requires both privileges. Membership in `pg_read_all_settings` alone grants neither privilege. Missing privileges produce `42501`.

```sql execute
SELECT name, setting FROM pg_catalog.pg_config ORDER BY name;
SELECT sourcefile, sourceline, name, setting, applied, error
FROM pg_catalog.pg_file_settings ORDER BY seqno;
SELECT file_name, line_number, error
FROM pg_catalog.pg_hba_file_rules WHERE error IS NOT NULL;
SELECT map_name, sys_name, pg_username
FROM pg_catalog.pg_ident_file_mappings ORDER BY map_number;
```

## SQL cursors

```sql
BEGIN;
DECLARE tasks_cursor SCROLL CURSOR WITH HOLD FOR
SELECT task_id, title FROM tasks ORDER BY task_id;
FETCH FORWARD 10 FROM tasks_cursor;
MOVE BACKWARD 2 FROM tasks_cursor;
COMMIT;
FETCH NEXT FROM tasks_cursor;
CLOSE tasks_cursor;
```

Top-level `DECLARE`, `FETCH`, `MOVE`, and `CLOSE` use session portals with PostgreSQL 18 cursor SQLSTATEs, forward, backward, absolute, and relative positioning, `SCROLL` and `NO SCROLL`, and `WITH HOLD`. In SQL, a row mark on an outer query target prevents both `SCROLL` and `WITH HOLD`. A lock confined to a nested query permits either option in SQL. PL/pgSQL rejects an explicit scroll request when the executable plan locks rows. When neither scroll option is specified, backward movement requires native backward scanning and no row locks anywhere in the query, including `VALUES`, `LIMIT` and `OFFSET` subqueries. For example, `SELECT 1` defaults to forward-only, while a plain table scan can move backward. Outer ordering can make window, target-set and `UNION ALL` output scrollable; a target set above sorting or a window that already supplies the requested ordering remains forward-only. Deferred CTEs inherit their query's traversal support, while materialized CTE scans can move backward. Constant ordering keys do not create backward support. Explicit `SCROLL` enables the existing materialization path when needed. Scrollable scan, `VALUES`, filter, projection, sort, and limit pipelines re-execute volatile expressions in the requested direction when PostgreSQL does; physical plans without backwards execution materialize at their supported semantic boundary so revisits retain the values PostgreSQL freezes. `UNION ALL` keeps backwards-capable child plans live and crosses `Append` boundaries in child order or reverse child order; if any child cannot scan backwards, the complete `Append` output is materialized incrementally. A non-holdable portal closes at transaction end, a holdable portal survives commit, and rolling back to a savepoint closes portals declared after that savepoint without rewinding older portal positions. A PostgreSQL simple-query command string may declare and fetch a cursor inside its shared implicit transaction, after which a non-holdable cursor closes. Cursor behavior for PostgreSQL physical node families not implemented by UQA remains open.

At commit, a forward-only `WITH HOLD` cursor keeps its executor position and materializes the unread rows. A scrollable held cursor restarts the query to materialize the full result, so volatile expressions can run again for previously fetched rows.

`pg_catalog.pg_cursors` exposes the current session's SQL and PL/pgSQL portals, including implicit query-loop cursors and a cursor executing its own query. Its columns are `name text`, `statement text`, `is_holdable boolean`, `is_binary boolean`, `is_scrollable boolean`, and `creation_time timestamptz`. SQL DECLARE preserves the complete submitted message; PL/pgSQL preserves the original static query or evaluated dynamic SQL before parameter and variable binding. Creation time is the containing SQL message's statement timestamp. The flags describe the declaration, so automatically retaining a procedural loop cursor across COMMIT does not change `is_holdable`. Closing, transaction/savepoint rollback and DISCARD remove rows with their corresponding portals; WITH HOLD entries survive commit. The view is read-only and follows ordinary catalog name resolution and SELECT privileges.

## SQL-language scalar function

```sql
CREATE FUNCTION add_tax(amount NUMERIC, rate NUMERIC)
RETURNS NUMERIC
AS $$
    SELECT amount + amount * rate
$$
LANGUAGE sql
IMMUTABLE;

SELECT add_tax(100.00, 0.10);
```

`pg_get_functiondef(oid)` reconstructs a schema-qualified `CREATE OR REPLACE FUNCTION` or `CREATE OR REPLACE PROCEDURE` declaration from the stored catalog identity. It includes argument modes and defaults, the result declaration, language, nondefault attributes, ordered routine-local settings and the source or SQL-standard body. Source bytes are preserved inside a collision-free dollar delimiter; SQL-standard bodies and default expressions use current catalog names and invoking search-path visibility. The operation neither executes nor rebinds the body, and it does not require ownership or EXECUTE privilege. Unknown OIDs and NULL input return NULL; aggregates report `42809`. The shared argument and result inquiry functions preserve builtin `OUT`, `VARIADIC` and `SETOF` declarations. `CREATE OR REPLACE` compares effective result identity and set cardinality, so equivalent inferred OUT, explicit record, TABLE and SETOF declarations can replace one another. Record output names and types must still match; procedures retain this check even for a single output column. A changed result reports `42P13` with PostgreSQL's DETAIL and DROP hint.

```sql execute
SELECT pg_get_functiondef('pg_catalog.bit_length(text)'::regprocedure) AS definition;
```

SQL functions can return scalar, `SETOF`, or `TABLE` results according to their declaration. SQL-standard `RETURN expression` and `BEGIN ATOMIC ... END` bodies are also implemented for supported statement shapes. `pg_get_function_sqlbody(oid)` returns the stored SQL-standard body as text for user routines and built-ins that have one. A `RETURN` expression prints on one line, and each `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, or `WITH` statement of a `BEGIN ATOMIC` body uses PostgreSQL's layout, with column references qualified by their relation and parameters by name, qualified by the routine's name whenever the statement has a range table. Source-string and internal bodies, unknown OIDs and NULL input return NULL. Reconstruction is read-only and qualifies a selected routine whenever the invoking search path contains an earlier routine with the same name and argument types; a different overload does not hide it. Stored views, defaults and generated expressions use the same selected-identity rule.

A SQL-standard body accepts analyzed queries and data-modifying statements. Utility commands report `0A000` with their PostgreSQL command name during definition, including when `check_function_bodies` is off. CTAS, materialized-view creation, `EXPLAIN`, cursor declarations and `CALL` analyze their inputs first, so an invalid contained query or unresolved procedure retains its earlier error. Statements are analyzed in source order without executing them. Quoted SQL bodies retain their separate creation-validation and execution-time behavior.

```sql execute
SELECT pg_get_function_sqlbody('pg_catalog.bit_length(text)'::regprocedure) AS body;
```

### SQL body planning

Scalar SQL functions can be expanded into the caller plan when their selected definition, result, strictness, volatility and argument-use rules permit it. Named, default and variadic arguments keep their selected coercions and identities. Fresh ordinary and custom plans analyze an eligible source body with the current scanner settings and emit its lexical notices; a reused generic plan retains the expression already analyzed. Scalar functions that are configured, SECURITY DEFINER or structurally complex retain their invocation boundary; set functions in FROM follow the separate rules below. Immutable scalar calls with constant arguments may be evaluated during planning, and a strict constant-NULL call can disappear without executing the body or checking its EXECUTE privilege. Repeated arguments must be safe to duplicate; PostgreSQL can discard an unused argument of a nonstrict inlined function, including its side effects.

An eligible SQL set function in FROM becomes a caller-owned subquery when its body is a single SELECT, including aggregates, windows, DISTINCT, CTEs, set operations and VALUES. Its declaration must be nonvolatile, nonstrict, without SECURITY DEFINER or SET options, and its arguments must contain neither volatile calls nor subqueries. A single ROWS FROM member is eligible; WITH ORDINALITY and groups of multiple functions retain their function scans. Row-dependent arguments keep their caller scope even when the function body reuses the same relation alias or CTE name. Unused arguments remain unused, conditional expressions keep their demand, and the declared result types and OUT names remain intact. Result assignment casts follow body distinctness, grouping, ordering and set operations. Immutable constant errors in an expanded body are reported during planning even under LIMIT 0; executable body effects still require a row to be requested.

A SQL invocation parses its source separately from caller-plan expansion. Each reached statement retains its successfully analyzed inputs for that routine revision and concrete parameter types. A changed effective search path or selected relation/routine definition causes fresh analysis from the original source statement; a row-data change or enum-label rename alone preserves its converted constants. The current enum label is still used for text output. Catalog invalidations are also applied at transaction completion and rollback, so an entry prepared after local DDL does not escape its invalidation. `DISCARD PLANS` and `DISCARD ALL` clear retained input analysis. An analysis or return-validation failure is retried; a later execution error preserves successful analysis. Static effects and dependency inspection neither initialize these execution caches nor emit execution-time parser notices.

SQL and PL/pgSQL errors retain structured CONTEXT separately from SQLSTATE, the primary message, DETAIL and HINT. Scalar SQL expansion identifies the inlined function; SQL invocation identifies body startup or the statement number. PL/pgSQL identifies the function signature and the original line and statement kind, with inner frames before their callers. Embedded-query preparation errors retain their original expression or statement text; runtime errors of simple scalar expressions retain only their procedural frame. Exception handlers see the primary SQLERRM, and a bare RAISE preserves the caught context without adding another frame for the rethrow. Rust exposes `SQLError::context()`, the PostgreSQL protocol sends its W field, and `usql` prints CONTEXT.

### PL/pgSQL expression preparation

Creation-time body validation and runtime SQL preparation have separate lifetimes. Each embedded expression or static statement is prepared when execution first reaches that source occurrence, using the current routine-scoped scanner settings and variable/catalog bindings. Identical text in different branches has separate preparation state. An unreached declaration does not evaluate its DEFAULT; reached blocks initialize their own declarations in order each time they enter. Polymorphic argument specializations and trigger relations retain separate preparations, while recursive calls share their matching compiled body.

A failed initial parse or analysis retries at the next reach and can emit its lexical warnings again. Successful preparation retains the parsed syntax and converted input literals, even if optimization or execution subsequently fails; each execution reads fresh variable values. Selected relation/routine changes, effective search-path changes, `DISCARD PLANS` and `DISCARD ALL` invalidate analysis while keeping that successfully parsed syntax. Reanalysis therefore uses current catalog bindings without reinterpreting string escapes or repeating lexical warnings, including when reanalysis fails. Row-data changes and enum-label renames alone preserve input constants. Transaction completion and rollback resend relevant catalog invalidations. Replacing a routine creates fresh preparation sites; an anonymous `DO` block retains its sites only for that activation. Dynamic SQL still parses the produced command text on each execution.

Static procedural statements and cursor sources retain custom/generic plan history under `plan_cache_mode`; simple scalar expressions without FROM, subqueries, aggregates, windows or set-returning calls use generic plans with runtime variables, as PostgreSQL does; reusable generic plans avoid repeated analysis and optimization while reading current variables and rows. Dynamic `EXECUTE` still plans each generated command. A prepared record-field parameter retains its original type OID: evaluating it after the field changes type reports `42804`, including PostgreSQL’s original datum number and type names. An unevaluated branch does not raise that error, and a typmod change within the same type remains valid. Invalidation permits fresh parameter types when the source occurrence is analyzed again.

A simple PL/pgSQL `CASE expression WHEN ...` evaluates its operand once. Each reached `WHEN` compares its alternatives using the operand’s SQL type, including when the operand is NULL.

### Parameter names

A SQL body refers to the routine's input parameters by name or by position (`$1`), and resolves a name as PostgreSQL's parser does: the name is a parameter only when nothing the statement can see takes it. A column of a relation visible at that point, in the statement's own query or in an enclosing one, takes the name first, so `CREATE FUNCTION f(id int) RETURNS int LANGUAGE sql AS 'SELECT id FROM t'` returns the column; so does an output column that a bare name in `ORDER BY`, `DISTINCT ON` or `GROUP BY` names, and a relation of that name used as a whole-row value. The routine's own name qualifies a parameter that a column hides, as `f.id` does inside `f`, unless a relation in the statement takes that name and has the column. Each clause of a data-modifying statement sees what PostgreSQL's parser lets it see: the rows and the source query of an `INSERT` see no relation, its `ON CONFLICT` clauses and `RETURNING` list see the target, and `DO UPDATE` also sees `excluded`, so a name that both carry is ambiguous (`42702`); the clauses of `UPDATE` and `DELETE` see the target and their `FROM` or `USING` relations, which themselves do not see the target; and a `MERGE` action sees the target, the source or both as its `WHEN` clause allows. A body given as a string resolves each statement at its first analysis and after dependency or search-path invalidation, so a column added after `CREATE FUNCTION` can take a name from a parameter; a SQL-standard body resolves its names when the routine is defined and stores each parameter reference as the positional parameter it names, so a column that a later `ALTER TABLE ... RENAME COLUMN` or `CREATE OR REPLACE VIEW` gives a parameter's name does not take the reference, also after a restart. As in PostgreSQL, the input parameters of a SQL-standard body go by the names declared at their positions among all parameters, so an output parameter declared before an input lends the input its name. A procedure's output parameter takes a placeholder in `CALL` but is not a parameter of its body: its name reports `42703`, and a position beyond the input parameters reports `42P02`.

For a composite parameter `p`, use `p.field` or `function_name.p.field`. A visible table column wins over a parameter field. If the first name also names the function, an input parameter matching the second name takes precedence over the field. The forms `p.*` and `function_name.p.*` expand the live attributes in declaration order in a select list. Reading a field of a NULL parameter returns a typed NULL.

An SQL-standard body binds each parameter reference at definition time. Renaming a composite attribute changes how the reference appears in `pg_get_functiondef` and preserves the value it reads and the original result label. A string body resolves its names again when it is analyzed.

A row constructor can supply a named composite argument. When multiple composite overloads could accept the same anonymous record, the call is ambiguous (`42725`). Cast the row to the intended type to select that overload.

```sql execute
CREATE TYPE payload AS (f integer, caption text);

CREATE FUNCTION range_test(p payload) RETURNS integer
LANGUAGE SQL BEGIN ATOMIC
  SELECT p.f + range_test.p.f FROM (VALUES (30)) AS p(f);
END;

SELECT range_test(ROW(3, 'r'));
```

The result is `33`. The first reference reads `30` from the range table and the second reads `3` from the argument.

### Body validation

`CREATE FUNCTION` and `CREATE PROCEDURE` validate the body as PostgreSQL's language validators do while `check_function_bodies` is on, its default. A SQL body given as a string is analyzed statement by statement against the catalog under the routine's own `SET` clauses, without running any statement, so every table, column, function and procedure it names must exist; a table that an earlier statement of the same body creates does not exist yet. A reference to a parameter the routine does not declare reports `42P02`, `there is no parameter $2`, and a `CALL` of a procedure with output arguments reports `0A000`, `calling procedures with output arguments is not supported in SQL functions`. The final statement is then checked against the declared result, reporting `42P13`, `return type mismatch in function declared to return integer`, with a detail: unless the routine returns `void`, the final statement must be a query or a data-modifying statement with `RETURNING`; a scalar result needs exactly one column whose type assignment converts to the declared type; and a row result needs one column per output parameter in order, each assignable to the parameter's type, or a single row value, whose fields fill the output columns. The body may call the routine being created, a routine with polymorphic arguments has its body only parsed until a call supplies the argument types, and a SQL-standard body is analyzed whatever the setting says, with its final statement checked while the setting is on. A PL/pgSQL body is parsed and its declarations and `%TYPE` references resolved; the statements it runs are analyzed when they first run.

During source-body analysis, an unknown literal is read by the input function of the type selected for it, including integer, enum and OID alias inputs. Invalid inputs fail at their position in semantic analysis; an earlier missing relation or expression error retains PostgreSQL's diagnostic precedence. Unknown literals left in the final output resolve to `text` before the return-type check. Ordinary arithmetic, typed casts, scalar-domain coercions and body statements remain unevaluated; constraints invoked by a selected type input function, such as a domain-array element input, are part of analysis. Analysis does not replace the stored source with creation-time constants. A failed `CREATE OR REPLACE FUNCTION` preserves the existing definition.

A named composite result can come from one composite value or from one output column per live attribute, including the row type of a table or view. Expanded SQL columns use assignment conversion, including a caller's record definition; a whole anonymous record returned for OUT parameters or a caller's record definition must already have the expected field types. PL/pgSQL record returns likewise require the expected field identities and report `42804` with the mismatching column in DETAIL. Each row retains its producer's field types through CASE selection, intermediate materialization and spill, so `integer`, `bigint`, unknown fields and typed NULLs remain distinct. Caller-defined SQL output columns are checked before the final statement executes. Whole-record field checks run only for non-NULL returned records. SQL set-returning functions reject changing record descriptors between non-null rows with `42804`. A single composite OUT parameter remains one value, and a domain over a composite remains a scalar domain conversion.

With `check_function_bodies = off`, as a `pg_dump` script sets it before it creates routines, a body given as a string is stored without being examined. Caller planning may analyze an eligible SQL body for expansion as described above. An actual invocation compiles the source under the routine's own settings, reports what fails then, checks the final SQL statement before it runs, and retains source compilation separately from statement analysis for later calls of the same definition. The declared argument and result types are checked whatever the setting says: a pseudo-type that the language does not accept reports `42P13`, `SQL functions cannot return type cstring` or `SQL functions cannot have arguments of type internal`, for a SQL routine, and `0A000`, `PL/pgSQL functions cannot return type cstring` or `PL/pgSQL functions cannot accept type internal`, for a PL/pgSQL routine; a PL/pgSQL trigger function with declared arguments reports `42P13`, `trigger functions cannot have declared arguments`, when its body is compiled.

## PL/pgSQL scalar function

```sql
CREATE FUNCTION classify_priority(value INTEGER)
RETURNS TEXT
AS $$
BEGIN
    IF value <= 1 THEN
        RETURN 'urgent';
    ELSIF value <= 3 THEN
        RETURN 'normal';
    ELSE
        RETURN 'low';
    END IF;
END;
$$ LANGUAGE plpgsql IMMUTABLE;
```

The implemented PL/pgSQL surface includes declarations, assignment, `IF` and `CASE`, basic loops, `WHILE`, integer, static-query, dynamic-query, and bound-cursor `FOR`, array `FOREACH`, labeled blocks and exits, `RETURN`, `RETURN NEXT`, `RETURN QUERY`, `PERFORM`, static SQL, dynamic `EXECUTE`, nested blocks, recursive calls with a depth limit, diagnostics, exception handlers, assertions, procedural transaction control, and cursors covered by the routine tests.

A PL/pgSQL function declared `RETURNS void` produces a non-null `void` value when it executes a bare `RETURN` or reaches the end of its body. The value renders as empty text. A `STRICT` function called with a null argument returns SQL `NULL` before its body runs.

### Variable names in statements

A variable declared with a named composite type keeps its declared fields and their types from block entry. Before assignment, each field reads as a typed SQL NULL. Assigning a row converts its fields by position to the declared types. A variable declared as `record` acquires its field layout when it receives a row.

Within an exception handler, `SQLSTATE` and `SQLERRM` refer to the error caught by that block. A nested declaration can shadow either variable. Leaving the nested block restores the enclosing binding. The same lexical rule applies to trigger variables.

A PL/pgSQL variable, including a parameter, that a statement or an expression names stands for its current value, but a name that a column or relation the statement can see at that point also takes is resolved as `plpgsql.variable_conflict` directs. Under `error`, its default, the statement fails when it first runs with `42702`, `column reference "id" is ambiguous`, and the detail `It could refer to either a PL/pgSQL variable or a table column.`; `use_variable` takes the variable and `use_column` the column. A bare name in `ORDER BY`, `GROUP BY` or `DISTINCT ON` that matches an output column of its query names that column whatever the setting says, the rows of an `INSERT` see no relation, and the text of a dynamic `EXECUTE` names no variables. A body can choose for itself with `#variable_conflict error`, `#variable_conflict use_variable` or `#variable_conflict use_column` before its first block, which takes precedence over the setting. The setting is a superuser setting, defined when the session loads PL/pgSQL, and applies when a session compiles a body: `CREATE FUNCTION` compiles it in the creating session while `check_function_bodies` is on, every other session at its first call, each under the routine's own `SET` clauses, and the session keeps that compilation until the definition changes; an anonymous block is compiled when it runs.

Scalar domain declarations retain their type identity in routine parameters, local variables, and return values. A local variable without an initializer starts with NULL; a domain default does not supply its initial value, and a NOT NULL domain rejects that initialization. Converting a base value checks domain constraints, while passing, assigning, or returning an already typed value preserves it without repeating those checks. Constraint functions that change stored state participate in the statement transaction, including implicit parameter, local-variable, and return coercions.

### Query FOR loops

The implemented forms are `[ <<label>> ] FOR target IN query LOOP statements END LOOP [ label ];`, `[ <<label>> ] FOR target IN EXECUTE text_expression [ USING expression [, ...] ] LOOP statements END LOOP [ label ];`, and `[ <<label>> ] FOR record_variable IN bound_cursor [ ( [ argument_name => ] argument_expression [, ...] ) ] LOOP statements END LOOP [ label ];`.

Static and dynamic query targets can be a record variable, a row variable, or a comma-separated scalar target list. A bound-cursor loop declares its record variable for the loop, so a same-named outer variable is shadowed only within that loop. Cursor arguments can be positional or named; named arguments are matched in declaration order.

The dynamic query expression and each `USING` expression are evaluated exactly once when the loop is entered, with the query text evaluated before the parameters. Static and dynamic loops use an implicit `NO SCROLL` portal and fetch up to 10 rows initially and up to 50 on later fetches, so volatile row expressions in the fetched batch can run before an early `EXIT`; a bound-cursor loop fetches one row at a time because its cursor remains visible to the routine. Every loop pins its portal while the body runs and closes it on normal completion, `EXIT`, `RETURN`, or error. A bound cursor whose variable was NULL receives an automatically generated portal name during the loop and becomes NULL again afterward; an explicit cursor name is retained, including a name assigned by the body.

The target receives each row before the body runs. After a nonempty static or dynamic loop, the target retains the last assigned row; if the query returns no rows, the target is assigned NULL. `FOUND` is not changed by ordinary loop iteration and is set only when the loop exits: true if at least one row was assigned and false otherwise. Evaluating a nonempty bound-cursor argument list follows PostgreSQL's internal single-row `SELECT` behavior, so it sets `FOUND` to true and `ROW_COUNT` to 1 before the first loop body execution.

A NULL dynamic query string fails with SQLSTATE `22004`. A dynamic string containing multiple statements or a command without result rows fails with `42P11`, and the latter is rejected before changing data. Opening a bound cursor that is already in use fails with `42P03`; attempting to `CLOSE` the cursor from inside its loop fails with `24000` because the active portal is pinned.

```sql execute
CREATE FUNCTION manual_dynamic_for(limit_value INTEGER)
RETURNS TEXT
AS $$
DECLARE
    loop_row RECORD;
    output TEXT := '';
BEGIN
    FOR loop_row IN EXECUTE
        'SELECT value FROM generate_series(1, $1) AS source(value) ORDER BY value'
        USING limit_value
    LOOP
        output := output || loop_row.value;
    END LOOP;
    RETURN output || ':found=' || FOUND;
END;
$$ LANGUAGE plpgsql;

SELECT manual_dynamic_for(3);
```

### Array FOREACH

The implemented syntax is `[ <<label>> ] FOREACH target [ SLICE number ] IN ARRAY expression LOOP statements END LOOP [ label ];`. Omitting `SLICE` is equivalent to `SLICE 0`.

The array expression is evaluated exactly once. With `SLICE 0`, the target must not have an array type and receives each scalar element in storage order regardless of declared array dimensions or lower bounds. With a positive `SLICE`, the target must be an array variable and receives successive subarrays whose trailing dimensions and lower bounds are preserved; the slice number cannot exceed the input array's dimension count.

`FOREACH` produces no SQL result rows. Its body can use the ordinary labeled `CONTINUE` and `EXIT` forms, and after the loop `FOUND` is true when at least one iteration began and false for an empty array.

A NULL expression fails with SQLSTATE `22004`; a non-array expression or target whose scalar-versus-array shape does not match `SLICE` fails with `42804`; and a slice number outside `0..array_dimensions` fails with `2202E`. The dimension check precedes the target-shape check, including for a zero-dimensional empty array.

```sql execute
CREATE FUNCTION manual_foreach_sum(items INTEGER[])
RETURNS INTEGER
AS $$
DECLARE
    item INTEGER;
    total INTEGER := 0;
BEGIN
    FOREACH item IN ARRAY items LOOP
        total := total + item;
    END LOOP;
    RETURN total;
END;
$$ LANGUAGE plpgsql IMMUTABLE;

SELECT manual_foreach_sum(ARRAY[1, 2, 3]);
```

### Notices

A `%` placeholder in a PL/pgSQL `RAISE` message uses the expression’s declared SQL type for text output. For example, `pg_typeof(1)` prints `integer`. A NULL argument prints `<NULL>`, and `%%` prints a literal percent sign.

`RAISE DEBUG`, `LOG`, `INFO`, `NOTICE` and `WARNING` report a notice. `RAISE EXCEPTION` raises an error with SQLSTATE `P0001` by default. A condition name such as `division_by_zero` or an explicit `SQLSTATE '22012'` supplies the code. Other notices use `00000` by default, and warnings use `01000`.

`RAISE ... USING` accepts `ERRCODE`, `MESSAGE`, `DETAIL`, `HINT`, `SCHEMA`, `TABLE`, `COLUMN`, `DATATYPE` and `CONSTRAINT`. Write each option as `option = expression` or `option := expression` and separate successive options with commas. PL/pgSQL evaluates the expression for each field in written order and uses its declared type for text output. `ERRCODE` accepts a condition name or a five-character uppercase SQLSTATE. A NULL value raises `22004`. PL/pgSQL evaluates the repeated expression before reporting `42601` for a duplicate field. If the stored SQLSTATE is `00000`, a later `ERRCODE` can replace it. Object names are separate fields and need not identify existing objects. A bare `RAISE` in an exception handler propagates the original error and its fields.

```sql execute
DO $$
BEGIN
    RAISE NOTICE USING MESSAGE = 'Import complete', TABLE := 'orders';
END;
$$;
```

Statements report their own notices with the SQLSTATE PostgreSQL gives each, such as `42P07` for `relation "t" already exists, skipping` and `25P01` for `there is no transaction in progress`. `Engine::take_sql_notices` drains a session's notices in the order they were reported, as `SQLNotice` values with `level`, `sqlstate`, `message`, `detail` and `hint`. The Python binding returns dictionaries with these five keys, and the Node.js and WASM bindings as objects whose `detail` and `hint` are present when set. `usql` prints notices on standard error with detail and hint on separate lines. In Rust, `SQLNotice::objects` and `SQLError::objects()` expose the optional object names. The PostgreSQL server includes each available name in its own `NoticeResponse` or `ErrorResponse` field.

`Engine::try_take_sql_notice_with` admits a destination for one notice before removing it. Its preparation closure receives a borrowed view of the oldest notice and runs once under the queue lock; it must not reenter the Engine or the notice queue. Success returns the original notice and the prepared owner without copying notice fields. Rejection or unwinding preserves the queued notice. An empty queue returns `Ok(None)` without running the closure. Each admitted dequeue visits one notice, preserving the original emission order and emission-time filtering.

### Reading diagnostics

`GET CURRENT DIAGNOSTICS` reports the most recent SQL command's `ROW_COUNT`, the routine's `PG_ROUTINE_OID` or the active call stack in `PG_CONTEXT`. The keyword `CURRENT` is optional.

Inside an exception handler, `GET STACKED DIAGNOSTICS` reads the exception being handled. It accepts `RETURNED_SQLSTATE`, `MESSAGE_TEXT`, `PG_EXCEPTION_DETAIL`, `PG_EXCEPTION_HINT`, `PG_EXCEPTION_CONTEXT`, `SCHEMA_NAME`, `TABLE_NAME`, `COLUMN_NAME`, `PG_DATATYPE_NAME` and `CONSTRAINT_NAME`. An absent field yields an empty string. `PG_EXCEPTION_CONTEXT` describes the point of failure, including SQL run by a foreign key action. `PG_CONTEXT` describes the current location in the handler. After a nested handler finishes, the outer handler can still inspect its original exception. Reading stacked diagnostics outside a handler raises `0Z002`.

Each item uses the assignment rules for its SQL type. `ROW_COUNT` is `bigint`, `PG_ROUTINE_OID` is `oid` and the other fields are `text`. Assigning `MESSAGE_TEXT` to an integer variable reuses the session's selected conversion from `text` to `integer`. When the session has no cached conversion for that pair, PL/pgSQL selects a declared assignment cast if one exists. Otherwise it uses the text output and integer input functions.

Diagnostic assignments share conversions across functions in the same session. Each prepared `:=` statement selects its own conversion. Creating or dropping a cast affects later selections. Replacing the selected function or executing `DISCARD PLANS` or `DISCARD ALL` causes the next use to select the conversion again.

The first call below returns `created`. The second catches the duplicate key and returns `customer.customer_key`.

```sql
CREATE SCHEMA order_app;
CREATE TABLE order_app.customer (id int CONSTRAINT customer_key PRIMARY KEY);
CREATE FUNCTION add_customer(new_id int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    failed_table text;
    failed_key text;
BEGIN
    INSERT INTO order_app.customer VALUES (new_id);
    RETURN 'created';
EXCEPTION WHEN unique_violation THEN
    GET STACKED DIAGNOSTICS failed_table = TABLE_NAME, failed_key = CONSTRAINT_NAME;
    RETURN failed_table || '.' || failed_key;
END;
$$;
SELECT add_customer(42);
SELECT add_customer(42);
```

### Assertions

The implemented syntax is `ASSERT condition [, message];`. The condition uses PL/pgSQL assignment-style Boolean coercion. A true condition is a no-op, while false or NULL raises `assert_failure` with SQLSTATE `P0004`. The optional message is evaluated only on failure and coerced to text; an omitted or NULL message becomes `assertion failed`.

A successful assertion does not change `FOUND` or `ROW_COUNT`. An exception handler can catch `assert_failure` by name, while `WHEN OTHERS` excludes it as in PostgreSQL 18. Sequence calls and other nontransactional sequence effects evaluated by a failing assertion remain visible after the handler's subtransaction rollback.

`plpgsql.check_asserts` is a user-settable Boolean setting that defaults to `on`; PL/pgSQL defines it, with its `pg_settings` row, once the session has loaded the language. When it is `off`, the assertion skips both its condition and message without evaluating either expression. A routine-local `SET plpgsql.check_asserts = off` applies only while that routine executes.

```sql execute
CREATE FUNCTION manual_assert_positive(value INTEGER)
RETURNS INTEGER
AS $$
BEGIN
    ASSERT value > 0, 'value must be positive';
    RETURN value;
END;
$$ LANGUAGE plpgsql;

SELECT manual_assert_positive(3);
```

PL/pgSQL cursors support bound `CURSOR [(arguments)] FOR query` declarations with positional or named `OPEN` arguments, unbound static `OPEN ... FOR query`, dynamic `OPEN ... FOR EXECUTE ... USING`, explicit `SCROLL` and `NO SCROLL`, directional single-row `FETCH ... INTO`, `MOVE` directions and counts including `ALL`, `FOUND`, `ROW_COUNT`, and `CLOSE`. Static and dynamic cursor plans may be relational queries, `SHOW`, `EXPLAIN`, `CALL` with output parameters, or `INSERT`, `UPDATE`, `DELETE`, and `MERGE` with `RETURNING`; a mutation command without a result row is rejected before it can change data. Query cursors use query-dependent default scrollability, while command cursors default to `NO SCROLL`; PostgreSQL 18's explicit-`SCROLL` DML behavior for `INSERT`, `UPDATE`, and `DELETE`, which retains the returned row count while exposing `NULL` values, is preserved, `CALL` output cursors may scroll explicitly, and explicit-`SCROLL` `MERGE` cursors fail with SQLSTATE `0A000`.

A row-returning command cursor does not execute at `OPEN`. Its complete command runs when the portal is first used, including by `MOVE 0`, and execution errors are reported by that operation; closing the unread cursor has no command side effects. `CALL` returns its output-parameter row, and `MERGE ... RETURNING` completes every selected action before the first row is fetched. Query cursors evaluate target expressions for rows discarded by `OFFSET`, stop before rows excluded by `LIMIT`, and remain one-row incremental. Scrollable scan, `VALUES`, filter, projection, sort, and limit pipelines re-evaluate volatile expressions in the requested direction, including PostgreSQL's `FETCH 0` back-and-forward execution and execution-free `MOVE 0`; plans without backwards execution materialize below re-evaluated parent expressions or at the completed plan boundary according to the supported physical shape. Native `UNION ALL` branches retain independent directional state across boundaries, nested unions, and surrounding limits, while one unsupported branch causes the complete `Append` output to retain its first-evaluation values. An opened cursor is a session portal, so a routine may return its `refcursor` name and a later routine or SQL statement in the same session and transaction may continue fetching. Cursor behavior for PostgreSQL physical node families not implemented by UQA remains open.

This is a deliberate subset. Validate every routine body during migration instead of assuming all PostgreSQL PL/pgSQL statements or diagnostics exist.

## Triggers

A trigger cannot alter, drop or truncate a table that its statement is writing. UQA reports SQLSTATE `55006` even for a statement trigger that fires without any matching rows. Nested triggers retain the outer statement's table references until its queued events finish. A later statement in the same transaction can alter the table when no deferred trigger events remain.

PL/pgSQL uses the resolved return type to identify a trigger function. A function returning `pg_catalog.trigger` or `pg_catalog.event_trigger` can be described by a query. An ordinary SQL call that invokes either handler raises `0A000`. A `STRICT` function returns `NULL` without invoking its handler when any input argument is `NULL`. A function returning a user-defined type with either name follows the ordinary function calling rules.

### Syntax

The implemented ordinary creation form is `CREATE [OR REPLACE] TRIGGER name { BEFORE | AFTER } event [ OR event ... ] ON relation [ REFERENCING { OLD TABLE [ AS ] old_transition_name | NEW TABLE [ AS ] new_transition_name } [...] ] [ FOR EACH { ROW | STATEMENT } ] [ WHEN (condition) ] EXECUTE FUNCTION function_name([argument, ...])`, where an event is `INSERT`, `UPDATE [ OF column [, ...] ]`, `DELETE`, or `TRUNCATE`. The implemented constraint form is `CREATE CONSTRAINT TRIGGER name AFTER event [ OR event ... ] ON relation [ FROM referenced_relation ] [ NOT DEFERRABLE | DEFERRABLE ] [ INITIALLY IMMEDIATE | INITIALLY DEFERRED ] FOR EACH ROW [ WHEN (condition) ] EXECUTE FUNCTION function_name([argument, ...])`, where the event is `INSERT`, `UPDATE [ OF column [, ...] ]`, or `DELETE`. Lifecycle forms are `DROP TRIGGER [ IF EXISTS ] name ON relation`, `ALTER TRIGGER name ON relation RENAME TO new_name`, `ALTER TABLE relation RENAME CONSTRAINT name TO new_name`, `ALTER TABLE relation { ENABLE | DISABLE } TRIGGER { name | ALL | USER }`, and `ALTER FOREIGN TABLE relation { ENABLE | DISABLE } TRIGGER { name | ALL | USER }`; `SET CONSTRAINTS { ALL | name [, ...] } { DEFERRED | IMMEDIATE }` controls deferrable constraint triggers inside a transaction.

### Arguments

The relation, optional referenced relation, trigger, constraint, function, transition-table, and `UPDATE OF` column names are identifiers. The `WHEN` clause is a Boolean expression over the event row images allowed at that timing and level. Function arguments are stored string values exposed through `TG_ARGV`; the trigger function itself has no declared ordinary arguments and returns `trigger`.

A row trigger condition can read the entire row or individual fields. Use `NEW` for the inserted row, `OLD` for the deleted row and both for an update. For example, `WHEN (OLD IS DISTINCT FROM NEW)` compares the declared fields, including nulls. A change to a row version alone does not satisfy this condition. A column reference such as `id` that matches both row images is ambiguous (`42702`). A qualifier outside the event namespace gives `42P01`.

On tables, `OLD.ctid` identifies the original version. An `AFTER UPDATE` condition can compare it with `NEW.ctid` to detect a new version. The system columns of `NEW` are unavailable in a `BEFORE` condition (`0A000`). The same restriction applies to generated fields of `NEW` and to the whole new row when it includes such a field.

Only a true condition fires the trigger. False and NULL both suppress the call. Statement triggers can use a condition without row references, even when the command affects no rows. Each `BEFORE` handler runs before the next condition is tested, so a later trigger sees changes made by earlier handlers, including a change to `session_replication_role`. UQA evaluates an `AFTER` condition when it selects events to queue. Changes made by a queued row handler do not change that selection.

A row trigger may assign `NEW` or `OLD` to a local `record` and return that variable. Assigning one of its fields changes the local record independently. Fields such as `tsvector` retain their values and positions across the assignment.

### Result, effects, and errors

Creation, replacement, rename, enable state, and removal update the durable trigger catalog transactionally and invalidate affected prepared plans. Trigger DDL has no row result. The trigger relation, trigger function, and an optional constraint-trigger `FROM` relation resolve once through the active role's effective schema `USAGE` boundary; qualified inaccessible schemas report `42501`, missing qualified schemas report `3F000`, and unqualified lookup skips inaccessible search-path entries. Their canonical identities are stored, so catalog restoration and trigger execution do not reinterpret those names through the restoring or executing session's namespace. `DROP TRIGGER IF EXISTS` distinguishes a missing schema from a missing relation in its notice. Invalid timing/event or transition-relation combinations, non-Boolean or out-of-scope `WHEN` expressions, wrong function signatures, dependency violations, and unsupported trigger kinds fail before partial catalog publication with the PostgreSQL-shaped SQLSTATE documented by the compatibility tests.

A duplicate trigger reports `42710` and a missing trigger reports `42704`. Both errors name the table by its catalog name, including the child partition when a trigger conflicts there. A `DROP TRIGGER IF EXISTS` notice for a missing trigger preserves the schema when the command specifies one. For example, on `shipping."Order.Items"` a duplicate refers to `"Order.Items"` and the notice refers to `"shipping.Order.Items"`.

Every user-routine call in a `WHEN` condition binds its exact overload when the trigger definition is published. Replacing the trigger atomically replaces that dependency set, routine rename rewrites the stored condition without changing its object identity, and recreating the old routine name cannot retarget the condition. `DROP FUNCTION ... RESTRICT` reports `2BP01` while either the trigger execution target or its `WHEN` condition depends on the routine; `CASCADE` removes the trigger while retaining its relation and any unrelated execution function. Committed bindings survive reopen, initial-open migration upgrades legacy conditions transactionally, and ordinary catalog reloads validate without repairing them.

Creating or replacing a table, view, or foreign-table trigger requires the target relation's `TRIGGER` privilege and the trigger function's `EXECUTE` privilege. PostgreSQL's error order is preserved: the target relation privilege is checked before trigger-function lookup, function `EXECUTE` is checked before return-type and duplicate-trigger validation, and a qualified function name remains qualified in its permission error. Function authorization is a creation-time check; revoking `EXECUTE` later does not disable an already-defined trigger. DROP and ALTER authority is derived from the target relation's current owner rather than stored on the trigger, including inherited ownership, owner transfer, rollback, cross-session catalog refresh, and reopen. `DROP TRIGGER` checks ownership only after finding the named trigger, so `IF EXISTS` and an actually missing trigger do not require relation ownership.

Row-trigger records retain each field's declared SQL type. Assigning to a domain field checks its constraints at the assignment, so a surrounding PL/pgSQL exception block can handle a violation. Reading or returning an already typed domain value does not repeat those checks. A returned record is matched to the triggering table by position, including domain identity and required type modifiers; incompatible row structures report `42804` with a DETAIL identifying the mismatched field type or column count, and record field labels need not match the table's column names. Values passing through view inputs, rule OLD/NEW rows, trigger results and `RETURNING` retain their declared type and already-read value. In particular, an internal `"char"` byte is preserved through those transfers, while fresh text still follows the normal input conversion.

Foreign tables accept durable ordinary `BEFORE` and `AFTER` row and statement definitions for `INSERT`, `UPDATE`, `DELETE`, and `TRUNCATE`, including `UPDATE OF`, `WHEN`, replacement, rename, enable modes, and removal. PostgreSQL rejects constraint triggers, transition relations, and `INSTEAD OF` timing on a foreign table with `42809`; UQA preserves those boundaries, exposes the definitions through `pg_trigger`, projects `pg_class.relhastriggers`, retains function dependencies, and removes the definitions atomically with `DROP FOREIGN TABLE`. Because the built-in foreign wrappers currently expose only read-only scans, writable foreign-table DML and execution of these triggers remain unimplemented.

```sql
CREATE FUNCTION normalize_item() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.title := upper(NEW.title);
    RETURN NEW;
END;
$$;

CREATE TRIGGER normalize_item_before
BEFORE INSERT OR UPDATE OF title ON items
FOR EACH ROW
WHEN (NEW.title IS NOT NULL)
EXECUTE FUNCTION normalize_item();
```

The implemented trigger surface supports durable PL/pgSQL `BEFORE` and `AFTER` row and statement triggers for `INSERT`, `UPDATE`, `DELETE`, and `TRUNCATE`, including `UPDATE OF`, boolean-typed `WHEN`, multiple events, string arguments, executable `CREATE OR REPLACE TRIGGER`, `DROP TRIGGER`, `ALTER TRIGGER ... RENAME`, and `ALTER TABLE ... ENABLE` or `DISABLE TRIGGER`. Row triggers fire in name order. Returning `NULL` from a `BEFORE` row trigger skips that row; returning a modified `NEW` row changes an insert or update. An `AFTER` row trigger's `WHEN` predicate is decided immediately after its logical row change, while the selected function invocation runs after all rows have been changed and before `AFTER` statement triggers. Statement triggers fire even when the command changes zero rows, foreign-key referential actions run the recursive child row and statement trigger lifecycle, and `TRUNCATE` triggers cover every explicit, descendant, and `CASCADE`-added relation in statement discovery order. The superuser-only `session_replication_role` setting accepts `origin`, `local`, and `replica`: `origin` and `local` execute Origin and Always triggers, `replica` executes Replica and Always triggers, Disabled triggers never execute, and replica mode suppresses foreign-key check and referential-action triggers as in PostgreSQL 18. A statement fires the row triggers its table had when the statement began: a trigger that one of its trigger functions creates fires from the next statement, and one that a trigger function drops still fires for the rest of the statement. The replication role is read at each firing, so a `BEFORE` row trigger that changes it decides for the triggers that follow it, of the same row included, and an `AFTER` row trigger is selected by the role in effect when its row has been changed.

A `BEFORE INSERT` or `BEFORE UPDATE` row trigger can return a named composite value. Its live fields must match the triggering table by position and type. Field names may differ, and dropped attributes occupy no result position. A mismatched field type or count raises `42804`.

On entry to a trigger function, `pg_typeof(OLD)` and `pg_typeof(NEW)` both return the row type of the table or view that fired the trigger. In a statement trigger both values are NULL, and the engine discards the function's composite return value. In a row trigger, `OLD` is NULL for an insert and `NEW` is NULL for a delete. Reading a field of an absent record yields a typed NULL. Assigning a field creates a row, even when the assigned value is NULL. Returning the absent record from a `BEFORE` or `INSTEAD OF` trigger suppresses the row.

Views support durable `INSTEAD OF` row triggers for `INSERT`, `UPDATE`, and `DELETE` together with `BEFORE` and `AFTER` statement triggers. Multiple row triggers run alphabetically; `NULL` suppresses later triggers, the affected-row count, and `RETURNING`, while non-NULL `INSERT` and `UPDATE` results flow into the next trigger and final `RETURNING` row. For `DELETE`, PostgreSQL preserves the original `OLD` image for later triggers and `RETURNING` while using a non-NULL result only as the performed-row signal. Table and view `INSERT SELECT`, `UPDATE`, `DELETE`, and trigger-backed `MERGE` source and target scans retain the statement-start snapshot across writes performed by `BEFORE` statement triggers. The view-trigger path covers multi-row `INSERT`, `INSERT SELECT`, `UPDATE FROM`, `DELETE USING`, all `MERGE` candidate and action kinds, source columns and current, `OLD`, and `NEW` row images in `RETURNING`, zero-row statement triggers, catalog deparsing, rename and drop lifecycle, and durable reopen. PostgreSQL's invalid table/view timing, statement level, `WHEN`, `UPDATE OF`, transition-table, `TRUNCATE`, and enable-mode definitions retain their SQLSTATEs.

For a trigger-backed view `MERGE`, every named mutation action must resolve through an `INSTEAD OF` trigger at the same selected layer; a statement cannot mix automatic and trigger-backed action paths, while `DO NOTHING` needs no mutation trigger. `BEFORE` statement events run in INSERT, UPDATE, DELETE order and `AFTER` statement events run in DELETE, UPDATE, INSERT order even when no row selects an action. A `NULL` row-trigger result suppresses that action, a final non-NULL result drives the affected count and `RETURNING`, and repeated source candidates may invoke the trigger repeatedly because no physical view row is modified. Automatic outer-view rewriting can terminate at a trigger-updatable inner view, after which outer check options validate the trigger-returned final row. Trigger definitions continue to select this path when `session_replication_role` suppresses their execution, and each selected action then counts and returns its row as it stands.

Without an `INSTEAD OF` trigger definition, automatically updatable single-source projection views rewrite `INSERT`, `ON CONFLICT`, `UPDATE`, `DELETE`, and `MERGE` variants to the underlying table or nested view. The base relation owns statement and row triggers, defaults, constraints, partition routing, and row images; statement triggers declared on the automatically rewritten view do not fire. Direct projected columns are writable, omitted trailing implicit-INSERT columns take base defaults, computed and system columns are read-only but available to predicates and `RETURNING`, and partitioned DML retains the physical leaf `tableoid` in current, `OLD`, `NEW`, and rule images. The creation-time public view row type plus ordinary target/source ambiguity checks are enforced before automatic-updatability shape errors, including INSERT `RETURNING` and correlated scalar-subquery references across the complete containing DML namespace, including target and `excluded` rows, `FROM` or `USING` sources, and explicit `OLD` and `NEW` `RETURNING` aliases; `UPDATE FROM` and `DELETE USING` preserve source-only hidden names even for an unaliased derived source, preserve source relations named `old` or `new`, and emit target columns before source columns for bare `RETURNING *`; `MERGE` instead emits source columns before public view-target columns. A target-list set-returning expression prevents automatic updatability, and a view with no writable columns still supports automatic DELETE but not INSERT or UPDATE. Nested `LOCAL` or `CASCADED` check options validate post-`BEFORE` rows atomically from the innermost view outward for ordinary and `UPDATE FROM` paths, while creating or altering a directly non-updatable view with a check option is rejected without persisting the option. For `INSERT`, `UPDATE`, and `DELETE`, `ALSO` and `INSTEAD` rules on every automatic-view rewrite layer execute in PostgreSQL order, evaluate qualification columns before projecting columns needed only by matching actions, and can provide `RETURNING` with its provider-level scalar subqueries from the actual provider layer; conditional `INSTEAD`-only paths are rejected at every layer, outer suppression prevents inner actions, and INSERT actions run from the base layer outward. `MERGE` rejects a user rewrite rule on any targeted view layer with `0A000`. When rewriting reaches a nonautomatically updatable underlying view with an applicable unconditional rule, that rule handles the mutation while the outer rule layers retain PostgreSQL ordering. An underlying view with an `INSTEAD OF` row trigger for the command ends the rewrite whether or not it is automatically updatable, since each view is checked only by its own query; its trigger performs the `INSERT`, `UPDATE`, or `DELETE`, and the outer check options validate the row the trigger returns. An unconditional `INSTEAD` rule suppresses the original view mutation and its row and statement triggers, accepts supplied computed view columns when an action consumes them, and reports the affected-row count of the final executed action. A rule-suppressed view INSERT does not evaluate base defaults or generated columns, route a partition, or consume an identity, and its rule image contains NULL for omitted defaulted and identity columns plus NULL `tableoid` before routing; once view rules permit the base rewrite, base-table rules receive applied defaults and identities. When a directly targeted view has both rewrite rules and an `INSTEAD OF` trigger, PostgreSQL event-specific ordering and suppression are preserved for INSERT, UPDATE, and DELETE. Repeated ordinary user `id` values in rule action tables remain distinct from internal document identities across reopen. A defined `INSTEAD OF` row trigger retains the trigger path even when `session_replication_role` suppresses its invocation, so suppression does not fall back to an automatic base write; the row still counts, returns its row from `RETURNING`, and meets the outer check options.

PostgreSQL 18 transition relations are available to ordinary `AFTER` row and statement triggers through `REFERENCING OLD TABLE AS name` and `REFERENCING NEW TABLE AS name`. An `INSERT` trigger may name only the new table, a `DELETE` trigger only the old table, and an `UPDATE` trigger either or both; a transition trigger must name exactly one mutation event and cannot use `UPDATE OF`, `TRUNCATE`, `BEFORE`, constraint-trigger syntax, duplicate transition kinds, identical old and new names, or `OLD ROW` and `NEW ROW`. Each invocation sees the complete typed row set for its statement, including an empty set for a zero-row statement, post-`BEFORE` values and stored generated values, separate action sets for `ON CONFLICT` and `MERGE`, `UPDATE FROM`, recursive foreign-key cascades, and root-shaped rows aggregated across partition and inheritance descendants. The commands of a statement, its data-modifying `WITH` queries and the foreign-key actions its rows take share one queue of `AFTER` events and, for each relation and event, one transition set, as PostgreSQL's per-query trigger state does: the set's `BEFORE` statement triggers fire once, with the first command's updated columns; each later command or action on the relation moves the set's `AFTER` statement events to the end of the queue, where they fire once for the last command's updated columns; and its transition relations collect the rows of every command and action until a trigger reads them, after which further rows start a new set with its own statement-trigger invocations. Without an `AFTER ROW` transition trigger, the rows of recursive foreign-key actions therefore stay in one set, while such a row trigger closes the set when it first fires and deeper cascade steps receive separate transition relations and statement-trigger invocations. Row-level transition triggers are rejected on a partitioned table, a partition, or an inheritance child. Transition relations are scoped to their declaring trigger routine, masked from nested ordinary routines and triggers, and cannot be captured by a persistent view or materialized view.

Constraint triggers implement PostgreSQL 18 `AFTER ROW` execution for `INSERT`, `UPDATE`, and `DELETE`, including multiple events, `UPDATE OF`, optional `FROM`, `NOT DEFERRABLE`, `DEFERRABLE INITIALLY IMMEDIATE`, and `DEFERRABLE INITIALLY DEFERRED`. A deferred event captures the row image after the row change and evaluates its `WHEN` predicate at that time, then invokes the stored trigger at `SET CONSTRAINTS ... IMMEDIATE` or outer commit; savepoint rollback, trigger removal, and removal of the referenced `FROM` relation discard the affected queued events. `SET CONSTRAINTS` name resolution shares PostgreSQL constraint namespaces with foreign keys, applies `ALL` and per-constraint modes, and immediately drains already queued matching events when a mode changes to `IMMEDIATE`.

Trigger functions declare no ordinary parameters and return `trigger`. They receive `OLD`, `NEW`, `TG_NAME`, `TG_WHEN`, `TG_LEVEL`, `TG_OP`, `TG_RELID`, `TG_TABLE_NAME`, `TG_TABLE_SCHEMA`, `TG_NARGS`, and zero-based `TG_ARGV`; calling a trigger function directly fails with SQLSTATE `0A000`. `pg_trigger_depth()` returns how many trigger functions the current code runs in, `0` outside any. A statement that a trigger or a function starts runs under a later command than the statement that started it, so an `UPDATE`, `DELETE` or `MERGE` that reaches a row which such a statement modified, as when a `BEFORE` row trigger updates another row of the table its statement updates next, fails with SQLSTATE `27000`, `tuple to be updated was already modified by an operation triggered by the current command` (`deleted` for a `DELETE`, and `updated or deleted` for a `MERGE`, of a table without `BEFORE` row triggers for the operation), with the hint `Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows.`. Stored generated columns are recomputed after `BEFORE` triggers, so their fields in `NEW` are `NULL` during a `BEFORE` trigger and available afterward, while virtual generated fields are `NULL` in every trigger `OLD` and `NEW` image as in PostgreSQL 18. `INSERT ... ON CONFLICT` and `MERGE` invoke the applicable root and referential-action triggers in PostgreSQL order, and a trigger-suppressed `MERGE` action does not consume that target's once-per-row modification identity. A partition-moving `UPDATE` uses source DELETE and destination INSERT row-trigger lifecycles after source UPDATE `BEFORE` triggers, preserves UPDATE statement triggers and transition rows, and applies PostgreSQL's distinct empty UPDATE transition sets for partition-moving MERGE actions.

Trigger definitions participate in table, referenced-table, column, exact zero-argument execution-function, and exact-overload `WHEN`-condition routine dependencies, survive storage reopen, roll back with catalog transactions, preserve temporary triggers across unrelated catalog reloads, and invalidate prepared plans. `pg_trigger`, including `tgoldtable` and `tgnewtable`, trigger-owned `pg_constraint` rows, `pg_class.relhastriggers`, `pg_tables.hastriggers`, and both PostgreSQL 18 `pg_get_triggerdef` overloads expose the implemented catalog; the boolean overload selects compact or pretty rendering and propagates `NULL`, trigger deparsing includes transition-table clauses, and a `WHEN` condition prints as `get_rule_expr` prints it over the trigger's `old` and `new` entries, spelling constants through the catalog so that an enum constant prints its current label after `ALTER TYPE ... RENAME VALUE`. Trigger and constraint names have independent rename lifecycles and stable independent OIDs. A row trigger created on a partitioned table fires for leaf rows and appears as a parent-linked leaf clone with its own trigger and constraint identities.

Views with `TABLESAMPLE`, system columns other than `tableoid`, or whole-row columns, which cannot be defined yet, direct ALTER or DROP operations on generated partition clones, trigger privileges, exact PostgreSQL `pg_node_tree` serialization, dump and restore, and the complete upstream trigger regression schedule remain compatibility bugs.

## Event triggers

An event trigger belongs to the database. A superuser can register a zero-argument function returning `pg_catalog.event_trigger` to run before or after a supported DDL command. The handler can read `TG_EVENT` and `TG_TAG`. The following trigger records completed `CREATE TABLE` commands in the same transaction as the new table.

```sql
CREATE TABLE ddl_log (event text, command_tag text);

CREATE FUNCTION record_table_ddl() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO ddl_log VALUES (TG_EVENT, TG_TAG);
END
$$;

CREATE EVENT TRIGGER log_table_ddl
    ON ddl_command_end
    WHEN TAG IN ('CREATE TABLE')
    EXECUTE FUNCTION record_table_ddl();
```

Use `ddl_command_start` to run before the command. Triggers for the same event run in name order. Omitting `WHEN TAG IN (...)` selects every supported command for that event. Shared objects such as roles and databases are outside the DDL event scope.

`ALTER EVENT TRIGGER` can rename a trigger, transfer it to a superuser or change its firing mode. `ENABLE` fires in origin and local sessions, `ENABLE REPLICA` fires in replica sessions, `ENABLE ALWAYS` fires in either mode and `DISABLE` suspends firing. `DROP EVENT TRIGGER` removes the definition. `pg_catalog.pg_event_trigger` exposes the owner, handler, firing mode and tag filter.

Use `CREATE EVENT TRIGGER trigger_name ON login EXECUTE FUNCTION handler()` to run a handler when a client connects. The handler sees the authenticated session and its startup settings. `TG_EVENT` is `login` and `TG_TAG` is `LOGIN`. All login handlers run in one transaction. If a handler raises an error, the login fails and their transactional writes roll back. A superuser can set `event_triggers=off` at connection startup to recover from a rejecting handler.

In `REPEATABLE READ`, a query of `pg_event_trigger` sees the transaction’s original snapshot plus its own changes. DDL uses the current firing mode. For example, if another session disables a trigger and commits, it stops firing for subsequent DDL even while the query still shows it as enabled. If another session renames a trigger and the reading transaction reuses its old name, the query shows both rows with that name and their distinct OIDs.

## Rewrite rules

### Syntax

The implemented creation form is `CREATE [OR REPLACE] RULE name AS ON { INSERT | UPDATE | DELETE } TO relation [ WHERE condition ] DO [ ALSO | INSTEAD ] { NOTHING | action | (action; ...) }`. Lifecycle forms are `DROP RULE [ IF EXISTS ] name ON relation`, `ALTER RULE name ON relation RENAME TO new_name`, and `ALTER TABLE relation { ENABLE | DISABLE } RULE { name | ALL | USER }`.

### Arguments

The rule and relation names are identifiers. `OLD` and `NEW` expose the event-row fields valid for the selected event, the optional condition is a Boolean expression over the supported event scope, and each action is an implemented `SELECT`, `INSERT`, `UPDATE`, `DELETE`, or unconditional `NOTIFY` statement, including `INSERT DEFAULT VALUES`. `ALSO` preserves the original command; `INSTEAD` conditionally or unconditionally replaces it; `NOTHING` suppresses it for matching rows.

### Result and effects

A rule condition sees `NEW` on insert, `OLD` on delete and both on update. Qualify a column that occurs in both rows. A table alias inside a subquery can hide a transition name. A table rule can reference system columns in its condition and actions. For an update, `NEW` takes assigned fields from the input expressions and retains the original row's system attributes. For example, `OLD.ctid = NEW.ctid` compares two references to the same original version during the rewrite. On insert there is no original version and `NEW.xmin` is NULL. The rule fires only when the condition is true.

Rule DDL has no row result. Definitions, enable state, rename, replacement, and removal are durable and transactional, update `pg_rewrite` and `pg_rules`, participate in relation and column lifecycle, and invalidate affected prepared plans. Active row-bearing actions execute once over the qualified OLD/NEW row set rather than once as an independent SQL statement per event row. An unconditional `NOTIFY` action executes once for its event statement even when the event affects zero or multiple rows, follows outer-transaction commit and rollback, and participates in transaction-wide notification deduplication. `OLD.*` and `NEW.*` list items in action `VALUES` rows, `SELECT` target lists, and `ROW` constructors expand to the event relation's columns in declaration order when the rule is created; the stored expressions remain fixed when columns are added, follow column rename and drop dependencies, and persist across reopen.

Each relational INSERT rule action retains an independent input query. A single `VALUES` row substitutes its input expressions at each `NEW` reference; multiple `VALUES` rows evaluate their fields once per row for each surviving action, including fields the action does not read. `INSERT ... SELECT` actions also evaluate their own input, and volatile source outputs remain observable even when an action does not read their columns. Unused pure source outputs, including scalar subqueries, are removed before constant evaluation; volatile calls inside those subqueries remain observable. Column, domain and identity defaults retain their original `DEFAULT` provenance across rule actions and automatic view layers; `OVERRIDING USER VALUE` supplies identity defaults to `NEW` references. The original INSERT runs first when it survives the rules. Outer `RETURNING` evaluation and output conversion occur as the providing action emits each row, so an error stops later input rows and precedes the action's AFTER statement triggers. Input relations and assignment subqueries retain the invoking relation authority; rule action relations and rule-condition subqueries use the rule owner without changing SQL-visible user identity.

### Errors

Duplicate and missing rules report `42710` and `42704` respectively. These errors use the local relation name. The notice for a missing rule in `DROP RULE IF EXISTS` retains any schema in the command.

Creation rejects invalid OLD/NEW scope, result-column or type mismatches for a DML `RETURNING` provider, multiple providers, recursive definitions, reserved `_RETURN` misuse, and unsupported targets before publishing the definition. A conditional `NOTIFY` action reports SQLSTATE `42P17`; active rules reject `ON CONFLICT` and `MERGE`; unsupported conditional set-operation and multi-row rewritten action shapes report their PostgreSQL 18 SQLSTATEs.

### Example

```sql execute
CREATE TABLE manual_rule_items (id INTEGER PRIMARY KEY, value TEXT);
CREATE TABLE manual_rule_log (item_id INTEGER, value TEXT);
CREATE RULE manual_rule_insert_log AS ON INSERT TO manual_rule_items DO ALSO INSERT INTO manual_rule_log VALUES (NEW.id, NEW.value);
INSERT INTO manual_rule_items VALUES (1, 'created');
SELECT item_id, value FROM manual_rule_log ORDER BY item_id;
```

Durable table rewrite rules execute INSERT VALUES, INSERT DEFAULT VALUES, INSERT SELECT, UPDATE, DELETE, and unconditional `NOTIFY` actions with PostgreSQL 18 cardinality: OLD- or NEW-referencing actions consume the matching event rows set-oriented, row-independent UPDATE and DELETE actions follow the original command's qualification tuples, including no-predicate, false-predicate, empty-target, `UPDATE FROM`, and `DELETE USING` cases, and `NOTIFY` runs once per event statement even for zero or multiple affected rows. Rule definition and removal targets and DML action targets resolve once through the active role's effective schema `USAGE` boundary; missing qualified schemas report `3F000` for the rule relation but the ordinary DML `42P01` for an action target, and `DROP RULE IF EXISTS` distinguishes a missing schema from a missing relation in its notice. Each stored DML action retains its canonical target identity and does not repeat namespace lookup when the rule later executes or the catalog is restored. Each rule also stores creation-bound event, source, and action-target column identities; unique unqualified source references are qualified at creation, projection stars and positional INSERT targets are frozen to the then-visible attributes, scalar whole-row values remain live, and rename, DROP RESTRICT and CASCADE, transaction rollback, and reopen preserve those identities. Ordinary-table, regular-view, materialized-view, and foreign-table renames rewrite creation-bound rule and dependent-view references; regular-view event rules follow the renamed event relation, materialized-view and foreign-table event definitions retain PostgreSQL SQLSTATEs `0A000` and `42809`, and views, materialized views, and foreign tables preserve their relation and row-type OIDs. Each bound action remains one statement, so its statement trigger fires once rather than once per source row. The implemented surface includes collision-free internal row sources, correlated LATERAL action sources, PostgreSQL query-scope rejection for event-row references in CTEs, set-operation members, and `ON CONFLICT DO UPDATE`, unqualified INSERT and DELETE conditions, alphabetical `ALSO` and conditional or unconditional `INSTEAD` ordering, `NOTHING`, recursion protection, replacement with enable-state retention, relation and rule-name lifecycle, view `_RETURN` replacement and protection, PostgreSQL-shaped `pg_rewrite`, `pg_rules` and rule flags, and `pg_get_ruledef` as `make_ruledef` prints it in both forms, with conditions and actions deparsed through the catalog as `get_rule_expr` and `get_query_def` print them, so constants of user-defined types print their current names and labels. Rule `WHERE` conditions accept constant, correlated, scalar, `IN`, external-relation, locally shadowed, and correlated-CTE subqueries over event-appropriate OLD and NEW rows; validate Boolean type, names, routines, and relations before catalog publication; retain bound relation and routine identities across search-path changes and reopen; evaluate INSERT actions against PostgreSQL's action-time relation state; report scalar cardinality as `21000` atomically; authorize condition range-table relations as the live rule-relation owner while routine calls retain the invoker; and preserve exact event-column projection, rename, dependency, and SQL deparsing state. As in PostgreSQL 18, an unconditional `ON INSERT` action containing `UNION`, `INTERSECT`, or `EXCEPT` accepts a single `VALUES` row or `DEFAULT VALUES`, but a query source or multiple `VALUES` rows makes the rewritten action conditional and reports `0A000` before input expressions or statement triggers run. Recursive rule expansion reports `42P17` before `ON CONFLICT` compatibility is checked. An unconditional `INSTEAD` rule can provide DML `RETURNING` positionally with PostgreSQL-compatible creation-time row type and type-modifier checks, single-provider restrictions, lazily evaluated provider projections, provider action current/OLD/NEW images, outer row-image aliases, outer `UPDATE FROM` source columns for UPDATE-provider actions, and outer `DELETE USING` source columns for DELETE-provider actions. Scalar OLD and NEW whole-row composites in conditions, actions, and action `RETURNING` use the live event-row shape across add, rename, drop, and durable reopen, preserve set-oriented cardinality and exact event-side errors, and let catalog-backed local relation, column, derived-table, and CTE names shadow the pseudo-rows. Within an action `RETURNING` list, INSERT action default `OLD` and `NEW` names denote action row images, UPDATE and DELETE action defaults denote rule-event rows, and explicit `RETURNING WITH` aliases denote action images; event-row stars expand at rule creation, retain set-oriented cardinality and rename, drop, and reopen dependencies, and report PostgreSQL namespace errors and added-column `XX000` width failure atomically. Action-target `RETURNING` stars expand at rule creation across bare, target-alias, default-image, and explicit-image namespaces, ignore later additions, follow rename and drop dependencies, and survive durable reopen. Active rules reject `ON CONFLICT` and `MERGE` with the PostgreSQL SQLSTATEs. Rule enable modes follow `session_replication_role`: Origin and Always rules run for `origin` and `local`, Replica and Always rules run for `replica`, and Disabled rules never run. Remaining cross-object dependencies, inheritance and partition behavior, remaining privilege object kinds, exact node trees and complete deparsing, dump/restore, and the complete upstream rule schedule remain compatibility bugs.

In automatic-view RULE conditions, pure computed OLD/NEW fields retain CASE and COALESCE evaluation boundaries, including scalar subqueries and whole-row expressions. A field in an unselected runtime branch is not read eagerly. Required volatile view outputs retain their projection barrier and are materialized once. Constant planning errors still occur before volatile effects, while a condition eliminated during planning does not evaluate its discarded inputs. Nested query columns and relation aliases can shadow OLD and NEW.

Relations introduced by a rule action, including a sequence read as a range-table relation, are authorized as the rule relation's live owner. User-defined function `EXECUTE` checks in rule conditions and actions and `nextval`, `currval`, `lastval`, and `setval` sequence-function checks instead use the invoking role, including a sequence function reached through an action target's default expression; SQL-visible `current_user` also remains the invoker. Transferring the rule relation changes only the relation privilege subject, not these expression privilege subjects.

## Procedures and CALL

```sql
CREATE PROCEDURE record_message(IN message TEXT)
AS $$
BEGIN
    INSERT INTO messages (body) VALUES (message);
END;
$$ LANGUAGE plpgsql;

CALL record_message('manual generated');
```

Procedures support input, output, and in-out parameters in implemented forms. `CALL` returns output values according to the parameter declaration.

## Anonymous DO block

```sql
DO $$
BEGIN
    INSERT INTO audit_log (message) VALUES ('maintenance started');
END;
$$ LANGUAGE plpgsql;
```

An anonymous block executes without creating a durable routine identity.

## PL/pgSQL transaction control

The implemented transaction-control syntax in a PL/pgSQL procedure or anonymous block is `COMMIT [ AND [ NO ] CHAIN ];` and `ROLLBACK [ AND [ NO ] CHAIN ];`. Each command ends the current transaction segment and automatically starts a new one while retaining local PL/pgSQL datum values. `COMMIT` makes the current segment durable, `ROLLBACK` discards it, and an unhandled later error rolls back only the active segment rather than an earlier committed segment. `AND CHAIN` carries the current isolation level, read-only mode, and deferrability into the new segment; the default and `AND NO CHAIN` use the current session defaults.

Transaction control is allowed when the outer command is a standalone top-level `CALL` or `DO` outside an explicit transaction block, including an uninterrupted direct nesting chain of `CALL` and `DO`. It is rejected with invalid transaction termination (`2D000`) in functions, triggers, exception-handler subtransactions, `SECURITY DEFINER` procedures, procedures that have a `SET` clause, explicit transaction blocks, a `CALL` or `DO` that is not the only statement in its simple-query command, and nested routine calls reached through another SQL command such as `SELECT`. Dynamic `EXECUTE` rejects transaction commands with feature not supported (`0A000`).

At the first transaction boundary inside a query-driven cursor `FOR` loop, the remaining query rows are materialized and its pinned portal becomes holdable so iteration can continue. A transaction command inside a command-driven cursor loop, including `SHOW`, `EXPLAIN`, `CALL`, or DML with `RETURNING`, fails with object not in prerequisite state (`55000`). Explicit cursors close at the boundary and a later access reports invalid cursor name (`34000`).

```sql execute
CREATE TABLE manual_procedural_tx_log (step TEXT);
```

```sql execute
CREATE PROCEDURE manual_split_transaction()
AS $$
BEGIN
    INSERT INTO manual_procedural_tx_log VALUES ('before commit');
    COMMIT;
    INSERT INTO manual_procedural_tx_log VALUES ('after commit');
END;
$$ LANGUAGE plpgsql;
```

```sql execute
CALL manual_split_transaction();
```

```sql execute
SELECT step FROM manual_procedural_tx_log ORDER BY step;
```

```sql execute
DROP PROCEDURE manual_split_transaction();
DROP TABLE manual_procedural_tx_log;
```

## Overloads, defaults, and replacement

Routine identity includes schema, name, and input identity argument types. Function or procedure kind is not a separate identity component, so a function and a procedure cannot coexist with the same schema, name, and input identity signature. `IN`, `INOUT`, and `VARIADIC` parameters participate in identity, pure `OUT` and `TABLE` parameters do not, and a `VARIADIC` parameter contributes its declared array type rather than its expanded element calls.

Ordinary scalar SQL and PL/pgSQL, table-returning, and `SETOF` function overloads retain declared argument types from direct casts and scalar subqueries, while procedures retain direct-cast and concrete PL/pgSQL datum declarations, including typed NULL variables, until candidate selection. Named and default arguments are matched before effective-signature search-path shadowing, typed routine identities survive catalog reopen, and exact implemented information-schema domain overloads outrank their base-type overloads, including when a nested cast restores the domain at the call boundary. PostgreSQL's unqualified `COALESCE`, `GREATEST`, `LEAST`, and `NULLIF` syntax keeps built-in identity, while quoted or schema-qualified calls and ordinary function names such as `upper` and `concat` remain catalog routines selected through the search path. `SETOF` calls in a select list keep the selected scalar or set-returning signature stable through projection expansion, including when a visible user overload shadows a built-in. Table-function sources and every member of a `ROWS FROM` group keep their exact binding through UPDATE, DELETE, MERGE, correlated LATERAL execution, and stored-view serialization and reopen. A stored view owns an exact dependency on each bound user-function signature, so the default `DROP FUNCTION` RESTRICT behavior rejects removal with dependent-objects-still-exist (`2BP01`) instead of leaving the view to fall through to another overload or same-named built-in. `CALL` uses PostgreSQL's visible signature for OUT and TABLE parameters: omitting a required output placeholder reports undefined procedure (`42883`), while supplying the placeholder to a structurally matching function reports wrong object type (`42809`); PostgreSQL also rejects subqueries in `CALL` arguments.

Visible functions and procedures participate in the same overload ranking before the selected routine kind is validated. A procedure can therefore shadow a built-in with the same effective signature; using that selected procedure in a scalar or table-function call reports wrong object type (`42809`) and the hint `To call a procedure, use CALL.` Named arguments remain present in the diagnostic signature. An earlier explicit or implicit `pg_catalog` entry still gives the built-in precedence for the same signature.

String-form SQL routines and PL/pgSQL routines use the input collation selected for that call when evaluating collatable parameters. SQL-standard routine bodies keep the collation bound when the routine was defined. For example, a function defined with `AS 'SELECT lower($1)' LANGUAGE SQL` applies the collation of its text argument. A PL/pgSQL variable of a collatable type inherits the call's collation. A declaration such as `label text COLLATE "C"` selects the variable's own collation.

### Polymorphic and VARIADIC routines

The implemented simple polymorphic family resolves `anyelement`, `anyarray`, `anynonarray`, `anyenum`, `anyrange`, and `anymultirange`; the compatible family resolves `anycompatible`, `anycompatiblearray`, `anycompatiblenonarray`, `anycompatiblerange`, and `anycompatiblemultirange`. `anyenum` requires a user-defined enum type, and range substitutions use the six implemented [built-in range and multirange families](01-data-types.md#range-and-multirange-types). One call derives a concrete substitution shared by its input, return, `OUT`, and `TABLE` positions; compatible-family arguments first select their PostgreSQL common type and must remain consistent with any selected range subtype. That concrete type is retained through SQL and PL/pgSQL scalar execution, `TABLE` and `SETOF` rows, `RETURN NEXT`, `CALL`, nested overloads, generated columns, stored views, and catalog reopen.

A `VARIADIC` parameter must be the final input parameter and must have an array declaration. An array of a domain is valid; a domain over an array is not itself an array declaration and reports `42P13`. Ordinary positional calls pack trailing element arguments, while `VARIADIC array_expression` passes one array through without packing; named notation for the variadic slot likewise requires the explicit `VARIADIC` keyword. A defaulted variadic array can serve a zero-argument call, but PostgreSQL candidate ranking can still make that call ambiguous with a fixed zero-argument overload. Fixed candidates, expanded variadic candidates, explicit array calls, defaults, and search-path visibility participate in the same overload selection before execution.

An unresolved polymorphic NULL reports datatype mismatch (`42804`), incompatible substitutions or an ineligible call shape report undefined function or procedure (`42883`), and equally ranked candidates report ambiguous function (`42725`). Invalid pseudo-type or variadic declarations fail before registry mutation, commonly as invalid function definition (`42P13`). User-defined range and multirange declarations remain open compatibility work; they are separate from the implemented built-in range carriers and polymorphic substitutions.

```sql execute
CREATE FUNCTION manual_pack(VARIADIC items INTEGER[])
RETURNS INTEGER[]
LANGUAGE sql
IMMUTABLE
AS 'SELECT $1';

SELECT manual_pack(1, 2);
SELECT manual_pack(VARIADIC ARRAY[3, 4]);
```

`CREATE OR REPLACE` replaces a compatible routine identity. It does not permit an incompatible return contract to masquerade as the same routine. Use qualified names when `search_path` could make an overload ambiguous.

### Routine attributes and creation checks

`CREATE FUNCTION` and `CREATE PROCEDURE` check a statement in the order of PostgreSQL's `CreateFunction`. After `CREATE` on the routine's schema, the attribute clauses are checked in written order: a repeated clause reports `conflicting or redundant options` (`42601`), and an attribute only a function can have (a volatility, `STRICT`, `LEAKPROOF`, `COST`, `ROWS`, `SUPPORT`, `PARALLEL` or `WINDOW`) reports `invalid attribute in procedure definition` (`42P13`) for a procedure. The `SET` values and privileges follow, then `COST` and `ROWS`, each of which must be positive once rounded to `float4` (`22023`), the `SUPPORT` function, and the `PARALLEL` value (`42601`). The language comes next: without `LANGUAGE` or a SQL-standard body the statement reports `no language specified` (`42P13`), and UQA accepts `sql` and `plpgsql` bodies and registered C entry points. `LEAKPROOF` then requires a superuser. Each `TRANSFORM FOR TYPE` clause looks up a registered transform for the type and routine language. An array uses its element type, including when the array is the base of a domain. A missing transform reports `42704`. Each argument is resolved in order, a missing type named as written and unquoted as PostgreSQL names it, and is checked for its place after a `VARIADIC` argument, an array type for a `VARIADIC` argument, a name repeated within one direction, and its default: only inputs may have one, every later input needs one, and a procedure's later outputs report `42P13`. The result type follows, a missing one quoted. The body comes last: no body, both an `AS` body and a SQL-standard body, a SQL-standard body for another language, and more than one `AS` string each report `42P13`, and `ROWS` on a function that does not return a set reports `22023`. A `WINDOW` function, which PostgreSQL creates, reports `0A000` once every other check passes and remains an open compatibility bug.

Each parameter DEFAULT is analyzed and checked for assignment to its declared type before the next parameter or result type, including when `check_function_bodies` is off. Unknown input literals with a concrete target are converted at creation, so an integer default of `'abc'` reports `22P02` immediately and a timestamp default of `'now'` retains the creation transaction clock. Ordinary expressions, sequence calls and domain checks run when the default is used. NULL keeps an optional argument slot. Omitted polymorphic defaults contribute their analyzed types after overload selection; explicitly supplied arguments do not use the defaults. `CREATE OR REPLACE` may add defaults but cannot remove existing defaults or change their result type; rejected replacement preserves the existing function or procedure.

`COST` and `ROWS` appear in `pg_proc.procost` and `pg_proc.prorows`, which otherwise show PostgreSQL's defaults of 100 and of 1000 rows for a set-returning function and 0 otherwise, and they survive reopen, a value that overflows `float4` as infinity. An ownership failure names the routine as the command does: `ALTER` and `DROP` by the object kind and the name as written, and `RENAME`, `OWNER TO` and `CREATE OR REPLACE` as a function by its unqualified name. `DROP` checks each routine's ownership before it looks up the next, and the owner of the routine's schema may drop it.

### Declaring host type functions

A superuser can declare the input and output functions of a [registered host type](../internals/08-extension-points.md#host-type-codecs). The first `AS` string identifies the deployed package. The second selects a case-sensitive symbol within the package. Omitting the symbol or writing `'-'` selects the local SQL function name, including its case if quoted. The engine only uses the registry supplied at database startup. SQL cannot load a library from the filesystem.

For example, a package with the key `org.example.host` and the symbols `read_text` and `write_text` can declare functions for a new type as follows. Run these commands after registering that package.

```text
CREATE TYPE item;
CREATE FUNCTION read_text(cstring) RETURNS item
    AS 'org.example.host' LANGUAGE C IMMUTABLE STRICT;
CREATE FUNCTION show_item(item) RETURNS cstring
    AS 'org.example.host', 'write_text' LANGUAGE C IMMUTABLE STRICT;
```

A call can pass the result of `read_text` directly to `show_item`. With a UTF-8 codec that preserves its input, `SELECT show_item(read_text('héllo'))` returns `héllo`. Calling either function requires `EXECUTE`. A mismatched host I/O signature raises `42P13` at invocation.

While `item` is a shell, `SELECT read_text('abc')` cannot return a column of that type (`42704`). The error occurs when the first row is delivered, even if the column is null. A query with `LIMIT 0` returns no rows. Passing an untyped literal directly to `show_item` would require input conversion by the shell, which raises `0A000`.

The declarations reserve catalog identities. A shell has no value layout. Its functions depend on the same type OID through completion. `DROP TYPE item` reports `2BP01` while the procedures depend on it. Use `DROP TYPE item CASCADE` to remove the type and those procedures together. The declaration supplies the module in `pg_proc.probin` and the symbol in `pg_proc.prosrc`. `pg_get_functiondef` renders both fields. The default cost for a C function is one unit.

The caller needs schema creation rights and type usage rights. A non-superuser gets `42501`. A missing module reports `58P01` and an unknown symbol in an available module reports `42883`, including with `check_function_bodies` off. If the return type is missing, a C declaration can create the corresponding shell. A type modifier on such a declaration raises `42601`. A failed declaration rolls back the shell.

### Altering routine attributes

`ALTER FUNCTION` and kind-neutral `ALTER ROUTINE` can change volatility, null-input behavior, `SECURITY DEFINER` or `SECURITY INVOKER`, leakproofness, parallel-safety metadata, planner-support metadata, the `COST` and `ROWS` estimates, and routine-local `SET` configuration without changing identity or replacing the compiled body. Once it has found the routine and checked its ownership, it checks the actions as `AlterFunction` does: in written order for repetition and for attributes a procedure cannot have, then `LEAKPROOF`, `COST`, `ROWS` (positive, and only for a set-returning function), `SUPPORT`, `PARALLEL`, and `SET`. `ALTER FUNCTION`, `ALTER PROCEDURE`, and `ALTER ROUTINE` can transfer an exact routine to another existing owner. An explicit signature selects one exact input identity, `()` selects only the zero-input identity, and an omitted signature succeeds only when one visible routine of the requested kind remains unambiguous. Signature types can use implemented `%TYPE` references, and resolution follows `search_path` before checking whether the selected object has the requested kind.

The changed attributes are visible in `pg_proc` and survive catalog reopen. Only the bootstrap superuser may mark a function leakproof or select one of the recognized PostgreSQL planner-support functions; UQA Engine records the corresponding PostgreSQL support OID but does not yet apply every planner consequence of those support callbacks. Missing, ambiguous, wrong-kind, privilege, and configuration failures leave the prior definition intact; function-only attributes applied through `ALTER PROCEDURE` or to a procedure selected by `ALTER ROUTINE` report invalid function definition (`42P13`).

```sql execute
CREATE FUNCTION manual_identity(value INTEGER)
RETURNS INTEGER
LANGUAGE sql
VOLATILE
CALLED ON NULL INPUT
AS 'SELECT $1';

ALTER FUNCTION manual_identity(INTEGER) STABLE STRICT;
SELECT manual_identity(7);
```

### Routine ownership, roles, and EXECUTE

The durable bootstrap role is initially named `uqa`. `CREATE ROLE`, `CREATE USER` and `ALTER ROLE` support the `SUPERUSER`, `INHERIT`, `CREATEROLE`, `CREATEDB`, `LOGIN`, `REPLICATION` and `BYPASSRLS` attributes, connection limits, `PASSWORD` and `VALID UNTIL`. `pg_roles` and `pg_user` mask the password. A role with access to `pg_shadow` can read the stored verifier and expiration timestamp for a login role. A role that owns a routine or appears in its ACL can be dropped after that dependency is removed.

`ALTER DATABASE uqa SET` and `ALTER ROLE … [IN DATABASE uqa] SET` store defaults in `pg_db_role_setting`. A zero database or role OID applies that setting to every database or role, respectively. A new session takes its most specific default for each parameter. A role-in-database setting takes precedence over a role setting, followed by a database setting and then a global setting. Client startup parameters take precedence over all four. `SET ROLE` preserves the current session settings. `RESET` in a session restores its login value, while `ALTER ROLE … RESET` removes the saved value for future sessions.

`password_encryption` selects the verifier format for a newly assigned password and defaults to `scram-sha-256`. `scram_iterations` controls the SCRAM iteration count. `PASSWORD NULL` clears the verifier. Renaming a role clears an MD5 verifier because its digest includes the role name. The embedding host authenticates connections before opening an Engine session.

`DROP ROLE [IF EXISTS] name [, ...]` takes role identifiers, returns no rows and completes with `DROP ROLE`. Deletions participate in transaction and savepoint rollback and survive reopen when committed; validation failure leaves every requested role intact. CREATEROLE authority is checked first (`42501` on denial), then targets are validated in written order. The special specifiers CURRENT_USER, CURRENT_ROLE, SESSION_USER and PUBLIC, including the exact lowercase quoted name `"public"`, report `22023` instead of resolving a session identity. Quoted uppercase names such as `"CURRENT_USER"` and `"PUBLIC"` are ordinary role identifiers. A missing ordinary name reports `42704`; `IF EXISTS` emits a notice and continues, but does not permit special specifiers. An earlier missing-name error or notice retains its position before a later invalid target.

`DROP ROLE` protects the effective current role, the outer role selected by SET ROLE before any SECURITY DEFINER substitution, and the session user. Deleting any of these identities reports `55006`; the effective/outer role uses the current-user diagnostic, and a distinct session user uses the session-user diagnostic. These checks precede target-administration and object-dependency checks after validating CREATEROLE authority. A rename does not release this protection, and reusing the former name does not transfer it to the replacement role.

Multi-target deletion checks CREATEROLE once at command entry. Each target is resolved and authorized, waits for its shared-object lock, then removes memberships where that identity is the role or member before processing the next target. Later target errors therefore follow earlier waits, and earlier membership removals can remove the caller's ADMIN path for a later or repeated target. After this ordered traversal, dependency checks and definition-tuple deletion follow the distinct targets in written order. Any failure rolls back the statement's role and membership effects; transaction and savepoint rollback preserve the same atomic behavior.

```sql execute
CREATE ROLE manual_drop_target;
DROP ROLE manual_drop_target;
```

`ALTER ROLE old_name RENAME TO new_name` changes a role's name; `ALTER USER` and `ALTER GROUP` accept the same rename form. Both arguments are identifiers, including quoted names such as `"CURRENT_USER"`, and are not session-keyword substitutions. The command returns no rows and completes with `ALTER ROLE`. Renaming preserves the role's OID, incarnation, attributes, memberships, owned objects and ACL paths without rewriting dependent catalogs. An MD5 password verifier uses the old role name as its salt, so a rename clears it. Assign a new password before the next password login. Existing sessions and stored SECURITY DEFINER owners retain that identity and display its new name. A new role at the former name acquires none of this authority. Changes participate in transaction and savepoint rollback and survive reopen when committed.

A missing source reports `42704`. The session user and the outer selected user cannot be renamed (`0A000`), including inside SECURITY DEFINER code; a definer's effective owner can otherwise be renamed. Reserved `pg_` names report `42939`, and an already visible destination reports `42710`, before permission checks. Superusers may rename other roles; renaming a non-superuser otherwise requires CREATEROLE and direct or transitive ADMIN authority over that role (`42501` on denial). Role definition changes and deletion follow membership paths regardless of their INHERIT or SET options; the final edge must carry ADMIN authority. Read-only transactions reject the command (`25006`). Competing definition changes retain the original tuple: a committed update or deletion during its wait reports `XX000`, while rollback permits the rename. Concurrent creators or renamers of its destination wait for the reservation; a committed destination reports `23505`, while rollback permits publication.

```sql execute
CREATE ROLE manual_rename_source;
ALTER ROLE manual_rename_source RENAME TO manual_rename_target;
SELECT rolname FROM pg_roles WHERE rolname = 'manual_rename_target';
DROP ROLE manual_rename_target;
```

Role OIDs are assigned when a role is created and retained through attribute changes, renaming, rollback restoration, catalog refresh and reopen. Dropping and recreating a name creates a new role identity. Owner fields in `pg_class`, `pg_namespace`, `pg_proc` and `pg_database`, membership references in `pg_auth_members`, `pg_roles.oid`, `pg_user.usesysid` and `regrole` conversion use the stored identity. Opening an existing database preserves its role OIDs and rejects invalid or duplicate persisted OIDs; the bootstrap identity remains OID 10 even after renaming. Catalog refresh during `REPEATABLE READ` and `SERIALIZABLE` preserves uncommitted role definitions and memberships, including when a direct Rust API read triggers the refresh; savepoint and full rollback restore the corresponding role state. On native SQLite, SQLite Key/Value and redb, independent role creation and attribute changes can commit while another session retains private role changes. Concurrent creators of the same role name wait for the first transaction; its commit produces a unique-constraint error (`23505`) in the waiter, while rollback permits creation. A name already visible before creation still produces `42710`. Name and OID reservations follow transaction and savepoint rollback. Refresh combines the committed and private role records; committing, rolling back or undoing a savepoint retains the other session's committed roles.

A fresh database installs the PostgreSQL 18 predefined roles alongside the bootstrap login. The role identified by the current database's `pg_database.datdba` is the sole implicit member of `pg_database_owner`, which initially owns the `public` schema. Changing the database owner transfers that membership automatically. The three initial memberships of `pg_monitor` in `pg_read_all_settings`, `pg_read_all_stats` and `pg_stat_scan_tables` appear as ordinary grants in `pg_auth_members`. They can be revoked and survive reopening and backup restoration in their committed state.

Membership in `pg_read_all_data` provides `SELECT` on tables, views and sequences. Membership in `pg_write_all_data` provides `INSERT`, `UPDATE` and `DELETE` on tables and views and `UPDATE` on sequences. Both roles provide schema `USAGE`. Row security continues to apply to reads and writes. Membership in `pg_maintain` provides the table's `MAINTAIN` privilege.

Role membership accepts PostgreSQL 18 `GRANT role [, ...] TO role [, ...] [WITH ADMIN {TRUE|FALSE}, INHERIT {TRUE|FALSE}, SET {TRUE|FALSE}] [GRANTED BY role]` and the corresponding full or option-only `REVOKE ... [CASCADE|RESTRICT]`. New edges default `ADMIN` to false and `SET` to true, while `INHERIT` follows the grantee role's `INHERIT` attribute; a re-grant changes only named options. Independent grantors retain independent rows, revoking the last ADMIN path observes dependent grants and `CASCADE`, cycles fail with `0LP01`, role drops remove member edges but reject a surviving grantor dependency, and every mutation is transactional and durable. `CREATE ROLE ... IN ROLE ... ROLE ... ADMIN ...` and legacy `ALTER GROUP ... ADD|DROP USER` use the same graph. `pg_auth_members` exposes PostgreSQL 18's `oid`, `roleid`, `member`, `grantor`, `admin_option`, `inherit_option`, and `set_option` columns. `pg_has_role` implements PostgreSQL's six current-user or explicit-user name/OID overloads: `MEMBER` checks direct or transitive membership, `USAGE` follows `INHERIT`-enabled paths, `SET` follows `SET`-enabled paths, comma-separated checks use OR semantics, and either `WITH ADMIN OPTION` or `WITH GRANT OPTION` tests ADMIN privilege.

PostgreSQL checks the acting user's ADMIN authority through direct and transitive membership. Recording a grant also requires a grantor whose privileges the acting user can exercise. A user who can switch to an ADMIN holder with `SET ROLE` can issue the grant after switching. Only a superuser may change membership of a superuser role. Without `GRANTED BY`, a superuser records the bootstrap role (initially `uqa`) as grantor, while another user records its nearest inherited ADMIN holder. An explicit grantor requires the current user to inherit that grantor's privileges; a GRANT additionally requires the grantor's own direct ADMIN option unless it is the bootstrap role. ADMIN grants cannot depend on the authority being granted back: all recipients in the statement are checked together, and the grantor must retain an independent ADMIN source.

```sql
GRANT reporting TO analyst WITH ADMIN FALSE, INHERIT TRUE, SET TRUE;
REVOKE SET OPTION FOR reporting FROM analyst;
```

A `CREATEROLE` user receives an ADMIN, non-inheritable, non-settable membership in each role it creates and can administer that role, but it may create or alter `CREATEDB`, `REPLICATION`, `BYPASSRLS`, `CREATEROLE`, or `SUPERUSER` attributes only when its own current role holds the corresponding authority. `SUPERUSER` changes remain superuser-only.

New routines are owned by `current_user` and grant `EXECUTE` to `PUBLIC` by default. `GRANT` and `REVOKE` accept `EXECUTE` or `ALL [PRIVILEGES]`, exact function, procedure, or routine signatures, `PUBLIC`, `CURRENT_USER`, `SESSION_USER`, grant-option changes, `GRANTED BY`, and `CASCADE` or `RESTRICT`. Owners, superusers, and roles with a direct or inherited grant-option path may alter ACLs; each grantee and grantor path remains independent in `pg_proc.proacl`, while `GRANTED BY` currently accepts only the effective current user. A grant attempted with EXECUTE but without grant option emits PostgreSQL's warning and changes nothing; without either authority it fails with `42501`. `RESTRICT` rejects dependent grants with `2BP01`, and `CASCADE` recursively removes paths that no longer have a rooted grant option while preserving paths with independent authority. Grant option to `PUBLIC` is rejected with `0LP01`; a strict call simplified to a constant NULL during planning is removed before EXECUTE checks, while surviving calls retain their execution authority checks. `CREATE OR REPLACE` preserves the existing owner and ACL, and ownership transfer rewrites owner-issued grantor paths to the new owner.

`GRANT` and `REVOKE` also select existing catalog routines with `ON ALL FUNCTIONS | PROCEDURES | ROUTINES IN SCHEMA schema [, ...]`. FUNCTIONS selects ordinary functions, aggregates and window functions; PROCEDURES selects procedures; ROUTINES selects every kind. Schema names are checked in written order, including USAGE, before recipients and privilege names; objects follow catalog OID order within each schema. Repeated schemas retain repeated warnings. All selected ACL changes publish together, participate in transaction and savepoint rollback, and survive durable reopen. The selection does not establish defaults for routines created later.

Builtin functions exposed in `pg_proc` have the bootstrap owner and their own mutable EXECUTE ACLs. Explicit signatures and `ALL FUNCTIONS IN SCHEMA pg_catalog` select the same immutable routine OIDs. `pg_proc.proacl`, `has_function_privilege` and role dependencies read that ACL; a same-named user function retains its independent authority. Grant options, inheritance, rollback and durable reopen use the same rules as user routines.

A builtin call that constant planning evaluates must have EXECUTE privilege. A strict call simplified to NULL and an unreachable CASE or COALESCE branch require no call permission. Surviving calls require permission when the executable initializes, even if its input is empty or LIMIT is zero; the check precedes argument side effects. INSERT, UPDATE, DELETE, MERGE and EXPLAIN follow the same rule before statement triggers or data-modifying CTE effects. Referenced VIRTUAL generation expressions are initialized, while STORED generation remains a row-time operation. A PREPARE definition does not invoke its body. Once a generic executable has folded a builtin call to a constant, a later ACL change does not turn that constant back into a call; remaining calls use current privileges, including changes committed by another session. Discarding an unused derived output preserves the SELECT authority required by its original column references.

Routine ownership and EXECUTE privileges follow transitive membership edges whose `INHERIT` option is true. An inherited owner may alter, replace, grant on, or drop the routine and retains the owner's implicit grant options. EXECUTE itself follows the owner's revocable ACL entry; a `SET`-only member must first assume the owner role. An actual ownership transfer additionally requires the current user to be able to `SET ROLE` to the new owner and requires the new owner to have `CREATE` on the routine's schema; superusers bypass these checks. An unchanged routine owner skips ownership, SET and schema CREATE checks, while ordinary namespace USAGE lookup still applies. Every explicit DROP target is ownership-checked before dependency expansion, so unauthorized multi-target replacement or removal cannot mutate the routine graph.

`has_function_privilege([user,] function, privilege)` accepts an optional role name (`name`) or OID, a function/procedure signature (`text`, such as `app.calculate(integer)`) or OID, and a privilege string. Omitting the user checks `current_user`; the six overloads return `boolean`. `EXECUTE` and `EXECUTE WITH GRANT OPTION` are case-insensitive, and a comma-separated list succeeds when any requested privilege is present. Text signatures resolve through the invoking user's namespace permissions and search path; an OID lookup does not require schema USAGE. The inquiry reads catalog permissions without invoking the routine or changing state.

Any NULL argument produces NULL. A missing named role reports `42704`; lowercase `public` means PUBLIC, and an unknown role OID still receives PUBLIC privileges. Invalid signature syntax reports `22P02`, an unknown argument type reports `42704`, and an unknown named routine reports `42883` before privilege-string validation. Invalid privileges report `22023`. A missing routine OID produces NULL for an ordinary subject and true for a superuser; a numeric text signature with a missing nonzero OID instead reports `XX000` for an ordinary subject. Superusers bypass ACL checks after name and privilege validation. Owners retain grant options even after revoking their own EXECUTE; calls and `pg_proc.proacl` reflect the revocation, including after reopen.

```sql execute
SELECT has_function_privilege('pg_catalog.abs(integer)', 'EXECUTE') AS allowed;
```

`SECURITY INVOKER` runs with the caller's `current_user`; `SECURITY DEFINER` temporarily uses the routine owner while `session_user` remains unchanged. Routine `SET` and `SET ... FROM CURRENT` configure values for the call; routine `RESET` and `RESET ALL` remove those configuration entries. A configured parameter restores its caller value on successful return unless an ordinary `SET` or `RESET` in the body overrides it. An ordinary assignment also supersedes enclosing routine configuration for that parameter. `SET LOCAL` on a configured parameter restores at the corresponding function exit; `SET LOCAL` on an unconfigured parameter lasts until transaction end. Errors restore the preceding values and their pending LOCAL restoration, and definition-time configuration validation preserves that restoration state. Authorization restoration retains the original role identity even when another session deletes and recreates its name. Function and procedure creation enforces schema `CREATE`. Calls and ALTER, DROP, GRANT, and REVOKE routine-target lookup enforce schema `USAGE` for the effective role: qualified inaccessible schemas fail with `42501` before routine existence or `EXECUTE` is considered, unqualified lookup skips inaccessible search-path entries, inherited grants apply, and revocation invalidates a prepared statement before its next execution. Ordinary relation lookup follows the same namespace rule. Views, materialized views, stored generated expressions, SQL-standard routine query bodies, and declared cursors retain exact identities bound by an authorized creator and therefore do not repeat the original schema-name access check; string-literal SQL and PL/pgSQL bodies resolve names under the active invoker or definer identity. Ordinary tables, regular views, materialized views, and foreign tables persist their creating role and enforce their implemented owner, ACL, catalog, and durable lifecycle. Remaining object schema `USAGE`, database `CONNECT` enforcement at the embedding connection boundary, remaining relation-owner enforcement, row-level-security consequences, extension languages, and the remaining PostgreSQL object privilege model remain compatibility bugs. Database and schema ACLs and their six privilege-inquiry overloads are described in [Data Definition Language](02-ddl.md#database-privileges) and [Schemas](02-ddl.md#schemas).

Foreign tables also persist their creating role and relation and column ACLs as one authorization state, enforce inherited owner or containing-schema-owner lifecycle authority, validate owner transfers and rewrite owner-rooted grants before publication, block removal of dependent owners, grantors, or grantees, and restore authorization through transaction and savepoint rollback, cross-engine catalog refresh, explicit migration, and reopen. Direct and nested scans use the active invoker or stored view security subject for exact table or column `SELECT` checks.

## Volatility and mutation

Declare `IMMUTABLE`, `STABLE`, or `VOLATILE` accurately. A SQL or runtime callback that changes database or session state must be volatile. An immutable function must depend only on its arguments and may be duplicated, reordered, or eliminated by safe optimizer rewrites.

## Routine lifecycle

```sql
DROP FUNCTION add_tax(NUMERIC, NUMERIC);
DROP PROCEDURE record_message(TEXT);
```

Signatures disambiguate overloads. `DROP FUNCTION` uses RESTRICT behavior: an unrelated overload may be dropped, but an exact user-function signature referenced by a stored scalar expression, table-function source, `ROWS FROM` member, nested query, ordinary- or foreign-table column default, column- or table-level CHECK constraint, generated column, trigger execution target or `WHEN` condition, SQL-standard routine query or mutation-command body, or parameter default is retained and reports `2BP01` with its dependents. Column defaults, CHECK constraints, and trigger `WHEN` conditions bind exact routine calls whenever their owning schema state is published. SQL-standard query bodies and `INSERT`, `UPDATE`, `DELETE`, and `MERGE` bodies bind exact routine calls and canonical relation references when the routine is created, while parameter defaults bind exact routine identities for every supported routine body form and use the creation-time search path. String-literal SQL and PL/pgSQL bodies retain PostgreSQL's dynamic dependency behavior, but their parameter defaults remain creation-bound. Multi-target drops preflight the whole set, so an internal dependency is satisfied when both routines are explicit targets, and replacing a default, CHECK constraint, trigger, view, or routine atomically replaces the prior dependency set.

For the implemented CASCADE graph, `DROP FUNCTION signature CASCADE` removes the exact routine, dependent ordinary- and foreign-table column defaults and CHECK constraints, triggers whose execution target or `WHEN` condition binds it, generated columns and stored views bound to it, transitive stored views, and transitive functions or procedures whose SQL-standard query bodies, supported mutation-command bodies, or parameter defaults bind the target while retaining unrelated overloads and objects. A default or CHECK cascade retains its column and table, a generated-column cascade retains its ordinary or foreign table, and a trigger-condition cascade retains the relation and unrelated trigger execution function. A single dependent emits PostgreSQL's relation-kind-aware `drop cascades to ...` notice and multiple dependents emit the object-count notice. Rename rewrites the same exact bindings without retargeting them if the old name is recreated, wrong-kind, missing, and RESTRICT failures are atomic, initial-open migration binds legacy ordinary- and foreign-table schema and trigger-condition expressions transactionally while ordinary reloads only validate them, and committed dependency bindings survive reopen. The complete PostgreSQL dependency catalog, additional dependency-object kinds, exact deletion order, and complete diagnostic details remain required implementation work.

Relation and sequence deletion follows [stored relation and routine dependencies](02-ddl.md#stored-relation-and-routine-dependencies), including function/view cycles, indirect domain and generated-column dependencies, and creation-bound `regclass` constants and parameter defaults. [Domain deletion](02-ddl.md#domain-declarations-and-deletion) also follows direct column references in SQL-standard query and mutation-command bodies, preserving routines that use only unrelated columns.

[Column renames](02-ddl.md#alter-table) rewrite and recompile SQL-standard query and mutation-command bodies against the same column identity. Stored projections retain their output names, unrelated routine parameters and CTE bindings retain their names, and later reuse of the old column name does not redirect the routine.

[Column deletion](02-ddl.md#alter-table) rejects stored routine dependents with RESTRICT and removes their transitive dependency closure with CASCADE, preserving routines that use only unrelated columns. Retained MERGE routines skip a deleted write-only destination without evaluating its value expression, yet keep the expression's stored routine and sequence dependencies and the domain identities used by non-DEFAULT assignment coercions. The destination retains its original column identity across old-name reuse; restored catalogs validate the complete stored expressions separately from the executable writes.

SQL-standard table sources retain their creation-time input columns and positional aliases through column additions, deletion of unread columns, and old-name reuse, including nested join aliases and expanded projections. Column and generated-column cascades adjust surviving source aliases before the rewritten definitions are published; sequence regclass constants retain their original object through rename and schema refresh. Initial open migrates legacy source metadata and schema constants transactionally, and later reload validates the persisted definitions. Parameter lookup preserves wildcard and expression positions until their stored bindings are recorded; later executable expansion uses those bound sources. Catalog body output retains required conversions without adding casts around parameters that already have the selected argument type.

Durable SQL and PL/pgSQL routine definitions are restored with the catalog. A body given as a string is restored as text and compiled by each session when it first calls the routine, as each PostgreSQL backend compiles a function at its first call, so a body that no longer compiles, such as one whose `%TYPE` names a dropped table, does not keep the database from opening and reports its error when the routine is called. Restoration installs routine definitions before rebinding stored views and compiles routine bodies after every row-producing relation is present, so a stored view may call a routine while another SQL-standard routine reads that view. Restoration retains logical query plans without evaluating constants or requesting execution statistics. Routine invocation performs optimization against the current execution context, so a body such as `SELECT 1 / 0` can be stored and reports its planning error when invoked. Rust, Python, Node.js, and browser WASM runtime callbacks are not durable and must be registered after process start.

## Cancellation and failure

Cancellation is session-local and cooperative, and a statement timeout cancels through the same path. Routine errors propagate through SQL. An exception handler can catch implemented SQL-state categories inside PL/pgSQL; unhandled errors abort the current statement and should lead the caller to roll back an explicit transaction when its invariant is no longer satisfiable.
