# PG18 differential probes

`role_settings_catalog_oracle.input.json` covers scoped login defaults, role credentials, permissions, catalog descriptors and transactional role changes. From this directory, set `PG_COMPLETION_CONNECTION` to a libpq connection string for a fresh PostgreSQL 18.4 database named `uqa`. All four embedded backends replay the expected transcript.

```sh
export PG_COMPLETION_CONNECTION='dbname=uqa user=postgres'
python3 capture_command_completion_oracle.py --case-ids --rows --details --notices < role_settings_catalog_oracle.input.json > role_settings_catalog_oracle.expected.json
```

The shared description reference uses a fresh PostgreSQL 18.4 cluster initialized with `initdb -U uqa --no-locale -E UTF8`. Connect to its `postgres` database as `uqa` so catalog ACLs include the same bootstrap owner as the embedded engine. The example uses a cluster started with the Unix socket directory `/tmp/uqa-pg18-reference` and port `55432`. Use the socket directory and port passed to your server at startup. The transcript covers database templates, tablespace identities, role ownership and removal, and missing-object diagnostics.

```sh
capture_reference() (
    set -eu
    fixture=$1
    shift
    output=$(mktemp "./$fixture.expected.json.XXXXXX")
    trap 'rm -f "$output"' EXIT
    python3 capture_command_completion_oracle.py --case-ids --rows --details --notices "$@" < "$fixture.input.json" > "$output"
    mv "$output" "$fixture.expected.json"
)

PG_COMPLETION_CONNECTION='host=/tmp/uqa-pg18-reference port=55432 dbname=postgres user=uqa' capture_reference shared_description_oracle --context
```

The publication transcripts cover catalog rows and functions, ownership, option and member diagnostics, inheritance, partition routing, row filters and replica identity. Use a disposable PostgreSQL 18.4 cluster with `wal_level=logical`, bootstrap superuser `uqa` and an empty database named `uqa`. These tests create roles, including a temporary superuser, and exercise database grants. Run each input in a new session. The inputs roll back or remove their objects so the full set can run repeatedly in the same database.

From this directory, define `capture_reference` as above and set the connection to the disposable cluster. The example uses its default local socket and port.

```sh
(
    set -eu
    export PG_COMPLETION_CONNECTION='dbname=uqa user=uqa'
    for input in publication*.input.json
    do
        capture_reference "${input%.input.json}"
    done
)
```

Compare the command tags, column names and type OIDs, rows, diagnostics and notices. The server build description appears in both `postgresql_version` and the initial `version` result and can differ between PostgreSQL 18.4 builds.

Run every input that creates or drops replication origins, including all `replication_origin*.input.json` files, only on a dedicated, disposable PostgreSQL 18.4 cluster. A new database on a shared cluster is unsafe. Origin names and progress are shared across databases. The collector continues after expected errors, so a failed creation followed by a drop can remove a pre-existing origin and its progress.

Initialize the cluster with bootstrap superuser `uqa`, `wal_level=logical` and an empty database named `uqa`. Keep other clients disconnected. Before each capture, verify that `SELECT * FROM pg_catalog.pg_replication_origin` returns no rows. If it returns any rows, stop and start with a fresh disposable cluster. Use a separate session for each input and the `capture_reference` helper above with the connection set to that cluster.

The subscription relation probes use the same disposable cluster. The subscriber connects to `uqa_remote` over the server's default local socket as `uqa`. Allow this connection and point the client tools at the same cluster. Create the publisher once on the fresh cluster.

```sh
psql -X -v ON_ERROR_STOP=1 -U uqa -d postgres -c 'CREATE DATABASE uqa_remote'
psql -X -v ON_ERROR_STOP=1 -U uqa -d uqa_remote <<'SQL'
CREATE SCHEMA transfer;
CREATE TABLE transfer.prices (id integer PRIMARY KEY, total integer);
CREATE TABLE transfer.orders (id integer PRIMARY KEY, price integer);
CREATE TABLE transfer.orders_archive (id integer PRIMARY KEY, price integer);
CREATE TABLE transfer.missing (id integer);
CREATE PUBLICATION sales FOR TABLE transfer.prices, transfer.orders;
CREATE PUBLICATION archive FOR TABLE transfer.orders, transfer.orders_archive;
CREATE PUBLICATION absent FOR TABLE transfer.missing;
CREATE PUBLICATION nothing_yet;
SQL
```

Before each capture of `subscription_relation_refresh`, create the logical slot on the publisher. The subscription uses `create_slot = false` and its `DROP SUBSCRIPTION` at q19 removes the slot. Run the following block for each capture using the `capture_reference` helper above.

```sh
(
    set -eu
    export PG_COMPLETION_CONNECTION='dbname=uqa user=uqa'
    psql -X -v ON_ERROR_STOP=1 -U uqa -d uqa_remote -c "SELECT * FROM pg_create_logical_replication_slot('uqa_sub_observe', 'pgoutput')"
    capture_reference subscription_relation_refresh
)
```

The security label references use fresh PostgreSQL 18.4 databases. Capture the catalog transcript in a session with no label provider. For the registered-provider transcript, build PostgreSQL's `src/test/modules/dummy_seclabel` and load `dummy_seclabel` in the capture session using `session_preload_libraries`. The fixture exercises table, column and role labels through ownership changes, renames, rollback and deletion.

```sh
capture_reference security_label_catalog_oracle
PGOPTIONS='-c session_preload_libraries=dummy_seclabel' capture_reference registered_security_label_oracle
```

`sequence_catalog_oracle.input.json` covers PostgreSQL 18.4 sequence definitions, type and attribute identities, catalog privileges, allocation, transactional DDL and temporary and identity sequences. The AGE fixture covers graph and label allocators and requires Apache AGE 1.8.0. Point `PG_COMPLETION_CONNECTION` at a fresh database for each capture. The sequence integration tests replay both transcripts on all four embedded backends.

```sh
python3 capture_command_completion_oracle.py --case-ids --rows --details < sequence_catalog_oracle.input.json > sequence_catalog_oracle.expected.json
python3 capture_command_completion_oracle.py --case-ids --rows --details < age_sequence_catalog_oracle.input.json > age_sequence_catalog_oracle.expected.json
```

`union_output_demand_oracle.input.json` contains 56 observations for unused UNION ALL and derived outputs, conditional and unconditional members, LIMIT/OFFSET/WITH boundaries, type coercion, positional aliases, DISTINCT, ordering, aggregate cardinality, SRFs and sequence effects. For a disposable PostgreSQL 18.4 Docker database, the following command records the fixture and collector hashes with the reference rows. The `queries::projection_demand` integration submodule replays them on four providers.

```sh
python3 capture_command_completion_oracle.py --case-ids --rows --details --provenance 'PostgreSQL 18.4 disposable Docker database' < union_output_demand_oracle.input.json > union_output_demand_oracle.expected.json
```

The [official upstream regression harness](upstream/README.md) separately imports all 354 PostgreSQL 18.4 core and isolation tests, preserves their original scripts and expected files, validates the PostgreSQL reference with the official drivers, and accounts for every UQA test in a complete burn-down ledger.

`run_diff.py` validates `manifest.json`, executes every probe in `probes.sql` against a real PostgreSQL 18 instance and against the `usql` release binary, then reports divergences in four categories:

- `engine-error`: PostgreSQL answers, the engine rejects (missing feature).
- `engine-accepts`: PostgreSQL rejects, the engine answers (missing guard, e.g. division by zero).
- `sqlstate-mismatch`: both engines reject, but with different SQLSTATE codes.
- `value-mismatch`: both answer, values differ after normalization (boolean display and numerically equivalent float formatting are normalized; JSON and JSONB output text is compared exactly).

## Captured backup rule rows

`backup_rule_bindings_oracle.sql` and its six-line expected result record correlated UPDATE/DELETE row references, a local NEW alias, whole-row JSONB output, a source system-column read, later column rename/add/drop, a renamed Boolean domain and a renamed unevaluated SQL function. PostgreSQL 18.4 produced the reference with `psql -XqAt -v ON_ERROR_STOP=1`; the image identity is `sha256:9a8afca54e7861fd90fab5fdf4c42477a6b1cb7d293595148e674e0a3181de15`, SQL SHA-256 `934ef464981101b47b0a48d3dd0d080870180eb0036938e4cb2018c620d3cd10` and result SHA-256 `4c1d750fce79bedd8341adee8fd76ec0921992f9977c0b17f72e9d2b1c925ca1`. The Engine backup tests capture at the marked boundary and execute the remaining workload after source and archive retirement on all four providers. Memory compares exact stored row identities; persistent restore and reopen compare every stored field under their existing consistent process-local OLD/NEW renaming. Ordinary names, column ordinals and routine/type identities are not normalized.

`backup_rule_dependencies_oracle.sql` runs after that workload in the same transaction and reads PostgreSQL 18.4 catalog dependencies. Its fourteen-line reference identifies thirteen declared-column edges and the renamed deferred routine; whole-row references retain their relation identity without adding individual column edges. The query selects positive column attribute numbers; system-column dependency catalog rows remain tracked in #1025. SQL SHA-256 is `6e769f9544335a0645e3d6a8bc55e722c7d687c7fd4f7a7b0e41120ed0a1859c` and result SHA-256 is `58173211811578730cbbe0eaee6ccd2c5b87903110ad8af91db09341900fcf31`. The same four-provider archive fixture compares these exact dependencies before capture, after publication and after persistent reopen.

## Foreign-column deletion

`foreign_column_drop_oracle.expected.json` records 35 initial messages and four fresh-connection observations from PostgreSQL 18.4, captured with `capture_command_completion_oracle.py --rows --details --notices`. PostgreSQL setup registers `memory_fdw` to match UQA’s native wrapper. `sql_foreign_ddl::columns` replays both ALTER spellings, missing targets and notices, wrong relation kinds, system columns, multi-action atomicity, dependent-view RESTRICT/CASCADE, owned sequence cleanup, savepoint rollback and authority on all four providers, reopening each persistent provider before the final observations. A separate public Engine test retains loaded foreign row values through column deletion, prepared query reanalysis and rollback.

`backup_rule_scopes_oracle.sql` records eight rule effects and seven declared-column dependencies for DISTINCT ON output aliases, qualified input columns, correlated outer aliases and relation names containing dots, spaces and escaped quotes. PostgreSQL 18.4 produced the reference with `psql -X -qAt -v ON_ERROR_STOP=1` using image `sha256:9a8afca54e7861fd90fab5fdf4c42477a6b1cb7d293595148e674e0a3181de15`. SQL SHA-256 is `a5e6e0d08fa56a383cff45fc572c8bc3aed303a397aecb678a45bd8b7acb5a2c`; result SHA-256 is `e5de611e2dabebff68f04bba16999714b3c3619b9be8fab636249657acf1d53d`. Engine backup tests compare the exact reference before capture, after source and archive retirement, after rollback and after persistent reopen on all four providers.

`backup_routine_parameters_oracle.sql` records four PostgreSQL 18.4 observations: a SQL-standard body's returned value and inserted row, input positions across an output-only procedure argument, and lazy source compilation SQLSTATE `42883`. It runs with `psql -X -qAt -v ON_ERROR_STOP=1` on image `sha256:9a8afca54e7861fd90fab5fdf4c42477a6b1cb7d293595148e674e0a3181de15`. SQL SHA-256 is `0ee76cc27b5a390236baf364b34a508059746b5929de201fbf25f452dbaeb007`; result SHA-256 is `dcaa98847b01b2b98463efbc5eba117f2845d4d44f05554d2c85a595bff8a032`. Engine archive cases compare the exact reference after source and archive retirement, preserve rollback and subsequent writes, and reopen every persistent provider.

`backup_routine_types_oracle.sql` records PostgreSQL 18.4 routine default/body results after renaming the selected enum and creating a different enum under its former name. The two results come from `psql -X -qAt -v ON_ERROR_STOP=1` on image `sha256:9a8afca54e7861fd90fab5fdf4c42477a6b1cb7d293595148e674e0a3181de15`. SQL SHA-256 is `a533887e4d25e1d75a40e4fe8154c4ac8a1bc2afdde6af8ee13c0a3a6f5c62ef`; result SHA-256 is `2fe30e774b18a6c620d04b088ca2478179ea5be5efcd7e9f619d7d0d00f8a0aa`. Actual archives compare these results after source/archive retirement and rollback, then reopen all persistent providers.

## Relation attribute slots

`relation_attribute_slots_oracle.expected.json` records 91 initial SQL messages and eleven observations from a fresh PostgreSQL 18.4 connection, captured with `capture_command_completion_oracle.py --rows --details --notices`. PostgreSQL setup registers `memory_fdw` to match UQA’s native wrapper. The Engine integration module `pg18_semantics::relation_attribute_slots` compares every message over memory, SQLite, SQLite Key/Value and redb, reopening each persistent provider before the durable observations. Cases cover dropped slots, live numbers, physical metadata, rename/type changes, defaults, constraints and indexes, inheritance/partitions, savepoint rollback, empty relations, stored MERGE targets, column privileges, view dependencies, triggers and foreign-column removal through type dependency deletion. SQL and Execution owner tests separately validate invalid layouts, column limits and initial-only conversion; Engine tests force a later restoration failure to verify conversion rollback and peer-session loading.

## Index declaration reference

The [index declaration reference](index_definition_order.expected.json) separately captures 66 PostgreSQL 18.4 index-definition, option, included-column and error-order cases. The [SQL probe](index_definition_order_oracle.sql) rolls back every attempted index and its temporary setup. SQL owner tests check option parsing and diagnostics; Engine tests execute the complete statements against the independently captured results and assert that rollback retains the original index. Regenerate into an ignored output directory with `python3 tests/parity/pg18/capture_index_definition_order.py --container uqa-pg18 --output target/index-definition-order.reference.json`, then review the difference before changing the committed expectation.

## Numeric comparison reference

The compact [`pg18.json`](../../../crates/uqa-sql/src/expr/binary/comparison/pg18.json) records 44 operand pairs across six comparison operators, plus typed-column filters, grouping, joins and unique constraints. Expectations come from PostgreSQL 18.4, including SQLSTATEs and result types, and retain the Docker image identity. Core's internal exact numeric ordering is checked separately from SQL's operator-selected casts; Planner tests check constant folding, Execution tests exercise SQL binding and both scalar evaluators, and Engine tests exercise public SQL without starting Docker. Engine tests compare scans, indexes and reopened native SQLite, SQLite Key/Value and redb databases.

```sh
python3 tests/parity/pg18/capture_numeric_comparisons.py --container uqa-pg18 --output target/numeric-comparisons.reference.json
```

The collector reads only the checked-in operand and statement inputs, obtains every expected result from PostgreSQL, and rolls back its temporary relational setup. Compare the resulting small fixture with the committed reference before accepting any changed expectation.

## Temporal comparison reference

The compact [`pg18_temporal.json`](../../../crates/uqa-core/src/types/tests/pg18_temporal.json) records 780 TIME/TIMETZ scalar outcomes, 75 relational queries and unique-constraint outcomes from PostgreSQL 18.4. It includes day endpoints, UTC-adjusted times crossing midnight, offset ties and equivalent textual spellings. Core checks the independent results, transitivity and ordered containers; Execution checks equality, controlled keys, hashes and serializable index ordering; public Engine tests cover constant/prepared comparisons, scans, indexes, grouping, joins, uniqueness and provider reopen. The oracle expectations are never derived from UQA's comparator.

```sh
python3 tests/parity/pg18/capture_temporal_comparisons.py --container uqa-pg18 --output target/temporal-comparisons.reference.json
```

The collector reads only fixture inputs, records the PostgreSQL version and Docker image identity, and rolls back each temporary setup. Keep the compact reference in Git and generated diagnostics under ignored output directories.

## JSONB comparison reference

The compact [`pg18_jsonb.json`](../../../crates/uqa-core/src/types/tests/pg18_jsonb.json) records 2,352 scalar comparison outcomes, 88 relational queries and uniqueness errors from PostgreSQL 18.4. Cases include signed zero, equivalent scale/exponent spellings, positive and negative fractions, large exponents and nested arrays/objects. Core checks the independent outcomes, transitivity and ordered containers; Execution checks ordered ranges, controlled keys and equality/hash consistency. Public Engine tests cover ordinary and prepared SQL, scan/index/group/join/unique paths, serializable ranges and reopen on all three providers.

```sh
python3 tests/parity/pg18/capture_jsonb_comparisons.py --container uqa-pg18 --output target/jsonb-comparisons.reference.json
```

The collector reads only fixture inputs, obtains all expectations from PostgreSQL and rolls back temporary setup. It records the exact reference version and Docker image; generated diagnostics stay outside Git.

## Ordered-set mode reference

The compact [`pg18_mode.json`](../../../crates/uqa-execution/src/aggregation/tests/pg18_mode.json) records 58 ascending/descending outcomes from PostgreSQL 18.4. Each expected result identifies the first input belonging to the returned value's SQL equality class, or NULL for empty/all-NULL input. Cases include ties, signed zero, NaN, decimal precision, equivalent intervals, TIME/TIMETZ, JSONB, bpchar and arrays. Execution tests consume those expectations with original and reversed inputs in memory and encrypted spill, including merged runs; public tests use ordinary and prepared SQL.

```sh
python3 tests/parity/pg18/capture_mode.py --container uqa-pg18 --output target/mode.reference.json
```

The collector records the PostgreSQL version and Docker image and uses read-only queries. Expected winners come only from PostgreSQL, independently of UQA's comparator and mode implementation.

## Grouping name reference

The compact [`pg18_names.json`](../../../crates/uqa-sql/src/semantics/grouping_sets/pg18_names.json) records PostgreSQL 18.4 input-column precedence, output-alias fallback, ordinals, grouping sets and ambiguity/context errors. SQL owner tests verify schema-aware resolution, and Engine tests consume the external results and verify prepared statements and stored views across column renaming and reopen.

```sh
python3 tests/parity/pg18/capture_grouping_names.py --container uqa-pg18 --output target/grouping-names.reference.json
```

This collector also rolls back each temporary setup and derives expectations only from PostgreSQL.

## Concurrent writer reference

The compact [`concurrent_writes.expected.json`](concurrent_writes.expected.json) records three PostgreSQL 18.4 schedules in which B writes and commits an independent row while A still owns an uncommitted write. A subsequently commits, rolls back, or rolls back to a savepoint and commits. [`capture_concurrent_writes.py`](capture_concurrent_writes.py) retains both connections, waits for B's actual commit completion before sending A's termination step, and records the source hash and Docker image identity. Its random test schema is removed when the sessions close. These are reference expectations; current UQA provider acceptance remains pending in the [concurrent transaction plan](../../../docs/plans/0008-concurrent-storage-transactions.md).

```sh
python3 tests/parity/pg18/capture_concurrent_writes.py --container uqa-pg18-completion-oracle --output target/concurrent_writes.reference.json
```

## Prerequisites

- A PostgreSQL 18 container named `uqa-pg18` with user `postgres`, database `uqa`:

  ```sh
  docker run -d --name uqa-pg18 \
    -e POSTGRES_PASSWORD=uqa -e POSTGRES_DB=uqa \
    -p 15432:5432 postgres:18
  ```

- A release build of the CLI: `cargo build --release -p uqa-cli`.

## Run

```sh
python3 tests/parity/pg18/run_diff.py --validate-manifest
python3 tests/parity/pg18/run_diff.py
```

Manifest schema version 2 records the pinned parser chain, oracle provenance, milestone titles and exit gates, exact single ownership of every evidence item, positive evidence, and every currently tracked incomplete gate. The validator derives milestone states from owned item statuses, synchronizes the plan ledger and manual snapshot, rejects malformed ownership, stale wrapper revisions, duplicate or orphaned items, verified items with open issues, and any complete-compatibility claim made before M6 and every item are complete.

The differential summary line reports `total/match/diff`, and any difference makes the runner exit nonzero. Error rows match only when their SQLSTATE codes match; message text is not compared. The runner discovers every probe directly from `probes.sql`. Update it freely: one probe per line, `--` comments skipped; probes must be side-effect-free single statements. Set `UQA_PG_CONTAINER`, `UQA_PG_DATABASE`, or `UQA_USQL` to override the defaults while keeping both systems under test in equivalent contexts.

## CHECK inheritance oracle

`check_inheritance_stateful.sql` and its checked-in PostgreSQL 18.4 expected transcript verify named column and table CHECK merges, local and inherited origins, direct-parent counts, directional enforcement and validation, recursive additions and column merges, ordinary and partition hierarchy changes, DROP and RENAME boundaries, owner failures, atomic rollback, and stable constraint identities. The stateful runner reopens the engine database for each case; focused engine tests also verify savepoints and in-session rollback.

```sh
env UQA_USQL=target/debug/usql python3 tests/parity/pg18/run_routines_stateful.py --suite check-inheritance
```

## Recursive ALTER ownership oracle

`recursive_alter_ownership_oracle.sql` records PostgreSQL 18.4 ownership checks for recursive column, CHECK, and NOT NULL changes. Its 41 transcript records cover existing child definitions, ownership before conflicting definitions, table grants versus inherited ownership, role revocation, partition ownership, changed and unchanged grandchild paths, multiple inheritance, unchanged root definitions, statement rollback, and savepoint failure recovery. The matching engine integration tests additionally verify unchanged catalog state, retained rows, inherited-column counts, and durable role and schema state across reopen.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/recursive_alter_ownership_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/recursive_alter_ownership_oracle.expected.txt -
cargo test -p uqa-engine --test integration catalog::sql_relation_hierarchy::ownership::
```

## ONLY NOT NULL inheritance oracle

`not_null_only_inheritance_oracle.sql` records 37 PostgreSQL 18.4 outcomes for ONLY changes on inheritance parents, ordinary leaves, partition parents with and without children, explicit and merged NO INHERIT constraints, preserved names and validation state, unchanged NOT VALID descendants during inherited merges, column diagnostics, and rollback. Six matching engine integration tests also verify constraint OID stability, owner-error precedence, and durable reopen. The PostgreSQL scripts provide the reference transcripts; the Rust tests execute the corresponding engine behaviors.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/not_null_only_inheritance_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/not_null_only_inheritance_oracle.expected.txt -
cargo test -p uqa-engine --test integration catalog::sql_relation_hierarchy::not_null::
```

## MERGE and RETURNING oracle

`not_null_origin_oracle.sql` records 29 PostgreSQL 18.4 outcomes for local and inherited NOT NULL constraint origins, nullable column redeclarations, explicit and generated constraint names, recursive SET, constraint and column ADD, multiple inheritance, last-parent removal and rollback, partition creation, attachment and detachment, localizing an inherited NOT VALID constraint before later validation, and excluded NO INHERIT constraints. Six matching engine integration tests verify these behaviors, persistent reopen, and the legacy serialized-column default.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/not_null_origin_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/not_null_origin_oracle.expected.txt -
```

[`merge_returning_oracle.md`](merge_returning_oracle.md) records the pinned PostgreSQL 18.4 container provenance, full-join candidate results, clause-order and visibility SQLSTATEs, repeated-target cardinality behavior, all mutation row images, `DO NOTHING`, source-column NULLs, `merge_action()`, and source-before-target `RETURNING *` layout used by the focused compiler and engine tests.

## Stateful routine oracle

`run_routines_stateful.py` executes the 200 delimited cases in `routines_stateful.sql` against PostgreSQL 18.4 with Apache AGE and UQA, then compares both results with `routines_stateful.expected.json`. It covers polymorphic and variadic resolution, pseudo-type declaration validation, user `pg_proc` identity, ALTER lifecycle, persisted concrete bindings, routine ownership and security, PL/pgSQL array `FOREACH`, static-query, dynamic-query, and bound-cursor `FOR` traversal, assignment-style Boolean conditions, `ASSERT`, lazy messages, assertion handlers and settings, nontransactional sequence effects, expression evaluation, portal prefetch and cleanup, `FOUND`, validation order, session portals, transitive function and procedure `DROP CASCADE` effects, and exact SQLSTATEs.

`routine_rename_oracle.sql` records PostgreSQL 18.4 function, procedure, routine, and schema-expression dependency behavior. The checked-in transcript verifies overload and kind selection, omitted-signature ambiguity, collisions, missing targets, rollback, stable `pg_proc` OIDs and `information_schema.routines.specific_name` suffixes, `CREATE OR REPLACE` identity preservation, bound SQL-standard query and command bodies, routine parameter defaults, ordinary- and foreign-table column defaults, column- and table-level CHECK constraints and stored generated columns, foreign-table sequence rename and DROP dependencies, generated `SERIAL` and identity sequences, schema-local implicit-name collision suffixes, automatic and internal ownership dependency kinds, `pg_get_serial_sequence`, owned-sequence protection and owner-drop behavior, scalar and table-function views, rewrite rules, trigger targets and `WHEN` conditions, dependency rejection and object-granular cascade, old-name recreation isolation, and the intentionally dynamic behavior of SQL string and PL/pgSQL bodies.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/routine_rename_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/routine_rename_oracle.expected.txt -
```

The `predefined_roles.input.json` transcript starts with a fresh PostgreSQL 18.4 cluster initialized with `initdb --username=uqa`. Capture it with `capture_command_completion_oracle.py --case-ids --rows` on standard input. It records installed role OIDs and attributes, every bootstrap membership, the implicit database owner, effective table and sequence privileges, row security and independent grantors. The provider tests replay the transcript and repeat the final `reopen_` cases after closing each persistent database.

The same runner's `--suite roles` mode executes the 182 cases in `roles_stateful.sql` and compares them with `roles_stateful.expected.json`. It covers PostgreSQL 18 role-membership defaults and option changes, independent grantors, ADMIN dependency `RESTRICT` and `CASCADE`, cycles, CREATE ROLE membership clauses, legacy ALTER GROUP, transactions and reopen, `pg_auth_members`, CREATEROLE attribute-delegation limits, transitive SET, INHERIT, and ADMIN behavior, all six name/OID `pg_has_role` overloads and privilege modes, scalar and array `regrole` OID storage, role-removal output, stored scalar-constant dependency rejection, CHECK, partition-key, and routine error precedence, and allowed runtime forms, stable-function generated-column rejection, membership-aware routine ownership and ACLs, unauthorized replacement and drop, SECURITY INVOKER role persistence, SECURITY DEFINER restrictions, role-drop dependencies, and exact SQLSTATEs.

The same runner's `--suite constraints` mode executes `constraints_stateful.sql` and compares it with `constraints_stateful.expected.json`. The 162-case transcript covers named CHECK, foreign-key, and `NOT NULL` `NOT VALID` state, validation and enforcement failure atomicity, supported ALTER forms, inferred primary-key references, exact referenced-key and physical-partition event identity, directional and temporal cross-type keys, initially-deferred outer-commit and savepoint behavior, `SET CONSTRAINTS` name resolution and trigger recreation, dependency-aware drops and pending-event precedence, multi-action rollback, catalog flags, and exact SQLSTATEs.

The `--suite type-temporal` mode executes `type_temporal_stateful.sql` and compares it with `type_temporal_stateful.expected.json`. It covers built-in range and multirange identity, canonical values and operators, polymorphic range routine resolution, failure-atomic type rewrites, `WITHOUT OVERLAPS`, aggregate `PERIOD` coverage, catalog persistence, and exact SQLSTATEs.

The `--suite triggers` mode executes the 609 cases in `triggers_stateful.sql` and compares them with `triggers_stateful.expected.json`. It covers trigger creation and executable replacement, row and statement execution, `WHEN` validation and timing, generated-row images, zero-row updates, `TRUNCATE`, constraint-trigger immediate and deferred execution, `SET CONSTRAINTS`, captured row images, savepoint and commit lifecycle, trigger-owned constraints, partition clones, catalogs, enable and independent rename lifecycle, `session_replication_role` mode selection and foreign-key suppression, dependency drops, queued-event cancellation, transition-relation definition validation, typed setwise execution for multi-row and zero-row mutations, `INSERT SELECT`, `ON CONFLICT`, `UPDATE FROM`, `MERGE`, partition-moving UPDATE, UPDATE FROM, and MERGE row-trigger and transition lifecycles including cancellation and destination mutation, partition and inheritance descendants, cumulative direct multi-foreign-key actions, statement-global event ordering across independently prepared multi-row conflict-update cascade trees, PostgreSQL's recursive chain and branching cascade waves with coalesced, split, and trailing empty sets, statement-start source and target snapshots across `BEFORE` statement-trigger writes, `INSTEAD OF` view-trigger definition validation, alphabetical row chaining, suppression, statement timing, row-image `RETURNING`, `UPDATE FROM`, `DELETE USING`, rename, drop, enable-mode rejection, catalog and reopen behavior, automatically updatable nested view `INSERT`, implicit leading-column values and queries, scalar, `EXISTS`, and `IN` subqueries in view projections and predicates, correlated and unqualified view-definition references, local-alias collision avoidance, statement snapshots, `OLD` and `NEW` computed row images, check options, rewrite-rule images, `ON CONFLICT`, `UPDATE FROM`, `DELETE USING`, `MERGE`, public-row-type name boundaries with fixed star expansion, correlated scalar-subquery binding across the complete containing DML namespace, including target and `excluded` rows, `FROM` or `USING` sources, and explicit `OLD` and `NEW` `RETURNING` aliases, ordinary source relations named `old` or `new` and source-only hidden-name resolution including unaliased derived sources, target-before-source `UPDATE FROM` and `DELETE USING` plus source-before-target `MERGE RETURNING *` layout, computed projections and physical partition `tableoid` row images, base-trigger routing, automatic `MERGE` user-rule rejection, nested-layer view `ALSO` and `INSTEAD` rule suppression and action ordering including nonautomatic rule-backed inner-view boundaries, qualification-before-action row projection, provider-level `RETURNING` subqueries, pre-routing NULL `tableoid`, suppressed `UPDATE` and `DELETE` zero command counts, final-action `INSERT` rule command counts, base-rule defaults, actual rule-provided `RETURNING` selection, direct rule-plus-trigger ordering, conditional-INSTEAD rejection, unconditional-rule input, source, assignment, and view-materialization laziness, omitted computed-column NULL rule images, computed-column action inputs, `CASE` short-circuiting, rule action event cardinality, view-rule `ON CONFLICT`, uniqueness-before-check-option error order, duplicate view mappings, rule-backed information-schema flags, original view-trigger suppression, and suppressed INSERT identity/default behavior, duplicate ordinary `id` persistence across reopen, defined-but-suppressed `INSTEAD OF` triggers, inner-to-outer `LOCAL` and `CASCADED` check options after `BEFORE` triggers including `MERGE`, failure atomicity, system and no-writable-column handling, materialized-view relation errors, information-schema flags, target-list SRF and CREATE or ALTER check-option rejection, non-updatable shape errors, canonical catalog deparsing, nested-routine scope isolation, persistence guards, and exact SQLSTATEs.

The trigger suite's view `MERGE` slice covers direct and nested automatic-to-trigger targets, INSERT, UPDATE, DELETE, and DO NOTHING actions, action-path selection and errors, statement-trigger order, current, OLD, and NEW row images, NULL suppression, repeated candidates, replication-mode suppression, user-rule rejection, final check options, hidden target rows, failure atomicity, and statement-start snapshots.

The trigger suite's DML row-image slice covers ordinary and partitioned INSERT, UPDATE, DELETE, ON CONFLICT, and MERGE, including BEFORE-trigger mutation and suppression, trigger assignments that do not replace the original OLD image, AFTER-trigger writes that do not retroactively change RETURNING, stored generated values, same-leaf and cross-leaf updates, and source and destination physical `tableoid` identities.

The `--suite view-definitions` mode compares the view-definition transcript in `view_definitions_stateful.sql` with PostgreSQL 18.4. It verifies the five `pg_get_viewdef` signatures and catalog metadata, NULL and non-view results, SQLSTATEs, SELECT clauses and expression formatting, joins, CTEs, subqueries, sets, windows, pretty printing and wrapping, view and materialized-view catalogs, `_RETURN` deparsing, relation renames, and evaluated `string_agg` delimiters. Quoted CTE names are checked with materialization, repeated references, recursion, and nested shadowing. Engine integration tests also execute every reconstructed query and cover schema visibility, fixed public column names, column rename, transactions, savepoints, temporary and foreign sources, prepared statements and cursors, multiple engines, and persistent reopen.

The `--suite rules` mode executes the 194 rewrite-rule cases in `rules_stateful.sql` and compares them with `rules_stateful.expected.json`. It covers `OLD` and `NEW` binding including nullable integer row images, collision-free and correlated LATERAL action sources, PostgreSQL CTE, set-operation member, conditional set-operation action, and `ON CONFLICT` reference-scope errors, qualified and unqualified conditions, alphabetical action ordering, `ALSO`, conditional and unconditional `INSTEAD`, `NOTHING`, set-oriented action and statement-trigger cardinality, INSERT SELECT, row-independent UPDATE and DELETE action qualification cardinality including no-predicate, false-predicate, empty-target, `UPDATE FROM`, and `DELETE USING` cases, positional DML `RETURNING` provider validation, lazy projection evaluation, action row images, aliases, UPDATE-provider `UPDATE FROM` source columns, DELETE-provider `DELETE USING` source columns, view-target action validation, canonical recursion detection, DML restrictions, `session_replication_role` mode selection, `pg_rewrite` and `pg_rules`, enable and rename lifecycle, persistence-safe replacement, token-safe column dependency rewrites, reserved `_RETURN` naming, view `_RETURN` replacement and protection, materialized-view rejection, and exact SQLSTATEs.

The `--suite transactions` mode executes the 275 cases in `transaction_stateful.sql` and compares them with `transaction_stateful.expected.json`. It covers schema catalog/session views, `CREATE SCHEMA` rollback, commit, and durable reopen, execution-free relation and column validation at `DECLARE`, lazy row evaluation, deferred execution errors and transaction cleanup, typed zero-movement and one-row incremental portal execution including target-list evaluation for `OFFSET` rows and stopping at `LIMIT`, directional volatile target-list and filter reevaluation during scroll-cursor revisits, native `UNION ALL` branch traversal and complete-Append materialization when a branch cannot scan backwards, declaration-time relation, virtual-catalog, view-name, nested-view-plan, literal-regclass sequence, routine-definition, and inheritance binding, `AccessShare` relation locking, `DECLARE`-time snapshots including this transaction's own changes, fixed-snapshot relation lifetimes and transaction-local writes across transactional DDL, volatile cursor routines observing earlier cursor writes, PL/pgSQL row-returning command cursors with first-use execution, error timing, output-producing `CALL`, `MERGE ... RETURNING`, and PostgreSQL command scrolling rules, stable relation OIDs across rename and `TRUNCATE` with replacement after drop and recreation, PostgreSQL holdable-cursor rewind and materialization timing, deferred-constraint revalidation after materialization, targeted `VACUUM FULL`, read-only and post-write `ANALYZE` command acceptance, snapshot acquisition by `PREPARE`, `pg_attribute` missing-value behavior for fast and volatile added-column defaults, sequence cache reservation, session-local consumption, invalidation, rollback behavior, name and schema lifecycle with stable OIDs and dependencies, logged-state transitions, and stable sequence ownership across renames, owner drops, transitive `RESTRICT` and `CASCADE`, `TRUNCATE`, transactions, detachment, serial and identity dependency kinds, and `pg_get_serial_sequence`.

`sequence_persistence_session_oracle.sql` uses `dblink` to change two cached sequences from a sibling PostgreSQL 18.4 backend. The checked-in transcript verifies that an actual logged-state change invalidates the first backend's reserved block, while a same-state change preserves it and both paths retain session-local `currval`.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/sequence_persistence_session_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/sequence_persistence_session_oracle.expected.txt -
```

`sequence_name_lifecycle_session_oracle.sql` uses `dblink` to rename and move cached sequences from a sibling PostgreSQL 18.4 backend. The checked-in transcript verifies that both operations retain the first backend's reserved values, `currval`, `lastval`, stable OIDs, and numeric `regclass` calls.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/sequence_name_lifecycle_session_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/sequence_name_lifecycle_session_oracle.expected.txt -
```

`database_privilege_oracle.sql` records PostgreSQL 18.4 database ownership, ACL, and privilege inquiry behavior. The checked-in transcript verifies default `PUBLIC` privileges, explicit grants and revokes, rooted grant-option chains, dependent `RESTRICT` and `CASCADE`, owner and inherited-owner privileges, all six name/OID `has_database_privilege` overloads, strict NULLs, missing objects, error precedence, exact `pg_database` ACL output, and exact `pg_proc` identities.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/database_privilege_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/database_privilege_oracle.expected.txt -
```

`database_privilege_enforcement_oracle.sql` records PostgreSQL 18.4 database `CREATE` and `TEMPORARY` enforcement. The checked-in transcript verifies schema and every implemented temporary relation or index creation form, exact precedence across existing, reserved, qualified, invalid-definition, and missing-source targets, inherited grants, immediate revocation after temporary-namespace allocation, and `DISCARD TEMP` behavior.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/database_privilege_enforcement_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/database_privilege_enforcement_oracle.expected.txt -
```

`schema_privilege_inquiry_oracle.sql` records PostgreSQL 18.4 schema privilege inquiry behavior. The checked-in transcript verifies all six name/OID `has_schema_privilege` overloads, owner and inherited-role privileges, ACL and grant-option paths, comma-any checks, system and current temporary namespaces, strict NULLs, missing OIDs, name and OID resolution precedence, and exact `pg_proc` identities.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/schema_privilege_inquiry_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/schema_privilege_inquiry_oracle.expected.txt -
```

`schema_create_enforcement_oracle.sql` records PostgreSQL 18.4 schema `CREATE` enforcement across supported schema object boundaries. The checked-in transcript verifies tables, CTAS, `SELECT INTO`, views, materialized views, sequences, foreign tables, functions, procedures, indexes, indexed key constraints, qualified and search-path targets, collision and definition-error precedence, inherited grants, immediate revocation, inferred temporary views, transactions, and savepoints.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/schema_create_enforcement_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/schema_create_enforcement_oracle.expected.txt -
```

`relation_if_not_exists_oracle.sql` records PostgreSQL 18.4 definition-analysis ordering for `CREATE TABLE IF NOT EXISTS` and `CREATE FOREIGN TABLE IF NOT EXISTS`. The checked-in transcript verifies shared-namespace collisions across relation kinds, skipped type, column, constraint, hierarchy, typed-table, tablespace, foreign-server, and generated-sequence work, and the corresponding errors when the target name is free.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/relation_if_not_exists_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/relation_if_not_exists_oracle.expected.txt -
```

`routine_schema_usage_oracle.sql` records PostgreSQL 18.4 schema `USAGE` enforcement at routine name-resolution boundaries. The checked-in transcript verifies qualified and effective-search-path function and procedure calls, argument column and type errors before namespace checks in projections and filters, missing-object and schema-before-`EXECUTE` precedence, ALTER, GRANT, REVOKE, and DROP targets, inherited grants, immediate prepared-plan invalidation after revocation, and the distinction between dynamically resolved invoker or definer bodies and exact bindings stored in views, generated expressions, and SQL-standard routine bodies.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/routine_schema_usage_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/routine_schema_usage_oracle.expected.txt -
```

`relation_schema_usage_oracle.sql` records PostgreSQL 18.4 schema `USAGE` enforcement at relation name-resolution boundaries. The checked-in transcript verifies qualified and effective-search-path lookup, missing-relation and column-error precedence, DML, TRUNCATE, ALTER, DROP, trigger and rule targets, constraint-trigger references, rule-action mutation targets, hierarchy parents, foreign-key references, hard and soft `regclass` input, inherited grants, immediate prepared-plan invalidation, security-context-aware string SQL, and namespace-check-free identities stored in views, materialized views, SQL-standard query bodies, declared cursors, and rule actions.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/relation_schema_usage_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/relation_schema_usage_oracle.expected.txt -
```

`index_namespace_oracle.sql` records PostgreSQL 18.4 index identity and shared relation-namespace behavior. The checked-in transcript verifies equal local index names in distinct schemas, distinct `regclass` OIDs, quoted component boundaries, default-name collision suffixes, table/index collisions, `IF NOT EXISTS`, effective-search-path `DROP INDEX`, wrong-kind precedence, missing schemas and indexes, and schema `USAGE` filtering.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/index_namespace_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/index_namespace_oracle.expected.txt -
```

`index_ownership_oracle.sql` records PostgreSQL 18.4 standalone-index ownership. The checked-in transcript verifies schema `USAGE`, table ownership, schema `CREATE`, and definition-error ordering for creation; inherited table-owner and containing-schema-owner drop authority; `IF EXISTS`; atomic multi-target preflight; table-owner transfer; transaction rollback; and exact `pg_class.relowner` projection.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/index_ownership_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/index_ownership_oracle.expected.txt -
```

`trigger_privilege_oracle.sql` records PostgreSQL 18.4 table and view trigger authorization. The checked-in transcript verifies target `TRIGGER` before function lookup, trigger-function `EXECUTE` before return-type and duplicate-name validation, inherited owner authority, CREATE OR REPLACE, relation-owner-derived DROP and ALTER checks, missing-trigger `IF EXISTS`, creation-time-only function authorization, table-owner transfer, and exact SQLSTATEs and primary messages.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/trigger_privilege_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/trigger_privilege_oracle.expected.txt -
```

`rule_privilege_oracle.sql` records PostgreSQL 18.4 table and regular-view rewrite-rule authorization and action security. The checked-in transcript verifies owner-only creation and replacement, inherited ownership, DROP, rename, enable, missing-rule ordering, live owner transfer, action target and source relation privileges, direct sequence relation scans, invoker-authorized routine and sequence-function calls including action-target defaults, `INSERT DEFAULT VALUES` cardinality, invoker-visible `current_user`, and exact SQLSTATEs and primary messages.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_privilege_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_privilege_oracle.expected.txt -
```

`rule_condition_subquery_oracle.sql` records PostgreSQL 18.4 rewrite-rule condition subqueries. The checked-in transcript verifies constant, correlated, scalar, `IN`, external-relation, local-name-shadowing, and correlated-CTE forms; INSERT action-time relation state; UPDATE and DELETE OLD/NEW rows; creation-time SQLSTATEs; scalar cardinality and atomicity; stored relation binding; target-column rename deparsing; rule-owner relation privileges; and invoker-authorized routine calls.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_condition_subquery_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_condition_subquery_oracle.expected.txt -
```

`rule_dependency_oracle.sql` records PostgreSQL 18.4 rewrite-rule object dependencies. The checked-in transcript verifies creation-bound action-target, action-source, and condition-source relations, exact routine overload identities, search-path and later-overload stability, DROP RESTRICT and CASCADE behavior, multi-target failure atomicity, transaction rollback, table and sequence rename, and durable catalog restore.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_dependency_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_dependency_oracle.expected.txt -
```

`rule_relation_kind_oracle.sql` records PostgreSQL 18.4 rewrite-rule lifecycle across regular views, materialized views, and foreign tables. The checked-in transcript verifies stable relation and row-type OIDs through direct and historical `ALTER TABLE` rename syntax, dependent-view and rule-definition rewrites, old-name recreation isolation, executable regular-view event rules, materialized-view and foreign-table event SQLSTATEs, transaction rollback, collision errors, missing-schema `IF EXISTS` behavior, and DROP RESTRICT and CASCADE behavior.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_relation_kind_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_relation_kind_oracle.expected.txt -
```

`rule_column_dependency_oracle.sql` records PostgreSQL 18.4 rewrite-rule column dependencies. The checked-in transcript verifies source projections and predicates, action target columns, positional INSERT targets, stable ownership of initially unqualified source columns, creation-bound projection stars, live source whole-row composites, one-sided and two-sided `JOIN USING` renames, one-sided `NATURAL JOIN` rename, catalog deparsing through range-table column aliases, unreferenced-column drops, rename execution, DROP COLUMN RESTRICT and CASCADE behavior, and rule removal.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_column_dependency_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_column_dependency_oracle.expected.txt -
```

`rule_row_expansion_oracle.sql` records PostgreSQL 18.4 rewrite-rule action-row expansion. The checked-in transcript verifies multi-row `OLD.*` and `NEW.*` expansion in `VALUES` rows, `SELECT` target lists, and `ROW` constructors; event-side SQLSTATEs; nested local-alias shadowing; CTE and set-operation scope rejection; creation-time stability across added columns; rename and drop dependencies; and cascade cleanup.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_row_expansion_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_row_expansion_oracle.expected.txt -
```

`rule_returning_event_row_oracle.sql` records PostgreSQL 18.4 rewrite-rule action `RETURNING` event-row behavior. The checked-in transcript verifies INSERT action-image versus UPDATE and DELETE event-row namespaces, explicit action-image aliases, `OLD.*` and `NEW.*` expansion, `RETURNING`-only set-oriented cardinality, event-side and column errors, target-alias ambiguity, inaccessible INSERT event rows, rename and drop dependencies, added-column `XX000` behavior, and statement atomicity.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_returning_event_row_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_returning_event_row_oracle.expected.txt -
```

`rule_whole_row_oracle.sql` records PostgreSQL 18.4 scalar rewrite-rule whole-row composites and action-target `RETURNING` stars. The checked-in transcript verifies live event-row shape across add, rename, and drop, whole-row conditions, exact invalid-side SQLSTATEs, local relation, column, derived-table, and CTE shadowing, command-specific event versus action row images, creation-bound target stars and namespaces, target-column dependencies, and exclusion of system attributes from composite row values while retaining their individual visibility.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_whole_row_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/rule_whole_row_oracle.expected.txt -
```

`rule_notify_oracle.sql` records PostgreSQL 18.4 rewrite-rule `NOTIFY` actions and asynchronous transaction behavior. The checked-in transcript verifies zero-row and multi-row statement cardinality, unconditional `ALSO` and `INSTEAD`, durable deparsing, final subscription state, transaction-wide duplicate collapse, rollback and savepoint rollback, conditional-rule SQLSTATE `42P17`, channel and payload byte boundaries, NULL handling, notification inquiry functions, backend process identifiers, exact `pg_proc` identities, and the non-null `void` result boundary.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/rule_notify_oracle.sql 2>&1 | sed -E 's/PID [0-9]+/PID <pid>/' | diff -u tests/parity/pg18/rule_notify_oracle.expected.txt -
```

`foreign_table_trigger_oracle.sql` records PostgreSQL 18.4 foreign-table trigger definition and lifecycle behavior. The checked-in transcript verifies ordinary row and statement forms, replacement, `UPDATE OF`, `WHEN`, `TRUNCATE`, invalid constraint, transition, and `INSTEAD OF` forms, target and function authorization, `pg_trigger`, `relhastriggers`, enable, rename, drop, owner transfer, rollback, function dependencies, and relation-drop cleanup.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/foreign_table_trigger_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/foreign_table_trigger_oracle.expected.txt -
```

`table_ownership_oracle.sql` records PostgreSQL 18.4 ordinary-table owner creation, inherited owner authority, ALTER and DROP checks, containing-schema owner DROP authority, target-role existence, SET and schema-CREATE requirements, superuser transfer, serial-sequence propagation, transaction rollback, catalog projection, and dependent-role errors.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/table_ownership_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/table_ownership_oracle.expected.txt -
```

`view_ownership_oracle.sql` records PostgreSQL 18.4 regular-view and materialized-view owner creation, inherited owner authority, ALTER, replacement, refresh, and direct DROP checks including dependency-error precedence, containing-schema owner DROP authority, ownership-independent cascading removal, target-role existence, SET and schema-CREATE requirements, superuser transfer, transaction rollback, catalog projection, and dependent-role errors.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/view_ownership_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/view_ownership_oracle.expected.txt -
```

`view_maintenance_oracle.input.json` and its PostgreSQL 18.4 transcript cover 63 statements. They exercise search-path resolution, completion tags for column renames and missing relations, source and destination name checks, refresh error and privilege ordering, and system-column privileges on regular and materialized views. Capture in a fresh database with `capture_command_completion_oracle.py --case-ids --rows --notices --details`.

`foreign_table_ownership_oracle.sql` records PostgreSQL 18.4 foreign-table owner creation, inherited owner authority, direct and historical ALTER spellings, containing-schema owner DROP authority, target-role existence, SET and schema-CREATE requirements, target foreign-server privilege independence, superuser transfer, transaction rollback, catalog projection, and dependent-role errors.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/foreign_table_ownership_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/foreign_table_ownership_oracle.expected.txt -
```

`foreign_table_privilege_oracle.sql` records PostgreSQL 18.4 foreign-table relation and column ACL behavior. The checked-in transcript verifies NULL defaults, exact ACL text and privilege ordering, all-table and column grants, rooted grant-option dependencies, `RESTRICT` and `CASCADE`, `ALL TABLES IN SCHEMA`, owner-transfer rewriting, role dependencies, name/OID inquiry, direct SELECT enforcement, exact-column and `count(*)` authorization, and information-schema visibility and read-only metadata.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/foreign_table_privilege_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/foreign_table_privilege_oracle.expected.txt -
```

`view_privilege_oracle.sql` records PostgreSQL 18.4 regular-view and materialized-view ACL and enforcement behavior. The checked-in transcript verifies NULL defaults, exact relation and column ACL text, rooted grant-option revocation, all-in-schema targeting, name/OID privilege inquiry, information-schema visibility, regular-view definer and security-invoker authorization, automatically updatable DML, delegated materialized-view `MAINTAIN`, refresh owner context, unpopulated and DML error precedence, owner-transfer grantor rewriting, and role dependencies.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/view_privilege_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/view_privilege_oracle.expected.txt -
```

`table_privilege_oracle.sql` records PostgreSQL 18.4 ordinary-table ACL and enforcement behavior. The checked-in transcript verifies the NULL default ACL, `arwdDxtm` catalog order, target-read-sensitive DML checks, rooted grant-option revocation, implicit owner rights after self-revocation, explicit sequence targets, all-in-schema sequence exclusion, all six `has_table_privilege` overloads, information-schema visibility, exact error precedence, and ownership-transfer grantor rewriting.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/table_privilege_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/table_privilege_oracle.expected.txt -
```

`column_privilege_oracle.sql` records PostgreSQL 18.4 ordinary-table column ACL and enforcement behavior. The checked-in transcript verifies NULL and explicitly empty `attacl` state, exact `SELECT`, `INSERT`, `UPDATE`, and `REFERENCES` column requirements, table-to-column privilege implication, independent grant-option chains, system-column and attnum boundaries, sequence columns, all twelve `has_column_privilege` overloads, information-schema visibility, and ownership-transfer grantor rewriting.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/column_privilege_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/column_privilege_oracle.expected.txt -
```

`sequence_security_oracle.sql` records PostgreSQL 18.4 sequence role ownership and ACL behavior. The checked-in transcript verifies the default ACL and owner, an independent grant-option chain, all six `has_sequence_privilege` name/OID overloads, value-function access, grant-option `CASCADE`, implicit owner grant options after self-revocation, and ownership-transfer grantor rewriting.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/sequence_security_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/sequence_security_oracle.expected.txt -
```

`sequence_schema_security_oracle.sql` records PostgreSQL 18.4 schema ownership and ACL behavior at sequence boundaries. The checked-in transcript verifies `CREATE` and `USAGE` requirements, definition-error and missing-schema precedence, dependent grant-option `RESTRICT` and `CASCADE`, new-owner and target-schema `CREATE`, owned-sequence rejection and same-owner or same-schema no-op precedence, and `pg_namespace` owner and ACL output.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/sequence_schema_security_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/sequence_schema_security_oracle.expected.txt -
```

`sequence_information_schema_oracle.sql` records PostgreSQL 18.4 `information_schema.sequences` metadata and visibility. The checked-in transcript verifies current-session temporary namespace filtering in both sequence views, declared type and numeric precision, sequence options, exclusion of identity-owned internal sequences, explicit sequence privileges, and inherited-owner visibility.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/sequence_information_schema_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/sequence_information_schema_oracle.expected.txt -
```

`sequence_introspection_oracle.sql` records PostgreSQL 18.4 physical sequence tuples and built-in introspection behavior. The checked-in transcript verifies `pg_class.relnatts`, the three positive-numbered sequence attributes in `pg_attribute`, `last_value`, `log_cnt`, and `is_called`, bounded cached reservations, `pg_sequence_parameters`, `pg_get_sequence_data`, `pg_sequence_last_value`, each function's distinct `SELECT`, `UPDATE`, and `USAGE` visibility rule, `pg_sequences.last_value`, and exact `pg_proc` identities.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/sequence_introspection_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/sequence_introspection_oracle.expected.txt -
```

## Transaction catalog visibility oracle

`transaction_catalog_visibility_oracle.sql` uses `dblink` to commit catalog and storage changes from a sibling PostgreSQL 18.4 session after a `REPEATABLE READ` snapshot is established. The checked-in transcript verifies that the fixed snapshot uses current committed view and routine definitions, resolves a relation created after snapshot acquisition with no snapshot-visible rows, and treats a concurrently truncated relation as empty. The paired `pg18_fixed_snapshot_*` Rust integration tests exercise the same catalog identities and row-visibility boundaries in UQA, including transaction-local DDL and rollback.

```sh
docker exec -i uqa-pg18-age psql -U postgres -d postgres -X -qAt -f - < tests/parity/pg18/transaction_catalog_visibility_oracle.sql 2>/dev/null | diff -u tests/parity/pg18/transaction_catalog_visibility_oracle.expected.txt -
cargo test --locked -p uqa-engine --test integration pg18_fixed_snapshot
```

The PostgreSQL side keeps one generated schema across case-specific `psql` connections. The UQA side keeps one temporary database file and deliberately reopens it for every case, so the same comparison also verifies durable routine, view, generated-column, catalog, and ALTER state. Successful observation cases use COPY text rows; type-sensitive cases project `pg_typeof(...)`; expected failures compare SQLSTATE exactly.

Build the pinned PostgreSQL 18.4 and Apache AGE 1.8.0 oracle from AGE commit `b570cf7c1486863f77c14e9c0e07b0e9bfd01bf4`; `Dockerfile.pg18-age` also pins the PostgreSQL multi-platform image digest used for the checked-in transcript:

```sh
repo_root=$(git rev-parse --show-toplevel)
oracle_source=$(mktemp -d)
git -C "$oracle_source" init
git -C "$oracle_source" remote add origin https://github.com/apache/age.git
git -C "$oracle_source" fetch --depth=1 origin b570cf7c1486863f77c14e9c0e07b0e9bfd01bf4
git -C "$oracle_source" checkout --detach FETCH_HEAD
docker build --file "$repo_root/tests/parity/pg18/Dockerfile.pg18-age" --tag uqa-pg18-age:1.8.0 "$oracle_source"
docker run -d --name uqa-pg18-age -e POSTGRES_PASSWORD=uqa -e POSTGRES_DB=postgres uqa-pg18-age:1.8.0
```

Build the current CLI before running the oracle:

```sh
cargo build --release -p uqa-cli --bin usql
python3 tests/parity/pg18/run_routines_stateful.py
python3 tests/parity/pg18/run_routines_stateful.py --suite roles
python3 tests/parity/pg18/run_routines_stateful.py --suite constraints
python3 tests/parity/pg18/run_routines_stateful.py --suite type-temporal
python3 tests/parity/pg18/run_routines_stateful.py --suite triggers
python3 tests/parity/pg18/run_routines_stateful.py --suite rules
python3 tests/parity/pg18/run_routines_stateful.py --suite view-definitions
python3 tests/parity/pg18/run_routines_stateful.py --suite transactions
```

The runner executes PostgreSQL and UQA concurrently by default. `--backend postgres` and `--backend uqa` select one side for diagnosis. Canonical transcript updates require the PostgreSQL-only backend and use an atomic file replacement; regenerate only from the pinned PostgreSQL 18.4 + AGE oracle, then review the checked-in JSON diff:

```sh
python3 tests/parity/pg18/run_routines_stateful.py --backend postgres --update-expected
python3 tests/parity/pg18/run_routines_stateful.py --suite roles --backend postgres --update-expected
python3 tests/parity/pg18/run_routines_stateful.py --suite constraints --backend postgres --update-expected
python3 tests/parity/pg18/run_routines_stateful.py --suite type-temporal --backend postgres --update-expected
python3 tests/parity/pg18/run_routines_stateful.py --suite triggers --backend postgres --update-expected
python3 tests/parity/pg18/run_routines_stateful.py --suite rules --backend postgres --update-expected
python3 tests/parity/pg18/run_routines_stateful.py --suite transactions --backend postgres --update-expected
```

Every fixture case starts with `-- @case <name> <ok|rows|error>` and ends with `-- @end`; this explicit framing allows routine bodies to contain semicolons without making the runner guess SQL statement boundaries. The runner replaces `__UQA_STATEFUL_SCHEMA__` and the role-suite placeholders with isolated generated names and rejects an expected transcript whose fixture SHA-256 or ordered case modes are stale.

## Routine security and cursor oracle

[`routine_security_cursor_oracle.md`](routine_security_cursor_oracle.md) records the PostgreSQL 18.4 with Apache AGE owner, EXECUTE ACL, `SECURITY DEFINER`, dynamic `current_user` versus stable `session_user`, routine configuration, planner-support metadata, `refcursor` type identity, and cross-call session-portal results used by the focused compiler and engine tests.

## Protocol client matrix

`clients/run.sh` builds pinned psycopg, pgx, and node-postgres images, provisions a password-authenticated role in a running PostgreSQL 18.4 container, checks the deterministic operation/version evidence from each driver against `clients/expected.json`, and reruns the same operations against the server fixture assembled from `uqa-pg-wire`. The matrix covers prepared reuse, binary formats, COPY in and out, failed-transaction rollback recovery, and one-connection pool reuse; it also runs the existing PostgreSQL 18 psql/libpq protocol 3.0/3.2 suite.

The default container name is `pg-parity`, the default published PostgreSQL port is `15432`, and the runner uses the Docker runtime's host-gateway alias. Override `UQA_PG18_WIRE_CONTAINER`, `UQA_PG18_ORACLE_PORT`, or `UQA_PG18_DOCKER_HOST` for another local runtime, then run:

```sh
bash tests/parity/pg18/clients/run.sh
```

## Command CTE and Simple Query oracles

`cte_commands_oracle.expected.json` contains 98 PostgreSQL 18.4 statements covering data-modifying CTE result types, snapshots, statement effects, and diagnostics. `cte_command_composition_oracle.expected.json` adds 56 statements covering MERGE CTE scopes in automatic views and privilege analysis, statement-trigger order and snapshots, validation before trigger effects, SQL-standard routine dependencies, quoted rewrite-rule column names, and qualified function output labels. `command_completion_oracle.expected.json` contains 105 Simple Query messages covering ordered command tags and transaction boundaries. Engine tests execute all three fixtures on memory and SQLite, and separate SQLite tests verify bound UPDATE and MERGE routines after reopen and relation rename.

The fixtures record SQL input, PostgreSQL version, ordered command tags, primary errors and SQLSTATEs, column labels and type OIDs, and rows. Reproduce a fixture by passing its JSON to `capture_command_completion_oracle.py --rows` in a fresh PostgreSQL 18.4 database through `PG_COMPLETION_CONNECTION`; the composition fixture also requires a fresh `merge_actor` role name. The capture script uses libpq and preserves each case as one Simple Query message.

```sh
cargo test -p uqa-engine --test integration sql_cte_commands
cargo test -p uqa-engine --test integration sql_simple_query
```

## Domain deletion oracle

`domain_drop_oracle.expected.json` contains 208 PostgreSQL 18.4 cases covering domain deletion, schema ownership transfer, namespace access, exact command tags and errors, type/column/index/routine/view dependency cascades, multi-target atomicity, and transaction boundaries. The `domain_drop` engine tests run it on memory, SQLite, and forced-spill execution; a separate SQLite test covers ownership and dependency restoration, sibling-engine refresh, stable domain identity, and durable reopen.

Reproduce the transcript with `capture_command_completion_oracle.py --rows` in a fresh PostgreSQL 18.4 database named `uqa`, with fresh `domain_drop_*` role names and a superuser connection in `PG_COMPLETION_CONNECTION`. The database name is significant because the ownership cases grant CREATE on that database. The checked-in JSON itself is accepted as input, and the capture tool verifies the first `SELECT version()` before writing reference evidence.

## Stored routine column rename oracle

`stored_column_rename_oracle.expected.json` contains 109 PostgreSQL 18.4 cases covering column renames in SQL-standard query and mutation-command routines, functions and procedures, aliases, CTEs, subqueries, joins, preserved result names, late-bound bodies, target errors, ownership, and reuse of the old name. The `stored_column_rename` tests run it on memory, SQLite, and forced-spill engines; a separate SQLite lifecycle test checks rollback, cross-engine refresh, and durable reopen. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database and a fresh `stored_column_owner` role name.

## Stored routine column deletion oracle

`stored_column_drop_oracle.expected.json` contains 196 PostgreSQL 18.4 cases covering DROP COLUMN RESTRICT and CASCADE, query and mutation-command routines, generated columns, views, owned sequences, indirect routine/domain/default/CHECK dependencies, authority, missing columns, multi-action atomicity, and savepoints. MERGE cases distinguish column reads from write-only destinations and verify retired writes, skipped nextval evaluation, preserved routine/sequence dependencies, implicit INSERT destination lists, command CTEs, procedures, repeated name reuse, and persistent domain coercion dependencies while excluding DEFAULT assignments and omitted destinations. The `stored_column_drop` tests run the transcript on memory, SQLite, and forced-spill engines, with separate direct-API, rollback/refresh/reopen, and legacy target-identity migration tests.

Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows` in a fresh PostgreSQL 18.4 database through a superuser `PG_COMPLETION_CONNECTION`. The `stored_column_owner` and `stored_column_outsider` role names must be unused. The first SELECT version() is verified before reference evidence is written.

## Stored routine source aliases after column deletion

`stored_column_alias_drop_oracle.expected.json` contains 186 PostgreSQL 18.4 cases covering positional source aliases after unread-column deletion, table and nested join input shapes, subqueries, CTEs, lateral and FULL/USING joins, added columns, old-name reuse, expanded projections, routine replacement, table-function star projections, zero-column table sources, query and mutation-command functions/procedures, late-bound SQL string bodies, owner authority, multi-action rollback, and domain/function/schema/sequence cascades. Sequence cases verify creation-bound regclass constants in stored and virtual generated columns, defaults and CHECK constraints, rename, old-name recreation, RESTRICT diagnostics, and savepoint restoration. The `stored_column_alias_drop` tests run the transcript on memory, SQLite, and forced-spill engines; four lifecycle tests cover direct Rust column deletion, rollback, observer refresh, initial-open source/regclass migration, and durable reopen.

Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows` in a fresh PostgreSQL 18.4 database through a superuser `PG_COMPLETION_CONNECTION`, with an unused `alias_column_owner` role name. The first SELECT version() is verified before reference evidence is written.

## Prepared analysis and session metadata oracles

The prepared-statement fixtures compare PostgreSQL 18.4 command tags, SQLSTATEs and primary diagnostics, result names and type OIDs, and ordered text values. `prepared_parameters_oracle.expected.json` retains 125 execution and lifecycle cases. `prepared_analysis_oracle.expected.json` adds 53 preparation and fixed-descriptor cases on memory, SQLite, and forced-spill engines; `ordered_parameter_inference_oracle.expected.json` adds 178 ordered inference cases; `static_cast_analysis_oracle.expected.json` checks 2917 preparation-time casts; `static_operator_analysis_oracle.expected.json` checks 4207 preparation-time binary operator cases; and `prepared_signatures_metadata_oracle.expected.json` checks 40 function-signature, original-source, zero-column result, and read-only metadata cases. Separate integration tests verify callback registration does not bypass fixed result validation and that changing a scalar callback to an aggregate invalidates its cached plan.

Reproduce each transcript by passing its JSON to `capture_command_completion_oracle.py --rows` through a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database. The reference image is `postgres@sha256:22c89fe0d0f507606260237fd55e51f6137f58b2d5bcf6152242b96d9fe8f9a4`. The operator and cast signature tables in `uqa-execution` come from this image's `pg_catalog.pg_operator` and `pg_catalog.pg_cast`; the fixtures test their use during semantic analysis without running the prepared expressions.

```sh
cargo test -p uqa-engine --test integration sql_prepared
```

`constant_planning_oracle.expected.json` contains 62 PostgreSQL 18.4 cases for constant arithmetic, typed results, CASE and Boolean evaluation order, COALESCE, relation and column error precedence, deferred view planning, zero-parameter EXECUTE, and distinct scalar-subquery namespaces in ON CONFLICT and RETURNING. `prepared_plan_error_order_oracle.expected.json` adds 16 cases for argument errors preceding body planning and for plan-use counters after planning failures. The engine integration target runs both fixtures through the existing prepared-statement oracle helper, and the PostgreSQL server target compares them over a real TCP connection.

`rule_input_planning_oracle.expected.json` contains 66 PostgreSQL 18.4 cases for suppressed commands, unused NEW inputs, rule RETURNING diagnostics, and command tags from same-kind versus different-kind INSTEAD actions, ALSO actions, multiple actions, UPDATE FROM, and automatic views. The engine target runs this fixture on memory and SQLite, and the server target runs it over TCP; a separate wire assertion verifies primary-message and hint fields.


`prepared_plan_selection_oracle.expected.json` contains 84 PostgreSQL 18.4 cases for automatic and forced custom/generic selection, plan-use counters, argument errors, planning errors, and invalidation. `prepared_plan_cost_oracle.expected.json` contains 60 cases over a 1,000-row indexed relation with a 999:1 distribution: rare keys retain custom plans while common keys switch to generic plans. `prepared_plan_settings_oracle.expected.json` contains 53 cases for enum metadata, exact invalid-value errors, SET DEFAULT completion, and local/session changes across savepoints, commit, rollback, and RESET ALL. `prepared_plan_types_oracle.expected.json` contains 25 cases for scalar and array types, domain identity, typed NULLs, constraint diagnostics, and smallint overflow in both plan modes. The existing engine integration target and server TCP target run these fixtures; selection and skewed-data fixtures also run against SQLite. The skewed-data transcript was recaptured from PostgreSQL 18.4 after reducing its setup from 10,000 to 1,000 rows: all 60 cases retain the same custom/generic plan counters, mode transitions, SQLSTATEs and result types, while the common-key row count changes from 9,999 to 999. Each TCP transcript has its own test; the 20-second socket read deadline is unchanged.

```sh
cargo test -p uqa-engine prepared
cargo test -p uqa-pg-server --test integration prepared_plan_
```

## Type lifecycle oracle

`type_lifecycle_oracle.expected.json` contains 256 PostgreSQL 18.4 cases covering `ALTER TYPE | DOMAIN` renames, schema moves and ownership changes, `GRANT | REVOKE USAGE` with `typacl` and `has_type_privilege`, `USAGE` enforcement, stored references that follow renames, the details of `DROP TYPE | DOMAIN` and `DROP ROLE`, search-path visibility of type names, and the notices of those commands. The `sql_type_lifecycle` tests run it on memory and SQLite engines, and the PostgreSQL server target replays it over TCP. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database, with unused `tl_owner`, `tl_user` and `tl_other` role names.

## Catalog dependency oracle

`collation_join_oracle.input.json` compares joined rows under declared and explicitly overridden collations. It covers hash joins with duplicate and NULL keys, outer joins, computed expressions, arrays, MERGE and a 64 kB work memory limit. ROW comparisons exercise field-specific ordering, NULLs, short-circuit evaluation, collation conflicts and nested records. Capture it against a fresh PostgreSQL 18.4 database with `capture_command_completion_oracle.py --case-ids --rows --details`.

`collation_foreign_key_oracle.input.json` exercises column collations in foreign-key declarations, lookup, validation and referential actions, including deferred and temporal keys. Capture it in a fresh PostgreSQL 18.4 database after `CREATE EXTENSION btree_gist` with `capture_command_completion_oracle.py --case-ids --rows --details`. The expected file records the server version, command completions, result rows and diagnostics.

`catalog_dependencies_oracle.expected.json` contains 74 PostgreSQL 18.4 cases covering `pg_depend` and `pg_shdepend` for enums, domains, tables with defaults, generation expressions, checks, keys, indexes, inheritance, partitions, foreign keys, triggers and rules, and for views, materialized views, sequences and routines; the details of `DROP TYPE`, `DROP DOMAIN` and `DROP ROLE`; `pg_describe_object`; and what cascading type and domain drops remove. The queries describe objects instead of printing OIDs, order rows by the bytes of the descriptions so that the database collation does not matter, and leave out TOAST objects and the internal triggers of foreign keys, whose names contain OIDs. The `catalog_dependencies` tests run it on memory and SQLite engines, and the PostgreSQL server target replays it over TCP. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database, with unused `dep_owner` and `dep_user` role names.

## Drop dependency oracle

`drop_dependencies_oracle.expected.json` contains 184 PostgreSQL 18.4 cases covering what `DROP TABLE`, `DROP VIEW`, `DROP MATERIALIZED VIEW`, `DROP SEQUENCE`, `DROP FUNCTION`, `DROP INDEX`, `DROP SCHEMA`, `DROP TYPE`, `DROP DOMAIN`, `DROP TRIGGER`, `DROP RULE`, and `ALTER TABLE ... DROP COLUMN` and `DROP CONSTRAINT` remove and report with and without `CASCADE`: the error, detail and hint of a restricted drop, the refusal to drop a part of another object, the notice of a cascading drop, and the objects that remain. Each drop runs in a transaction that is rolled back, and the remaining objects are described as `pg_describe_object` names them and ordered by the bytes of the descriptions. The `drop_dependencies` tests run it on memory and SQLite engines, and the PostgreSQL server target replays it over TCP. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

## ALTER COLUMN diagnostics oracle

`alter_column_diagnostics_oracle.expected.json` contains 74 PostgreSQL 18.4 cases covering the checks `ALTER TABLE ... ALTER COLUMN` makes before it changes a default, a generation expression, a type or a `NOT NULL` constraint: missing and system columns, identity and stored or virtual generated columns with their hints, `DROP EXPRESSION IF EXISTS` notices, and columns that a partition or an inheritance child takes from its parent, including `ONLY` on a partitioned table. The `alter_column_diagnostics` tests run it on memory and SQLite engines, and the PostgreSQL server target replays it over TCP. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

## Window frame oracle

`window_frames_oracle.expected.json` contains 75 PostgreSQL 18.4 cases covering window frames and window functions: running aggregates over the default `RANGE` frame, whose peers share one result; `ROWS`, `RANGE`, and `GROUPS` frames with `CURRENT ROW`, offset, and unbounded bounds; `RANGE` offsets over nullable `integer` keys in both directions and NULL placements, and over `numeric` and `date` keys with numeric and `interval` offsets; `EXCLUDE CURRENT ROW`, `GROUP`, `TIES`, and `NO OTHERS`; `first_value`, `last_value`, and `nth_value` over peers, fixed frames, empty frames, and exclusions; `rank`, `dense_rank`, `percent_rank`, `cume_dist`, `row_number`, `ntile`, `lag`, and `lead`; aggregates with `FILTER` over windows; named window references; and the frame, offset, argument, and window-reference errors, with the errors for `FILTER`, `DISTINCT`, aggregate `ORDER BY`, and `WITHIN GROUP` on window calls and ordinary functions. Cases that depend on the order of peers read from a subquery sorted by the ordering key and `id`, which PostgreSQL's window sort keeps. Correlated bounds are checked on empty and populated input, including a scalar subquery in the bound. The `sql_window_frames` tests run it on memory and SQLite engines. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

## Aggregate NULL and enum oracle

`aggregate_nulls_oracle.expected.json` contains 55 PostgreSQL 18.4 cases covering aggregates over NULL inputs and enum values: `array_agg`, `json_agg`, `jsonb_agg`, and `string_agg` with `ORDER BY`, `DISTINCT`, `FILTER`, empty inputs, and window frames; array accumulation of arrays and its dimensionality and NULL errors; domain element types; and `min`, `max`, `count`, `mode`, `percentile_disc`, `enum_range`, grouping, ordering, and window aggregates over an enum with a label inserted before an existing one, together with the undefined `sum`, `avg`, and domain `max` calls. The `sql_aggregate_nulls` tests run it on memory and SQLite engines. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

## Boolean condition oracle

`boolean_conditions_oracle.expected.json` contains 45 PostgreSQL 18.4 cases covering `coerce_to_boolean`: `unknown` literals read as boolean input, including prefixes, surrounding spaces and invalid text, in `WHERE`, `HAVING`, `JOIN ... ON`, searched `CASE`, `AND`, `OR`, `NOT`, and aggregate `FILTER`; the `42804` error each of these constructs reports for an integer, text, or `bigint` condition; a domain over `boolean`; the simple `CASE` form, whose values are compared rather than tested; and `UPDATE` and `DELETE` qualifications. The `sql_boolean_conditions` tests run it on memory and SQLite engines. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

## Interval arithmetic oracle

`interval_arithmetic_oracle.expected.json` contains 58 PostgreSQL 18.4 cases covering interval arithmetic: `interval * float8`, `float8 * interval`, and `interval / float8` with integer, numeric, and float factors, whose fractional months and days cascade downward through `TSROUND`; division by zero (`22012`) and NaN, infinite, and overflowing factors (`22008`); interval addition, subtraction, and negation that overflow or land on the field values reserved for infinity; `time` and `time with time zone` plus or minus an interval, which ignore its months and days and wrap the 64-bit sum; date and timestamp results out of range; `justify_hours`, `justify_days`, and `justify_interval` with their argument resolution error; and `sum` and `avg` over `interval` with grouping, NULL and empty input, `DISTINCT`, `FILTER`, window frames, and overflow. The `interval_arithmetic` tests in `pg18_semantics` run it on memory and SQLite engines. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

## Function SQL body oracle

`function_sqlbody_oracle.expected.json` contains 99 PostgreSQL 18.4 cases covering `pg_get_function_sqlbody`: `RETURN` bodies printed on one line, including a scalar subquery and `CASE`; `BEGIN ATOMIC` bodies of `SELECT`, set operations, `VALUES`, `WITH`, `INSERT` with single-row, multi-row, `SELECT`, and `DEFAULT VALUES` sources, `ON CONFLICT` arbiters, predicates, constraints, `DO NOTHING`, and `DO UPDATE` with `EXCLUDED`, `UPDATE` with `FROM`, aliases, and a multiple-column row assignment, `DELETE` with `USING`, `MERGE` with every action kind and `BY TARGET`, and `RETURNING *`; parameters printed by name and qualified by the routine's name when the statement has a range table; star expansion over `USING` joins; the positional naming of SQL-standard body parameters after an output parameter; the `42P13` final-statement check; a `regprocedure` input error; and a view whose sublinks omit the `?column?` name. The `function_sqlbody` catalog tests run it on memory and SQLite engines. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

`relation_creation_namespace_oracle.expected.json` contains 54 PostgreSQL 18.4 cases covering where a new relation goes and the persistence it takes: `TEMP` tables, views, sequences, CTAS and `SELECT INTO` targets in an ordinary schema (`42P16`), before and after `IF NOT EXISTS` finds an existing relation; `UNLOGGED` tables and sequences in `pg_temp` (`42P16`), which still create and then forget the temporary namespace; tables, views, sequences, CTAS and `SELECT INTO` targets qualified with `pg_temp` or created while `pg_temp` leads, follows a missing schema in, or trails `search_path`; views over a temporary table with the temporary-view notice, including `CREATE OR REPLACE` and a schema-qualified view (`42P16`); CTAS existence checks with their notice and message; and relations refused in `pg_catalog` (`42501` with its detail), each of which uses one OID, while a missing column type fails first. The `relation_creation_namespaces` catalog tests run it on memory and SQLite engines. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

`event_definition_oracle.expected.json` contains 43 PostgreSQL 18.4 cases covering `pg_get_ruledef` in both forms and `pg_rules` for rules on every event with `ALSO` and `INSTEAD`, `NOTHING`, several actions, `INSERT ... SELECT`, `UPDATE`, `DELETE` and `NOTIFY` actions with and without a payload, and conditions with subqueries, `CASE` and enum constants, a quoted rule name and a relation outside the search path; `pg_get_triggerdef` in both forms for `WHEN` conditions with `IS DISTINCT FROM`, `IS NOT DISTINCT FROM`, `ANY` and `ALL`, `IN` lists, `LIKE`, casts, `CASE` and enum constants; the definitions after `ALTER TYPE ... RENAME VALUE` and `ALTER TABLE ... RENAME COLUMN`; and the rows the rules and triggers write afterwards. The `event_definitions` catalog tests run it on memory and SQLite engines. Reproduce it by passing the JSON to `capture_command_completion_oracle.py --rows --details --notices` with a superuser `PG_COMPLETION_CONNECTION` in a fresh PostgreSQL 18.4 database.

## Added column target checks

`add_column_checks_oracle.expected.json` contains 67 PostgreSQL 18.4 statements covering `ATExecAddColumn`: direct partition rejection before column checks, duplicate and system-column names before type and clause analysis, `IF NOT EXISTS` skip notices, missing relations, inherited additions, quoted names, and statement and savepoint rollback. The `add_column_checks_match_postgresql` integration cases replay the same transcript on memory, native SQLite, SQLite Key/Value and redb. Capture it in a fresh disposable PostgreSQL 18.4 database with `capture_command_completion_oracle.py --rows --details --notices`; the fixture records the capture script checksum and Docker image.

## Column type analysis

`alter_type_analysis_oracle.expected.json` contains 294 PostgreSQL 18.4 statements covering USING analysis before ALTER COLUMN TYPE target checks, direct inherited and partition-key rejection before type lookup, generated-column and identity-sequence precedence, nested argument diagnostics, assignment coercion, planning errors on empty tables, lazy CASE and COALESCE, volatile call counts and savepoint restoration. `column_type_analysis_matches_postgresql` replays it on memory, native SQLite, SQLite Key/Value and redb, then verifies the final row and declared types after durable reopen. Capture it in a fresh disposable PostgreSQL 18.4 database with `capture_command_completion_oracle.py --rows --details --notices`; the fixture retains compact capture provenance. Recursive and multiple-column row rewrites remain tracked by [#400](https://github.com/cognica-io/uqa-engine/issues/400).

## Domain constraint lifecycle

`alter_domain_constraints_oracle.expected.json` records 140 independent PostgreSQL 18.4 statements for the [#398](https://github.com/cognica-io/uqa-engine/issues/398) correction: CHECK and named NOT NULL additions, existing-value validation, NOT VALID and VALIDATE, constraint removal, dependent domains, array rejection, savepoint restoration and prepared checks. The domain lifecycle implementation in PR #402 passes all 140 statements on memory, native SQLite, SQLite K/V and redb, including durable reopen, per-constraint identities and volatile CHECK side effects. Four separate two-session latest-snapshot schedules pass on all three persistent providers. PR #403 verifies the remaining prepared-domain input lifetime and dependency reanalysis requirements, completing #398. Capture with `capture_command_completion_oracle.py --rows --details --notices` in a disposable PostgreSQL 18.4 database; the fixture records the capture checksum and image.

`domain_constraint_snapshots.expected.json` records four independently captured two-session PostgreSQL 18.4 schedules. CHECK and NOT NULL validation see a sibling session’s committed violation after REPEATABLE READ or SERIALIZABLE established an older ordinary-query snapshot. The provider regression replays these schedules and also verifies that successful validation does not advance ordinary query visibility.

### Prepared input lifetime and reanalysis

`prepared_input_invalidation_oracle.expected.json` preserves 371 independently captured PostgreSQL 18.4 statements for input lifetime, actual relation/routine dependencies, effective search path, rollback and explicit plan invalidation. `prepared_domain_invalidation_oracle.expected.json` preserves 51 statements for domain CHECK changes while unrelated prepared temporal inputs remain frozen. The permanent tables in these two transcripts disable automatic analysis so a background statistics update cannot reanalyze a prepared input between observations. PostgreSQL 18.4 produced the same rows, command tags, errors and notices for all 422 statements with this setting. Both fixtures pass on memory, native SQLite, SQLite Key/Value and redb in PR #403, including the prepared-domain acceptance required by #398.

`prepared_dependency_sessions.expected.json` records 81 steps across two PostgreSQL 18.4 sessions. They distinguish committed DML, unrelated DDL, referenced table, routine and view replacements, rollback, namespace invalidation and domain CHECK replacement with a retained temporal input. The tables disable automatic analysis. The second session runs `ANALYZE` on an unrelated table, then twice on the referenced table. Only the first change in the referenced table's measurements replaces the prepared input. The capture checksum is the SHA-256 of the schedules encoded as compact JSON with sorted keys. The fixture runs on native SQLite, SQLite Key/Value and redb.

`prepared_catalog_inputs.expected.json` adds 20 PostgreSQL 18.4 statements for enum scalar and array input identities through label rename, empty and bounded enum-array text output, and sequence input dependencies through relation rename. It uses the same command-completion capture script and records its checksum. The combined prepared-input reference contains 442 single-session statements and 75 two-session steps. The single-session references pass on all four providers, and the two-session references pass on the three persistent providers in PR #403.

## Session date input order

`datestyle_input_oracle.expected.json` records 55 independently captured PostgreSQL 18.4 messages for MDY/DMY/YMD inputs, short BC years, temporal modifiers, arrays, domains and ranges, exact setting diagnostics and normalization, local/savepoint restoration, prepared and cursor input lifetimes, stored domain constants with exactly-once array element checks, interval input modifiers and persistent reopening. Capture with `capture_command_completion_oracle.py --rows --details --notices` in a disposable PostgreSQL 18.4 database; the fixture retains compact provenance. The existing Engine integration harness replays it on memory, native SQLite, SQLite Key/Value and redb, with two observations after each persistent provider reopens.

`named_array_overloads_oracle.expected.json` records 29 independently captured PostgreSQL 18.4 messages for builtin/user array-call selection, written named argument order, Boolean option input and declared parameter types, modifier diagnostics, prepared metadata, stored view/routine output and persistent reopening. The fixture records the capture script and input hashes; the existing Engine provider harness replays all four durable definition observations after reopening.

`stored_regrole_validation_oracle.expected.json` records 39 independently captured PostgreSQL 18.4 messages for scalar role constants in stored definitions, partition-key dependencies, routine default/declaration/body error order, exact polymorphic-result DETAIL and CHECK diagnostics, and valid runtime/numeric/NULL/array exceptions. The provider harness also checks four successful catalog/value observations after persistent reopening; the fixture retains capture script and input hashes.

`create_table_foreign_key_order_oracle.expected.json` retains 58 independently captured PostgreSQL 18.4 messages for interleaved column/table foreign keys, repeated REFERENCES, names and catalog order, referenced-key errors, implicit sequence ownership, identity DEFAULT values, partition ancestry and failed statement rollback. Its capture script and input hashes are embedded as compact provenance. The SQL owner regressions and `catalog::pg18_constraint_lifecycle::foreign_key_order` verify all four providers and fifteen read-only observations after each persistent reopen.

`array_inspection_routine_identities_oracle.expected.json` contains 45 independent PostgreSQL 18.4 messages covering six array inspection routine identities, catalog attributes, typed/empty/NULL arrays, lower bounds, invalid calls, user overloads, stored expressions and EXECUTE denial/grant/rollback. The owning Execution metadata regression and `pg18_semantics::array_inspection_identities` verify the reference on all four providers, with seven observations retained across persistent reopening.

`temporary_materialized_views_oracle.expected.json` records 34 PostgreSQL 18.4 creation, catalog, refresh, rollback, rename, dependency and deletion messages plus three observations from a fresh PostgreSQL connection. `sql_views::temporary_materialized` replays creation on all four providers, then verifies independent same-named session objects and fresh reopen on native SQLite, SQLite Key/Value and redb. Execution publication tests reject every durable-write attempt for temporary definitions, populated rows and unpopulated snapshots.

`temporary_foreign_tables_oracle.expected.json` records 38 PostgreSQL 18.4 messages and two fresh-connection observations for temporary foreign definitions, serial sequences, catalog fields, grants, refresh, rename, rollback, dependencies and DISCARD. `sql_foreign_ddl::temporary` verifies the transcript on all four providers and independent session rows and reopening on the three persistent providers. `temporary_foreign_role_dependencies_oracle.expected.json` independently records seventeen two-session commands; the role-lease regression compares command tags, SQLSTATE and primary messages through grants, uncommitted revoke, rollback, owner transfer and DISCARD. Peer catalog names and DETAIL remain part of the original shared temporary namespace/catalog task.

`builtin_schema_storage_oracle.expected.json` records 39 PostgreSQL 18.4 messages and nine fresh-connection observations for user tables, indexes, views, materialized views, sequences and foreign tables in `information_schema` and `ag_catalog`, plus rename, schema grants, search-path creation and rollback. The disposable reference database preinstalls `ag_catalog` and the metadata-only `memory_fdw` wrapper to match UQA’s initial namespaces and available FDWs. `catalog::relation_creation_namespaces::builtin_storage` replays the initial transcript on all four providers and checks secondary sessions and persistent reopen. Execution owner tests cover one-time initialization, authority preservation, read-only restoration and identity conflicts; Engine state tests verify complete rollback after a later restoration failure on all three persistent providers.

`multi_column_assignment_oracle.expected.json` records 72 initial PostgreSQL 18.4 Simple Query messages and five durable observations for grouped subquery assignments. It includes UPDATE, conflict updates, MERGE, duplicate output names, no-row NULLs, width/type/cardinality diagnostics, original-row subscript inputs, volatile effect counts, correlated VALUES and UNION ALL, automatic views, rule substitution, prepared statements and SQL/PL/pgSQL bodies. The engine's existing integration harness replays the initial transcript on every provider and reopens the three persistent providers before replaying the durable observations. The compact fixture carries the Docker capture script and input hashes; local build and diagnostic logs remain outside the repository.

`foreign_wrapper_oracle.input.json` and its independent PostgreSQL 18.4 expected transcript cover wrapper creation, exact validator selection, ordered options, callback authority/effects, dependency deletion and missing-reference retention across fresh connections. All 84 messages now pass on every provider and persistent reopen, without catalog exclusions. `foreign_catalog_oracle.*` adds 22 independently captured messages for relation/type/attribute metadata, owner references, option order and direct wrapper RESTRICT/CASCADE, authority, notices and rollback. `raise_options_oracle.*` records twenty messages for ERRCODE/MESSAGE/DETAIL/HINT evaluation and transport. `membership_sets_oracle.*` records twenty messages distinguishing rejected set-valued individual IN comparisons from legal scalar-array expansion, including input-error order and prepared/user calls. Each expected fixture retains its capture script and input hashes; generated diagnostic logs remain outside the repository.

## Record comparisons in array builtins

`array_record_comparisons_oracle.input.json` and its independent PostgreSQL 18.4 expected transcript contain 106 messages covering sorting, position searches, removal and replacement, named and anonymous records, nested arrays and records, typed NULLs, unsupported field operators, deciding prefixes, diagnostic operand order and start-position validation. The reference distinguishes equality from ordering for `refcursor`, `xid`, `aclitem`, `pg_node_tree`, `int2vector` and `void`, and verifies the corresponding named-composite cases. They also retain composite/domain identity through casts to the resolved record pseudotype, quoted qualified names and a user type named `record`. The existing Engine integration submodule `queries::sql_composites::array_comparisons` replays all four providers and six stored-array/view observations after persistent reopening. Capture with `capture_command_completion_oracle.py --rows --details --notices` in a disposable database; the expected fixture embeds the collector and input hashes, image identity and a separate fresh-connection observation checksum.

## Catalog cast qualification and retained type identity

`catalog_cast_qualification_oracle.input.json` and its independently captured PostgreSQL 18.4 transcript contain 85 cases for parser-selected namespaces, quoted identifiers, builtin-name shadowing, domain checks, modifiers, generated domain arrays, prepared metadata and stored views/routines. Internal char cases cover byte input, signed integer casts, unsigned comparison and retained scalar, array and composite values. The existing Engine integration submodule `queries::catalog_cast_qualification` passes all four providers and ten fresh-connection observations after persistent reopening. Capture with `capture_command_completion_oracle.py --rows --details --notices`; the fixture retains collector/input hashes, Docker image identity and a separate fresh-connection checksum.

## Typed view mutation results

`typed_view_returning_oracle.input.json` and its independent PostgreSQL 18.4 transcript contain 21 cases for typed view INSERT VALUES/SELECT, rule OLD/NEW rows and RETURNING, validated INSTEAD OF trigger results, fresh text input, NULL suppression, incompatible descriptor details and rollback. All four providers pass the existing `sql_views::common_coercions` integration replay, including three independently captured fresh-connection observations after reopening persistent providers. Capture with `capture_command_completion_oracle.py --rows --details --notices`; the expected fixture retains input and collector hashes, Docker image identity and the fresh-connection checksum.

## Declared composite comparison capabilities

`composite_comparison_capabilities_oracle.input.json` and its independent PostgreSQL 18.4 transcript retain 77 cases, including three fresh-connection observations, for declared equality/ordering, empty inputs, nested named types, anonymous reached-field comparisons, exact SQLSTATE/DETAIL/HINT, constant and mixed keys, admitted ROW assignment, equality-only DISTINCT and spilled grouping. The existing `queries::sql_composites::comparison_capabilities` submodule replays each provider and reopens persistent storage for the fresh-connection cases. Capture with `capture_command_completion_oracle.py --rows --details --notices`; compact provenance includes collector/input hashes, the Docker image and a fresh-connection checksum.

## LATERAL diagnostic origins

`lateral_positions_oracle.input.json` and its PostgreSQL 18.4 transcript cover 29 observations for forbidden RIGHT/FULL references in table functions, ROWS FROM, subqueries, VALUES and qualified stars. They retain exact primary, DETAIL, HINT, POSITION, internal-position and internal-query fields, including repeated reference names, Unicode, batched requests, PREPARE, views, atomic routines, quoted/escaped routine bodies and ambiguous or continued source literals, and deferred validation at invocation. The invocation diagnostic is also replayed after each persistent reopen. Capture in a fresh reference database with `capture_command_completion_oracle.py --rows --details --notices --positions --context`. The existing `sql_lateral::functions` Engine submodule replays the same transcript on memory, native SQLite, SQLite Key/Value and redb; SQL owner tests verify that both admitted and ordinary plan production retain transient origins without changing stored reference identity.

## Selected aggregate identity and star arguments

`function_star_oracle.input.json` and its expected file capture 28 independent PostgreSQL 18.4 observations through `capture_command_completion_oracle.py --rows --details`. The Engine `queries::projection_demand` module replays scalar-star diagnostics, qualified and whole-row counts, same-name user scalars, numeric and collection aggregates, FILTER, DISTINCT, grouping, windows, ordered sets and empty inputs on memory, native SQLite, SQLite Key/Value and redb; the persistent providers reopen before 24 retained observations. SQL owns zero-argument star decoding and selected routine validation, Planner retains that identity when recomputing aggregate execution, and Execution tests the qualified streaming kernels without retaining or spilling input rows.

`empty_derived_scope_oracle.input.json` and its expected file retain 29 independent PostgreSQL 18.4 observations for anonymous zero-column relation scopes, captured with `capture_command_completion_oracle.py --rows --details`. The `queries::projection_demand` regression covers whole-row nesting versus ROW-star expansion, LEFT/RIGHT/FULL/LATERAL presence, correlation, aliases, CTEs, zero-width UNION ALL, missing fields and excess aliases, stored views and prepared parameters on all four providers; persistent providers replay 27 observations after reopening. Input and capture-script hashes remain embedded in the expected fixture.

`grouping_output_demand_oracle.input.json` and its expected file capture thirteen PostgreSQL 18.4 observations using `capture_command_completion_oracle.py --rows --details`. They cover row-count consumers of grouped output aliases, ordinals, expressions, grouping sets, ROLLUP/CUBE, CTEs, joined inputs, input-column precedence, unused errors, reached errors and empty inputs. The existing `queries::projection_demand` submodule replays all observations on memory, native SQLite, SQLite Key/Value and redb and after each persistent reopen.

`foreign_user_mapping_catalog_oracle.input.json` and its expected file capture 186 PostgreSQL 18.4 statements with `capture_command_completion_oracle.py --case-ids --rows --details --notices`. They cover the private and public catalogs, role-dependent option visibility, stable mapping OIDs, retired server dependencies, cascading USAGE grants, independent grant paths, effective privileges after DROP OWNED, foreign-table creation and permission diagnostics. The Engine integration suite replays the capture on memory, native SQLite, SQLite KV and redb.

### Catalog row types

`catalog_row_types.tsv` contains the relation, row type and array type OIDs and attribute nullability from PostgreSQL 18.4. Each character in `required` corresponds to one attribute in declaration order. Capture the reference from an initialized PostgreSQL database with `psql -XqAt` and the following query.

```sql
COPY (
    SELECT c.relname AS relation, c.oid AS relation_oid, c.reltype AS row_type,
           t.typarray AS array_type,
           (SELECT string_agg(CASE WHEN a.attnotnull THEN 't' ELSE 'f' END, '' ORDER BY a.attnum)
            FROM pg_catalog.pg_attribute AS a
            WHERE a.attrelid = c.oid AND a.attnum > 0) AS required
    FROM pg_catalog.pg_class AS c
    JOIN pg_catalog.pg_type AS t ON t.oid = c.reltype
    WHERE c.relnamespace = 'pg_catalog'::regnamespace
    ORDER BY c.relname COLLATE "C"
) TO STDOUT WITH (FORMAT csv, DELIMITER E'\t', HEADER true);
```
