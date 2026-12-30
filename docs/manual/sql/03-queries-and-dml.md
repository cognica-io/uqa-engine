# Queries and DML

UQA Engine executes relational SQL together with retrieval and graph relations. This chapter covers ordinary query blocks and mutations; ranked predicates are detailed in [Retrieval SQL](06-retrieval.md).

## SELECT pipeline

A query block can contain projection, `FROM`, `WHERE`, grouping, `HAVING`, window expressions, distinct processing, ordering, offset, and limit.

Comparison keys must have the operators required by their declared types before optimization or execution. DISTINCT and grouping require equality; ORDER BY requires ordering, including an output column selected by its one-based position or alias. Window partition and order keys have the same requirements, even in an unused named window. Types such as `void` and `json` lack these operators and report SQLSTATE `42883`, including queries with no input rows or LIMIT 0. An ordinary output of either type and UNION ALL remain valid when they require no comparison.

Relation names are resolved through the current role's effective `search_path`, in which `$user` stands for the current role's name. An unqualified lookup skips schemas on which the role lacks `USAGE`, while a qualified name in an inaccessible schema raises `42501` before relation existence or column validation. The same namespace boundary applies to ordinary queries, `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`, supported relation DDL, trigger and rule targets, rule-action mutation targets, hierarchy parents, foreign-key references, and hard or soft `regclass` input. ACL revocation is observed by the next execution of a prepared statement. A stored view, materialized view, SQL-standard routine query body, declared cursor, or stored rule-action mutation target instead retains the exact relation identity authorized when it was bound, so executing it does not reinterpret the original schema-qualified text under the caller's `search_path`; string SQL remains dynamically resolved under its active invoker or definer identity.

Virtual catalog names use that same namespace order. When `pg_catalog` is absent from `search_path`, it is searched before the listed schemas; when explicitly listed, its position is respected. The session's temporary schema is searched first unless `pg_temp` or its actual schema name is explicitly positioned. `information_schema` and `ag_catalog` are searched for unqualified names only when listed. Quoted identifier case is preserved. Query rows and schemas, stored view and cursor sources, and `regclass` input/output resolve the same selected relation, including a user relation that precedes a virtual catalog relation. These namespace rules follow [PostgreSQL 18 schema search semantics](https://www.postgresql.org/docs/18/ddl-schemas.html#DDL-SCHEMAS-PATH).

```sql
SELECT department, count(*) AS employees, avg(salary) AS average_salary
FROM employees
WHERE active
GROUP BY department
HAVING count(*) >= 2
ORDER BY average_salary DESC NULLS LAST, department ASC
LIMIT 20 OFFSET 0;
```

Ascending order defaults to NULLS LAST and descending order defaults to NULLS FIRST. Use explicit `NULLS FIRST` or `NULLS LAST` when portability matters.

An output column without an alias is named as `FigureColname` names it: a column reference by its column, a function call by its function, a cast by its type, and an operator expression `?column?`. The operators the parser lowers to calls (`||`, `~`, `~*`, `!~`, `!~*`, `LIKE`, `ILIKE`, `SIMILAR TO`, `@>`, `<@`, `&&`, `@@`, `@?`, `->` and `->>`) are operators here too, so `SELECT a ~ 'b' FROM t` yields `?column?` while `SELECT regexp_like(a, 'b') FROM t` yields `regexp_like`, and `pg_get_viewdef` prints them as operators.

## System columns and hierarchy scans

A scan of an inherited or partitioned parent includes its physical descendants unless `ONLY` is specified. The PostgreSQL system column `tableoid` is an `OID` that identifies the physical relation which supplied each row. It can be selected, qualified, joined to `pg_catalog.pg_class`, and used in predicates. The `xmin` system column is an `XID` that identifies the transaction or savepoint subtransaction that wrote the current tuple version. `INSERT` and `UPDATE` assign it, `RETURNING` exposes it on the current, old and new images, and persistent reopen and `VACUUM FULL` preserve it.

The `ctid` system column has type `tid` and identifies a row version within its physical table. An update assigns the replacement a new address. `RETURNING old.ctid, new.ctid` exposes both versions on update, with a NULL old address on insert and a NULL new address on delete. Two partitions can use the same address, so select `tableoid` alongside `ctid` to identify a version across partitions. Full and incremental backups restore the addresses visible at the captured snapshot. A wildcard selects the declared table columns. Name a system column explicitly and qualify it with the input table's name or alias when selecting from a join.

```sql
SELECT e.event_id, c.relname AS physical_table
FROM events AS e
JOIN pg_catalog.pg_class AS c ON c.oid = e.tableoid
ORDER BY e.event_id;
```

Parent planner statistics aggregate the hierarchy members scanned by the parent. `ANALYZE parent` refreshes that combined column distribution, and a later mutation of a descendant invalidates the ancestor statistics so the next statistics read cannot reuse a stale parent estimate.

### Ordered pages

For keyset pagination, an index that supplies the requested order can stop as soon as enough rows pass the filter. Use a unique, non-null key to resume after the last row of the previous page. If the first page ended at ID 2, this query returns IDs 3 and 4.

```sql
CREATE TEMP TABLE page_events (id integer PRIMARY KEY);
INSERT INTO page_events VALUES (1), (2), (3), (4), (5);

SELECT id
FROM page_events
WHERE id > 2
ORDER BY id
LIMIT 2;
```

If several rows share an ordering key, include a unique tie-breaker in both the ordering and the continuation condition. For a nullable key, account for the specified null ordering in the continuation condition. A comparison such as `id > 2` excludes nulls even when `NULLS LAST` places them after 2.

When a sort is necessary, UQA Engine evaluates its keys before sorting. Volatile output expressions and expensive scalar expressions independent of a bounded sort run as the consumer requests rows. This includes rows skipped by `OFFSET` and the first nonmatching row inspected by `WITH TIES`.

### FETCH WITH TIES

`FETCH FIRST count ROWS WITH TIES` takes the requested prefix from the available ordered rows and extends it through every following row whose complete `ORDER BY` key is equal to the last requested row. `OFFSET` is applied first, an omitted count defaults to one row, and a zero count returns no rows.

```sql
SELECT player_id, score
FROM leaderboard
ORDER BY score DESC
FETCH FIRST 10 ROWS WITH TIES;
```

`WITH TIES` requires `ORDER BY`; otherwise UQA Engine raises SQLSTATE `42601`. A NULL count raises SQLSTATE `2201W` instead of behaving like an unlimited `LIMIT`.

A `LIMIT`, `OFFSET` or `FETCH` count can refer to parameters and to the columns of enclosing queries, but not to a column of its own query, even inside a subquery, which reports SQLSTATE `42P10`, `argument of LIMIT must not contain variables` (or `OFFSET`). The count of a set operation sees no output column of the operation.

## DISTINCT and DISTINCT ON

```sql
SELECT DISTINCT department
FROM employees
ORDER BY department;

SELECT DISTINCT ON (department)
    department, employee_id, salary
FROM employees
ORDER BY department, salary DESC, employee_id ASC;
```

`DISTINCT ON` keeps the first row under the supplied ordering for each key. Make the order complete and deterministic.

## Joins

Implemented join forms are inner, left outer, right outer, full outer, and cross joins.

```sql
SELECT e.employee_id, e.name, d.name AS department
FROM employees AS e
LEFT JOIN departments AS d ON d.department_id = e.department_id
ORDER BY e.employee_id;
```

Qualified joins accept `ON`, `USING (column, ...) [AS alias]`, or `NATURAL`, with exactly one qualification. `USING` emits the merged columns in list order, then the remaining left columns, then the remaining right columns; left, right, and full outer joins choose the merged value with PostgreSQL 18 semantics. The optional `USING` alias names only the merged columns and does not hide either input alias. `NATURAL` derives the `USING` list from common visible names in left-input order and becomes a cross join when there are no common names.

```sql
SELECT merged.id, l.left_value, r.right_value
FROM (VALUES (1, 'left')) AS l(id, left_value)
FULL JOIN (VALUES (1, 'right')) AS r(id, right_value)
USING (id) AS merged;
```

Duplicate or missing `USING` names, ambiguous common input names, and unsupported equality/common-type pairs are rejected with PostgreSQL SQLSTATEs before execution. Differently declared columns use the implemented PostgreSQL 18 common-type coercion matrix; collations, domains, user-defined equality operators, and the complete common-type matrix remain open.

Two distinct tables in different schemas can share a name in the same query. In `FROM stock.items JOIN sales.items USING (id)`, use `stock.items.qty` or `sales.items.qty` to select a particular input. The qualifier in `items.qty` or `items.*` is ambiguous (SQLSTATE `42P09`), even if only one table has a column named `qty`. Joining a table to itself requires distinct range names (SQLSTATE `42712`).

A table alias hides the original relation name within the query. In `FROM sales.orders AS o`, use `o.id` and `o.*`. A reference through the original name can produce SQLSTATE `42P01` and a hint naming the alias. The hint applies when the original name resolves to the selected relation. A common table expression or an earlier schema in the search path can give an unqualified name a different meaning. A schema-qualified column or star must refer to the selected, unaliased relation in that schema.

An alias after a parenthesized join names the complete shaped output and hides every input relation and `USING` alias from the enclosing query level. Its optional column aliases apply positionally after `USING` or `NATURAL` has placed merged columns first, may rename only an initial prefix, and are visible to later joins and LATERAL sources.

Inside the join, an `ON` condition still uses the input names. For a stored view, `pg_get_viewdef` preserves these references even when the join reuses an input alias. It also keeps the two sides of each `USING` key aligned. For example, a subquery with columns `x, x, x_1` joined on `x_1` prints the columns as `x, x_2, x_1` so the third column remains the key.

```sql execute
SELECT joined.joined_id, joined.left_value, joined.right_value
FROM ((VALUES (1, 'left')) AS l(id, left_value)
JOIN (VALUES (1, 'right')) AS r(id, right_value)
USING (id)) AS joined(joined_id);
```

## LATERAL

A lateral subquery or table function can depend on preceding `FROM` items:

```sql
SELECT t.id, series.value
FROM tasks AS t,
LATERAL generate_series(1, t.repeat_count) AS series(value)
ORDER BY t.id, series.value;
```

`LATERAL (VALUES ...)` evaluates every row expression with the current preceding row. Each output column uses the common type of its VALUES expressions, including mixtures of outer columns, constants and NULL. VALUES inside correlated scalar, EXISTS and IN subqueries uses the same enclosing-row scope.

```sql execute
SELECT t.a, v.x
FROM (VALUES (1), (2)) AS t(a),
LATERAL (VALUES (t.a), (t.a * 10)) AS v(x)
ORDER BY t.a, v.x;
```

A right input that references the current left row is evaluated for each such row. An independent table function or LATERAL source is evaluated once for the join, including when its expressions are volatile. RIGHT and FULL joins admit independent inputs and preserve each unmatched right row once; a right input that references the current left relation raises `42P10` because that correlation requires INNER or LEFT JOIN. References to an enclosing query remain available independently of the current join row. Dependency analysis preserves quoted identifier case: a local `"A"` or `"N"` does not hide a preceding `a` relation or `n` column.

Forbidden LATERAL reference diagnostics retain the one-based character position in the complete SQL request, including Unicode prefixes, earlier statements, PREPARE and definition-time view or routine binding. SQL string-body errors use the CREATE statement position when the body has an unambiguous matching literal; otherwise the diagnostic exposes the internal source and cursor, following PostgreSQL's routine error contract.

A LATERAL item anywhere inside a later explicit join can reference earlier comma-separated FROM items, including when it is that join's left operand. These preceding items remain at the same query level: a qualified name provided by both an earlier item and an input of the nested join raises `42P09`. A non-LATERAL subquery cannot read those preceding items; its error retains the unavailable namespace and the applicable LATERAL hint. UPDATE and DELETE source items cannot reference the mutation target, even with LATERAL.

```sql execute
SELECT a.n, r.n AS repeated, b.m
FROM (VALUES (1), (3)) AS a(n),
LATERAL (SELECT a.n) AS r
JOIN (VALUES (1), (3)) AS b(m) ON r.n = b.m
ORDER BY 1;
```

Use `FROM f() AS g(a,b)` to give the two fields of a composite domain result the names `a` and `b`. The aliases follow the live attributes of the base composite in declaration order. In an expression, `g` still has the domain type when no column has that name. A NULL result supplies NULL for every field. Expanding a result leaves the stored value unchanged.

The function returns one domain value per result and applies its constraints before field expansion. The final statement of a SQL function declared to return this domain must return one assignable column. Returning the individual fields as separate columns raises `42P13`.

```sql execute
CREATE TYPE line_item AS (sku text, quantity integer);
CREATE DOMAIN positive_item AS line_item CHECK ((VALUE).quantity > 0);
CREATE FUNCTION sample_item() RETURNS positive_item LANGUAGE SQL AS
    $$ SELECT ROW('pen', 2)::line_item::positive_item $$;
SELECT g.a, g.b, pg_typeof(g) FROM sample_item() AS g(a, b);
```

A scalar call can supply a row in `FROM [LATERAL] function(arguments) [WITH ORDINALITY] [AS alias(column)]`. Use a function name, optionally qualified by a schema, and the same SQL expressions as in a select list. Arguments may refer to an earlier source in the same `FROM` list. For a built-in that returns a single scalar, the column name defaults to the function name or the relation alias. An explicit column alias takes precedence.

The result is one row per invocation, even when the value is NULL. Ordinality starts at one for each invocation. A scalar member of `ROWS FROM` contributes its value to the first row and NULL to any further rows. The call uses the current session and transaction. The scan checks `EXECUTE` when it starts. An unresolved overload raises `42883`, an excess column alias raises `42P10` and a typed column list on a scalar result raises `42601`.

```sql execute
SELECT t.id, f.normalized, f.n
FROM (VALUES (1, 'AbC'), (2, NULL)) AS t(id, label)
CROSS JOIN LATERAL lower(t.label) WITH ORDINALITY AS f(normalized, n)
ORDER BY t.id;
```

The overload determines the column type before the first row is read. For example, `lower(int4range(1, 4))` produces an integer column and `upper(NULL::daterange)` produces a date column containing NULL. An empty range or a missing bound also gives a NULL endpoint. The same rule applies to multiranges. A predicate can infer the type of a NULL or string literal from its other range or multirange argument. For example, `multirange_contains_range('{[1,4)}'::int4multirange, NULL)` returns one NULL boolean. An element alone cannot identify the range family, so `range_contains_elem(NULL, 2)` raises SQLSTATE `42804`. Qualify the function with `pg_catalog` to select it when a local function has a matching signature.

```sql execute
SELECT * FROM ROWS FROM (lower(int4range(1, 4)), upper(NULL::daterange))
WITH ORDINALITY AS b(first_value, last_day, n);
```

For a single function with a scalar result, `FROM function(arguments) AS g(v)` exposes each value as `g.v`. An expression can also use `g` itself when no input column has that name. Both references preserve the result type, collation and NULLs. The alias of a function that returns a named composite keeps the composite type even when it has only one field. Multiple functions in `ROWS FROM` and sources with `WITH ORDINALITY` expose an anonymous record. A parenthesized field selection such as `(g).v` requires a composite value and reports `42809` for a scalar.

```sql execute
SELECT g, pg_typeof(g), g.v FROM generate_series(1, 2) AS g(v) ORDER BY g;
```

A table function followed by `WITH ORDINALITY` appends a one-based `BIGINT` column after the function's ordinary output columns; its default name is `ordinality`, a positional column-alias list may rename it, and a correlated invocation restarts it at one for each left row.

```sql execute
SELECT value, sequence
FROM generate_series(2, 4) WITH ORDINALITY AS series(value, sequence)
ORDER BY sequence;
```

`ROWS FROM` groups one or more table functions into one implicitly lateral source, concatenates their columns in declaration order, and zips their rows to the longest member with NULL padding; group-wide aliases and `WITH ORDINALITY` apply after that combined output is formed. See [General table functions](04-expressions-and-functions.md#general-table-functions) for member resolution, multi-array `unnest`, errors, and a runnable example.

### Generating a series

Use `generate_series(start, stop [, step])` with `integer`, `bigint` or `numeric` bounds. The default step is one. Timestamp bounds require an `interval` step. The `timestamp with time zone` form also accepts a fourth argument with a time zone name. A pair of `date` bounds and an interval selects the time zone aware form.

The result contains one column of the selected type. The series includes the stop value if a step reaches it exactly. A positive step with descending bounds, a negative step with ascending bounds or any null argument produces no rows. A numeric series preserves the starting scale and adds each step at the greater of the two scales.

For timestamps with time zones, a calendar day advances the local date in the specified zone or in the session time zone when omitted. A step of 24 hours advances by elapsed time. These steps can yield different instants across a daylight saving transition. The function only reads its arguments and session settings.

A zero step, a nonfinite numeric argument, an infinite interval step or an unknown time zone raises `22023`.

```sql execute
SELECT n FROM generate_series(1, 2, 0.50) AS s(n);
SELECT instant FROM generate_series(
    timestamptz '2024-03-09 12:00+00',
    timestamptz '2024-03-11 12:00+00',
    interval '1 day', 'America/New_York'
) AS s(instant);
```

## Subqueries

Supported expression and relation subqueries include scalar subqueries, correlated subqueries, `EXISTS`, `IN`, and derived tables.

Eligible pure predicates on one derived-table, view or folded-CTE source select its input rows before evaluating outputs that the predicate discards, including correlated LATERAL inputs. A pure condition on one output can therefore avoid a different output's division-by-zero error or volatile/set-returning call for an excluded row. A predicate that reads a volatile or set-returning output stays outside that output's evaluation; LIMIT/OFFSET, materialized CTEs, set-member type conversions and predicates that split DISTINCT ON groups or window partitions preserve their respective boundaries. Partial source aliases retain the remaining output names.

Simple derived projections also preserve the qualification-before-output order in these scalar-subquery and joined-input examples:

```sql execute
SELECT * FROM (SELECT x AS k, 10/x AS z FROM (VALUES (0), (2)) v(x)) s WHERE k = (SELECT 2);
SELECT s.z FROM (SELECT x AS k, 10/x AS z FROM (VALUES (0), (2)) v(x)) s CROSS JOIN (VALUES (0)) a(y) WHERE s.k + a.y > 0;
```


```sql execute
SELECT s.z
FROM (SELECT x AS k, 10 / x AS z FROM (VALUES (0), (2)) v(x)) s
WHERE s.k > 0;
```

```sql
SELECT e.employee_id, e.name
FROM employees AS e
WHERE e.salary > (
    SELECT avg(peer.salary)
    FROM employees AS peer
    WHERE peer.department_id = e.department_id
)
ORDER BY e.employee_id;
```

A scalar subquery must return one column and at most one row. A nested scalar subquery can refer to a column from an enclosing query, including through intermediate query levels. Use `EXISTS` when only row existence matters.

## Common table expressions

```sql
WITH active AS (
    SELECT employee_id, department_id, salary
    FROM employees
    WHERE active
)
SELECT department_id, sum(salary) AS payroll
FROM active
GROUP BY department_id;
```

Recursive CTEs accept PostgreSQL 18 traversal ordering and cycle detection. `SEARCH { DEPTH | BREADTH } FIRST BY column [, ...] SET sequence_column` appends one generated ordering column: depth-first search produces `record[]`, while breadth-first search produces a `record` containing the zero-based level followed by the `BY` values. `CYCLE column [, ...] SET mark_column [ TO mark_value DEFAULT mark_default ] USING path_column` appends a mark and a `record[]` path; the defaults are `true` and `false`. A cycle row is returned once with the mark value and is not expanded in the next iteration.

```sql execute
WITH RECURSIVE numbers(n) AS (
    VALUES (1)
    UNION ALL
    SELECT n + 1 FROM numbers WHERE n < 5
)
SEARCH DEPTH FIRST BY n SET traversal
SELECT n, cardinality(traversal) AS depth FROM numbers ORDER BY traversal;
```

The generated columns are visible to the query that reads the CTE. Inside the recursive term, an explicit generated cycle-column reference is legal, but `*` expands only the declared CTE columns so PostgreSQL's internal traversal state does not change the recursive union's column count.

```sql execute
WITH RECURSIVE ring(n) AS (
    VALUES (0)
    UNION ALL
    SELECT (n + 1) % 3 FROM ring WHERE NOT is_cycle
)
CYCLE n SET is_cycle USING path
SELECT n, is_cycle, cardinality(path) AS path_length FROM ring ORDER BY path_length;
```

`SEARCH` and `CYCLE` require an actually self-referencing `WITH RECURSIVE` query. Their `BY`/cycle columns must be unique members of the CTE column list, and generated sequence, mark, and path names must not conflict with one another or the declared columns. The cycle mark and default use a common type with equality semantics. These structural failures use PostgreSQL SQLSTATEs such as syntax error (`42601`), ambiguous column (`42702`), datatype mismatch (`42804`), and undefined equality operator (`42883`).

PostgreSQL 18 rejects a recursive query's combined top-level `ORDER BY`, `OFFSET`, and `LIMIT` or `FETCH` clauses with feature-not-supported (`0A000`), and UQA Engine rejects the same shapes before execution. Parenthesized clauses local to a nonrecursive or recursive UNION operand remain distinct and follow PostgreSQL's operand-local behavior.

An ordinary CTE defaults to PostgreSQL's planning policy: a side-effect-free, nonrecursive CTE referenced once may be folded into its parent, while a multiply referenced CTE is evaluated once and shared. `AS MATERIALIZED` is an optimization fence and forces one shared evaluation. `AS NOT MATERIALIZED` allows each reference to be folded and evaluated independently; PostgreSQL ignores that request for recursive or volatile CTEs and UQA Engine does the same.

A read-only materialized CTE produces rows as its consumers request them. A recursive CTE reads its seed and then successive working tables until the requested rows are available. Each reference has its own position in one shared, spill-bounded prefix; reading an existing row again does not repeat its expressions or sequence effects. An unused CTE or a LIMIT 0 consumer does not evaluate its rows. A consumer that needs the complete input, such as a sort or aggregate, still drives the producer to completion, including any error reached there. Data-modifying CTEs retain the complete-execution contract below.

Without `RECURSIVE`, each CTE definition sees enclosing bindings and the preceding definitions in its own `WITH` list. Its own name and later local names do not hide an enclosing binding inside that definition. Folding and materialization preserve these definition-time inputs and their output types, including prepared queries and stored views after reopening. An unavailable ordinary self or forward reference reports `42P01` with PostgreSQL's explanation and reorder/`WITH RECURSIVE` hint; `WITH RECURSIVE` retains its separate self-reference and dependency rules.

```sql execute
WITH source AS NOT MATERIALIZED (
    SELECT * FROM (VALUES (1), (2)) AS values_source(id)
)
SELECT left_source.id
FROM source AS left_source
JOIN source AS right_source ON right_source.id = left_source.id
ORDER BY left_source.id;
```

### Data-modifying CTEs

A top-level `WITH name [(column, ...)] AS (statement)` definition accepts `INSERT`, `UPDATE`, `DELETE`, or `MERGE`. Its `RETURNING` list defines the CTE's result columns and SQL types, including when no rows are changed. An explicit CTE column list renames those outputs by position. Without `RETURNING`, the command still executes, but its CTE name cannot be used as a query source.

Every data-modifying CTE executes once and to completion, even if the main query never reads it, requests no rows, or uses `NOT MATERIALIZED`. The commands and main query read the same statement snapshot; a sibling's writes become available through its `RETURNING` output. A later SQL statement sees the committed changes. An error rolls back the statement's changes and follows the surrounding transaction's failure rules.

A data-modifying CTE that the main query reads, directly or through another CTE, runs before the main query reads its rows. The ones that nothing reads run after the main query has finished, the last defined first: their `BEFORE` triggers fire after the main query has written its rows, a sequence they advance gives them values after the main query's, and a unique or `NOT NULL` violation of the main query is reported before theirs. Every `AFTER` trigger and foreign key check of the statement waits until the main query and every data-modifying CTE have finished, then fires in the order the commands queued them, so a CTE may insert a row that references a row the main query inserts. A row that one command of the statement inserted, updated or deleted is one the statement has already modified: a later `UPDATE` or `DELETE` of the statement skips it, and a `MERGE` or an `INSERT ... ON CONFLICT DO UPDATE` that reaches it fails with SQLSTATE `21000`.

MERGE retains its WITH scope in source queries, matched and target-only conditions, correlated assignments, and RETURNING, including automatically updatable views and SQL-standard routine bodies. Statement-level BEFORE triggers run before source evaluation; rows inserted by those triggers do not enter the current MERGE matching snapshot. MERGE action and RETURNING expressions are analyzed before statement-trigger execution.

Data-modifying CTEs must belong to the top-level statement. They cannot appear inside another CTE or a subquery, recursively reference their own output, or be stored in a view, materialized view, or declared cursor. `CREATE TABLE AS` can consume their results. A target with `DO ALSO`, conditional `DO INSTEAD`, `DO INSTEAD NOTHING`, or multiple-statement `DO INSTEAD` rewrite rules is rejected.

```sql execute
CREATE TABLE cte_pending (id INTEGER PRIMARY KEY, body TEXT);
CREATE TABLE cte_archive (id INTEGER PRIMARY KEY, body TEXT);
INSERT INTO cte_pending VALUES (1, 'archived'), (2, 'pending');

WITH moved AS (
    DELETE FROM cte_pending WHERE id = 1 RETURNING id, body
)
INSERT INTO cte_archive SELECT id, body FROM moved RETURNING id, body;
```

## Set operations

`EXCEPT` returns each distinct left row that has no equal right row. If a row occurs `m` times on the left and `n` times on the right, `EXCEPT ALL` returns `max(m - n, 0)` copies and `INTERSECT ALL` returns `min(m, n)` copies. Corresponding NULLs count as equal when matching rows. `UNION ALL` retains every row from both operands.

```sql
SELECT id FROM current_items
UNION ALL
SELECT id FROM archived_items;
```

Operands must have compatible column counts and coercible types. A combined `ORDER BY` accepts output column names or one-based positions. Expressions and parameters there report `0A000`, after name, type and ordering-operator analysis of the complete ordering clause. To sort by an expression, select it in each operand or wrap the set operation in an outer query. Parenthesized operand-local ordering follows ordinary SELECT rules. Apply final ordering and limiting to the combined query when result order matters.

Duplicate elimination and `ALL` multiplicities use SQL equality, including corresponding NULLs and enum label identities nested in arrays and records. Retained enum identities need not be valid for label output to participate in a set operation. Internal spill grouping does not impose an observable result order or invoke enum label output; an explicit final `ORDER BY` retains the type's ordinary ordering behavior.

## Grouping sets

UQA Engine expands `GROUPING SETS`, `ROLLUP`, and `CUBE`:

```sql
SELECT region, product, sum(amount) AS total
FROM sales
GROUP BY CUBE(region, product)
ORDER BY region, product;
```

An unqualified `GROUP BY` name first resolves to an input column of the query's own sources, then to an output name if no such column matches, and only then to a column of an enclosing query or a routine parameter. Output aliases are available as whole grouping items, not inside larger expressions. Repeated output names must resolve to the same analyzed expression; otherwise the name is ambiguous. These rules also apply to grouping sets and stored views.

Grouping expressions preserve their analyzed types and literal representations. Repeating `n + 1.0` selects the same group key, while `n + 1.00` remains a different expression even though the numeric values compare equal. No-op casts and unknown-literal input conversions use the same analyzed identity; numeric precision/scale coercions and distinct parameter slots remain significant. An ungrouped input column reports SQLSTATE `42803` during analysis, including empty input and PREPARE.

```sql execute
SELECT n + 1.0 AS shifted, count(*) AS tally
FROM (VALUES (10), (20), (10)) AS t(n)
GROUP BY n + 1.0
ORDER BY shifted;
```

HAVING reads the complete computed group value. A grouping-set key omitted from the selected set is NULL as a whole expression, even when that set includes one of the key's input columns; aggregate arguments still evaluate against the original input rows. Ordering by an output position preserves independent columns when output labels repeat.

An outer query can read just the aggregate columns of a grouped subquery. Each grouping set still contributes its rows, including the grand total for the empty set.

Numbered grouping keys refer to the output positions after expanding stars. Two targets can evaluate to the same value and belong to different grouping sets. In the following query the subtotal retains the first field and returns NULL for the second. The empty set returns NULL for both fields.

```sql execute
SELECT (ROW(2, 2)).*, count(*)
GROUP BY GROUPING SETS ((1, 2), (1), ())
ORDER BY 1, 2;
```

`GROUP BY DISTINCT` removes duplicate grouping sets after expanding `GROUPING SETS`, `ROLLUP`, and `CUBE`; `GROUP BY ALL` retains their multiplicity. Grouping-set identity is computed after resolving aliases, column references, and no-op casts, ignores key order and repeated keys, and keeps expressions with different analyzed types or operators distinct.

```sql execute
SELECT region, sum(amount) AS total
FROM (VALUES ('us', 10), ('eu', 20)) AS sales(region, amount)
GROUP BY DISTINCT GROUPING SETS ((region), (region), ());
```

## Window functions

A window sees the rows left after grouping and `HAVING`. For example, `SELECT category, count(*), sum(count(*)) OVER () FROM items GROUP BY category` returns each category's row count and the total count across categories. An aggregate inside the arguments of a window, or in an `ORDER BY` or `DISTINCT ON` expression, can make a query grouped even when the aggregate itself has no output column.

An aggregate cannot read the result of a window function at the same query level. To filter by a window result, compute it in a subquery and use its output column in the outer `WHERE`. A misplaced aggregate reports SQLSTATE `42803`. A misplaced window function reports `42P20`, and a window call inside an ordinary aggregate reports `42803`.

```sql
SELECT employee_id, department_id, salary,
       row_number() OVER (
           PARTITION BY department_id
           ORDER BY salary DESC, employee_id
       ) AS position,
       sum(salary) OVER (
           PARTITION BY department_id
           ORDER BY employee_id
           ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
       ) AS running_payroll
FROM employees;
```

The window functions are `row_number`, `rank`, `dense_rank`, `percent_rank`, `cume_dist`, `ntile`, `lag`, `lead`, `first_value`, `last_value`, and `nth_value`, and every built-in or registered aggregate, such as `sum`, `count`, `avg`, `min`, `max`, `array_agg`, `string_agg`, `json_agg`, `jsonb_agg`, `bool_and`, `bool_or`, and the statistical aggregates, can be computed over a window. Rows with equal `ORDER BY` values are peers: ranking and distribution functions give peers one value, and without a frame clause the frame is `RANGE UNBOUNDED PRECEDING`, which ends at the current row's last peer, so `sum(v) OVER (ORDER BY k)` gives every peer the same running total and `last_value(v) OVER (ORDER BY k)` returns the last peer's value. Without `ORDER BY`, every row of a partition is a peer of every other. `ROWS` frames count rows, `GROUPS` frames count peer groups and require `ORDER BY`, and a `RANGE` frame with an offset measures its single `ORDER BY` column: integer, `numeric`, `real`, and `double precision` columns take numeric offsets, and `date`, `time`, `timetz`, `timestamp`, `timestamptz`, and `interval` columns take `interval` offsets, with the offset type chosen and coerced as PostgreSQL chooses its `in_range` support function; a NULL ordering value is within range only of other NULLs. `EXCLUDE CURRENT ROW`, `EXCLUDE GROUP`, `EXCLUDE TIES`, and `EXCLUDE NO OTHERS` remove the current row, its peers, or both from the frame of aggregates and of `first_value`, `last_value`, and `nth_value`. Frame offsets are evaluated once per query and must not refer to the query's own columns (`42P10`); a NULL offset is `22004`, a negative `ROWS` or `GROUPS` offset is `22013`, and a negative `RANGE` offset is `22013` when a row is measured against it. `ntile` and `nth_value` reject arguments below one (`22014` and `22016`), and a frame the grammar cannot express, such as one starting at `UNBOUNDED FOLLOWING`, is `42P20`. Window calls that share their `PARTITION BY` and `ORDER BY` are evaluated over one sort, so they see peers in the same order. `ORDER BY` of the query may use columns that the SELECT list leaves out. A named `WINDOW` clause can share a complete definition or extend an earlier frameless definition with a missing `ORDER BY` or frame; definitions are processed left to right, `PARTITION BY` is inherited but cannot be added or overridden by a referencing definition, an existing ordering cannot be overridden, and copying a definition that already has a frame is rejected as in PostgreSQL 18. A direct `OVER window_name` reference uses the named frame without copying it.

```sql execute
SELECT department, salary,
       row_number() OVER ranked AS position,
       sum(salary) OVER running AS running_payroll
FROM (VALUES ('engineering', 120), ('engineering', 100), ('sales', 90)) AS employees(department, salary)
WINDOW by_department AS (PARTITION BY department),
       ranked AS (by_department ORDER BY salary DESC),
       running AS (by_department ORDER BY salary ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)
ORDER BY department, salary DESC;
```

## Row locking

`SELECT` accepts PostgreSQL 18 row-locking clauses.

1. Syntax: `FOR { UPDATE | NO KEY UPDATE | SHARE | KEY SHARE } [ OF relation [, ...] ] [ NOWAIT | SKIP LOCKED ]`. Multiple clauses may overlap: each relation uses the strongest requested lock, and its wait policy is `NOWAIT` if any applicable clause says `NOWAIT`, otherwise `SKIP LOCKED` if any says `SKIP LOCKED`, otherwise blocking.
2. Arguments: `OF` names are unqualified SQL relation or alias identifiers from the current `FROM` clause. An aliased item can be named only by its alias; an unaliased item accepts only its unqualified table name. Repeating a name is harmless, and one unqualified name can select multiple unaliased same-name relations from different schemas. Identifiers are not values and cannot be parameters. Omitting `OF` selects every lockable relation in the query block.
3. Result: the same rows the query would return without the clause. `_score` and other output columns are unchanged. Lock identity columns stay internal.
4. Effects: each returned tuple from a selected base table or lockable view/subquery is locked until the current transaction ends; rows skipped by `OFFSET` are locked as well. An outer clause cannot lock through a CTE, aggregate, window, distinct, or set-operation row-identity barrier, so place the clause inside the underlying query when that behavior is required. If a target tuple changes between the command-snapshot scan and lock acquisition, the current committed tuple is substituted and the query qualifications are rechecked while unchanged inputs remain on the original command snapshot; a pure lock wait does not admit later inserts. Autocommit statements take a statement transaction and release locks when that statement finishes. `UPDATE`, `DELETE`, and `MERGE`, including rows changed by referential actions, take `FOR NO KEY UPDATE` or `FOR UPDATE` locks on the rows they mutate. Locking queries also retain a relation lock, so operations such as `TRUNCATE` wait until the locking transaction ends. `ROLLBACK TO SAVEPOINT` removes row and relation acquisitions and strength upgrades made after that savepoint. Independent engines over the same durable database coordinate row and relation locks within one OS process and across OS processes; cross-process coordination uses the `<database>.uqa-locks` and `<database>.uqa-row-claims` sidecar files created next to the database. The cost of locking a row does not depend on how many rows are already locked.
5. Errors: `DISTINCT`, `GROUP BY`, `HAVING`, aggregate functions, window functions, and directly locked set-operation queries reject the clause (`0A000`). An explicit `OF` target rejects a CTE reference or table function; an unqualified clause silently skips CTEs, table functions, and `VALUES` sources because they have no lockable rows. A top-level `VALUES` statement, a foreign table, a virtual catalog view, and a lockable relation on the nullable side of an outer join reject the clause (`0A000`), while a `WHERE` qualification that cannot be true for the join's null-extended side reduces the outer join first and makes that side lockable. PostgreSQL base-catalog table shapes implemented as virtual relations, including `pg_type`, `pg_class`, and the AGE `ag_graph`/`ag_label` catalogs, accept the clause and return their synthesized rows without a storage-row lock. An `OF` name that is not visible in `FROM`, including a base name hidden by an alias, is `42P01`. Shape errors and locking clauses are validated in PostgreSQL order before later `OF` target failures. `NOWAIT` that cannot lock immediately is `55P03`. A wait-for cycle is `40P01`. Cancellation during a wait is `57014`.
6. Example:

```sql execute
CREATE TABLE accounts (
    id INTEGER PRIMARY KEY,
    owner TEXT NOT NULL,
    balance INTEGER NOT NULL
);
INSERT INTO accounts (id, owner, balance) VALUES (1, 'ann', 100);
BEGIN;
SELECT id, balance
FROM accounts
WHERE id = 1
FOR UPDATE;
UPDATE accounts SET balance = balance - 10 WHERE id = 1;
COMMIT;
```

`SKIP LOCKED` skips rows that another session already holds incompatibly and continues so `ORDER BY ... LIMIT` can take the next unlocked row. `NOWAIT` fails instead of waiting. Same-session lock upgrades keep the stronger strength. `FOR KEY SHARE` does not conflict with a non-key `UPDATE`; it does conflict with `FOR UPDATE` and `DELETE`.

```sql
SELECT a.id, o.active
FROM accounts AS a
JOIN owners AS o ON o.name = a.owner
WHERE a.id = 1
FOR UPDATE OF a;
```

## VALUES

`VALUES` can be a top-level relation, a CTE body, or an insert source:

```sql
SELECT *
FROM (VALUES (1, 'open'), (2, 'closed')) AS states(id, label)
ORDER BY id;
```

## INSERT

```sql
INSERT INTO tasks (task_id, title, state)
VALUES (1, 'write manual', 'open'),
       (2, 'verify links', 'open')
RETURNING task_id, state;

INSERT INTO queued_jobs DEFAULT VALUES
RETURNING job_id, state;
```

Insert accepts `VALUES`, `DEFAULT VALUES`, or a query source. `DEFAULT VALUES` contributes exactly one input row and applies every column default, including serial and identity generation, before constraints and `RETURNING`; defaults, generated values, indexes, and referential actions are updated in the same mutation boundary.

An `INSERT` source can read rows from its own `FROM` clause. Its target supplies no input row. For example, `INSERT INTO tasks (task_id) VALUES (task_id)` reports `42703` if only the target has a `task_id` column. Writing `tasks.task_id` instead reports `42P01`. The error detail names the target alias when present. A separate scan of the same table in the source query is valid. The target remains available to `ON CONFLICT DO UPDATE` and `RETURNING`.

A `GENERATED BY DEFAULT` identity column keeps a value the statement supplies, while a `GENERATED ALWAYS` column rejects one with SQLSTATE `428C9` unless the statement says `OVERRIDING SYSTEM VALUE`. `OVERRIDING USER VALUE` draws every identity column's value from its sequence and does not evaluate the supplied one; neither clause changes a serial column. A NULL is a supplied value, so it fails the column's NOT NULL constraint instead of drawing one. In an `UPDATE`, an `ON CONFLICT DO UPDATE` or a `MERGE` update, `DEFAULT` draws an identity column's next sequence value, and a `GENERATED ALWAYS` column takes no other value. These checks precede every row, so a statement whose source yields no row is rejected as well. `COPY FROM` writes the values its input supplies, as `OVERRIDING SYSTEM VALUE` does.

In an `ON CONFLICT` target, a collation written after a column or index expression must match that key's collation in the selected unique index. For example, a unique index on `lower(a) COLLATE "C"` can arbitrate `ON CONFLICT (lower(a) COLLATE "C")` or `ON CONFLICT (lower(a))`. An explicit `COLLATE "POSIX"` requires a matching index. PostgreSQL reports SQLSTATE `42P10` when no single unique index satisfies the complete target.

Array element and slice targets are accepted in INSERT, UPDATE, ON CONFLICT DO UPDATE and MERGE, including writes through automatically updatable views. An element target such as `values[2]` takes an element value; a slice target such as `values[2:4]` takes an array. Multiple dimensions and omitted slice bounds preserve PostgreSQL array bounds. Extending a one-dimensional array fills gaps with NULLs; multidimensional assignment must stay within the existing dimensions.

Bounds and right-hand expressions read the original row. Repeated partial targets compose in statement order, and an array domain checks the completed column value. Partial INSERT targets start from a NULL array instead of the whole-column default. Assigning a NULL slice to a NULL array produces an empty array; assigning a NULL element stores a NULL element. Whole-column and partial assignments to the same column in one statement are rejected.

Partial targets require a declared container type. A view column whose native callback has no declared result type rejects subscripted assignment with SQLSTATE `42804` before evaluating bounds, right-hand expressions or triggers; whole-column assignment to that untyped column remains available.

```sql execute
CREATE TABLE manual_array_targets (id integer PRIMARY KEY, readings integer[] DEFAULT ARRAY[100, 200]);
INSERT INTO manual_array_targets (id, readings[2]) VALUES (1, 20);
UPDATE manual_array_targets SET readings[1] = 10, readings[3:4] = ARRAY[30, 40] WHERE id = 1;
SELECT readings, array_dims(readings) FROM manual_array_targets;
DROP TABLE manual_array_targets;
```

Generated values, unique indexes, domain constraints and triggers receive the completed row in the same mutation boundary. A failing statement preserves its previous rows and indexes, including when rolled back to a savepoint. Unique-key violation DETAIL uses PostgreSQL's key syntax and type output; expression keys require table SELECT permission, while plain key columns may be disclosed with SELECT permission on every key column.

## UPDATE

In `UPDATE ... FROM` and `DELETE ... USING`, the WHERE clause can name the target by its schema and relation. For example, `UPDATE sales.items SET qty = o.qty FROM orders AS o WHERE sales.items.id = o.item` reads the target in `sales` even if another schema contains an `items` table. When the target has an explicit alias, refer to the target through that alias. The same rules apply inside SQL function bodies.

A sequential scan visits the visible versions of rows in heap order. Updating a row gives its new version a new physical location, even when the primary key stays the same. Immediate uniqueness checks can therefore depend on which row the scan encounters first. An update that leaves the indexed values unchanged on the same page can preserve the original index entry. A range scan through that entry can then visit the updated row earlier than a sequential scan. For an unordered range with `LIMIT`, the planner compares the cost of scanning the requested prefix, including any `OFFSET`, with the work needed to collect index matches. Use `ORDER BY` to specify a query's output order.

```sql execute
CREATE TABLE shifted_keys (id integer PRIMARY KEY);
INSERT INTO shifted_keys VALUES (3), (1);
UPDATE shifted_keys SET id = id + 2;
SELECT id FROM shifted_keys ORDER BY id;
DROP TABLE shifted_keys;
```

The update moves 3 to 5 before reusing 3 for the second row. The query returns 3 and 5.

```sql
UPDATE tasks
SET state = 'closed'
WHERE task_id = 1
RETURNING task_id, state;
```

Stored generated columns are recomputed when the UPDATE explicitly assigns one of their input columns, even if its value remains equal. Unrelated assignments retain the stored value; assigning the generated column itself to `DEFAULT` does not force recomputation. Any `BEFORE ROW UPDATE` trigger definition, including a disabled or column-specific one, requires all stored expressions to be recomputed after the row's triggers. `ON CONFLICT DO UPDATE` and referential UPDATE actions follow this rule; `MERGE` uses the union of all its UPDATE actions' target columns. A row moved to another partition takes the destination's stored expressions after its `BEFORE INSERT` triggers and before constraint checks.

A multiple-column item assigns each listed column the element of a row constructor at its position, as in `SET (state, priority) = ('closed', 1)` or `SET (state, priority) = ROW('closed', 1)`, in `UPDATE`, `ON CONFLICT DO UPDATE`, and `MERGE` alike. A row with a different number of elements reports `42601`, and a source that is neither a row constructor nor a sub-SELECT reports `0A000`.

`SET (a, b) = (SELECT ...)` consumes a single query result by position in UPDATE, ON CONFLICT DO UPDATE and MERGE. The query must return exactly as many columns as the target list; zero rows assign NULL to every target, one row supplies its values, and a second row raises SQLSTATE `21000`. Each target retains its own assignment conversion and constraint checks. Correlated queries and target subscripts see the original row; an uncorrelated query executes once per statement, including when it calls a volatile function. A failed statement preserves its previous table rows, while sequence calls retain PostgreSQL's nontransactional effects.

Rewrite rules that refer through `NEW` to one of these grouped target columns are rejected with `0A000`, as in PostgreSQL. Rules using only `OLD`, automatically updatable views, prepared statements and stored SQL or PL/pgSQL bodies retain the same assignment semantics.

```sql execute
CREATE TABLE manual_grouped_assignment(id integer PRIMARY KEY, a integer, b text);
INSERT INTO manual_grouped_assignment VALUES (1, 10, 'initial');
UPDATE manual_grouped_assignment AS t
SET (a, b) = (SELECT t.a + 1, t.b || '-changed')
WHERE id = 1 RETURNING id, a, b;
DROP TABLE manual_grouped_assignment;
```

`UPDATE ... FROM` is implemented:

```sql
UPDATE accounts AS a
SET balance = a.balance + b.amount
FROM bonuses AS b
WHERE b.account_id = a.account_id
RETURNING a.account_id, a.balance;
```

Every comma-separated FROM item participates in the source join. An empty input prevents a matching joined row, and a missing relation anywhere in the list fails before target changes are published. Aliases and dependencies on preceding inputs through LATERAL retain their source order. A target row is updated once even when multiple source rows match it; select a unique source match when the assigned values could otherwise differ.

Assignments can use expressions and scalar subqueries. Existing rows are validated against the resulting schema and constraints before publication.

For a table UPDATE without FROM, `WHERE text_match(body, $1)` qualifies rows by document membership in the existing GIN retrieval result; the query parameter is inferred as text. AND, OR and NOT compose that membership with ordinary scalar conditions, including conditions using CTEs and scalar subqueries. Search scores do not become SQL truth values. Retrieval input retains the statement's read generation across nested writes, and a row changed by another transaction during a lock wait is checked against the refreshed retrieval state before assignment.

## DELETE

```sql
DELETE FROM tasks
WHERE state = 'closed'
RETURNING task_id;
```

`DELETE ... USING` is implemented:

```sql
DELETE FROM sessions AS s
USING expired_users AS e
WHERE e.user_id = s.user_id;
```

Every comma-separated USING item participates in the source join, with the same empty-input, relation-validation and source-visibility rules as UPDATE FROM. A target row is deleted once even when multiple source rows match it.

Foreign-key actions can update or delete related rows as part of the same transaction. Parent-key checks and cascading actions probe an available child index whose equality matches the foreign-key comparison before loading candidate child rows, including the `parent_id` prefix of `PRIMARY KEY (parent_id, kind)`. Private changes and newly committed references retain the same visibility and locking rules. A NULL parent key does not select NULL child keys for an action.

### `RETURNING` row images

`INSERT`, `UPDATE`, `DELETE`, and `MERGE` may qualify result expressions with the default `old` and `new` row-image names or rename them with `RETURNING WITH (OLD AS before, NEW AS after)`. The target name denotes the new image for insert and update and the old image for delete; the missing image is a typed NULL row. `MERGE` additionally exposes its source relation and `merge_action()`.

```sql
UPDATE accounts
SET balance = balance + 25
WHERE account_id = 7
RETURNING WITH (OLD AS before, NEW AS after)
    before.balance AS old_balance,
    after.balance AS new_balance;
```

A successful `BEFORE` row trigger supplies the final new and current images after generated columns are recomputed, while the old image remains the original stored row even if trigger code assigns to `OLD`. Returning NULL from a `BEFORE` trigger suppresses that row and its command count. Writes performed by an `AFTER` trigger do not retroactively alter the outer command's returned images.

For a partitioned target, `old.tableoid` and `new.tableoid` identify the physical source and destination leaves. A same-leaf update keeps both identities equal, a cross-leaf update preserves the source leaf in `OLD` and destination leaf in `NEW`, insert has no old leaf, and delete has no new leaf. These rules also apply to `ON CONFLICT DO UPDATE` and every mutating `MERGE` action.

## MERGE

```sql
MERGE INTO inventory AS target
USING incoming AS source
ON target.item_id = source.item_id
WHEN MATCHED AND target.quantity <> source.quantity THEN
    UPDATE SET quantity = source.quantity
WHEN NOT MATCHED BY TARGET THEN
    INSERT (item_id, quantity) VALUES (source.item_id, source.quantity)
WHEN NOT MATCHED BY SOURCE THEN
    DELETE
RETURNING WITH (OLD AS before, NEW AS after)
    merge_action() AS action,
    source.item_id AS source_item_id,
    before.quantity AS old_quantity,
    after.quantity AS new_quantity;
```

`MERGE` performs a full candidate join whenever both target-missing and source-missing clauses are present. Each candidate is classified exactly once as `MATCHED`, `NOT MATCHED BY SOURCE`, or `NOT MATCHED [BY TARGET]`, and clauses are tested in written order until the first condition succeeds. MATCHED conditions and UPDATE expressions can read source and target columns, `NOT MATCHED BY SOURCE` conditions and UPDATE expressions can read only target columns, and `NOT MATCHED [BY TARGET]` conditions and INSERT values can read only source columns.

The condition and action of a `WHEN NOT MATCHED BY TARGET` clause can read source columns. A `WHEN NOT MATCHED BY SOURCE` clause can read target columns. A reference that requires the absent row reports `42703` for an unqualified column or `42P01` for a qualified reference. If the visible side has a column with the same name, an unqualified reference selects that column.

MATCHED and `NOT MATCHED BY SOURCE` support `UPDATE`, `DELETE`, and `DO NOTHING`; `NOT MATCHED [BY TARGET]` supports `INSERT` and `DO NOTHING`. One source row may change multiple distinct target rows, but two selected mutation actions for one target row fail atomically with cardinality violation (`21000`). An unconditional clause is the last reachable clause of its candidate kind, so a later clause of that kind fails with syntax error (`42601`); a relation hidden by the candidate kind fails with undefined table (`42P01`); join and action conditions must be boolean (`42804`); and a MERGE requiring both source-missing and target-missing candidates requires at least one hash-joinable or merge-joinable equality in the join condition (`0A000`).

An automatically updatable single-source projection view may be the `MERGE` target when no targeted view layer has a user rewrite rule. Nested aliases and predicates rewrite to the base target, only rows visible through the view enter target-side candidates, direct projected columns remain writable, omitted writable INSERT columns take base defaults, and computed projections remain available to conditions and `RETURNING` but fail as action targets with `0A000`. A row may leave the view after UPDATE when there is no check option; nested `LOCAL` and `CASCADED` check options validate the final post-`BEFORE` row atomically for UPDATE and INSERT. Base-table triggers, constraints, generated columns, partition routing, and row images retain their ordinary `MERGE` behavior. User rewrite rules on any targeted view layer and materialized-view targets fail with `0A000`, while nonautomatically updatable view shapes report the action-specific PostgreSQL updatability error. Bare `RETURNING *` retains `MERGE` ordering with source columns before the public view-target columns.

A view may instead use `INSTEAD OF` row triggers when every mutation action named by one `MERGE` resolves to the trigger path at the selected view layer; one statement cannot mix automatic and trigger-backed mutation actions, and a missing action trigger on a nonautomatically updatable view reports `55000` for the first action in `WHEN` order without a trigger, with the view's reason as DETAIL. A `DO NOTHING`-only statement needs no mutation trigger. `BEFORE` statement triggers fire in INSERT, UPDATE, DELETE order and `AFTER` statement triggers fire in DELETE, UPDATE, INSERT order for the action types present in the statement. Each selected row action receives the public view `OLD` or proposed `NEW` image, a `NULL` trigger result suppresses the affected-row count and `RETURNING`, and the final non-NULL trigger result supplies current, `OLD`, and `NEW` `RETURNING` images. Repeated source candidates may each invoke a view trigger because the executor does not physically update the view row. A defined but replication-suppressed trigger retains the trigger path without falling back to an automatic base write, and the action still counts and returns its row. Automatic rewriting may terminate at a trigger-updatable inner view, and outer `LOCAL` or `CASCADED` check options validate the final row returned by that inner trigger atomically.

The command count and `RETURNING` rows include only inserted, updated, and deleted rows. `DO NOTHING` neither increments the count nor emits a row. `merge_action()` returns `INSERT`, `UPDATE`, or `DELETE`; source columns are NULL for source-missing candidates; the target qualifier denotes the new image for INSERT and UPDATE and the old image for DELETE; `OLD` and `NEW` or aliases declared by `WITH` expose both images explicitly. Unqualified `RETURNING *` emits source columns first and target columns second, while qualified stars select their named source, target, old-image, or new-image relation. Native `merge_action()` syntax is valid only in MERGE RETURNING and its descendant subqueries; other contexts report SQLSTATE `42601` during analysis even when no row or branch is evaluated. Quoted and schema-qualified function names use ordinary routine resolution.

All selected actions are validated and staged before publication, including target-column names, candidate-kind visibility, unique and foreign-key constraints, generated columns, repeated-target cardinality, and referential actions, so a failed MERGE leaves no partial target mutation.

## Determinism and bags

SQL results are bags until an operation explicitly removes duplicates, and row order is unspecified without `ORDER BY`. A `LIMIT` without a complete ordering can select different tied rows after data, plan, or index changes. Use a stable unique key as the final ordering term for repeatable APIs and fixtures; omit that unique key intentionally when `FETCH ... WITH TIES` should return every peer at the boundary.
