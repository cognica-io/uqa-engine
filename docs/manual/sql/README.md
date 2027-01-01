# Supported SQL

UQA Engine parses PostgreSQL 18 SQL syntax with `libpg_query`, compiles supported statements into UQA Engine AST and plans, and executes them inside the embedded engine. Syntax acceptance does not imply complete PostgreSQL server behavior; this manual states the implemented contract.

## Reference map

| Document | Coverage |
| --- | --- |
| [Data types](01-data-types.md) | Scalar, temporal, JSON, array, vector, tensor, NULL, and conversion behavior |
| [DDL](02-ddl.md) | Schemas, tables, constraints, indexes, views, sequences, and foreign tables |
| [Queries and DML](03-queries-and-dml.md) | `SELECT`, joins, CTEs, grouping, windows, set operations, and mutations |
| [Expressions and functions](04-expressions-and-functions.md) | Operators, scalar functions, aggregates, windows, and table functions |
| [Analyzer SQL](05-analyzers.md) | Analyzer JSON, lifecycle functions, field phases, GIN binding, and diagnostics |
| [Retrieval SQL](06-retrieval.md) | Full-text, vector, hybrid, learned, and model retrieval functions |
| [Graph SQL and Cypher](07-graph.md) | Named graphs, Cypher, RPQ, traversal, and centrality |
| [Transactions and routines](08-transactions-and-routines.md) | Transactions, prepared statements, session settings, SQL functions, PL/pgSQL, procedures, triggers, and rewrite rules |
| [Compatibility](09-compatibility.md) | Verified PostgreSQL alignment, open compatibility bugs, and UQA-specific extensions |

## Statement summary

| Family | Implemented statements |
| --- | --- |
| Query | `SELECT`, `VALUES`, `WITH`, `WITH RECURSIVE`, `UNION`, `INTERSECT`, `EXCEPT` |
| Mutation | `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `TRUNCATE` |
| Relation DDL | `CREATE TABLE`, `CREATE TABLE AS`, `ALTER TABLE`, `DROP TABLE`; view and materialized-view creation, alteration and deletion; `REFRESH MATERIALIZED VIEW` |
| Namespace DDL | `CREATE SCHEMA`, `ALTER SCHEMA`, `DROP SCHEMA` |
| Type DDL | [Enum](02-ddl.md#enum-types) and [composite](02-ddl.md#composite-types) `CREATE TYPE`, `ALTER TYPE`, `DROP TYPE`; `CREATE DOMAIN`, `ALTER DOMAIN`, `DROP DOMAIN` |
| [Publications](02-ddl.md#publications) | `CREATE PUBLICATION`, `ALTER PUBLICATION` and `DROP PUBLICATION` select tables, columns, row filters and published actions |
| Index DDL | `CREATE INDEX`, `ALTER INDEX`, `DROP INDEX` for B-tree, hash, GIN, IVF, HNSW, and DiskANN. See [B-tree expression keys](02-ddl.md#relational-b-tree-indexes) and [hash indexes](02-ddl.md#hash-indexes) |
| Sequence DDL | `CREATE SEQUENCE`, `ALTER SEQUENCE`, `DROP SEQUENCE`; [identity column declarations and alterations](02-ddl.md#sequences) |
| Foreign data | [Creation, alteration and deletion](02-ddl.md#foreign-servers-and-tables) of foreign-data wrappers, servers, user mappings and foreign tables |
| Session and diagnostics | `SET`, `SHOW`, `DISCARD`, `LOAD`, `ANALYZE`, `EXPLAIN` |
| Transactions | `BEGIN`, `START TRANSACTION`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `RELEASE`, `ROLLBACK TO SAVEPOINT` |
| Prepared SQL | `PREPARE`, `EXECUTE`, `DEALLOCATE` |
| Routines and roles | `CREATE FUNCTION`, `CREATE PROCEDURE`, `CREATE OR REPLACE`, implemented `ALTER FUNCTION`/`PROCEDURE`/`ROUTINE` attributes and ownership, routine `GRANT`/`REVOKE`, `CREATE`/`ALTER`/`DROP ROLE`, `CREATE USER`, role-membership `GRANT`/`REVOKE`, legacy `ALTER GROUP ... ADD|DROP USER`, `SET ROLE`, `RESET ROLE`, `DROP FUNCTION`, `DROP PROCEDURE`, `DO`, `CALL` |
| Triggers and rewrite rules | `CREATE`/`CREATE OR REPLACE`/`DROP TRIGGER`, `ALTER TRIGGER ... RENAME`, `ALTER TABLE ... ENABLE`/`DISABLE TRIGGER`, `CREATE`/`CREATE OR REPLACE`/`DROP RULE`, `ALTER RULE ... RENAME`, `ALTER TABLE ... ENABLE`/`DISABLE RULE` |

Unsupported statement shapes fail with an error instead of silently discarding clauses.

## Function contract format

Function and feature references use one consistent contract order so a reader or LLM can distinguish syntax from executable behavior:

1. **Syntax** gives the implemented call shape rather than every PostgreSQL overload with the same name.
2. **Arguments** states each type and whether an operand is an SQL identifier, an expression, or a value.
3. **Result** states scalar type, support behavior, or table columns and types.
4. **Effects** states catalog, index, session, transaction, or persistence changes; read-only functions say so explicitly.
5. **Errors** states validation and unsupported shapes that fail.
6. **Example** is the smallest complete SQL example that demonstrates the contract.

Names in code font are canonical. Do not derive alternate spellings by splitting initialisms or component names: for example, analyzer JSON uses `html_strip` and `ascii_folding` exactly. A compatibility alias is documented only when the implementation registers it.

Arguments described as relation or column identifiers are SQL grammar, not string values. Parameters such as `$1` can replace values but cannot replace those identifiers. Relation-producing functions compose through `FROM`, aliases, joins, subqueries, and CTEs; they are not scalar expressions unless a function contract explicitly says otherwise.

Every fenced SQL block in this manual is checked by the `manual_sql_examples` integration test. Plain `sql` blocks must compile, `sql execute` blocks also run in source order against one in-memory engine per Markdown file, and `sql compile-fail` blocks must fail compilation. Unknown classifications and empty SQL blocks fail the test.

## Parameters

Use PostgreSQL positional placeholders:

```sql
SELECT id, title
FROM articles
WHERE status = $1 AND created_at >= $2
ORDER BY id;
```

`Engine::sql` receives a parameter slice in placeholder order. A placeholder is an expression value, not an identifier or SQL fragment. Bind untrusted values; select table, column, and ordering identifiers from trusted application metadata.

Vectors and tensors have explicit `SQLParam::vector` and `SQLParam::tensor` constructors. Scalar arrays can also be expressed with `ARRAY[...]` in SQL.

## Names and schemas

Unquoted identifiers follow PostgreSQL-style case folding. Double quotes preserve an identifier's spelling and can contain dots without turning them into name separators. UQA Engine supports schema-qualified names and `search_path`, but not cross-database three-part references.

```sql
CREATE SCHEMA app;
SET search_path TO app, public;
CREATE TABLE tasks (id INTEGER PRIMARY KEY);
SELECT current_schema();
```

## Literals and comments

The parser accepts ordinary SQL string, numeric, Boolean, NULL, byte, array, and dollar-quoted literals supported by the implemented expression compiler. Use `--` for a line comment and `/* ... */` for a block comment. Dollar quoting is especially useful for Cypher and routine bodies.

```sql
SELECT $$text containing 'quotes'$$ AS body;
```

## Ranked query columns

Retrieval predicates produce virtual columns such as `_score` and document support identities. Project `_score` only in a query that establishes ranked support, and order explicitly:

```sql
SELECT id, title, _score
FROM articles
WHERE text_match(body, 'embedded SQL')
ORDER BY _score DESC, id ASC
LIMIT 20;
```

## Diagnostics

Use `EXPLAIN` with optional `ANALYZE`, `VERBOSE`, and `FORMAT TEXT`, `JSON`, `XML` or `YAML`. Every format returns one column named `QUERY PLAN`. TEXT returns one text row per plan line; JSON, XML and YAML return one document row. An existing CREATE TABLE AS target skipped by IF NOT EXISTS has no TEXT rows and a format-specific marker in structured output. JSON has SQL type `json`, XML has SQL type `xml`, and TEXT/YAML have SQL type `text`. Prepared descriptions expose these identities before execution. JSON and YAML contain a sequence of query explanations; XML uses an `explain` document with a `Query` element. Each explanation contains the native UQA plan and available physical diagnostics.

For local table reads, the scan node identifies the relation and alias. An index scan also names the index and its search condition. An index-only scan can still fetch a document when a value is unavailable in the index. With `ANALYZE`, the direct index-only scan reports `Heap Fetches` from the reader. The physical execution record also counts `Index-only Rows`.

Equality joins show the selected outer and inner inputs. A hash join can build from either side without changing the column order of `SELECT *`. A merge join reads a unique index in key order and sorts the other input. `Sort Method` reports the algorithm actually used for that input. Independent scalar lookups appear as `InitPlan` children of the scan that uses their results. With `ANALYZE`, a child that the parent never needs has zero loops. `Rows Removed by Filter` counts rejected rows per loop at the scan that evaluated the filter. An index search that skips unrelated keys does not count those keys as filtered rows.

`COSTS` includes the native optimizer’s estimated startup and total cost, output row count and row width. Startup includes blocking work such as sorting, aggregation and the hash-join build; LIMIT and OFFSET account for the required fraction of streaming work. Row widths use analyzed SQL physical types and declared variable-width limits, with a fallback estimate where statistics are unavailable. These are native plan estimates rather than execution measurements. `COSTS FALSE` omits them in every format and skips the extra diagnostic estimation.

EXPLAIN retains option occurrences in source order. The last valid occurrence determines a setting, but an earlier invalid occurrence still fails when execution interprets it. Describing a prepared statement reads its FORMAT value without executing the body or interpreting other options. Bare format identifiers follow SQL identifier folding; quoted values preserve case. Execution checks options before optimizing or executing the analyzed body, so an invalid option cannot advance a sequence or apply an ANALYZE mutation. `EXPLAIN ANALYZE` executes its body once and has the body's ordinary transaction effects; use a transaction and rollback when those effects should be undone.

`SETTINGS` reports effective planning parameters that differ from their built-in boot values: `enable_indexonlyscan`, `plan_cache_mode`, `search_path` and `work_mem`. Transaction-local settings are observed before execution; rollback restores their preceding values. The engine's initial `work_mem=64MB` differs from the 4 MiB boot value and is therefore reported. Unrelated settings such as `statement_timeout` are omitted. `SUMMARY` includes measured planning time and, with ANALYZE, total execution time. It defaults to ANALYZE's value; `SUMMARY FALSE` suppresses both totals, independently of TIMING.

`MEMORY` reports the selected native executable's live storage immediately before execution. TEXT adds `Planning: Memory: used=...kB allocated=...kB`; JSON and YAML use `Planning` with `Memory Used` and `Memory Allocated`, and XML uses `Planning` with `Memory-Used` and `Memory-Allocated`. Values are rounded up to whole KiB. Used bytes cover live value layouts and payload lengths; allocated bytes also include unused container capacity. Shared retained constants count once, and only their resident buffers count after spilling. The option defaults to false and is independent of ANALYZE, SUMMARY, TIMING and BUFFERS. Prepared cache reuse reports the selected executable; skipped existing destinations have no planning memory. Observation uses the invoking memory allowance and cancellation scopes and does not execute the body. The [measurement boundary](../internals/02-planning-and-execution.md#native-planning-memory) excludes separately owned analysis/catalog and spill-file services, execution/output storage, allocator bookkeeping and opaque dependency capacities; the fields are not process totals or memory-limit peaks.

ANALYZE consumes query output through the ordinary consumer and discards rows after measurement. It retains the explained command's mutation and rollback semantics. Physical diagnostic fields, copied vector arguments, traversal paths, CTE lexical scopes and displayed planning settings retain their construction allowances. CTE scopes share their preceding lexical roots and borrow their original definitions. Plan formatting borrows those captured payloads and admits constructed strings, property containers, result column/type metadata and named row entries against the invoking session's retention allowance, checking its cancellation signals through result construction. A formatting error remains an ordinary statement failure and follows the enclosing transaction's recovery boundary.

`SERIALIZE TEXT` and `SERIALIZE BINARY` require ANALYZE and measure actual result encoding without sending rows to a client. Bare `SERIALIZE` selects TEXT; `SERIALIZE NONE` disables conversion. Each output row uses its declared SQL types, selected composite and array descriptors, live enum labels and session output settings. The reported `Serialization` output volume is the sum of PostgreSQL DataRow payloads, including column counts and NULL/field lengths, rounded up to whole KiB; it excludes transport headers. TIMING controls the conversion time field independently of SUMMARY. Encoding retains one row's output and current-field scratch under the invoking allowance; nested binary containers use admitted heap continuations. RETURNING is encoded as each mutation row is produced. A conversion or allocation failure stops later rows and AFTER statement triggers, then aborts through the ordinary transaction boundary. Internal CTE or routine results keep their own consumers. A binary output type without a send function, including `aclitem` and UQA's `vector`/`tensor` types, reports `42883` when the receiver first processes a row. Empty output and relation destinations such as CREATE TABLE AS serialize no client rows and report zero volume.

`EXPLAIN (GENERIC_PLAN)` accepts unbound positional parameters in ordinary SQL and infers their types from the explained statement. For example, `EXPLAIN (GENERIC_PLAN) SELECT $2::integer` needs no values for either position. Unknown parameter types and unused positions can remain unresolved when their expressions do not require a type. Conflicting occurrences and ambiguous operators still fail during analysis. The GENERIC_PLAN option is interpreted before ordinary body analysis when there are no supplied bindings; other option checks retain their normal order. Prepared statements keep native parameter inference and Bind requirements, including rejection of unresolved required declarations. GENERIC_PLAN cannot be combined with ANALYZE.

`EXPLAIN ANALYZE DECLARE` executes the source query without creating a cursor. `EXPLAIN EXECUTE` binds and explains the selected prepared query. CREATE TABLE AS and materialized-view bodies plan their source query and create the destination only with ANALYZE; WITH NO DATA leaves it empty. An existing target is checked before source planning. These destinations can be created in a read-only transaction, matching PostgreSQL, while the SQL read-only characteristic remains set and subsequent ordinary INSERT, UPDATE and DELETE remain forbidden.

`ANALYZE` collects optimizer statistics for the database or for named tables. Each table accepts a column list. Use `ANALYZE ONLY parent(id), other(amount)` to refresh the parent's statistics for `id` and analyze `amount` on the other table and its descendants. Standalone command options remain unsupported. See [Automatic analysis and column statistics](02-ddl.md#automatic-analysis-and-column-statistics) for per-table refresh thresholds and column targets.

```sql
ANALYZE articles;
EXPLAIN (ANALYZE, FORMAT JSON)
SELECT id FROM articles WHERE status = 'open';
```

The virtual `information_schema` and `pg_catalog` relations expose UQA Engine catalog state for inspection and compatibility, including durable logical roles in `pg_roles` and `pg_user` and per-grantor role-membership options in `pg_auth_members`. They are not a complete PostgreSQL system catalog.
