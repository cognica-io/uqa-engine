# State and Transactions

`Engine` coordinates six ownership domains. Correct session isolation and publication depend on keeping mutable state in its designated domain.

## Ownership domains

| Domain | Owns | Sharing rule |
| --- | --- | --- |
| `StorageContext` | Session-bound table handles, catalog and backend facades, provider factory | Rebuilt per logical session; provider is a shared factory |
| `DurableCatalogState` | Graph, model, scoring, view, schema, sequence, analyzer, FDW, index, and SQL-routine caches | Private per session and synchronized by epochs |
| `SessionContext` | Search path, variables, PRNG, sequence `currval`, prepared plans, statement cache, and transaction stack | Never shared between sessions |
| `RuntimeExtensions` | Runtime callbacks and in-memory FDW rows | Deliberately shared by derived sessions |
| `EpochCoordinator` | Published and observed generations, dirty bits, and refresh serialization | Published counters shared; observations local |
| `QueryRuntime` | Statement gate, cancellation, notices, and routine-depth policy | Private per session |

The detailed normative record is [Engine state ownership](../../design/engine-state-ownership.md).

## Execution capabilities

The composition facade constructs narrow capabilities over these owners. `CatalogReadView` owns an immutable `Arc` snapshot of statement-visible table definitions and durable registries; `RelationNameResolution` owns the matching search path and temporary namespace; `SessionExecutionView` exposes users, variables, and transaction-visible identity; `QueryRuntimeView` exposes cancellation, `work_mem`, callbacks, and diagnostics; and `MutationCoordinator` owns schema transitions, catalog publication, and the command mutation-overlay lifetime. None can dereference or otherwise recover the enclosing `Engine`.

When SQL analysis opens another reader on the same [catalog revision](../../../crates/uqa-engine/src/capabilities/catalog_reads.rs), it can share the [immutable table definitions](../../../crates/uqa-execution/src/catalog/production/root.rs) without walking the table registry. Each reader reserves the full footprint of the names, membership nodes and snapshot header against its own memory limit. Closing the reader releases that reservation. A new reader builds its own derived descriptors and attaches the current session's storage and sequence handles. A private graph overlay stays with its live reader. A different definition revision or temporary namespace requires a fresh selection.

The first lookup of incoming foreign keys builds an [index of referring tables](../../../crates/uqa-execution/src/catalog/foreign_keys.rs) for that definition generation. It resolves each stored constraint against the same set of relations. Subsequent lookups use the identity of the referenced table and visit only its enforced references. Readers that retain an earlier generation keep its original constraints.

The native `UnifiedPlanExecutor` borrows statement capabilities and captures query or mutation inputs at each branch's state boundary while retaining one exhaustive top-level plan match. `CTEScope` captures one catalog and name-resolution snapshot and passes it through binding, filter pushdown, virtual and local scans, evaluation, and physical construction. Static catalog builders and pure query leaves therefore cannot access transaction mutation, locks, storage publication, or unrelated registries. SQL `CREATE SCHEMA` and the public schema facade share the same `MutationCoordinator` implementation, including persistence-before-publication and rollback behavior. Every DML entry chooses an implicit transaction only when no explicit transaction exists, and a scoped overlay makes staged insert, rewrite, delete, conflict, rule, trigger, referential, and partition effects visible to the rest of that command; dropping the scope always removes the overlay. The transaction stack, savepoint lifecycle, row-lock manager, and committed-change observation remain the transaction-and-concurrency owners described below.

Session portal dependency discovery is owned by SQL [`binding/portals/dependencies.rs`](../../../crates/uqa-sql/src/binding/portals/dependencies.rs), which recursively expands CTE, view, routine, hierarchy, and table-function dependencies before a portal is sealed. Rule and trigger definition validation are separate owners under [SQL event definitions](../../../crates/uqa-sql/src/catalog/events/definition), while [native event publication](../../../crates/uqa-execution/src/schema/events.rs) schedules persistence and registry updates. [Engine event state tests](../../../crates/uqa-engine/src/tests/catalog/events.rs) verify the actual registry guards, pending triggers, rollback, and reopen behavior.

## Session derivation

```mermaid
flowchart TD
    A[PersistentStorageProvider] --> B[Parent session handles]
    A --> C[Child session handles]
    B --> D[Parent SessionContext]
    C --> E[Fresh child SessionContext]
    F[Shared runtime extensions] --> D
    F --> E
    G[Shared published epochs] --> D
    G --> E
    H[Private durable caches] --> D
    I[Private refreshed caches] --> E
```

`new_session` asks the provider for catalog and data handles bound to a new transaction context. SQLite binds another managed connection; redb binds independent read or write transaction state over the shared database. The child creates fresh session and query runtime state, shares runtime extensions and published epoch counters, and restores its own durable caches.

## Statement boundary

The re-entrant statement gate serializes unsafe mutation within one logical session and protects multi-registry snapshots. Public operations that access transactional state enter this boundary unless their implementation documents a safe exception.

Public methods do not return lock guards. Storage I/O occurs while building candidate state, and the in-memory registry is updated only after persistence succeeds.

## Transaction lifecycle

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Active: BEGIN
    Active --> Active: statement succeeds
    Active --> Active: SAVEPOINT or ROLLBACK TO
    Active --> Committing: COMMIT
    Committing --> Idle: provider commit and publication
    Active --> RollingBack: ROLLBACK or statement policy
    RollingBack --> Idle: provider rollback and state restore
```

An implicit statement transaction performs the same candidate, persistence, and publication ordering within one statement. An explicit transaction retains staged state across statements until commit or rollback.

For persistent tables, sessions reserve generated physical row identities before mutation staging exposes them to triggers, command overlays, or RETURNING. Session-local watermarks select candidates; transaction-owned reservation locks prevent another session or process from reserving the same identity. These reservations use a separate key namespace from tuple locks and SQL constraint keys to preserve their acquisition order. Allocation skips reserved candidates without waiting and checks occupied identities after acquiring the reservation, including commits newer than a pinned statement snapshot. The reservation survives backend writer promotion and follows ordinary transaction and savepoint lock cleanup. A supplied identity advances only the session-local watermark; the batch that stages its row observes the identity durably before the row is published, and the observation survives the row's rollback. The allocation loop belongs to mutation execution; Engine supplies watermark, lock, and retained committed-reader adapters.

A row write takes the tuple lock of its row and then refreshes its storage target, because the lock may have waited for a writer that has since committed. A newly inserted row of a versioned transaction takes no tuple lock (`with_inserted_row_write_transaction`). No other transaction can address its identity before this one commits: a supplied identity is a unique key whose value the transaction has reserved, a generated one was reserved for the row, and the row stays private until the commit. PostgreSQL likewise locks no tuple it inserts, and a session does not wait for a row it cannot see: a child row that references an uncommitted parent is rejected at once. The write is still refreshed, since it may meet the revision a deleted row left, unless the identity was never used. An insert that may replace a row, which a typed `add_document` and an INSERT that resolves conflicts are, locks the identity it names as before.

`Engine::transaction` gives one scoped owner the frame depth it opened. The owner commits on success, rolls back returned errors and panics, and performs a final rollback if it is dropped before either transition completes. `sql_batch` uses the same owner and commits its complete statement list or rolls the list back.

An implicit SQL statement or outer SQL batch defers its [data snapshot](../../../crates/uqa-engine/src/transactions/snapshots.rs) until a private write, a sequence change, a nested transaction, a savepoint or a committed memory capture needs the original state. Before that point, generated and supplied document identifiers for memory and temporary tables advance a private counter for each affected table. Capturing the original state precedes publishing those counters. If the transaction ends before capture, commit publishes the counters and rollback discards them. Direct transaction callbacks take the snapshot at entry because they can change state outside SQL execution.

Transaction coordination is decomposed under [`transactions/`](../../../crates/uqa-engine/src/transactions) into explicit control, implicit callbacks, savepoints, snapshots, backend transitions, publication, cleanup, characteristics, deferred checks, and row-lock session integration. Lock ownership is decomposed under execution's [`row_locks/`](../../../crates/uqa-execution/src/row_locks) into identities, grants, relation locks, waits and deadlocks, release cleanup, change observation and publication, registry sharing, and the durable cross-process adapter. The roots define the lifecycle and shared types; no child or root reaches the 1,000-line ceiling or hides descendant structural warnings.

## Snapshot and restore

Transactional session fields live behind one `SessionContext.state` lock, so a snapshot cannot combine an old search path with a new prepared cache, PRNG state, or sequence map.

Memory transaction snapshot order is statement gate, table registry and per-table state, durable registries in the coordinator-declared order, then in-memory FDW rows. Restore uses the same durable-registry order through the matching `DurableCatalogState` method. Adding a registry requires updating both directions and the coordinator's lock-order contract.

Runtime extension registrations are outside SQL catalog rollback by design. In-memory FDW row data is the exception with an explicit transaction snapshot because rows are mutable query-visible data.

### Database event triggers

A query of `pg_event_trigger` reads the physical catalog rows visible to its statement. In a fixed-snapshot transaction, those rows include committed versions visible at the transaction snapshot and the transaction’s own visible writes. A cursor keeps the rows visible at declaration. Rolling back to a savepoint discards the subsequent private versions for the next query.

Creation assigns an OID and writes a physical tuple. Alteration and renaming replace that tuple and preserve the OID. A fixed snapshot can therefore show two rows with the same name after a concurrent rename frees it for reuse, or two versions of one OID after successive alterations by different sessions. DDL resolves the current definition by its unique name and uses its current firing mode. The handler remains bound by OID across a rename.

For a DDL event, the executor takes the sequence of matching handler OIDs in trigger-name order at the start of that event. It applies each function to the transaction state produced by its predecessor. Induction on the sequence gives the specified firing order, with each handler seeing the preceding handlers’ effects. An empty sequence returns the incoming state. For a supported command, the start sequence, command body and end sequence compose in that order. A handler error aborts the statement through the transaction boundary. This preserves both the ordinary command result when no handler fires and the rollback of transactional effects when one fails.

Persistent backups capture the name index, current tuple pointers and physical definitions at one committed snapshot. Incremental backups carry the insertions, replacements and deletions since the parent snapshot. Restore checks that each name and current pointer identify the same physical row. A memory backup restores the definition registry from its catalog segment, which may be shared with the parent backup. Both restore paths validate the owner identity and handler signature before the triggers can fire.

The database catalog stores `dathasloginevt` with its owner and ACL. Creating or enabling a login handler sets the flag. After the last handler is disabled or dropped, an eligible login clears it if it obtains the database lock and confirms that no enabled login handler remains. An existing SQL snapshot observes this clear only on the database tuple it selected. A later replacement of that tuple, including a `GRANT` with an unchanged ACL, has its own flag. Full and incremental restores retain the captured flag and definitions. Restoring the database does not itself fire login handlers.

## Savepoints

A savepoint captures provider and transaction-owned in-memory state at an inner boundary. `ROLLBACK TO` restores that state while preserving the outer transaction. `RELEASE` discards the marker. Every new mutable subsystem participating in SQL must define how it snapshots or stages across savepoints. The row changes of a frame only grow between a savepoint and its release, so a savepoint records their length and `ROLLBACK TO` truncates them instead of copying them; the frame's index of changed rows for fixed-snapshot reads follows the same boundaries through the savepoints of its own record set, as [storage](03-storage.md) describes.

## Epoch coordination

Each epoch channel keeps its published generation, local observation, dirty flag, and refresh mutex together. Sibling sessions share published counters but not their local observations. `share_published_from` resets child observations before first synchronization.

A backend committed-change version detects commits made outside the in-process session family. Before using a private durable cache, a session compares versions and refreshes under the channel mutex when required.

Epochs are invalidation signals, not data. A refresh still reads and validates authoritative provider state. A change confined to physical tuple metadata advances the observed storage view without rescanning table revisions when the committed catalog, private changes and published epochs still match. A logical change from another session requires a fresh check.

The statistics coordinator keeps the most recent receipt for automatic analysis of one table. The transaction publishes that receipt and its epochs before admitting readers of the new commit. The reader must verify that the receipt accounts for the entire logical change between its previous view and its current pin. It then loads the affected table's statistics from that pin. Readers share decoded values by table identity and receipt. A change in relation size invalidates dependent plans. The table declarations stay valid because the engine reads the measurements for `pg_class` separately. The normal catalog refresh handles private writes, changes to definitions, extended statistics and gaps in the commit history.

While a SQL transaction still has no private data snapshot, a successful command refresh advances its rollback point to the committed catalog it just observed. It discards the saved plans from the previous view. A later failure keeps the refreshed definitions when the transaction is still clean. Once the transaction has captured its original data, the rollback point stays fixed.

[Rollback](../../../crates/uqa-engine/src/transactions/rollback.rs) decides how to restore the catalog before the backend discards its write history. The engine selects temporary tables for undo by seeking the ordered ranges of the session’s temporary namespaces. A transaction or savepoint can keep its persistent tables and value indexes when the active backend transaction reports no writes, the session has no dirty epochs and both the observed record view and the definition revision still match the original committed state. Session settings, temporary data, foreign memory tables and nontransactional sequence effects retain their own undo rules. The session still rejects statements in an aborted block with `25P02`. If the failure already ended the backend transaction and restored its data, closing the block releases the remaining frame resources without repeating data recovery.

Writes, changed views, missing evidence and incomplete recovery require [catalog restoration](../../../crates/uqa-engine/src/open/catalog_sync.rs). The engine reads tables and registries from the same snapshot, using the remaining transaction or pinning a read transaction for recovery. Only complete restoration publishes the cache revisions, read view, data epoch and commit version. Keeping an unchanged catalog never advances these observations. The next statement therefore detects commits by other sessions in either case.

A refresh keeps the caches when the read view is the one they reflect. When only the transaction's own writes changed the view, a catalog with cache revisions ignores their private generations. A catalog without them keeps its caches unless the transaction changed definitions. The session can adopt its own data-only commit when it is the only commit since the recorded view. Cache revisions show whether definitions changed. For the SQLite Key/Value and redb providers the session's dirty state supplies this information.

## Cache publication rules

- Persist and validate a candidate before inserting it into a published registry.
- Advance the relevant generation only after successful commit.
- On rollback, restore local registries and mark or synchronize affected caches.
- Never clear an error by returning an empty cache result.
- Statement and prepared-plan caches must include every schema, routine, analyzer, index, model, and parameter dependency that can change execution.

## Locking rules

Cross-process row entries compare an exact leased relation generation and the full document ID; key reservations retain their complete supplied 32-byte identity in a separate namespace. Hashes choose table probe positions only. Wait records carry the same full identity, and release retains individual acquisition/savepoint ownership. Native identity pins grow with relations rather than rows; key reservations add no per-key registry entry. Coordinator open validates both shared metadata formats before admitting operations. Temporary dependency admission uses an independent byte from the relation registry attachment. See the [identity preservation argument](../../design/exact-row-reservations.md).

Avoid holding a registry lock across provider I/O, callback execution, or another subsystem's unbounded work. Prepare data outside the lock, acquire locks in the documented canonical order, publish quickly, and release before calling external code.

One logical operation that needs several registries should use the domain snapshot or publication method rather than acquiring individual locks in an ad hoc order.

The lock manager separates stable identities, in-process grants, relation locks, wait-graph and deadlock traversal, committed row-change publication, shared manager registration, and the durable cross-process adapter. Scoped snapshot, publication, wait-advertisement, row-observation, statement, and transaction owners release their claims on every ordinary return and on drop; timeout and cancellation paths remove the same wait edges before they return an error. The cross-process adapter publishes the holder attributions that other processes' deadlock traversal reads only when a local session advertises a wait, because a wait-for cycle closes only when its last member starts waiting; claims therefore write no attribution, and a release clears the published attributions under one slot lock before it unlocks its bytes in ascending order.

## Cancellation and notices

Cancellation tokens and SQL notices belong to `QueryRuntime`, so one session does not cancel or drain another session's work. Cancellation is cooperative and is checked at execution boundaries. Resetting the token is explicit before later work proceeds.

A notice is a [`uqa_sql::SQLNotice`](../../../crates/uqa-sql/src/notice.rs) with PostgreSQL's level, SQLSTATE, message, detail and hint. The code that reports one names its SQLSTATE where PostgreSQL's `ereport` names one, and otherwise takes the level's default, `00000` or `01000` for a warning. The PostgreSQL server and `usql` render the fields separately, as they do for a `SQLError::Diagnostic`.

## Adding mutable state

Every new mutable field must answer:

1. Which of the six domains owns it?
2. Is it session-local, shared runtime state, or durable cached state?
3. How is it created for `new_session`?
4. How does it behave in implicit transactions, explicit transactions, and savepoints?
5. What is the persistence-before-publication order?
6. Which epoch invalidates it, including external commits?
7. Which lock order and statement gate protect it?
8. Which failure, rollback, reopen, and concurrency tests prove the contract?
