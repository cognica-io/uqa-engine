# Graph SQL and Cypher

Named property graphs are durable engine objects. SQL reaches them through an AGE-shaped `cypher` table function, regular path queries, graph support predicates, and centrality functions.

## Graph lifecycle

The graph management functions belong to `ag_catalog`. Qualify the function or put `ag_catalog` on the search path. SQL resolves overloads using the schema order, argument types and parameter names. For example, `SELECT ag_catalog.drop_graph(cascade => true, graph_name => 'network')` names both arguments in reverse order.

| Contract part | Definition |
| --- | --- |
| Syntax | `create_graph(graph_name name)` and `drop_graph(graph_name name, cascade boolean DEFAULT false)` |
| Arguments | The value of `graph_name` must be 3 to 63 bytes. It starts with an `ID_Start` character or an underscore and ends with an `ID_Continue` character. Interior characters may also include dots and dashes. Setting `cascade` to true removes the graph with all its labels. The default uses AGE’s restrictive schema drop. |
| Result | PostgreSQL `void` on success, displayed as an empty field |
| Effects | Creates or removes the durable named graph in the current transaction; a created graph reserves a namespace of the same name and initially owns the AGE default labels `_ag_label_vertex` (label id 1) and `_ag_label_edge` (label id 2); a restrictive drop succeeds after every label relation has already been removed, while a cascading drop also removes stored views that depend directly or transitively on its label relations |
| Errors | Apache AGE messages and SQLSTATEs: a SQL `NULL` name is `graph name can not be NULL` (`22023`), an invalid name is `graph name is invalid` (`22023`), a duplicate graph is `graph "name" already exists` (`3F000`), a name that is already a schema is `schema "name" already exists` (`42P06`), a missing drop target is `graph "name" does not exist` (`3F000`), and a false or omitted drop while the namespace still owns a label is `cannot drop schema name because other objects depend on it` (`2BP01`); wrong arity or argument types and persistence failures are also rejected |

```sql execute
SELECT ag_catalog.create_graph('network') AS created;
SELECT ag_catalog.drop_graph('network', true) AS dropped;
```

The native functions `graph_create` and `graph_drop` expose the native Boolean lifecycle result and are less strict than the AGE-compatible names. The Rust engine API also provides `create_graph`, `drop_graph`, and `list_graphs`.

## AGE session bootstrap

| Contract part | Definition |
| --- | --- |
| Syntax | `LOAD 'age'` followed by `SET search_path = ag_catalog, "$user", public` |
| Arguments | `LOAD` takes the shared-library string PostgreSQL clients send; `age`, `age.so`, `$libdir/age`, and `$libdir/age.so` name the embedded Apache AGE surface |
| Result | No rows |
| Effects | Loading AGE is a no-op because the engine embeds the AGE surface; the `search_path` assignment makes the bare `ag_graph` and `ag_label` names and the unqualified AGE functions resolve as they do in PostgreSQL |
| Errors | Any other library fails as `could not access file "$libdir/name": No such file or directory` (`58P01`, using the given path when it contains a directory separator) |

```sql execute
LOAD 'age';
SET search_path = ag_catalog, "$user", public;
SELECT typelem FROM pg_type WHERE typname = '_agtype';
```

Drivers such as apache-age-python run exactly this sequence and then register the `agtype` type by its `pg_type` OID; both queries succeed against the embedded catalog.

## Graph existence and label management

| Contract part | Definition |
| --- | --- |
| Syntax | `graph_exists(graph_name name)`, `create_vlabel(graph_name cstring, label_name cstring)`, `create_elabel(graph_name cstring, label_name cstring)`, `drop_label(graph_name name, label_name name, force boolean DEFAULT false)` and `alter_graph(graph_name name, operation cstring, new_value name)` |
| Arguments | Graph and label names are string values; a valid AGE label name is 1 to 63 bytes, starts with a Unicode letter or underscore, and continues with letters, digits, marks, or underscores; `operation` is the case-insensitive `RENAME`; `force` defaults to `false` |
| Result | `graph_exists` returns the agtype boolean text `true` or `false`; the other functions return PostgreSQL `void` on success |
| Effects | `create_vlabel` / `create_elabel` register an empty vertex or edge label with the next label id, so its graphids are allocated ahead of any entity; `drop_label` follows AGE's `DROP TABLE ... RESTRICT`, removes the target relation, sequence, catalog row, and its own vertex or edge rows, but preserves rows in other label relations, including edges whose endpoint vertex rows were removed; either default label can be removed and stays absent across rename and reopen; `alter_graph ... RENAME` renames the graph, its namespace, and surviving catalog rows while keeping every entity id |
| Errors | Apache AGE messages and SQLSTATEs: `graph name must not be NULL` / `label name must not be NULL` (`22023`), `graph name is invalid` / `label name is invalid` (`22023`), `graph "name" does not exist.` (`3F000`, with the trailing period AGE prints from `create_vlabel` and `create_elabel`), `label "name" already exists` (`3F000`), `graph "name" does not exist` and `label "name" does not exist` for `drop_label` (`3F000` and `42P01`), `force option is not supported yet` (`0A000`), and `cannot drop table graph.label because other objects depend on it` (`2BP01`) while a same-kind user label inherits from a default relation or a stored view references the target; after a default is removed, same-kind label creation and Cypher patterns that require it fail safely as `relation "graph._ag_label_kind" does not exist` (`42P01`); `graph_name must not be NULL` / `operation must not be NULL` / `new_value must not be NULL` (`22023`), `invalid operation "name"` (`22023`), `new graph name is invalid` (`22023`), and `schema "name" already exists` (`42P06`) when the new name is taken; `graph_exists(NULL)` is `graph name can not be NULL` (`22023`) |

A graph ID identifies a vertex or edge within one graph. Two graphs can return the same ID for different rows. Use the graph name together with the ID when looking up an entity. Each label has its own entry sequence. Dropping a label and reusing its number starts a fresh sequence for the new label. A rollback removes uncommitted rows and definitions. Values already reserved from a surviving sequence remain consumed. Full and incremental backups preserve the rows and sequence positions at the backup snapshot.

```sql execute
SELECT create_graph('catalog_demo') AS created;
SELECT graph_exists('catalog_demo') AS present, graph_exists('missing') AS absent;
SELECT create_vlabel('catalog_demo', 'Person') AS vlabel;
SELECT create_elabel('catalog_demo', 'KNOWS') AS elabel;
SELECT * FROM cypher('catalog_demo', $$
    CREATE (:Person {name: 'ada'})-[:KNOWS]->(:Person {name: 'bob'}), (:City {name: 'Seoul'})
$$) AS (ignored agtype);
SELECT drop_label('catalog_demo', 'City') AS dropped_label;
SELECT alter_graph('catalog_demo', 'RENAME', 'catalog_demo_renamed') AS renamed;
```

Cypher `CREATE` and `MERGE` register labels implicitly with the same allocator, and a label keeps one kind: creating a vertex with an edge label fails as `label name is for edges, not vertices` and the reverse as `label name is for vertices, not edges` (`0A000`). The reserved names `_ag_label_vertex` and `_ag_label_edge` always denote the default labels, so Cypher entities created under them take the reserved label ids 1 and 2 instead of a new user label.

The graph's `_label_id_seq` cycles from 65,535 to 1. Allocation skips IDs held by existing labels, including the two default labels while present. A graphid uses the upper 16 bits for its label ID and the lower 48 for its entry ID. SQL and Cypher display it as a signed 64-bit integer. For example, entry 1 of label 32,768 has graphid `-9223372036854775807`.

Removing a vertex label can intentionally leave dangling endpoint ids in surviving edge-label rows, exactly as AGE's table-level DDL does. Removing a default label leaves the graph registered but broken for operations that require that kind; operations confined to the surviving kind, catalog inspection, rename, `drop_graph(..., true)`, and a restrictive graph drop after all labels are gone remain available. The last operation intentionally differs from direct `DROP SCHEMA graph RESTRICT`: AGE's `drop_graph(..., false)` removes the remaining graph catalog sequence as part of its lifecycle, while direct schema removal still reports `2BP01` because `_label_id_seq` depends on the namespace. Apache AGE 1.8.0 can terminate its PostgreSQL backend on some accesses to this broken state; UQA Engine preserves the same durable catalog and row state but reports deterministic `42P01` errors instead of crashing the process.

Call `drop_label` to remove a label. A direct `DROP TABLE graph.label`, including `IF EXISTS` or `CASCADE`, is rejected like AGE's object-access hook with `table "label" is for label "label"` (`2BP01`) and changes nothing.

Stored views bind to label-relation identities. `alter_graph(..., 'RENAME', ...)` rewrites those identities durably so the views remain queryable and continue to block `drop_label` under the new graph name; `drop_graph(..., true)` removes the dependent view closure with the graph, matching `DROP SCHEMA ... CASCADE`.

## AGE catalog relations

| Contract part | Definition |
| --- | --- |
| Syntax | `ag_catalog.ag_graph` and `ag_catalog.ag_label` in `FROM`; the bare names `ag_graph` and `ag_label` resolve while `ag_catalog` is on the session `search_path` |
| Arguments | Ordinary relations; filter, join, and project them like any table |
| Result | `ag_graph (graphid oid, name name, namespace regnamespace)` has one row per graph and `ag_label (name name, graph oid, id label_id, kind label_kind, relation regclass, seq_name name)` has one row per surviving label by ascending label id; a new graph starts with the two default labels before user labels, while a dropped label and its relation and sequence disappear; `kind` is `v` or `e`, `relation` denotes the same relation OID as `pg_class.oid` and `to_regclass` and displays the schema when the label is outside the search path or shadowed, and `seq_name` is the label's own `<label>_id_seq` sequence (the graph-level `_label_id_seq` allocator appears only in `pg_sequences`) |
| Effects | Read-only synthesized rows that reflect the current transaction's graph catalog |
| Errors | The bare names fail as unknown relations when `ag_catalog` is not on the `search_path`, exactly like the extension schema in PostgreSQL |

```sql execute
SELECT name FROM ag_catalog.ag_graph ORDER BY name;
SELECT l.name, l.id, l.kind, l.relation, l.seq_name
FROM ag_catalog.ag_label AS l
JOIN ag_catalog.ag_graph AS g ON g.graphid = l.graph
WHERE g.name = 'catalog_demo_renamed'
ORDER BY l.id;
SELECT count(*) AS graphs FROM ag_graph WHERE name = 'catalog_demo_renamed';
```

The PostgreSQL catalogs mirror each graph the way the extension does: `pg_namespace` and `information_schema.schemata` list `ag_catalog` and one namespace per graph, `pg_class` / `pg_attribute` / `information_schema.tables` / `information_schema.columns` describe the label relations (`id graphid, properties agtype` for vertex labels and `id graphid, start_id graphid, end_id graphid, properties agtype` for edge labels), `pg_class` and `pg_sequences` list `_label_id_seq` and every `label_id_seq` with the last allocated value, and `pg_type` carries `agtype`, `_agtype`, `graphid`, `_graphid`, and the `label_id` / `label_kind` domains in the `ag_catalog` namespace. Because a graph owns its namespace, `CREATE SCHEMA` rejects a graph name as `schema already exists`, `DROP SCHEMA name` on a graph namespace fails as `cannot drop schema name because other objects depend on it` (`2BP01`), `DROP SCHEMA name CASCADE` drops the graph, `current_schema()` returns the first existing namespace on the `search_path` (so `ag_catalog` when it leads the AGE session path), `current_schemas(false)` lists the existing namespaces in path order including `ag_catalog` and graph namespaces, and `current_schemas(true)` also prepends the implicit `pg_catalog`. Graphs take their catalog OIDs from the database's counter in the order Apache AGE 1.8 creates the objects: the graph's namespace, whose OID is also its `ag_graph.graphid`, its `_label_id_seq`, and then for each label its sequence, its relation with the relation's array and row types, and the column defaults, NOT NULL constraints, TOAST relation, key and endpoint indexes and trigger AGE creates with it, so the objects created afterwards take the OIDs PostgreSQL gives them. The OIDs survive `alter_graph ... RENAME` and reopen; graphs created by earlier releases keep deriving theirs from their names. Label relations can be selected directly: a user-label relation returns its own entity rows, while a default parent relation includes all surviving rows of that kind through PostgreSQL table-inheritance semantics; `cypher(...)` remains the graph-query interface.

```sql execute
SELECT drop_graph('catalog_demo_renamed', true) AS dropped;
```

### Operator classes for graph values

A B-tree on `ag_catalog.graphid` uses `ag_catalog.graphid_ops` by default. A B-tree on `ag_catalog.agtype` uses `ag_catalog.agtype_ops_btree`. A unique index tests values with the selected comparator, so a key of `2` prevents insertion of `2.0` into the same `agtype` column. A duplicate raises SQLSTATE `23505`.

The AGE catalog also declares `graphid_ops_hash`, `agtype_ops_hash` and `gin_agtype_ops`. Join `pg_opclass.opcfamily` to `pg_opfamily.oid` to inspect a family. Its operators and support procedures appear under the same family OID in `pg_amop.amopfamily` and `pg_amproc.amprocfamily`.

Use `CREATE INDEX name ON relation USING hash (column)` for equality on one `graphid` or `agtype` column. The command creates a persistent index, returns no rows and rejects `UNIQUE` or multiple keys. A probe rechecks equality against the stored value. For example, this query returns the ID of the matching vertex.

```sql execute
SET search_path = public, ag_catalog, pg_catalog;
CREATE TABLE vertex_keys (id graphid, weight agtype);
CREATE INDEX vertex_weight ON vertex_keys USING hash (weight);
INSERT INTO vertex_keys VALUES ('11', '2'), ('12', '3');
SELECT id FROM vertex_keys WHERE weight = '2'::agtype;
RESET search_path;
```

## Cypher table function

| Contract part | Definition |
| --- | --- |
| Syntax | `cypher(graph_name TEXT, source TEXT [, parameters]) AS alias(column type, ...)` in `FROM` |
| Arguments | Graph name and Cypher source are string values; SQL calls require an output column definition list |
| Result | One relation shaped by the declared output list; `agtype` columns contain canonical AGE-shaped text |
| Effects | Read-only clauses only read graph state; supported Cypher mutations participate in the surrounding SQL transaction |
| Errors | An unknown graph, malformed or unsupported Cypher, excessive expression nesting, a missing or incompatible output definition, parameter mismatches, and runtime graph errors are rejected |

```sql
SELECT *
FROM cypher('network', $$
    MATCH (n:Service)
    WHERE n.active = true
    RETURN n.service_id, n.name
$$) AS result(service_id int, name agtype);
```

The arguments are the graph name, Cypher source, and optional parameters through the typed API path. SQL calls require an output definition list. `agtype` returns canonical AGE-shaped text; UQA Engine also allows concrete SQL types in the list for direct relational composition.

Single- and double-quoted Cypher strings accept doubled delimiters and the escapes `\b`, `\f`, `\n`, `\r`, `\t`, `\"`, `\'`, `\/` and `\\`. Use `\uXXXX` or `\UXXXXXXXX` for a Unicode code point. A high surrogate must be followed by an escaped low surrogate. An unknown escape, an incomplete Unicode escape, a NUL code point or an invalid Unicode value raises `22025`.

The `subject =~ pattern` operator searches for a PostgreSQL advanced regular expression anywhere in the subject under the `C` collation. Both operands must be strings. Either null operand yields null. Other operand types raise `22023`, and invalid patterns raise `2201B`. To pass a backslash to the regular expression engine, escape it in the Cypher string. For example, `'aa' =~ '(a)\\1'` matches a repeated character.

Cypher permits up to 64 levels of recursive expression parsing and expression-tree depth. Deeper parentheses, lists, maps, calls, CASE expressions, unary operators, and nested operator or indexing chains return a parse error before exhausting the stack. The limit measures depth; flat list width and independent projection items do not share a cumulative nesting budget.

## Supported Cypher clauses

| Family | Implemented clauses and forms |
| --- | --- |
| Match | `MATCH`, `OPTIONAL MATCH`, node patterns, edge patterns, path variables, fixed and variable lengths |
| Filter | `WHERE`, property access, comparisons, Boolean conditions, `IN`, string predicates |
| Pipeline | `WITH`, `UNWIND` |
| Output | `RETURN`, `DISTINCT`, aggregation, `ORDER BY`, `SKIP`, `LIMIT` |
| Create | `CREATE`, `MERGE`, `ON CREATE SET`, `ON MATCH SET` |
| Update | `SET` |
| Delete | `DELETE`, `DETACH DELETE` |

The parser and executor implement a deliberate subset, not the complete Neo4j or Apache AGE language. Port Cypher with executable fixtures.

## Create and merge

```sql
SELECT * FROM cypher('network', $$
    CREATE (a:Service {service_id: 1, name: 'api'})
$$) AS (ignored agtype);

SELECT * FROM cypher('network', $$
    MERGE (a:Service {service_id: 1})
    ON MATCH SET a.seen = true
    ON CREATE SET a.name = 'api'
$$) AS (ignored agtype);
```

`CREATE` creates a new pattern. `MERGE` matches or creates according to the implemented pattern identity and is the correct path for idempotent loading.

## Relationships and variable length

```sql
SELECT endpoint
FROM cypher('network', $$
    MATCH (:Service {service_id: 1})-[:CALLS*1..3]->(target:Service)
    RETURN DISTINCT target.service_id
$$) AS paths(endpoint int)
ORDER BY endpoint;
```

Bound variable-length traversal with a maximum when the application does not need an unbounded closure.

## Relational composition

```sql
SELECT s.service_id, s.owner
FROM services AS s
JOIN cypher('network', $$
    MATCH (:Service {name: 'api'})-[:CALLS]->(target:Service)
    RETURN target.service_id
$$) AS called(service_id int)
    ON called.service_id = s.service_id
ORDER BY s.service_id;
```

The graph result is an ordinary relation at the SQL boundary and can participate in joins, subqueries, filters, groups, and set operations supported by the relational engine.

## Regular path queries

As a table function:

```sql
SELECT *
FROM rpq('manages/manages', 1, 'network');
```

As a support predicate over a relation whose row identity matches graph vertex identity:

```sql
SELECT id
FROM people
WHERE rpq('manages*', 1, 'network')
ORDER BY id;
```

The expression grammar is:

- Label atom: `manages`
- Group: `(manages|reviews)`
- Concatenation: `manages/reviews`
- Alternation: `manages|reviews`
- Repetition: `manages*` or `manages{1,3}`

Precedence is repetition, concatenation, then alternation. The start vertex must be non-negative. When the graph argument is omitted, the two-argument form requires one unambiguous registered graph. Syntax depth is limited to 256 and NFA or DFA state count to 16,384.

## Traversal support predicates

```sql
SELECT id
FROM people
WHERE graph_traverse('network', 1, 'manages', 2)
ORDER BY id;
```

`graph_traverse(graph, start, edge_label, depth)` includes reachable support through the requested depth. A NULL label permits all labels according to the function contract.

One-hop neighbors use direction:

```sql
SELECT id
FROM people
WHERE graph_neighbors('network', 1, 'manages', 'out')
ORDER BY id;
```

`graph_edges(graph)` produces graph edge support. `traverse_match` integrates traversal with ranked retrieval, and `temporal_traverse` adds the implemented time interval constraints.

## Centrality

Named graph functions are `graph_pagerank`, `graph_hits`, and `graph_betweenness`. Short aliases `pagerank`, `hits`, and `betweenness` can use the single registered graph where unambiguous.

```sql
SELECT id, _score
FROM people
WHERE graph_pagerank('network')
ORDER BY _score DESC, id ASC;
```

Centrality produces ranked support and `_score`, so it can be filtered or fused with other retrieval signals.

## Transactions

Graph catalog, vertices, edges, path indexes, and relational state share the engine transaction protocol. Use an explicit transaction when an application writes the same identity to a table and a graph:

```sql
BEGIN;
INSERT INTO services (service_id, owner) VALUES (10, 'platform');
SELECT * FROM cypher('network', $$
    CREATE (:Service {service_id: 10, name: 'worker'})
$$) AS (ignored agtype);
COMMIT;
```

An error before commit should lead to rollback of the complete unit.
