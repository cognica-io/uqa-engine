# Expressions and Functions

This chapter is a name-level catalog of built-in expression functions. Most signatures follow familiar PostgreSQL forms, but only the names and argument shapes implemented by UQA Engine are available. Validate a migration with executable fixtures instead of assuming the complete PostgreSQL overload set.

## Operators and conditional expressions

Implemented expression families include arithmetic, bitwise operations on integers and bit strings, comparison, Boolean logic, NULL tests, `BETWEEN`, `IN`, `EXISTS`, `LIKE`, `ILIKE`, regular-expression matching, `SIMILAR TO`, concatenation, array construction and subscripting, casts, and searched or simple `CASE`.

`expression IS [NOT] TRUE`, `expression IS [NOT] FALSE` and `expression IS [NOT] UNKNOWN` accept a Boolean expression, including a Boolean domain, and always return a non-NULL Boolean. Unknown literals and undeclared parameters receive Boolean context; explicitly declared non-Boolean operands and set-valued operands fail with `42804`, and invalid Boolean input fails with `22P02`. Analysis checks these requirements before runtime short circuits. A reached operand evaluates once, preserving its errors and effects. NULL `IS NOT TRUE` and NULL `IS NOT FALSE` are true, while NULL `IS NOT UNKNOWN` is false. Stored views and constraints retain the predicate and its selected operand types across reopening.

```sql execute
SELECT value, value IS TRUE AS is_true, value IS NOT FALSE AS is_not_false, value IS UNKNOWN AS is_unknown
FROM (VALUES (true), (false), (NULL::boolean)) AS inputs(value)
ORDER BY value NULLS LAST;
```

For an array comparison such as `v = ANY(items)`, SQL resolves the operator using the type of `v` and the element type of `items`. Use `v OPERATOR(public.=) ANY(items)` to specify the operator schema. A view keeps the operator selected when the view was defined. Changing `search_path` affects new queries. The [rational example](../../../examples/rust/extensibility/src/rational/tests/operators.rs) shows how these queries behave when two schemas define different equality operators for the same type.

Range predicates follow PostgreSQL's separate comparison rules: `x BETWEEN lo AND hi` uses `x >= lo AND x <= hi`; `BETWEEN SYMMETRIC` also checks the reversed bounds. Each comparison selects its operand types independently. Volatile expressions and scalar subqueries can therefore run once for each reached comparison, subject to strict-NULL constant folding and Boolean short circuits. Negated range predicates use the corresponding negated comparisons. Initial catalog restoration expands predecessor compound range predicates in views, defaults, CHECK constraints, generated columns, index expressions, partition keys, domain definitions, routines, rules, trigger conditions and foreign-table schemas. Copied operands retain their bound catalog identities and receive independent subquery initialization slots. Schema/procedural execution and view execution optimize private copies; view planning then selects its streaming or materialized path. Rule WHERE conditions use analyzed scalar plans and reject constant UNKNOWN qualifications without executing discarded operands. Scalar values and CHECK constraints retain their distinct three-valued behavior. Required catalog changes commit together during initial open; a failed restoration rolls them back and secondary sessions cannot perform the migration. Eligible volatile view and derived-table projections evaluate rows as their parent requests them, so a parent LIMIT does not exhaust unrelated input rows. Shared CTE materialization remains controlled by the CTE owner.

```sql
SELECT CASE
           WHEN score >= 0.8 THEN 'high'
           WHEN score >= 0.5 THEN 'medium'
           ELSE 'low'
       END AS band
FROM predictions;
```

The conditions of `WHERE`, `HAVING`, `JOIN ... ON`, a searched `CASE`, `AND`, `OR`, `NOT`, and an aggregate's `FILTER` must be `boolean` or a domain over it, as in PostgreSQL: any other type is `42804` (`argument of WHERE must be type boolean, not type integer`), and a quoted literal whose type is not yet known is read as boolean input, so `'false'`, `'no'`, `'off'`, `'0'`, and their prefixes are false and text that is not a boolean is `22P02`. The operand of a simple `CASE` is compared with each value instead. The retrieval predicates in [Retrieval](06-retrieval.md) are conditions as well.

`LIKE`, `ILIKE`, `SIMILAR TO`, `~`, `~*`, `!~` and `!~*` select their PostgreSQL operator from the declared operands. Invalid operand types report `42883`. Character input retains its padding for native pattern matching. `LIKE` also accepts bytea operands: `_` consumes one byte, including a non-UTF-8 byte, and `%` consumes any byte sequence. SQL functions and host callbacks with pattern-like names retain their ordinary call semantics. Stored views preserve both kinds of identity and the distinction between a negative operator and an explicit outer `NOT`. `LIKE` and `ILIKE` use the call's input collation: `ILIKE` folds the case of both operands with the collation's provider, so under `C`, `POSIX` and `ucs_basic` it folds ASCII letters only, and operands whose implicit collations conflict report `42P22`, `could not determine which collation to use for LIKE` or `ILIKE`, with the hint `Use the COLLATE clause to set the collation explicitly.` Regular-expression operators follow the [regular-expression rules](#regular-expressions).

`LIKE`, `ILIKE`, and `SIMILAR TO` accept a runtime `ESCAPE` expression; bytea LIKE requires a bytea escape. Omitting the clause uses PostgreSQL's default backslash escape, `ESCAPE ''` disables escaping, and `ESCAPE NULL` produces NULL. A nonempty text escape contains exactly one character; a binary escape contains one byte. Invalid escapes report `22025` with PostgreSQL's hint. Escaped wildcard and regular-expression metacharacters are literal, while escaped alphanumeric characters in `SIMILAR TO` retain PostgreSQL regular-expression escape behavior. Escape helpers remain independently evaluated strict expressions, including when the match input is NULL.

```sql execute
SELECT value
FROM (VALUES ('a_b'), ('axb')) AS candidates(value)
WHERE value LIKE 'a!_b' ESCAPE '!';
```

```sql execute
SELECT '\xff'::bytea LIKE '_'::bytea AS binary_match,
       'a'::character(4) LIKE 'a' AS padded_match;
```

## Integer bitwise operators

`left & right`, `left | right` and `left # right` compute bitwise AND, OR and exclusive OR; prefix `~value` complements every bit. These forms select the `smallint`, `integer` or `bigint` overload from the declared operands and return that integer type. Mixed integer operands use the selected common integer width. `value << count` and `value >> count` require an `integer` shift count and preserve the left operand's selected integer type. Right shift extends the sign bit; left shift discards bits beyond the result width. For `smallint`, shifting first promotes the value to 32 bits and then truncates to 16 bits. Shift counts use their low five bits for `smallint` and `integer`, and their low six bits for `bigint`, including negative counts.

These operators are strict and immutable. They introduce no state change; reached argument expressions retain their ordinary effects, conversion errors and evaluation order, including PostgreSQL's planning-time strict-NULL folding. Unknown literals and parameters use ordinary operator inference. Unsupported types report `42883`, an ambiguous all-unknown signature reports `42725`, and invalid or out-of-range integer input retains its normal cast diagnostic. Generated columns, expression indexes and stored views retain the selected integer width through reopening. Binary `~` continues to mean regular-expression matching.

```sql execute
SELECT 7 & 3 AS intersection, 7 | 8 AS union_bits, 7 # 3 AS exclusive_bits,
       ~7 AS complement, 1::smallint << 32 AS promoted_shift, (-7)::bigint >> 1 AS signed_shift;
```

## Concatenation

`left || right` selects text, bytea, JSONB or compatible-array concatenation from the operands' declared types. A text operand can also concatenate with a non-array value using that value's typed text output; enum and composite inputs retain their catalog identity, and temporal output observes the invoking session settings. The result is text for the text overloads, bytea for bytea inputs, JSONB for JSONB inputs or the selected compatible array type. Array append and prepend preserve element order, selected element conversions and scalar versus array NULL roles.

Scalar concatenation returns NULL if either input is NULL. Array concatenation retains the existing non-strict cat, append and prepend behavior: a scalar NULL can become an element rather than discarding the entire result. An undefined operand pair reports `42883`. The operator evaluates reached operands once in their existing order and introduces no separate state change. Stored expressions and both `pg_get_viewdef` SQL forms retain the selected operator independently of ordinary function lookup; named SQL functions and host callbacks remain ordinary calls.

```sql execute
SELECT 'value=' || 7 AS label, ARRAY[1, 2] || ARRAY[3] AS items;
```

## Row and composite values

`ROW(...)` and a parenthesized list of two or more expressions build an anonymous row; casting it to a [composite type](02-ddl.md#composite-types) or assigning it to a column of one coerces each field to its attribute's type, and a row with a different number of fields reports `42846` with PostgreSQL's detail. Text casts to a composite type as `record_in` reads it, and a composite value casts to text as `record_out` writes it, quoting a field that is empty or contains a separator, parenthesis, quote, backslash or whitespace. `(value).field` selects a field: an attribute of a composite value, the `fN` field of an anonymous row, or a column of a relation through its whole-row reference, which `pg_get_viewdef` prints as the column itself. A missing field reports `42703`, as `column t.missing does not exist`, `column "missing" not found in data type pair` or `could not identify column "f3" in record data type`, and field notation on a value that is not composite reports `42809`.

Use `(expression).*` as a list item in `SELECT`, `RETURNING`, `VALUES` or `ROW(...)`. The expression can be a composite column, a whole row, a function call, a cast, a subscript or a nested field. A plain composite expression remains a single value. For example, `ROW(t.*)` includes each column of `t` and `ROW(t)` has one nested row.

Expansion selects each live field in declaration order. Two fields can have the same label. Expanding the row selects both positions, including when a subquery or common table expression passes the row to the enclosing query. Each field keeps its type and collation. In a select or returning list its name becomes the output label. Unnamed fields of a row constructor have labels `f1`, `f2` and so on. A typed NULL produces one NULL per field. A quoted `(expression)."*"` selects a single attribute named `*`.

Each selection can evaluate the expression separately. For a volatile function, use a `LATERAL` source and select its columns to share one invocation per input row. Stored views and SQL-standard function bodies retain the selected fields and their output labels when an attribute is renamed. Adding a column later does not extend a stored row constructor.

When rendering a stored query, UQA assigns distinct aliases to ranges and fields that would otherwise collide. For example, a subquery with the fields `x`, `x`, `x_1` can appear as `unnamed_subquery(x, x_1, x_1_1)`. An outer reference to the third field then reads `x_1_1 AS x_1`. A whole table row keeps its named composite type even with column aliases. A whole join row has the anonymous type `record` regardless of the types of its input tables.

A noncomposite value reports `42809`. A star in a scalar context such as a function argument reports `0A000` with `row expansion via "*" is not supported here`.

```sql execute
SELECT (ROW(1, 'a'::text)).*;
VALUES ((ROW(1, 'a'::text)).*), (2, 'b');
SELECT ROW((ROW(1, 'a'::text)).*, 9);
SELECT (q.r).* FROM (SELECT s AS r FROM (SELECT 1 AS x, 'two'::text AS x) AS s) AS q;
```

Composite values compare field by field: equality treats two NULL fields as equal, and ordering places NULL fields after all other values, as PostgreSQL's record operators do; anonymous rows compare with SQL's three-valued row comparison instead. `IS NULL` is true for a row or composite value whose fields are all NULL, and `IS NOT NULL` is true when none of its fields is NULL, so a value with both kinds of fields satisfies neither.

```sql execute
SELECT (ROW(1, 'a'::text)).f2 AS second_field,
       ROW(NULL, NULL) IS NULL AS all_null,
       ROW(1, NULL) IS NOT NULL AS none_null,
       ROW(1, NULL) IS NULL AS some_null;
```

## NULL and comparison helpers

| Functions | Purpose |
| --- | --- |
| `coalesce`, `nullif` | NULL selection and conditional NULL |
| `greatest`, `least` | Extremum across scalar arguments |
| `num_nulls`, `num_nonnulls` | Count NULL or non-NULL arguments |

### Counting NULL arguments

`num_nulls(value [, ...])` and `num_nonnulls(value [, ...])` accept one or more values of any SQL types. Use `VARIADIC array_expression` to count array elements. The result is an integer. A single NULL argument contributes one to `num_nulls` and zero to `num_nonnulls`. A NULL variadic array yields NULL.

A table or domain `CHECK` can use either function. The stored call keeps the selected procedure when the database reopens or the search path changes. Omitting every argument raises `42883`. A row that violates the constraint raises `23514`.

```sql
CREATE TABLE contact (
    id integer PRIMARY KEY,
    email text,
    phone text,
    CHECK (num_nonnulls(email, phone) = 1)
);
INSERT INTO contact VALUES (1, 'user@example.org', NULL);
SELECT num_nulls(email, phone) FROM contact;
```

## Function overload resolution

For the implemented fixed-signature built-ins documented below, ordinary expressions and generated expressions use one PostgreSQL 18-style candidate-selection contract. Unqualified calls combine visible SQL user functions with `pg_catalog` candidates according to `search_path`; qualified names, exact and implicit matches, preferred types, unknown-category selection, domain base types, named arguments, defaults, and stored bindings use the same resolver. This contract is limited to the listed implemented signatures and does not imply support for PostgreSQL's complete built-in, polymorphic, operator, cast, or `pg_proc` matrix.

The shared fixed-signature registry covers `abs`, `mod`, `power`, `pow`, `sqrt`, `cbrt`, `casefold`, `reverse`, `substring`, `md5`, `crc32`, `crc32c`, `sha224`, `sha256`, `sha384`, `sha512`, `scale`, `min_scale`, `trim_scale`, `div`, `gcd`, `lcm`, the documented one-argument length family, `extract`, `date_part`, `date_trunc`, `justify_days`, `justify_hours`, `justify_interval`, `gamma`, `lgamma`, `json_strip_nulls`, `jsonb_strip_nulls`, `to_bin`, `to_hex`, `to_oct`, `to_regproc`, `to_regprocedure`, `to_regclass`, `to_regcollation`, `to_regnamespace`, `to_regrole`, `to_regtype`, `pg_collation_for`, `format_type`, the unit and range `random` functions, and the documented UUID generation and extraction functions. Polymorphic array transformations retain their specialized type-substitution path.

Numeric operator syntax (`%`, `^`, unary `+`, `@`, `|/`, and `||/`) selects an operator independently of ordinary function names and `search_path`. Modulo preserves its selected integer or numeric type, power selects numeric or double precision, unary plus and absolute value preserve the selected numeric width, and the square-root and cube-root operators return double precision. Ordinary numeric functions participate in the fixed-signature lookup above; for example, a visible user `mod(integer, integer)` can change `mod(7, 3)` while `7 % 3` still returns `1`. Prepared parameters and stored definitions retain the selected operand types. Undefined operand combinations report `42883`, ambiguous combinations report `42725`, integer result overflow reports `22003`, and invalid floating power or square-root inputs report `2201F`.

## View definition functions

```sql
SELECT pg_get_viewdef(view_oid);
SELECT pg_get_viewdef(view_oid, pretty);
SELECT pg_get_viewdef(view_oid, wrap_column);
SELECT pg_get_viewdef(view_name);
SELECT pg_get_viewdef(view_name, pretty);
```

`view_oid` is an `oid` value, including a relation name cast to `regclass`; `view_name` is a `text` value resolved through the current search path and schema `USAGE` privileges. `pretty` is a Boolean value that defaults to false. The integer `wrap_column` overload enables pretty printing and controls target-list wrapping; zero places targets on separate lines and a negative value permits an unlimited line width.

The result is `text` containing the reconstructed SELECT command and its terminating semicolon for a regular or materialized view. Reconstruction reads the stored query without executing it, preserves fixed public output names, and chooses schema qualification against the caller's search path. View and source renames, replacement, transactions, savepoints, temporary relations, and durable reopen are reflected in subsequent calls. `pg_views.definition` and `pg_matviews.definition` expose the same default definition. `information_schema.views.view_definition` exposes it only to an enabled owning role; another role with view privileges sees NULL in that column.

Stored arithmetic and comparison expressions retain the input conversions of their selected PostgreSQL operator. Numeric/integer expressions print the numeric input cast, and real/integer arithmetic prints the integer operand's selected double-precision conversion. Cross-type integer and real/double operators retain their independently declared operand types. Domain operands retain their base-type relabels, and explicitly written conversions remain explicit through rename and persistent reopening.

`NULLIF(left, right)` resolves its equality operator and returns NULL when that comparison is true; otherwise it returns the coerced left operand with that operand's selected type. For example, `NULLIF(1, 2.0)` returns numeric `1`, while `NULLIF(1::smallint, 2::integer)` retains smallint. A named composite or composite domain keeps its identity when accepted as a record operand. A constant NULL first argument is simplified before execution, while a generic prepared parameter retains runtime evaluation of both inputs. Qualified or quoted user routines named `nullif` keep their ordinary routine identity. Schema-less UQA inputs retain dynamic typing; an unresolved runtime value is not treated as a PostgreSQL `unknown` literal.

Common-type expressions retain the conversions selected during analysis: CASE result arms and COALESCE/GREATEST/LEAST arguments show their selected result type, including domain-to-base relabels. An implicit conversion of an array constructor prints around the array, such as `COALESCE((ARRAY[s])::bigint[], ARRAY[b])`; an explicitly written constructor cast prints its converted elements. Stored SQL-standard routine bodies and generated expressions preserve the same distinction. Array `||` operands retain the selected element promotion in views, generated expressions and SQL-standard bodies. A domain over an array wraps its base array, retaining a separate base conversion only when required; operator expressions keep PostgreSQL's unnamed output label. Reconstruction does not execute the expressions or change CASE/COALESCE branch laziness. The display origin of an otherwise identical conversion does not distinguish inherited CHECK constraints, ON CONFLICT index inference or GROUP BY expression identities. A character cast of an explicitly collated input retains the selected outer COLLATE around the analyzed coercion; redundant casts of the exact same type and modifier disappear. Regular and pretty output preserve this form after the view is reopened.

Named windows retain their declaration order and quoted names in a `WINDOW` clause. Calls print the selected definition as `OVER name`; copied definitions retain their base reference, and an inline specification that matches an earlier raw definition reuses that definition as PostgreSQL does. Unused declarations remain visible and retain their column and type dependencies. Each definition's literal inputs are analyzed once before its effective partition, order and frame are shared by its calls. Reconstructing or reopening the view does not repeat those input effects. Legacy records containing only expanded specifications remain readable and print inline windows because they contain no original names to recover.

Every overload propagates NULL arguments. An unknown OID or the OID or name of an existing non-view relation returns NULL. A missing textual relation reports `42P01`, a missing explicitly named schema reports `3F000`, and denied schema access reports `42501`; invalid names and unmatched overloads follow PostgreSQL's name and function-resolution errors. OID lookup does not require SELECT on the view. The routines are stable and parallel restricted, with their five PostgreSQL 18 signatures exposed in `pg_proc`.

```sql execute
CREATE TABLE definition_source (id integer, label text);
CREATE VIEW definition_example (item_id, label) AS
SELECT id, label FROM definition_source WHERE id > 0;
SELECT pg_get_viewdef('definition_example'::regclass) AS definition;
SELECT pg_get_viewdef('definition_example'::regclass, true) AS pretty_definition;
```

## Index definition functions

```sql
SELECT pg_get_indexdef(index_oid);
SELECT pg_get_indexdef(index_oid, column_number, pretty);
```

Both overloads return text reconstructed from the stored index metadata. The one-argument form and a zero `column_number` return the complete CREATE INDEX command without a terminating semicolon. Positive column numbers are one-based and return the selected key expression or included column without its ordering options; negative or out-of-range numbers return an empty string. The full definition preserves uniqueness, the access method, key expressions and order, NULL placement, included columns, `NULLS NOT DISTINCT`, and the partial predicate. Pretty output uses visible relation names and fewer parentheses. Unknown index OIDs and NULL arguments return NULL. Both PostgreSQL signatures are stable, strict, and parallel safe and are exposed in `pg_proc`.

## Role names

`pg_get_userbyid(role_oid oid)` returns the selected role's current name as `name`, including when the caller cannot assume that role. It reads the role catalog without changing database state. NULL input returns NULL; an unknown OID returns `unknown (OID=n)`. The built-in is strict, stable and parallel safe, with PostgreSQL catalog OID 1642. Its result must not be used in an immutable index or generated-column expression.

```sql execute
SELECT pg_get_userbyid(0) AS missing_role,
       pg_get_userbyid(oid) AS role_name
FROM pg_roles WHERE rolname = current_user;
```

## Type display

```sql
SELECT format_type(type_oid, type_modifier);
```

`format_type(type_oid oid, type_modifier integer)` returns the represented catalog type's SQL display name as `text` without changing database state. A NULL modifier omits a modifier; an explicit negative modifier also omits it but preserves PostgreSQL's `bpchar` spelling for unconstrained character types. Character lengths, numeric precision and signed scale, temporal precision, interval fields, and array element modifiers use PostgreSQL's encoded typmods.

A NULL type OID returns NULL, OID zero returns `-`, and an unknown OID returns `???`. Invalid encoded interval field combinations raise `XX000`. The function is stable, parallel safe, and non-strict, with its `(oid, integer) -> text` signature exposed in `pg_proc` as OID 1081. The complete PostgreSQL type and function catalogs remain subject to the compatibility matrix.

The following query returns `character varying(8)`, `numeric(10,2)`, and `timestamp(3) with time zone[]`:

```sql execute
SELECT format_type(1043, 12) AS bounded_text,
       format_type(1700, 655366) AS decimal_type,
       format_type(1185, 3) AS timestamp_array;
```

## Text functions

Text and bytea results use PostgreSQL’s 1 GB allocation limit (1,073,741,823 bytes including allocation overhead). Functions such as `repeat` reject oversized lengths before allocation. Functions that assemble their result incrementally, including `regexp_replace` and `string_agg`, report SQLSTATE `54000` on the append that would exceed the limit.

| Group | Functions |
| --- | --- |
| Case and shape | `upper`, `lower`, `casefold`, `initcap`, `reverse` |
| Length | `length`, `char_length`, `character_length`, `octet_length`, `bit_length` |
| Trim and pad | `trim`, `btrim`, `ltrim`, `rtrim`, `lpad`, `rpad` |
| Composition | `concat`, `concat_ws`, `replace`, `repeat`, `translate`, `overlay`, `format` |
| Slicing and location | `substring`, `substr`, `left`, `right`, `position`, `strpos`, `starts_with`, `split_part` |
| Pattern and regular expression | `like`, `ilike`, `similar_to`, `regexp_match`, `regexp_matches`, `regexp_replace`, `regexp_count`, `regexp_instr`, `regexp_like`, `regexp_substr` |
| Quoting | `quote_ident`, `quote_literal`, `quote_nullable` |
| Character conversion | `ascii`, `chr` |
| Arrays and tables | `string_to_array`, `array_to_string`, `string_to_table`, `regexp_split_to_array`, `regexp_split_to_table` |
| Hash and encoding | `md5`, `sha224`, `sha256`, `sha384`, `sha512`, `crc32`, `crc32c`, `encode`, `decode` |

`format`, `concat` and `concat_ws` use each argument’s declared SQL output function. For example, `format('%s', pg_typeof(1))` produces `integer`. An explicit `VARIADIC` array supplies its elements in row-major order. A NULL variadic array supplies zero arguments to `format` and yields NULL in `concat` and `concat_ws`.

`lpad`, `rpad` and `repeat` use integer counts, treating negative counts as zero. Padding counts characters and repeats a nonempty fill; an empty fill only truncates the input. Before allocating output, PostgreSQL's text-size check includes its four-byte header within the 1,073,741,823-byte allocation limit. Padding checks the UTF-8 worst case of four bytes per result character; `repeat` checks the input byte length times the count. A result beyond that limit reports `54000` (`requested length too large`); a valid result can still exceed the current memory allowance and report `53200`. NULL arguments retain the functions' strict behavior.

`text ^@ text` tests whether the left operand begins with the right operand, returning `boolean`; it shares the `starts_with(text, text)` kernel. Matching is case-sensitive and literal, so `%` and `_` have no wildcard meaning. An empty prefix matches every non-NULL text, and either NULL operand returns NULL. Character-family inputs use PostgreSQL's implicit `text` conversion; unrelated operand types report `42883`. A non-NULL comparison with indeterminate input collation reports `42P22` even for an empty or longer prefix, while conflicting explicit collations report `42P21`. The operator is immutable, changes no database state and retains its native identity in stored definitions independently of routines named `starts_with`. Its [comparison and composition argument](../../design/sql-prefix-comparison.md) describes the scalar boundary.

```sql execute
SELECT '한글문자' ^@ '한글' AS matched,
       'abc' ^@ 'a%' AS literal_prefix,
       'abc' ^@ NULL AS unknown;
```

`casefold(text)` uses the Unicode 16 full default case-fold mapping and returns `text`. It is strict, immutable, parallel-safe, not leakproof, and available through `pg_catalog`; unrelated types, named arguments, and every arity other than one report SQLSTATE `42883`. The regular-expression functions accept PostgreSQL 18 named argument notation; `regexp_replace` also implements its `start` and `N` overloads.

`lower`, `upper`, `initcap` and `casefold` map case under the call's input collation as PostgreSQL 18 does. `C`, `POSIX` and `ucs_basic` change ASCII letters only. `pg_c_utf8` uses Unicode's simple mappings, so `upper(chr(223) COLLATE "pg_c_utf8")` keeps the sharp s. `pg_unicode_fast` and the database default use Unicode's full mappings, special casing and PostgreSQL's final-sigma rule, so `upper(chr(223))` returns `SS`, and ICU collations such as `unicode` use ICU's root mappings and final-sigma rule. `initcap` starts a word after every character that is not a letter or digit, and under an ICU collation at ICU's word boundaries instead, so `initcap('foo_bar' COLLATE "unicode")` returns `Foo_bar` while the other collations return `Foo_Bar`. ICU uses word dictionaries for Thai, Lao, Khmer, Myanmar, Chinese and Japanese text. For example, `initcap('ไทยๆabc' COLLATE "unicode")` returns `ไทยๆabc`. A second repetition mark starts another word, so `initcap('ไทยๆๆabc' COLLATE "unicode")` returns `ไทยๆๆAbc`. An explicit `COLLATE` clause or the collation of a column or domain selects the collation. Operands whose implicit collations conflict leave it indeterminate, which reports `42P22` with the hint `Use the COLLATE clause to set the collation explicitly.` when a non-NULL value needs it, and conflicting explicit collations report `42P21`. Calls in stored definitions keep the collation selected when the definition was created.

An `ALTER COLUMN ... TYPE ... USING` expression reads each source column with its original collation. Partition bounds and arguments to `CALL` and `EXECUTE` also retain the collation selected for their expressions. Collatable results from a function in `FROM`, a merged `JOIN ... USING` column or a scalar subquery carry their derived collation into the outer query. When a text comparison, substring search or hash join reaches an indeterminate collation, the operation reports `42P22`. Use an explicit `COLLATE` on an operand to select the collation.

`reverse(text)` reverses Unicode scalar values and `reverse(bytea)` reverses raw bytes. An unknown literal, NULL, or untyped parameter selects the preferred `text` overload; `varchar`, `character`, `name`, and internal `"char"` inputs are implicitly converted to `text`, while unrelated types and every call other than one positional argument report PostgreSQL's undefined-function SQLSTATE `42883`. Both overloads are strict, immutable, parallel-safe, and available through `pg_catalog`; unqualified user overloads participate in PostgreSQL search-path, exact-match, and preferred-type resolution before a stable function binding is stored in generated expressions.

`md5(text)` hashes the text value's UTF-8 bytes and `md5(bytea)` hashes the raw byte payload; both return a 32-character lowercase hexadecimal `text` digest without changing database state. An unknown literal, NULL, or untyped parameter selects the preferred `text` overload; character-family values are implicitly converted to `text`, while unrelated types, named arguments, and every arity other than one report SQLSTATE `42883`. Both overloads are strict, immutable, parallel-safe, leakproof, available through `pg_catalog`, and bound with the same PostgreSQL search-path and exact-match rules used by generated expressions.

```sql execute
SELECT md5('abc') AS text_hash,
       md5(decode('00ff10', 'hex')) AS bytea_hash;
```

`sha224`, `sha256`, `sha384` and `sha512` take a `bytea` value and return the raw SHA-2 digest as `bytea`. An untyped string literal binds to `bytea`. A typed `text` argument raises `42883`. A NULL input returns NULL. The functions are immutable and leave database and transaction state unchanged. Use `encode` to display the digest as hexadecimal text.

```sql execute
SELECT encode(sha256('abc'::bytea), 'hex') AS digest,
       octet_length(sha512(decode('00ff10', 'hex'))) AS digest_bytes;
```

`crc32(bytea)` and `crc32c(bytea)` compute PostgreSQL's CRC-32 and CRC-32C checksums over the raw byte payload and return nonnegative `bigint` values in the unsigned 32-bit range. Because each function has only a `bytea` overload, an unknown literal, NULL, or untyped parameter binds as `bytea`; explicit text, character, numeric, array, named-argument, and non-one-argument calls report SQLSTATE `42883`. User-defined overloads participate in PostgreSQL's string-category, preferred-type, and search-path ranking, and an unresolved unknown call reports SQLSTATE `42725` instead of silently selecting the built-in. Both functions are strict, immutable, parallel-safe, leakproof, available through `pg_catalog` as OIDs 6364 and 6365, and generated expressions retain the selected binding across reopen.

```sql execute
SELECT crc32(decode('00ff10', 'hex')) AS crc32,
       crc32c(decode('00ff10', 'hex')) AS crc32c;
```

`get_byte(bytea, integer)` returns the unsigned byte at a zero-based position as `integer`. A negative index or an index at or beyond the byte length raises `2202E` with the valid range; either NULL argument returns NULL. The strict, immutable, parallel-safe function is available through `pg_catalog` and accepts the same implicit argument conversions as PostgreSQL.

`substr(bytea, start[, count])` and `substring(bytea FROM start [FOR count])` return raw bytes using one-based positions. A start before one reduces the available count; a start past the end or a zero count returns empty bytea. Negative counts raise `22011`, and NULL arguments return NULL. Binary substring, reverse, length, encoding, hashing, concatenation and position operate on the byte payload, including retained composite fields interpreted as bytea after an attribute type change.

`substring(bits FROM start [FOR count])` accepts `bit` or `bit varying` input and returns `bit`. Both `start` and the optional `count` are integers. The first bit is at position one. The comma form accepts the same arguments. The function clips the requested interval to the input and returns an empty bit string when they do not overlap. A negative count raises `22011`. A NULL argument yields NULL. Both overloads are immutable and leave database and transaction state unchanged.

```sql execute
SELECT substring(B'10101' FROM 0 FOR 3) AS first_two,
       substring(B'10101'::varbit, 2) AS last_four;
```

`substring(text FROM pattern)` and `substring(text, pattern)` take a POSIX regular expression and return the text matched by its first parenthesized subexpression, or by the whole pattern when it has none; no match, or a first subexpression that does not participate in the match, returns NULL. `substring(text SIMILAR pattern ESCAPE escape)`, `substring(text FROM pattern FOR escape)` with text arguments, and `substring(text, pattern, escape)` translate the SQL regular expression with `similar_to_escape(pattern, escape)`, require the whole string to match, and return the part between its two escape-double-quote separators, the part after a single separator, or the whole match when the pattern has none. The resolved signature selects the form, not the argument values: unknown literals and untyped parameters select the text pattern overloads, so `substring('Thomas' FROM '2')` searches for `2` and returns NULL, while an integer argument selects the positional form. Both pattern forms are immutable and return `text`. The POSIX form is strict. The SQL form follows PostgreSQL's SQL-language definition `substring($1, similar_to_escape($2, $3))`: a NULL pattern or escape returns NULL, a NULL string returns NULL only after the pattern has been translated, a constant NULL argument folds the whole call to NULL, and constant pattern and escape arguments are translated while the statement is planned, so their errors appear even when no row is read, but not when a view or CHECK constraint is created. An invalid POSIX pattern reports `2201B`, a SQL pattern with more than two separators `2200C`, and an escape longer than one character `22025` with PostgreSQL's hint. The text and bytea overloads of `substring` and `substr` are available through `pg_catalog` with PostgreSQL's OIDs, so CHECK constraints, defaults, `regprocedure` input and routine privileges accept them. Matching uses PostgreSQL's engine as described under [Regular expressions](#regular-expressions), including PostgreSQL's shortest match before the first separator when several splits exist. The [compatibility ledger](09-compatibility.md) tracks the remaining differences in error context and SQL syntax in stored definitions.

```sql execute
SELECT substring('Thomas' FROM '...$') AS suffix,
       substring('foobar' FROM 'o(.)b') AS first_group,
       substring('Thomas' SIMILAR '%#"o_a#"_' ESCAPE '#') AS similar_part,
       substring('Thomas' FROM '2') AS no_match;
```

`encode(bytea, format)` and `decode(text, format)` write and read the three formats of PostgreSQL's `encode.c`, whose names compare without regard to case. `hex` writes two lowercase digits for each byte and reads pairs of digits that spaces, tabs and line breaks may separate. `base64` writes a line break after every 76 characters, including one that ends the output, and reads past whitespace; an `=` pads the last group of a sequence. `escape` writes a NUL or a byte with its high bit set as a backslash and three octal digits and doubles a backslash, and reads a backslash followed by another backslash or three octal digits, as the `bytea` input function does. An invalid hex digit reports `22023`, `invalid hexadecimal digit: "g"`, an odd number of digits `22023`, `invalid hexadecimal data: odd number of digits`, an invalid base64 symbol or an incomplete group `22023` with PostgreSQL's message and hint, an invalid escape `22P02`, and an unknown format `22023`, `unrecognized encoding: "name"`.

The one-argument length family preserves PostgreSQL's declared string and binary overloads. `length(text)`, `char_length(text)`, and `character_length(text)` count Unicode characters; their `character` overloads ignore trailing blank padding. `length(bytea)` counts raw bytes. `octet_length(text)` and `octet_length(bytea)` count UTF-8 or raw payload bytes, while `octet_length(character)` includes declared blank padding. `bit_length(text)` and `bit_length(bytea)` return eight times the corresponding byte count; a `character` input reaches the text overload and therefore discards trailing padding. Every overload returns `integer` and is strict, immutable, parallel-safe, and not leakproof.

An unknown literal, NULL, or untyped parameter selects the preferred `text` overload. `varchar`, `name`, and internal `"char"` values convert to `text`; unrelated types, named arguments, and non-one-argument calls report SQLSTATE `42883` when no separate PostgreSQL overload exists. Exact built-in and user-defined overloads follow PostgreSQL search-path precedence, and generated expressions retain the selected binding across reopen. This documented slice does not describe PostgreSQL's separate two-argument `length(bytea, name)` encoding function or length overloads for types outside the implemented carriers.

```sql execute
SELECT length('é') AS characters,
       octet_length('é') AS utf8_octets,
       octet_length('a'::char(3)) AS padded_octets,
       length(decode('00ff10', 'hex')) AS raw_octets,
       bit_length(decode('00ff10', 'hex')) AS raw_bits;
```

### SQL function notation

```text
POSITION(needle IN source)
OVERLAY(source PLACING replacement FROM start [FOR count])
TRIM([BOTH | LEADING | TRAILING] [characters] FROM source)
SUBSTRING(source FROM start [FOR count])
```

Positions start at one. Use matching text, byte strings or bit strings with `POSITION` and `OVERLAY`. Positions count characters, bytes or bits respectively. `POSITION` returns the first matching position as an integer, or zero when the value is absent. `OVERLAY` replaces `count` units, defaulting to the length of the replacement, and returns `text`, `bytea` or `bit`. A start past the end appends the replacement.

`TRIM` removes any run of characters from the specified set at both ends unless you select one end. The default set contains only a space. Character inputs return `text`. For `bytea`, supply the set of bytes explicitly. The result is `bytea`. These string operations return NULL for a NULL argument. An `OVERLAY` start below one raises `22011`. Overflow in the ending position raises `22003`.

A stored expression retains its call notation. For example, `TRIM(LEADING '0' FROM code)` and `ltrim(code, '0')` use the same text overload. The view definition shows which form you wrote. This distinction also applies to `AT TIME ZONE`, `AT LOCAL`, `OVERLAPS`, `COLLATION FOR`, `EXTRACT` and the normalization forms below. The selected `SUBSTRING` overload determines whether the definition shows integer offsets, a regular expression call or `SIMILAR ... ESCAPE`. Changing the display form in a catalog query leaves stored values and dependencies unchanged.

```sql execute
SELECT POSITION('b' IN 'abc') AS pos,
       OVERLAY(B'1011' PLACING B'00' FROM 2) AS bits,
       encode(TRIM(LEADING '\x00'::bytea FROM '\x00004100'::bytea), 'hex') AS payload;
```

The result is `2`, `1001` and `4100`.

`time with time zone AT LOCAL` converts a time to the session time zone. `AT TIME ZONE` accepts a zone name or an interval offset. The result is a `time with time zone` at the requested offset, wrapping across midnight. A named zone uses its offset at the transaction timestamp. An interval must be finite and have no month or day fields, otherwise the call raises `22023`. A NULL argument yields NULL. These conversions leave the session time zone unchanged.

```sql execute
SELECT time with time zone '23:30:00-02' AT TIME ZONE INTERVAL '+03:00' AS shifted, time with time zone '23:30:00-02' AT LOCAL AS local_time;
```

`SYSTEM_USER` returns the authentication identity as text. An embedded session has no external authentication exchange and returns NULL. Use `SESSION_USER` for the session role.

```sql execute
SELECT SYSTEM_USER IS NULL AS no_external_identity;
```

### Unicode normalization

Use `normalize(text [, form])` to convert a string and `text IS [NOT] [form] NORMALIZED` to test its current representation. In this syntax the form is an unquoted keyword. The ordinary calls `pg_catalog.normalize(text [, text])` and `pg_catalog.is_normalized(text [, text])` take the form as a case-insensitive text value, so it can come from a parameter or column.

| Form | Conversion |
|---|---|
| `NFC` (default) | Canonical decomposition followed by composition |
| `NFD` | Canonical decomposition |
| `NFKC` | Compatibility decomposition followed by composition |
| `NFKD` | Compatibility decomposition |

`normalize` returns text. The predicate and `is_normalized` return a boolean. `unicode_assigned(text)` is true if every character has an assigned Unicode general category, including private-use characters. It is true for empty text. A NULL argument produces NULL, including in the negated predicate. `unicode_version()` and `icu_unicode_version()` return the Unicode data version as text. Both report `16.0`.

Normalization uses the same character data in every collation. It leaves the input unchanged in storage. Use the normalized result in a generated column or a check constraint to enforce a particular representation. An invalid text form raises `22023`. A quoted form in the SQL keyword syntax raises `42601`.

```sql execute
SELECT normalize('e' || chr(769)) = 'é' AS same,
       'é' IS NFD NORMALIZED AS decomposed,
       normalize('ﬁ', NFKC) AS letters;
```

This returns true, false and `fi`.

```sql execute
SELECT unicode_assigned('é') AS assigned, unicode_version() AS unicode_data, icu_unicode_version() AS icu_data;
```

### Regular expressions

The operators `~`, `~*`, `!~` and `!~*`, `SIMILAR TO`, the functions `regexp_like`, `regexp_match`, `regexp_matches`, `regexp_count`, `regexp_instr`, `regexp_substr`, `regexp_replace`, `regexp_split_to_table` and `regexp_split_to_array`, and the pattern forms of `substring` evaluate patterns with PostgreSQL 18.4's own Advanced Regular Expression engine, Henry Spencer's library from PostgreSQL's `src/backend/regex`, which the `uqa-pg-regex` crate builds from unchanged, checksummed sources. Patterns therefore have PostgreSQL's syntax and select PostgreSQL's matches: the whole match is the longest or the shortest at the earliest position, as the expression's first quantified atom prefers, and the engine supports back-references, lookahead and lookbehind constraints, the escapes `\d`, `\s`, `\w`, `\m`, `\M`, `\y`, `\Y`, `\A` and `\Z`, bracket expressions with character classes, bounds such as `{2,5}`, non-greedy quantifiers, embedded options such as `(?i)`, and the `***=` and `***:` directors.

The optional flags argument applies PostgreSQL's options in order, a later letter overriding an earlier one. `i` and `c` select case-insensitive and case-sensitive matching; `n` or `m`, `p`, `w` and `s` select newline-sensitive, partial newline-sensitive, inverse partial newline-sensitive and insensitive matching; `x` and `t` select expanded and tight syntax; `q` makes the pattern literal text; and `b` selects basic syntax. `e` also compiles a basic expression, as in PostgreSQL 18, whose flag parsing clears the extended bit together with the advanced one. `g` requests every match where `regexp_matches` and `regexp_replace` accept it. Any other character reports `22023` `invalid regular expression option` before the pattern is compiled.

Character classes, case-insensitive matching and word boundaries follow the call's input collation as PostgreSQL's regular-expression locale support does. `C`, `POSIX` and `ucs_basic` classify ASCII characters only. `pg_c_utf8` uses PostgreSQL's builtin Unicode tables with POSIX-compatible classes, `pg_unicode_fast` and the database default use the same tables with Unicode's classes, and deterministic ICU collations use ICU's locale-independent character properties. A declared libc collation uses the operating system's named character locale. Regular expressions under a nondeterministic collation raise `0A000` before pattern compilation. A call whose input collation is indeterminate reports `42P22` `could not determine which collation to use for regular expression` with the hint `Use the COLLATE clause to set the collation explicitly.`

`regexp_matches`, `regexp_match`, `regexp_count`, `regexp_instr`, `regexp_substr` and the split functions search as PostgreSQL's `setup_regexp_matches` does: each search starts where the previous match ended, or one character later after an empty match, and `^` and lookbehind constraints see the text before the start position. The split functions skip empty matches at the start or end of the input and directly after the previous match. A call that would record more match locations than PostgreSQL's 1 GB allocation limit admits reports `54000` `too many regular expression matches`. `regexp_replace` replaces as PostgreSQL's `replace_text_regexp` does: `\&` inserts the whole match, `\1` to `\9` a parenthesized subexpression, which is empty when it did not take part in the match, and `\\` a backslash, while any other backslash is copied as written; with `N`, the earlier matches are copied unchanged.

An invalid pattern reports `2201B` with PostgreSQL's message, such as `invalid regular expression: parentheses () not balanced`, and a failed search reports `2201B` `regular expression failed: ...`. Each compilation and search may use up to 2 MB of engine stack, PostgreSQL's default `max_stack_depth`, and runs on a separately allocated stack when its thread has less; a pattern that needs more reports `invalid regular expression: regular expression is too complex`. In the browser WASM binding the engine's recursion uses the JavaScript engine's call stack, so the engine maintains a conservative upper bound on its live call frames and reports the same error beyond about 1,490 frames, which admits roughly 300 levels of nested capturing groups or a literal of about 1,490 characters. A session reuses up to 32 compiled patterns with identical pattern text, compile flags and input collation; retained patterns share its bounded retention allowance and are evicted under pressure. The engine's per-search working memory is charged to the invoking statement's memory allowance where one applies, and matching observes statement cancellation and `statement_timeout`, reporting `57014`. The functions do not change database state.

```sql execute
SELECT regexp_match('abc01234xyz', '(.*?)(\d+)(.*)') AS shortest,
       regexp_count('ababab', 'ab|abab') AS matches,
       regexp_replace('a1b2c3', '([a-z])(\d)', '\2\1', 1, 2) AS second_swapped,
       regexp_split_to_array('one, two,three', ',\s*') AS pieces;
```

The query returns `{abc,0,""}`, `2`, `a12bc3` and `{one,two,three}`: the non-greedy first atom makes the whole match as short as possible, and the count takes the longest alternative at each position.

## Numeric functions

| Group | Functions |
| --- | --- |
| Basic | `abs`, `sign`, `round`, `trunc`, `ceil`, `ceiling`, `floor` |
| Powers and roots | `power`, `pow`, `sqrt`, `cbrt`, `gamma`, `lgamma`, `exp`, `ln`, `log`, `log10`, `log2` |
| Decimal scale | `scale`, `min_scale`, `trim_scale` |
| Division and number theory | `mod`, `div`, `gcd`, `lcm`, `factorial` |
| Trigonometric | `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2` |
| Hyperbolic | `sinh`, `cosh`, `tanh` |
| Angles and constants | `pi`, `degrees`, `radians` |
| Bucketing | `width_bucket` |
| Random | `random`, `setseed` |
| Formatting | `to_bin`, `to_oct`, `to_hex`, `to_number` |

`scale(numeric)` returns the number of displayed fractional digits as an `integer`. `min_scale(numeric)` returns the smallest number needed to represent the value exactly, also as an `integer`. `trim_scale(numeric)` returns a `numeric` with trailing fractional zeros removed. For NaN and both infinities the scale queries return NULL and `trim_scale` preserves the input.

`div(numeric, numeric)` returns the `numeric` quotient truncated toward zero. `gcd` and `lcm` each take two values of the same type and return that type. For finite inputs their results are nonnegative. The `numeric` overloads preserve the larger input scale and return NaN for nonfinite operands. The `integer` and `bigint` overloads report `22003` if the result exceeds the selected type. All six functions are immutable, return NULL for a NULL argument and leave database and transaction state unchanged.

```sql execute
SELECT scale(1.500) AS displayed, min_scale(1.500) AS required,
       trim_scale(1.500) AS trimmed, div(9.99, 0.3) AS quotient,
       gcd(7.50, 2.5) AS divisor, lcm(1.5, 2.5) AS multiple;
```

`factorial(bigint)` returns an exact `numeric`. Smallint and integer arguments widen to bigint; untyped text and NULL resolve through that signature. Typed numeric, floating-point, text and Boolean arguments and unsupported arities report SQLSTATE `42883`. The function is strict and immutable and does not change database state. It returns 1 for 0 and 1, accepts integer inputs through 32177, and reports `22003` for negative inputs or larger arguments. Invalid untyped integer text reports `22P02`. Numeric construction preserves the caller's memory allowance and cancellation scope.

```sql execute
SELECT factorial(34) AS exact_factorial;
```

The result is `295232799039604140847618609643520000000`.

`round(double precision)` and `round(numeric)` return the same type as the selected argument. `round(numeric, integer)` returns a numeric value rounded to the requested number of decimal places; floating-point values need an explicit cast to numeric when a precision argument is supplied. These functions do not change database state. A two-argument call with `real` or `double precision` reports SQLSTATE `42883`, including when the first argument is NULL.

```sql execute
SELECT round(2.71828::numeric, 2) AS rounded,
       round(sin(pi() / 2)::numeric, 6) AS rounded_sine;
```

`gamma(double precision)` evaluates the gamma function and `lgamma(double precision)` evaluates the natural logarithm of its absolute value. PostgreSQL's implicit numeric conversions let `smallint`, `integer`, `bigint`, `numeric`, and `real` inputs reach the `double precision` signature, while unknown inputs participate in the same category, preferred-type, exact-match, and search-path ranking as user-defined overloads. Both functions are strict, immutable, parallel-safe, not leakproof, available through `pg_catalog` as OIDs 6383 and 6384, and retain their selected binding in generated expressions across reopen. Native builds call the host C math library as PostgreSQL does, so platform-specific last-bit results follow that library; targets without a native C ABI use the portable Rust math implementation. `gamma` reports SQLSTATE `22003` at poles, overflow, and underflow and for negative infinity while preserving positive infinity and NaN; `lgamma` reports `22003` at poles while preserving either infinity as positive infinity and preserving NaN. Invalid unknown text reports the `double precision` input error SQLSTATE `22P02`, and unsupported explicit signatures report `42883`.

`to_bin`, `to_oct`, and `to_hex` accept PostgreSQL's exact `integer` and `bigint` overloads and return lowercase, unprefixed text; negative values use the argument type's 32-bit or 64-bit two's-complement representation. Because neither overload is preferred, an unknown, NULL, or `smallint` argument without an explicit target is ambiguous and reports SQLSTATE `42725`; unrelated types, named arguments, and unsupported arities report `42883`. `to_number(text, 'RN')` reads the PostgreSQL Roman-numeral prefix after leading whitespace, accepts values from 1 through 3999, and ignores input after that prefix.

`random()` returns a `double precision` value from 0.0 inclusive to 1.0 exclusive. `random(min, max)` has exact `integer`, `bigint`, and `numeric` overloads and samples both bounds inclusively; mixed integer arguments select PostgreSQL's promoted overload, and a numeric result uses the greater fractional scale of its bounds. NULL bounds produce NULL, a lower bound greater than the upper bound and non-finite numeric bounds report SQLSTATE `22023`, and equal bounds do not advance the random stream. Random state is session-local and nontransactional, so failed statements and transaction or savepoint rollback leave consumed draws and `setseed` changes in place; `setseed` reproduces PostgreSQL's sequence across the unit and range forms. Use these functions for deterministic tests and non-cryptographic sampling only; `gen_random_uuid` and `uuidv4` produce random version 4 UUIDs, while `uuidv7([shift interval])` produces time-ordered version 7 UUIDs.

## UUID functions

| Function | Result |
| --- | --- |
| `gen_random_uuid()`, `uuidv4()` | Random RFC variant version 4 UUID |
| `uuidv7([shift interval])` | RFC variant version 7 UUID with an optional timestamp shift |
| `uuid_extract_version(uuid)` | RFC 9562 version nibble as `smallint`, or NULL for a non-RFC variant including the nil UUID |
| `uuid_extract_timestamp(uuid)` | Version 1 or version 7 timestamp as `timestamp with time zone`, or NULL for every other version or variant |

The extraction functions are strict and immutable. Version 1 timestamps use the UUID 100-nanosecond epoch and are floored to PostgreSQL's microsecond precision, while version 7 timestamps use the leading 48-bit Unix millisecond field; sub-millisecond random or counter bits do not affect the extracted timestamp.

`gen_random_uuid()` and `uuidv4()` accept no arguments. `uuidv7()` also accepts one `interval` argument whose declared name is `shift`; unsupported argument types, names, and arities report SQLSTATE `42883`. The three generator functions are volatile and therefore unavailable in generated expressions. UUIDv7 shifts apply interval months and days through the invoking session's `TimeZone`, followed by elapsed microseconds. PostgreSQL retains only the low 48 bits of the shifted Unix millisecond timestamp: accepted pre-1970 or distant-future shifts wrap in that field, and infinite shifts use PostgreSQL's raw timestamp conversion. These shifts need not preserve timestamp ordering. A NULL shift returns NULL; an interval operation outside the valid timestamp domain reports `22008`. Random UUID bits are not reproducible across calls.

## Points

Use `point(x, y)` to construct a point or cast a pair such as `'(1.25,-2)'::point`. Both coordinates use `double precision`. The first coordinate is x and the second is y.

The result has type `point` and displays as `(x,y)`. A NULL coordinate makes the result NULL. A call in `FROM` contributes one column and one row even when the value is NULL.

A stored point retains both coordinates. Updates and rollbacks follow the containing row. Restoring the table and its views preserves their point types.

Text input accepts two comma-separated coordinates with optional surrounding parentheses. An invalid pair raises `22P02`. A coordinate outside the range of `double precision` raises `22003`.

```sql execute
SELECT p, pg_typeof(p) FROM point(1.25, -2) AS f(p);
```

## Array functions

| Functions | Purpose |
| --- | --- |
| `array_dims`, `array_ndims`, `array_length`, `array_lower`, `array_upper`, `cardinality` | Dimensions, bounds and element count |
| `array_cat`, `array_append`, `array_prepend` | Construction |
| `array_remove`, `array_replace`, `array_trim`, `array_sample`, `array_sort`, `array_reverse` | Transformation |
| `array_position`, `array_positions`, `array_overlap` | Search and overlap |
| `array_to_string`, `array_fill` | Conversion and construction |
| `unnest` | Expand values as a table function |

The six dimension, bound and element-count routines expose PostgreSQL builtin identities in `pg_proc`, including their `anyarray` argument signatures, immutable/strict behavior and parallel safety. Their names and signatures resolve through `regproc` and `regprocedure`, and their EXECUTE privileges apply to direct calls and stored expressions. Array arguments retain their concrete types; an untyped NULL or string cannot determine the polymorphic array type. Dimension arguments use the declared `integer` signature, including implicit `smallint` widening and rejection of `bigint`. Calls participate in ordinary overload resolution, while `pg_catalog` qualification selects the builtin.

`array_reverse(anyarray)` reverses the first dimension, and `array_sort(anyarray [, descending boolean [, nulls_first boolean]])` orders first-dimension elements while preserving dimensions and lower bounds. The result retains its concrete base-array type, including PostgreSQL's flattening of an array domain to that base type. The two- and three-argument sort overloads accept PostgreSQL's `"array"`, `descending`, and `nulls_first` named notation in declaration-independent order; unknown string literals and bare parameters in Boolean slots receive Boolean context, explicit non-Boolean arguments are rejected, NULL arguments are strict, and an unknown array argument cannot determine the polymorphic type. Unqualified calls participate in normal overload resolution: an exact concrete user-function overload can outrank the polymorphic built-in, an implicit-only user candidate conflicts with a viable built-in, and `pg_catalog` qualification selects the built-in directly. A user overload with incompatible argument names does not hide a matching builtin call. Preparation and stored expressions use the same selection, and stored definitions preserve the written named notation. Explicitly declared non-Boolean option parameters fail during preparation; untyped host scalar parameters still receive Boolean context. Sorting uses PostgreSQL element, nested-array, and record ordering for the implemented types. A declared composite element requires supported operators for every live field; anonymous record fields are checked when reached, preserving deciding prefixes and the exact type/arity errors. Sorting zero or one first-dimension element does not select an element comparator. Reversing does not require an element comparator.

`array_position`, `array_positions`, `array_remove` and `array_replace` use the selected element equality with two NULL elements considered equal. Record equality retains live field types, nested values and operator failures, including unsupported `json` fields. A declared composite element without equality support reports `42883` for that composite type before iteration. Searches pass the needle first to equality; removal and replacement pass the array element first, preserving PostgreSQL's diagnostic operand order. `array_position` reports `22004` for a NULL start position after PostgreSQL's empty-array and absent-NULL-search exits. Searches and removal reject multidimensional arrays with `0A000`; replacement retains multidimensional shape and lower bounds.

## Matching text search values

Use `to_tsvector(config regconfig, document text)` to parse a document and `to_tsquery(config regconfig, query text)` to parse a query. Match the results with `document_vector @@ search_query` or `search_query @@ document_vector`. Both orders work with `ANY`, `SOME` and `ALL` over arrays and subqueries.

The configuration argument is a value. For example, `'pg_catalog.simple'` names a configuration in a string literal. A bare identifier refers to a column. The `simple` configuration uses the default parser and the simple dictionary. A copy of the configuration uses its own token mappings. The document can contain ordinary prose. In the query, separate operands with operators such as `&`, `|` and `<->`. Single quotes within the query group words into a phrase.

`to_tsvector` returns a `tsvector` with lexeme positions. `to_tsquery` returns a `tsquery` with normalized operands. The match operator returns `boolean`. A NULL argument produces NULL. Quantified comparisons follow the usual rules for empty sets and NULLs.

The functions read the selected configuration and leave the document, query and configuration unchanged. An empty query produces a notice and an empty `tsquery`. The document parser ignores overlong words and reports a notice.

Invalid query syntax such as `to_tsquery('simple', 'one two')` raises `42601`. Use `'one <-> two'` for adjacent words. A written phrase distance must be between 0 and 16384 inclusive. A larger distance raises `22023`.

```sql execute
WITH articles AS (
    SELECT to_tsvector('simple', 'A quiet street') AS document
)
SELECT document @@ ANY (SELECT to_tsquery('simple', term)
                         FROM (VALUES ('quiet <-> street'), ('garden')) AS terms(term))
FROM articles;
```

## JSON and JSONB functions

| Group | Functions |
| --- | --- |
| Construction | `json_build_object`, `jsonb_build_object`, `json_build_array`, `jsonb_build_array`, `to_json`, `to_jsonb`, `array_to_json`, `row_to_json` |
| Type and size | `json_typeof`, `jsonb_typeof`, `json_array_length`, `jsonb_array_length` |
| Extraction | `json_extract_path`, `jsonb_extract_path`, `json_extract_path_text`, `jsonb_extract_path_text` |
| Containment and keys | `json_contains`, `json_contained_by`, `jsonb_exists`, `jsonb_exists_any`, `jsonb_exists_all` |
| SQL/JSON path | `jsonb_path_exists`, `jsonb_path_match`, `jsonb_path_query`, `jsonb_path_query_array`, `jsonb_path_query_first`, their `_tz` forms, `jsonpath_exists`, `jsonpath_match` |
| Mutation | `jsonb_set`, `jsonb_insert`, `json_delete_path` |
| Formatting | `jsonb_pretty`, `json_strip_nulls`, `jsonb_strip_nulls` |
| Records | [Record conversion](#json-record-conversion) |
| Expansion | `json_each`, `jsonb_each`, `json_each_text`, `jsonb_each_text`, `json_array_elements`, `jsonb_array_elements`, `json_array_elements_text`, `jsonb_array_elements_text`, `json_object_keys`, `jsonb_object_keys` |

The SQL/JSON path functions take `(target jsonb, path jsonpath [, vars jsonb [, silent boolean]])`. The operators `target @? path` and `target @@ path` test existence and a predicate respectively. Use `::jsonpath` to supply a typed path from a text expression. A column of type `jsonpath` holds a path for later use with any target document. You can use a path in a table or domain `CHECK` constraint. For example, `CHECK (body @? '$.field')` requires a non-NULL document to contain a matching field.

Within a path, `$` refers to the document and `@` refers to the current item in a filter. Supply variables such as `$min` as keys without the dollar sign in the `vars` object. Its default is `{}`. Use `.key` or `."a.b"` for a member, `.*` for all members, `[0]` for the first element, `[last]` for the last and `[*]` for all elements. A subscript can select several elements or inclusive ranges such as `[0,2 to last]`. A filter such as `? (@.price >= $min)` keeps items whose predicate is true.

`jsonb_path_query` returns one `jsonb` row per selected item. `jsonb_path_query_array` returns the selection as a single JSON array, including `[]` for no items. `jsonb_path_query_first` returns the first item or SQL NULL. A selected JSON null remains a JSON value. `jsonb_path_exists` tests whether the path yields any item, so a predicate that yields false still produces an item. `jsonb_path_match` returns the single predicate result, with SQL NULL for unknown. A SQL NULL argument produces SQL NULL for the scalar forms and no rows for the set form. The `_tz` signatures are stable. The other path functions are immutable.

Evaluating a path leaves the document unchanged. A stored path retains its mode and selectors through commits, rollback, reopen, and full or incremental restore.

The default `lax` mode skips absent members, unwraps arrays for member access and treats a scalar as a single element for array access. In `strict` mode, a missing key or an invalid subscript raises a structural error. The operators and `silent => true` suppress structural errors. A predicate with an invalid comparison yields unknown. A missing variable, a non-object `vars` argument or invalid path syntax is an error even when `silent` is true. A match requires one boolean or JSON null.

```sql execute
SELECT item, ordinality
FROM jsonb_path_query(
    '{"items":[{"price":1},{"price":3},{"price":4}]}',
    '$.items[*] ? (@.price >= $min).price',
    '{"min":3}'
) WITH ORDINALITY AS q(item, ordinality);
```

The two rows contain the prices `3` and `4` with ordinals `1` and `2`.

The inspection functions are `json_typeof(document)`, `jsonb_typeof(document)`, `json_array_length(document)` and `jsonb_array_length(document)`. The expansion functions in the table take the same single argument, as in `json_each(document)` and `jsonb_array_elements_text(document)`.

Supply a `json` value to a `json_` function or a `jsonb` value to its `jsonb_` counterpart. The argument is a document value. Its object keys need no SQL identifier quoting.

The `typeof` functions return the top-level kind as text. The `array_length` functions return the number of elements as an integer. The `each` functions return a text key and a value of the input type. The `object_keys` functions return just the keys. The `array_elements` functions return one value of the input type per element. Textual JSON retains source order, repeated keys and each member's original spelling. JSONB uses its canonical object order and retains the last value for a repeated key.

JSON null is a value in these results. The `each_text` and `array_elements_text` variants return text, decode string contents and turn JSON null into SQL NULL. A SQL NULL input yields SQL NULL for inspection or an empty set for expansion. These functions leave session and transaction state unchanged.

Textual JSON input, inspection and `json_array_elements` preserve Unicode escapes without decoding them. Operations that decode a string reject `\u0000` with `22P05` and unpaired surrogates with `22P02`. Invalid JSON syntax raises `22P02`. The detail describes the invalid token or unexpected end of input. The context identifies the line and shows the input up to the error. Applying an array function to an object or scalar, or an object function to an array or scalar, raises `22023`.

```sql execute
SELECT key, value, json_typeof(value) AS kind
FROM json_each('{"n":1e2,"n":null,"k":"x"}') WITH ORDINALITY
ORDER BY ordinality;
```

The first two rows have key `n`. Their values are `1e2` and JSON `null`. The final row has key `k` and the JSON string `"x"`. See [JSON member expansion](../../design/postgresql-json-members.md) for the rules shared by table functions and select lists.

`jsonb_exists(document jsonb, key text)` and `?` test whether the key matches a top-level object key, string array element or string scalar. `jsonb_exists_any(document jsonb, keys text[])` and `?|` test whether any key matches. `jsonb_exists_all(document jsonb, keys text[])` and `?&` require every key to match. Both array forms ignore NULL elements. With no keys to check, the first returns false and the second returns true. All forms return `boolean`, yield NULL for a NULL argument and leave database and transaction state unchanged. They are immutable.

```sql execute
SELECT jsonb_exists('{"a":1}', 'a') AS object_key,
       jsonb_exists_all('["a","b"]', ARRAY['a',NULL,'b']) AS array_members,
       '{"outer":{"a":1}}'::jsonb ? 'a' AS nested_key;
```

`array_to_json(array [, pretty_bool])` and `row_to_json(record [, pretty_bool])` return JSON. A true second argument inserts a newline and a space between top-level elements or fields. A null argument returns SQL NULL. An argument of the wrong type fails during function resolution. Extension values use their registered text output as JSON strings.

`SELECT array_to_json(ARRAY[[1, 2], [3, 4]], true)` returns the following JSON.

```json
[[1,2],
 [3,4]]
```

JSON expansion functions are table functions when used in `FROM`.

### JSON extraction operators

Use `value -> key`, `value ->> key`, `value #> path` or `value #>> path`, where `value` is a JSON or JSONB expression. A text `key` selects an object field; an integer `key` selects a zero-based array element, with negative indexes counted from the end. Text keys do not select array indexes, and integer indexes do not select object fields. A `path` is a PostgreSQL `text[]` value whose elements traverse object fields or array indexes; use an array constructor for keys containing commas or other array-literal syntax.

The `->` and `#>` operators return the input JSON or JSONB type. The `->>` and `#>>` operators return text, unquoting JSON strings. Missing keys, out-of-range indexes, incompatible structures and SQL NULL operands return SQL NULL. A present JSON null remains a JSON or JSONB null under `->` and `#>`, but becomes SQL NULL under text extraction. A NULL path element returns SQL NULL; an empty path returns the input value in the operator's result type.

These operators do not change database or transaction state. JSONB extraction results support JSONB equality, including in queries over empty tables, bound-parameter comparisons and generated-column expressions. Equality on JSON values remains an operator-resolution error. Invalid operand types fail operator resolution, and malformed JSON or path-array input fails conversion rather than being treated as a missing field.

```sql execute
SELECT ('{"query":{}}'::jsonb -> 'query') = '{}'::jsonb AS matches,
       ('{"query":null}'::jsonb -> 'query') = 'null'::jsonb AS json_null,
       ('{}'::jsonb -> 'query') IS NULL AS missing,
       '{"query":null}'::jsonb ->> 'query' AS null_text,
       '{"a,b":{"items":[7]}}'::jsonb #> ARRAY['a,b', 'items', '0'] AS nested,
       '{"name":"UQA"}'::jsonb #>> '{name}' AS name;
```

The results are `true`, `true`, `true`, SQL NULL, JSONB `7` and text `UQA`.

The selected operator determines both operand types before execution: field keys are `text`, positional keys are `integer`, and paths are `text[]`. Applicable implicit casts, including `smallint` to `integer` and `varchar[]` to `text[]`, follow the shared operator rules. A `bigint` or Boolean key, an integer-array path or an explicitly typed scalar-text path is not accepted merely because a value is NULL or the relation is empty. Unknown path literals are read as arrays during analysis. Textual `json` extraction preserves the selected value's original spelling and internal whitespace; `jsonb` uses canonical output. Object extraction selects the last matching duplicate key, and text extraction decodes selected strings.

### JSON record conversion

```text
json_to_record(document) AS alias (column_name type [, ...])
jsonb_to_record(document) AS alias (column_name type [, ...])
json_to_recordset(document) AS alias (column_name type [, ...])
jsonb_to_recordset(document) AS alias (column_name type [, ...])
json_populate_record(base, from_json [, use_json_as_text])
jsonb_populate_record(base, document)
json_populate_recordset(base, from_json [, use_json_as_text])
jsonb_populate_recordset(base, document)
jsonb_populate_record_valid(base, document)
```

Pass a `json` value to the `json_` functions and a `jsonb` value to the `jsonb_` functions. The single-row forms take an object. The set forms take an array of objects. In a `FROM` item, the alias, column names and type names are SQL syntax. The base and document are values. A typed base such as `NULL::address` supplies the row type. The optional Boolean `use_json_as_text` defaults to false.

Each output field takes the value of the matching key. Extra keys are ignored. Missing keys retain the base field, or yield SQL NULL when there is no base value. An explicit JSON null yields SQL NULL even if the base provides a value. Array and composite fields are converted recursively. JSON fields preserve JSON values, including the quotes around strings. JSONB fields use the same equality, grouping and ordering rules as other JSONB expressions.

A record set returns one row per array element in input order. Each conversion starts with the same base. A SQL NULL document yields no rows for a set, a NULL record for the single-row conversion or the base for the single-row population function. In `FROM`, a NULL record supplies one row of NULL fields. The functions read the current type definitions and leave database state unchanged.

A function returning anonymous `record` needs a column definition list in `FROM`. A named composite already defines the columns. Missing or redundant definitions raise `42601`. The set forms reject non-object elements with `22023`. Field conversions enforce the declared types and domain constraints. `jsonb_populate_record_valid` reports whether conversion succeeds and returns SQL NULL for a SQL NULL document.

```sql execute
SELECT * FROM jsonb_to_recordset('[{"a": 1}, {"a": 2}]') AS r(a int);
```

The result has one integer column `a` with values 1 and 2.

### JSONB and numeric hashes

`jsonb_hash(value jsonb)` and `hash_numeric(value numeric)` return `integer`. `jsonb_hash_extended(value jsonb, seed bigint)` and `hash_numeric_extended(value numeric, seed bigint)` return `bigint`. All arguments are values.

For a given seed, equal values have equal hashes. A numeric value's scale does not affect its hash, including inside a JSONB object or array. The low 32 bits of an extended hash with seed zero give the ordinary hash. Distinct inputs can have the same hash. Compare the original values to test equality.

A SQL NULL argument produces SQL NULL. JSON null is a JSONB value and has its own hash. These immutable functions read their arguments without changing database state. The input types enforce their usual syntax and range checks.

```sql
SELECT jsonb_hash('1'::jsonb) = jsonb_hash('1.00'::jsonb) AS equal_hash;
```

The result is one row with `equal_hash` set to true.

### JSON path functions

`json_extract_path(from_json json, VARIADIC path_elems text[])` returns `json`, and `jsonb_extract_path(from_json jsonb, VARIADIC path_elems text[])` returns `jsonb`. Their `_text` variants accept the same arguments and return `text`.

Supply one or more separate text path elements, or one explicit `VARIADIC` array. An explicit array can be empty and multidimensional; its elements are visited in row-major order. An empty path selects the input root. Named arguments require explicit `VARIADIC`, using `from_json` and `path_elems`. Ordinary routine lookup, including implicit `pg_catalog` and earlier explicitly listed schemas, determines whether a native or user-defined overload is selected.

All four functions are strict, immutable and parallel safe and do not change database state. A NULL input, NULL path array, NULL path element or missing path produces SQL NULL. The `_text` forms also convert JSON null to SQL NULL. Input and path arguments must match their declared types through PostgreSQL's implicit conversions; passing the other JSON storage type, a Boolean path element, an integer array or an array without `VARIADIC` fails function resolution. Malformed unknown JSON is rejected during input analysis. Textual extraction that requires an embedded `\u0000` character reports `22P05` with PostgreSQL's Unicode diagnostic.

```sql execute
SELECT json_extract_path('{"a" : [10, 20]}', 'a') AS original_json,
       jsonb_extract_path_text(from_json => '{"a":[10,20]}',
                               VARIADIC path_elems => ARRAY['a','1']) AS selected_text;
```

The results are JSON `[10, 20]` and text `20`. Stored views retain the selected declaration and explicit array argument, and reconstructed SQL can be executed with the same result after reopening.

### Stripping JSON nulls

`json_strip_nulls(target json [, strip_in_arrays boolean DEFAULT false]) -> json` and `jsonb_strip_nulls(target jsonb [, strip_in_arrays boolean DEFAULT false]) -> jsonb` recursively remove object fields whose value is JSON null. The optional flag retains null array elements when omitted or `false` and removes them when `true`; `target` and `strip_in_arrays` support named notation in declaration-independent order. Both functions are strict, immutable, and parallel safe, do not change database state, preserve the input base return type, and accept domains over their declared argument types. Textual `json` results compact insignificant whitespace while preserving object order, duplicate keys, and numeric lexemes and decoding string escapes; `jsonb` results use normal binary-JSON key and numeric canonicalization. Calls with explicit `text`, the other JSON storage type, a non-Boolean flag, an unknown argument name, or an unsupported arity fail during overload resolution, while malformed unknown JSON input reports invalid JSON syntax.

```sql execute
SELECT json_strip_nulls(strip_in_arrays => true, target => '{"keep":1,"drop":null,"items":[null,{"drop":null}]}'::json);
```

## Temporal functions

| Group | Functions |
| --- | --- |
| Current time | `now`, `transaction_timestamp`, `statement_timestamp`, `clock_timestamp`, `current_date`, `current_time`, `current_timestamp`, `localtime`, `localtimestamp`, `timeofday` |
| Conversion | `to_timestamp`, `to_date`, `to_char` |
| Parts and truncation | `extract`, `date_part`, `date_trunc`, `date_bin` |
| Arithmetic and construction | `age`, `make_timestamp`, `make_date`, `make_interval`, `justify_hours`, `justify_days`, `justify_interval` |
| Validation | `isfinite` |

`CURRENT_DATE`, `CURRENT_TIME[(precision)]`, `CURRENT_TIMESTAMP[(precision)]`, `LOCALTIME[(precision)]`, and `LOCALTIMESTAMP[(precision)]` are SQL value expressions. Their result types are `date`, `time with time zone`, `timestamp with time zone`, `time without time zone`, and `timestamp without time zone`, respectively. A precision from zero through six rounds fractional seconds and remains visible in result metadata. SQL value expressions keep their built-in identity even when the search path contains a user function with the same name.

Table and domain `CHECK` constraints retain the SQL value expression and its specified precision. For example, `CHECK (created_on <= CURRENT_DATE)` compares a new or changed row with the date at the start of the transaction. A later transaction evaluates the expression using its own start time.

Use `age(later, earlier)` or `age(earlier)` with timestamp values. Both forms accept `timestamp without time zone` and `timestamp with time zone`. With mixed types, the session time zone determines which instant the unzoned timestamp represents.

The result is an `interval` in calendar years, months, days and time. For zoned timestamps, each input uses its own offset in the session time zone. Either form returns NULL for a NULL input.

The one-argument form uses midnight on the transaction's `CURRENT_DATE` as the later argument. Neither form changes session or transaction state.

An argument list that matches no visible overload raises `42883`. Subtracting two infinities of the same sign raises `22008`. A single infinite operand or two infinities of opposite signs yield a signed infinite interval.

```sql execute
SELECT age(TIMESTAMP '2025-03-15 10:30:00', TIMESTAMP '2024-01-10 09:00:00') AS elapsed;
```

The result is `1 year 2 mons 5 days 01:30:00`.

Use `age(transaction_id)` with an `xid`, such as a row's `xmin`, to measure transaction ID distance. It returns an `integer` or NULL for a NULL input. The difference uses signed 32-bit arithmetic across wraparound. The reserved IDs 0, 1 and 2 have age 2147483647.

The first call with a non-NULL ID uses the current top-level transaction's assigned ID, or the next unassigned ID if the transaction has none. This observation does not consume an ID. The reference stays fixed until the outer transaction ends, including across savepoints. Cast a string literal to `xid` to select this overload explicitly.

```sql execute
SELECT age('3'::xid) - age('4'::xid) AS distance,
       age('2'::xid) AS frozen_age;
```

The result is `1` and `2147483647`.

`now()` and `transaction_timestamp()` return the current transaction's start time. The SQL current date/time expressions use the same transaction clock, which survives subsequent statements, savepoints, rollback to a savepoint, and nested execution. `statement_timestamp()` returns the start time of the outer SQL message; statements in one Simple Query message share it. `clock_timestamp()` and `timeofday()` read the wall clock when evaluated. These expressions do not change transaction state.

```sql execute
SET TIME ZONE 'UTC';
SELECT pg_typeof(CURRENT_TIME)::text AS time_type,
       pg_typeof(LOCALTIMESTAMP)::text AS timestamp_type,
       now() = CURRENT_TIMESTAMP AS same_transaction_clock,
       CURRENT_TIMESTAMP(3) = CURRENT_TIMESTAMP::timestamptz(3) AS same_precision;
```

The results are `time with time zone`, `timestamp without time zone`, `true`, and `true`. The clock example uses UTC. See the [compatibility ledger](09-compatibility.md) for other clock signatures and precision diagnostics.

`EXTRACT(field FROM source)` returns `numeric`, and `date_part(field text, source)` returns `double precision`. Each has overloads for `date`, `time`, `time with time zone`, `timestamp`, `timestamp with time zone` and `interval`. Fields are case-insensitive values, including PostgreSQL unit aliases. Numeric extraction preserves exact microseconds and PostgreSQL decimal scales; date_part uses PostgreSQL floating-point evaluation. Interval epoch counts whole stored years as 365.25 days and remaining months as 30 days while retaining the separate day and time fields. Calendar years, centuries and millennia have no year zero in BC output.

Timestamptz calendar fields and timezone fields use the invoking session's `TimeZone`; epoch remains the UTC instant. Timetz uses its stored offset, and its epoch may be outside a single day's range. The timestamptz overloads are stable; other source overloads are immutable. These functions do not change state and return NULL for a NULL argument. Unknown units report `22023`; recognized units unsupported by the selected source report `0A000`. EXTRACT rejects clock fields on a date, while date_part's SQL date wrapper converts the date to midnight timestamp first. Invalid source types fail overload selection. Stored defaults, views, generated expressions and prepared calls retain the selected source type and volatility.

```sql execute
SELECT extract(epoch FROM interval '1 year') AS exact_seconds,
       extract(epoch FROM timestamp '99999-12-31 23:59:59.123456') AS exact_timestamp,
       date_part('hour', date '2024-01-01') AS midnight_hour;
```

The results are `31557600.000000`, `3093527980799.123456` and `0`, with numeric, numeric and double-precision result types.

`date_bin(stride, source, origin)` takes three positional values. Supply an `interval` for the bin width and two `timestamp` or two `timestamp with time zone` values for the instant to locate and the alignment point. The argument labels describe the values and cannot be used for named notation.

The result has the timestamp type of the selected overload. It is the start of the half-open bin containing the source, aligned to the origin in either direction. A day in the stride spans 24 hours, including across daylight saving transitions. Any NULL argument gives NULL. Both overloads are immutable and leave the session and transaction unchanged.

An infinite source passes through unchanged. For a finite source the origin must be finite and the stride must be finite and positive. A stride with a month or year component raises `0A000`. Other invalid strides, a nonfinite origin and arithmetic overflow raise `22008`.

```sql execute
SELECT date_bin('15 minutes', timestamp '2024-01-01 10:23', timestamp '2024-01-01 10:05') AS start_time,
       date_bin('15 minutes', timestamp '2024-01-01 09:59', timestamp '2024-01-01 10:05') AS earlier;
```

The two bins start at `10:20` and `09:50` on January 1, 2024.

`to_timestamp(input_text, template)` and `to_date(input_text, template)` take two positional text values. The first contains the date or timestamp and the second describes how to read it. `to_timestamp(epoch_seconds)` takes a single double-precision value in seconds since the Unix epoch. The argument labels describe values and cannot be used for named notation.

`to_timestamp` returns `timestamp with time zone` and `to_date` returns `date`. All three overloads return NULL for any NULL argument. The template functions are stable and the epoch conversion is immutable. None changes session or transaction state.

Use `HH24` for a 24-hour clock or `HH12` with `AM` or `PM`. `MS` and `US` read fractional seconds. `FF1` through `FF6` select fractional precision. A template can specify an abbreviation with `TZ` or an offset with `TZH:TZM` or `OF`. Without a zone, timestamp input uses the session's `TimeZone`. An explicit zone identifies the instant. SQL output displays that instant in the session zone using the offset in force at that time.

Invalid field syntax raises `22007`, out-of-range dates and times raise `22008`, and an invalid numeric time zone displacement raises `22009`.

```sql execute
SET TIME ZONE 'UTC';
SELECT to_timestamp('05 Mar 2024 10:20:30.5 PM +05:30', 'DD Mon YYYY HH12:MI:SS.MS AM TZH:TZM') AS instant,
       to_date('2024 060', 'YYYY DDD') AS leap_day,
       to_timestamp(0) AS epoch;
```

The results are `2024-03-05 16:50:30.5+00`, `2024-02-29` and `1970-01-01 00:00:00+00`.

`date_trunc(unit text, source timestamp)` returns a timestamp, and `date_trunc(unit text, source interval)` returns an interval. The unit is a value naming the retained precision, from millennium through microseconds; PostgreSQL unit aliases are accepted case-insensitively. Interval truncation retains separate month, day and time fields, truncates negative fields toward zero and does not convert months into days or hours into days. Timestamp truncation follows calendar boundaries, including Monday-based weeks and BC centuries and millennia. These functions do not mutate state, and a NULL argument produces NULL. An unrecognized unit reports `22023`; a recognized but unsupported unit reports `0A000`, including `week` for intervals because an interval has no calendar date. A timestamp truncation result before PostgreSQL's minimum date reports `22008` instead of returning an out-of-range value.

```sql execute
SELECT date_trunc('hour', interval '1 day 02:34:56') AS whole_hours,
       date_trunc('week', timestamp '2024-05-19 15:23:45') AS week_start;
```

`date_trunc(unit text, source timestamptz [, timezone text])` returns a timestamptz at the requested local calendar boundary. The two-argument overload uses the invoking session's `TimeZone` and is stable; the explicit-zone overload is immutable and can be used in a stored generated column. The timezone argument accepts case-insensitive IANA names, PostgreSQL's default abbreviations and POSIX timezone rules. Named-zone transitions use bundled IANA 2026b data, including historical offsets, so the result does not depend on the host's installed timezone database. Day and coarser truncation resolves the resulting local date's offset; a DST gap uses the offset before the transition and a fold uses the offset after it. Hour and finer truncation retains the source instant's offset. Any NULL argument returns NULL. An unknown timezone reports `22023` before unit validation, and a final UTC result outside the timestamp range reports `22008`.

```sql execute
SET TIME ZONE 'Asia/Seoul';
SELECT extract(epoch FROM date_trunc('day', timestamptz '2024-01-02 03:04:05+00')) AS session_day,
       extract(epoch FROM date_trunc('day', timestamptz '2024-01-02 03:04:05+00', 'America/New_York')) AS explicit_day;
SET TIME ZONE 'UTC';
```

An interval keeps months, days, and time separately. Multiplying or dividing one by a number scales each field on its own and cascades a fractional month into days at 30 days a month and a fractional day into time at 24 hours a day, never upward, so `interval '1 month' * 0.5` is `15 days`; division divides each field rather than multiplying by the reciprocal, and dividing by zero reports SQLSTATE `22012`. `justify_hours` moves whole 24-hour periods of the time into days, `justify_days` moves whole 30-day periods into months, and `justify_interval` does both so that every field takes one sign; each carry truncates toward zero, so `justify_hours(interval '-25 hours')` is `-1 days -01:00:00`. Adding an interval to or subtracting it from a `time` or `time with time zone` value uses only its time field and wraps within the day. A date, time, timestamp, or interval result outside its type's range reports SQLSTATE `22008`.

```sql execute
SELECT interval '1 day' / 3 AS third,
       interval '1 mon 1 day 1 sec' * 0.3 AS scaled,
       justify_interval(interval '1 mon -00:00:01') AS justified;
```

The results are `08:00:00`, `9 days 07:12:00.3`, and `29 days 23:59:59`.

## Range and multirange functions

Each built-in range family has a two- or three-argument constructor such as `int4range(lower, upper [, bounds])`, and each paired multirange family has a variadic constructor such as `int4multirange(range, ...)`. The generic `multirange(range)` constructor returns the paired multirange identity. Constructor results and generated-column bindings retain the declared subtype across storage and reopen.

User SQL and PL/pgSQL routines may declare `anyrange`, `anymultirange`, `anycompatiblerange`, and `anycompatiblemultirange`. Simple-family calls require one exact built-in range family and link `anyelement` to its subtype; compatible-family calls select a common subtype and its paired range identities without inventing unavailable range-to-range casts. Concrete parameter and return bindings survive nested execution, stored expressions, and reopen, while an unknown call that cannot identify a range family reports SQLSTATE `42804`.

| Functions | Purpose |
| --- | --- |
| `lower`, `upper` | Return the outer lower or upper subtype value, or NULL for an empty or unbounded side |
| `isempty` | Test for an empty range or multirange |
| `lower_inc`, `upper_inc` | Test whether the corresponding finite bound is inclusive |
| `lower_inf`, `upper_inf` | Test whether the corresponding bound is unbounded |
| `range_merge(range, range)` | Return the smallest range covering both inputs |
| `range_merge(multirange)` | Return the smallest range covering every member |
| `multirange(range)`, family multirange constructors | Construct the paired normalized multirange |

The subtype distance functions `int4range_subdiff(integer, integer)`, `int8range_subdiff(bigint, bigint)`, `numrange_subdiff(numeric, numeric)`, `daterange_subdiff(date, date)`, `tsrange_subdiff(timestamp, timestamp)` and `tstzrange_subdiff(timestamptz, timestamptz)` return `double precision` without changing state. A NULL input returns NULL after type validation. Dates report a difference in days and timestamps in seconds. Integer and temporal functions convert each PostgreSQL internal value to `double precision` before subtracting; numeric subtracts before converting. Distinct large bigint values can therefore have zero distance, and infinite date/time endpoints follow the native sentinel arithmetic. These functions do not define range equality or ordering. Numeric conversion overflow or underflow reports `22003`; incompatible argument types report `42883`.

```sql execute
SELECT int4range_subdiff(7, 2) AS integer_distance,
       numrange_subdiff(1.25, 0.5) AS numeric_distance,
       daterange_subdiff(DATE '2000-01-02', DATE '2000-01-01') AS days;
```

Range and multirange relationship operators include `&&` for overlap, `@>` for containment, `<@` for contained-by and `-|-` for adjacency. Two containers must belong to the same range family. Distinct declarations with the same endpoint type form separate families. A range or multirange can contain an element of its declared subtype. The reversed form places the element on the left of `<@`. Integer widths and numeric and temporal types remain distinct. Numeric precision and temporal precision do not change the selected type. A domain over the container is accepted. A domain over the element is a distinct polymorphic type and requires an explicit cast to the subtype.

The position operators `<<` and `>>` test whether one range or multirange lies entirely before or after the other. The operator `&<` tests whether the left operand ends at or before the right operand's upper bound. The operator `&>` tests whether the left operand starts at or after the right operand's lower bound. These comparisons account for inclusive, exclusive and unbounded endpoints. They return false if either operand is empty and the other is non-NULL. A NULL operand returns NULL.

For two operands of the same range or multirange type, `+` computes the union, `-` the difference and `*` the intersection. A single range can hold one contiguous interval. A union or difference that would split its result raises SQLSTATE `22000`. A multirange can return several intervals. An empty intersection returns an empty value of the selected type, and a NULL operand returns NULL.

The comparison operators `=`, `<>`, `<`, `<=`, `>` and `>=` use the same order as `ORDER BY` for two values of the same declared range or multirange type. The type declaration determines the ordering of range endpoints.

Containment returns a boolean and does not change state. Included endpoints belong to a range, excluded endpoints do not, an empty range contains no element, and a multirange contains an element if any member does. A NULL operand returns NULL after type validation; incompatible types report `42883` even when their values are NULL. An untyped literal opposite a known range or multirange is read as that container type, so a scalar spelling such as `'2'` reports `22P02`; write `2` or `'2'::integer` to select an integer element. An untyped container opposite an element is ambiguous (`42725`).

```sql execute
SELECT lower('[1,5)'::int4range) AS lower_bound,
       '[1,5)'::int4range && '[4,8)'::int4range AS overlaps,
       '[1,5)'::int4range -|- '[5,8)'::int4range AS adjacent,
       '[1,5)'::int4range @> 2 AS contains_element,
       4 <@ '{[1,3),[4,6)}'::int4multirange AS element_contained,
       range_merge('{[1,3),[8,10)}'::int4multirange) AS covering_range;
```

## Session and identity functions

Implemented helpers include `current_database`, `current_catalog`, `current_user`, `session_user`, `current_schema`, `current_schemas`, `typeof`, and `pg_typeof`. `current_schema` and `current_schemas` follow the session `search_path`, and `current_schema` returns NULL when no schema of the path exists. [`current_setting(text [, boolean])`](08-transactions-and-routines.md#set-and-show) reads active session or transaction settings and returns text, with optional NULL for an unknown setting, and `set_config(text, text, boolean)` assigns one. [`pg_sleep`, `pg_sleep_for` and `pg_sleep_until`](08-transactions-and-routines.md#set-and-show) sleep in the session until a cancel or statement timeout ends them.

The `pg_proc` declaration of `pg_typeof` takes PostgreSQL's unconstrained `"any"` input and returns `regtype`. Matching an unconstrained argument retains its actual type without coercion, including named composite types, arrays and unknown inputs; it does not take exact-match precedence over a concrete overload. Whole-row inputs from a stored table retain that table's composite type through aliases, joins and grouping; derived query rows remain anonymous records. Each reached argument is evaluated normally before its declared type is returned, including side effects and errors. Typed NULL retains its declared type; a bare NULL or unknown string literal returns `unknown`. Unreachable expressions do not acquire runtime effects merely because they occur inside `pg_typeof`.

### Catalog lookup functions

```text
to_regoper(text) -> regoper
to_regoperator(text) -> regoperator
pg_operator_is_visible(oid) -> boolean
pg_opclass_is_visible(oid) -> boolean
pg_opfamily_is_visible(oid) -> boolean
to_regproc(text) -> regproc
to_regprocedure(text) -> regprocedure
to_regclass(text) -> regclass
to_regcollation(text) -> regcollation
to_regnamespace(text) -> regnamespace
to_regrole(text) -> regrole
to_regtype(text) -> regtype
```

`pg_opclass_is_visible(oid)` and `pg_opfamily_is_visible(oid)` test whether an unqualified lookup finds the specified object for its access method. An earlier schema shadows an object with the same name and access method. An unknown OID returns NULL.

`regoper` denotes an operator by name. `regoperator` adds the two operand positions. For example, `'pg_catalog.+(integer,integer)'::regoperator` identifies integer addition. Write `NONE` for the missing left operand of a prefix operator. `to_regoper(text)` and `to_regoperator(text)` return NULL for a missing or ambiguous lookup. `pg_operator_is_visible(oid)` tests whether the search path selects that particular signature and returns NULL for an unknown OID.

When multiple visible signatures share a name, `regoper` output includes the namespace. A `regoperator` value needs the namespace only when an unqualified lookup would fail to find its signature. Both types display unknown OIDs as decimal numbers, including zero. The spelling `-` denotes the minus operator.

The input to a `to_reg*` function is a PostgreSQL object name or type spelling. `to_regclass` resolves a relation, `to_regnamespace` resolves a schema, `to_regrole` resolves one global unqualified role, `to_regproc` resolves a unique visible routine name without selecting an overload, `to_regprocedure` requires a routine name followed by an exact input-type signature, and `to_regtype` accepts PostgreSQL type aliases, qualification, typmods, and array bounds while returning the underlying catalog type identity. Object-name components follow PostgreSQL's `reg*` identifier-string rules, so reserved words and non-whitespace punctuation do not require SQL-statement quoting in the text value; quoted components preserve case and doubled quotes, while unquoted components use PostgreSQL case folding and identifier-length clipping. Type spellings use PostgreSQL's dedicated type-name parser.

Each `to_reg*` function returns the catalog OID in its declared `reg*` alias. Relation, operator, routine and type lookups use `search_path` when the input is unqualified, while roles are global and qualified role names return NULL. A missing object returns NULL. Ambiguous `to_regproc` and `to_regoper` inputs also return NULL. An all-digit input uses PostgreSQL's OID input syntax, including its leading-zero octal form, without requiring the OID to identify an existing object, and `-` denotes OID 0. Text output follows the corresponding `reg*` carrier, including visible-name qualification, role identifier quoting, PostgreSQL built-in type aliases, and decimal output for an unresolved nonzero OID.

`to_regcollation` resolves a collation name to a `regcollation` value without changing database state. Built-in names include `"C"`, `"POSIX"`, `"default"`, `pg_c_utf8`, `ucs_basic`, `unicode` and `pg_unicode_fast`; quoted names retain case. NULL input returns NULL. Direct `regcollation` input reports `42704` for an absent collation, while `to_regcollation` returns NULL. Malformed names (`42602`) and invalid numeric input (`22P02` or `22003`) are likewise soft lookup failures. Cross-database names (`0A000`) and names with too many components (`42601`) remain errors in both paths. Scalars and arrays retain OIDs through casts, defaults, prepared parameters, indexes, views and reopen; OID zero prints `-`, and unknown nonzero OIDs print as decimal numbers.

```sql execute
SELECT '"C"'::regcollation AS collation_name,
       to_regcollation('pg_catalog."POSIX"')::oid AS collation_oid;
```

`pg_catalog.pg_collation` lists installed collations with their OID, provider, encoding, locale and stored version. Use `pg_collation_actual_version(oid)` to read the provider's version for a collation. Function arguments retain the selected collation. For example, `lower('I' COLLATE "tr-x-icu")` returns `ı`, and `COLLATION FOR` on that result reports `"tr-x-icu"`. The installed `und-x-icu` uses the same ordering as `unicode`. Comparisons and `ORDER BY` use the selected locale. Swedish sorts `ä` after `z`, while German sorts it before `z`. Deterministic ICU collations break ties using the original UTF-8 bytes.

```sql execute
SELECT collname, colllocale, collversion, pg_collation_actual_version(oid)
FROM pg_catalog.pg_collation
WHERE collname = 'und-x-icu';
```

`pg_collation_for(expression)` (also written `COLLATION FOR (expression)`) returns the expression's selected collation name as `text`, with identifier quoting. It observes the declared type even when the value is NULL: `pg_collation_for(NULL::text COLLATE "C")` returns `"C"`. An unknown literal or an expression with conflicting implicit collations returns NULL. A noncollatable argument raises `42804` when evaluated; explicit collation conflicts retain their analysis errors. The argument evaluates normally before the observation, preserving its effects and error ordering. The observer itself does not change database state.

```sql execute
SELECT pg_collation_for(NULL::text COLLATE "C") AS declared_collation;
```

The implemented clock routines `now()`, `transaction_timestamp()`, `statement_timestamp()`, `clock_timestamp()` and `timeofday()`, and the text `lower(text)`/`upper(text)` overloads expose their PostgreSQL identities through the same routine catalog. Their hard `regproc`/`regprocedure` inputs, soft lookup functions, numeric OID output and arrays use the ordinary visibility rules. The overloaded names `lower` and `upper` are ambiguous for hard `regproc` input (`42725`) and return NULL from `to_regproc`; `regprocedure` selects their exact text signature. Stored defaults and view definitions retain the selected OID through search-path changes and durable reopening.

The same catalog exposes `mod(smallint,smallint)`, `mod(integer,integer)`, `mod(bigint,bigint)`, `mod(numeric,numeric)`, the `double precision` and `numeric` overloads of `power`, `pow` and `sqrt`, and `cbrt(double precision)`. Exact `regprocedure` signatures select their PostgreSQL identities; the overloaded names `mod`, `power`, `pow` and `sqrt` are ambiguous as `regproc` (`42725`, or NULL from `to_regproc`), while `cbrt` selects its single identity. Default and view constants preserve those OIDs through shadowing and reopen. Prepared input is reanalyzed when `search_path` changes, following ordinary visibility rules.

A cast of a `reg*` value, or of an array of them, to `text`, `name`, `varchar` or `char` spells the value with its output function, element by element for an array, and then applies the target's length, as PostgreSQL's I/O conversion cast does: `'pg_class'::regclass::varchar(4)` is `pg_c` and `0::regclass::name` is `-`.

These lookups do not mutate state. They are strict, stable, parallel-safe, and not leakproof, so a NULL input returns NULL and the functions are rejected in generated-column expressions that require immutability. `pg_catalog.pg_proc` exposes PostgreSQL 18 OIDs 3494, 3479, 3495, 4195, 4086, 4093, and 3493 for the functions in the syntax order above, and `information_schema.routines` exposes their exact `reg*` return aliases.

Malformed relation, routine, namespace, or role names are soft lookup failures and return NULL. A cross-database relation, routine, or type name reports SQLSTATE `0A000`; a malformed type specification reports `42601`; and unsupported argument types, names, or arities report `42883`. Qualified namespace and role inputs do not name an object and return NULL. Direct text-to-`regnamespace` casts resolve a schema to its OID carrier, so the result compares directly with OID catalog columns; a missing schema reports `3F000`, malformed OID syntax reports `22P02`, an out-of-range OID reports `22003`, and a malformed or qualified name reports `42602`. Direct text-to-`regrole` and text-to-`regrole[]` casts likewise use the hard input contract: a missing role reports `42704` with the same numeric and name error states; table writes resolve role names to durable OID carriers, so later role removal changes text output to the stored decimal OID rather than corrupting the value.

PostgreSQL does not permit a non-NULL scalar `regrole` constant to be retained in a column default, `CHECK` constraint, generated expression, partition key, view or materialized-view definition, routine parameter default or SQL-standard body, trigger `WHEN` condition, or rule condition or action; such DDL reports `0A000` after applying the hard input errors above. A role literal remains prohibited when nested inside another cast or a partition expression. Routine declaration and SQL-standard body errors precede this dependency error. A runtime conversion through `text`, an integer or OID value explicitly cast to `regrole`, a NULL `regrole` constant, a `regrole[]` constant, and a SQL source-string routine body remain valid because they do not retain that scalar constant dependency.

```sql execute
SELECT to_regclass('pg_catalog.pg_type') AS relation_oid,
       to_regprocedure('casefold(text)') AS routine_oid,
       to_regproc('now') AS transaction_clock_oid,
       to_regprocedure('lower(text)') AS text_lower_oid,
       to_regprocedure('mod(integer,integer)') AS remainder_oid,
       to_regrole(current_user) AS role_oid,
       to_regtype('integer[]') AS type_oid;
```

## Spatial helpers

`point`, `st_distance`, `st_within`, `st_dwithin`, and `overlaps` provide the implemented point and range operations. UQA Engine does not expose an SQL R-tree index access method, so verify physical behavior for spatial workloads.

## Large objects

Use a large object for binary data that an application reads or writes in chunks. `lo_create(0)` creates an empty object and returns its OID. Pass an unused OID to choose the identifier, or use `lo_from_bytea(oid, data)` to supply the initial bytes. `lo_get(oid, offset, length)` reads a byte range, and `lo_put(oid, offset, data)` overwrites bytes at a zero-based offset. Writing past the end leaves a gap that reads as zero bytes.

```sql
BEGIN;
SELECT lo_from_bytea(73001, decode('aabb', 'hex'));
SELECT lo_put(73001, 4, decode('ff', 'hex'));
SELECT encode(lo_get(73001, 0, 5), 'hex');  -- aabb0000ff
SELECT lo_unlink(73001);
COMMIT;
```

For sequential access, call `lo_open(oid, 262144)` for reading or `lo_open(oid, 131072)` for writing inside a transaction. Pass the returned descriptor to `loread`, `lowrite`, `lo_lseek64`, `lo_tell64`, `lo_truncate64` or `lo_close`. A read-only descriptor retains the snapshot from when it opened. A writable descriptor sees writes in the transaction. Commit and rollback close the transaction's descriptors. A rollback to a savepoint closes descriptors opened since that savepoint. A successful `lo_unlink` closes every descriptor for that object in the calling session. If a savepoint rollback restores the object, call `lo_open` again to obtain a usable descriptor.

The owner can grant `SELECT` and `UPDATE` with `GRANT ... ON LARGE OBJECT oid`. By default, opening for reading requires `SELECT`, and opening for writing requires both privileges. In a session where a superuser enables `lo_compat_privileges`, the active role can read, write and unlink any existing large object. Use `has_largeobject_privilege` to check a role's access. `pg_catalog.pg_largeobject_metadata` exposes each object's OID, owner and ACL. The `pg_catalog.pg_largeobject` table stores its 2 KiB pages and has its own table privileges. Full and incremental backups retain the metadata, grants and stored bytes.

## Sequence functions

```text
nextval(sequence regclass)
currval(sequence regclass)
lastval()
setval(sequence regclass, value bigint)
setval(sequence regclass, value bigint, is_called boolean)
```

The sequence argument accepts the PostgreSQL `regclass` input forms, and smaller integer values are implicitly widened to `bigint`; `lastval` takes no arguments. The argument-bearing signatures are strict, so a NULL argument returns NULL without reading or changing sequence state, and `pg_proc` also marks the zero-argument `lastval` signature strict. Unsupported argument types, named notation, or arities report `42883`.

`nextval` returns the next allocated value and establishes the session's `currval` for that sequence. `currval` returns that session-local value. `lastval` returns the current session value of the sequence most recently advanced by `nextval`. Two-argument `setval` is equivalent to `setval(sequence, value, true)`: it stores the value as already called, establishes `currval`, and makes the next `nextval` advance by the sequence increment. `setval(sequence, value, false)` stores an uncalled value, leaves an existing `currval` unchanged, does not establish one when it is undefined, and makes the next `nextval` return the installed value exactly.

All four value functions acquire RowExclusive on the selected sequence before checking its privileges or using cached values. The lock lasts until the outer transaction ends and survives savepoint rollback; a direct Rust call outside a transaction releases its implicit lock before returning. A call waiting for a sequence definition change retains the original object identity through rename and name reuse, then checks the current definition and authority without advancing the query's ordinary data snapshot. If that object is removed during the wait, the call reports `XX000` rather than using a same-named replacement. This differs from `lastval` finding its selected object already absent before attempting the lock, which reports `55000`.

Only `nextval` selects the sequence read by `lastval`; calling `setval` for another sequence does not change that selection, while a called-state `setval` for the selected sequence changes the value subsequently returned by `lastval`. The first `nextval` that needs a cache block reserves up to the configured count durably without crossing a bound, returns the block's first value, and serves the remaining values from session-local state. Unused values are abandoned when that session ends or runs `DISCARD SEQUENCES`; a successful sequence-definition change invalidates matching blocks in every session. `setval` invalidates the caller's block, while another session may finish values that it reserved before the call. Values allocated by `nextval` or installed by either `setval` form, along with the affected session `currval` and `lastval` state, are not reclaimed by a failed statement, caught PL/pgSQL exception, transaction rollback, or savepoint rollback when the rollback target retains the same sequence definition. An allocation made against an uncommitted `ALTER SEQUENCE` or `RESTART` definition rolls back with that definition, while any earlier reservation against the restored definition remains preserved; the session `currval` and `lastval` produced by the later call still remain. A transaction that changes only a sequence's privileges, owner, name, schema or `OWNED BY` allocates the sequence's values outside itself, as PostgreSQL does, so other sessions draw the following values while it is open and no value is handed out twice whether it commits or rolls back; only a sequence the transaction created, or whose `RESTART`, value options or persistence it changed, allocates inside it. The durable reservation endpoint and called state survive reopen, while `currval`, `lastval`, and unconsumed cache blocks remain session-local. `DISCARD SEQUENCES` clears both session values and abandons those blocks. Rolling back `DROP SEQUENCE` restores its catalog and session identity, while a committed drop followed by same-named recreation does not transfer either session value to the new object.

`currval` reports `55000` when this session has not established a value for its target. `lastval` reports `55000` before any successful `nextval`, after `DISCARD SEQUENCES`, or when the selected sequence object no longer exists. A permanent sequence cannot be changed in a read-only transaction and reports `25006` before even a cached value is consumed; a temporary sequence remains writable there. Declared `smallint`, `integer`, and `bigint` sequence types use their PostgreSQL bounds, with ascending defaults from `1` through the type maximum and descending defaults from the type minimum through `-1`; explicit minimum and maximum values and cycling are honored. An out-of-bounds `setval` reports `22003`, a nonpositive cache size reports `22023`, advancing a noncycling sequence past its configured bound reports `2200H`, a missing relation reports `42P01`, and a relation of another kind reports `42809`. `pg_sequences` reports the declared type, configured start, minimum, maximum, increment, cycle setting, configured cache size, and the durable reservation endpoint as `last_value`, or NULL while the sequence is uncalled. `pg_proc` exposes the sequence functions' PostgreSQL 18 OIDs, signatures, volatility, parallel safety, strictness, and source identities.

```sql execute
CREATE SEQUENCE manual_setval_sequence START WITH 10;
SELECT setval('manual_setval_sequence', 25, false) AS installed;
SELECT nextval('manual_setval_sequence') AS first_allocated;
SELECT currval('manual_setval_sequence') AS current_value;
SELECT lastval() AS last_allocated;
```

## Aggregate functions

| Group | Functions |
| --- | --- |
| Count and numeric | `count`, `sum`, `avg`, `min`, `max` |
| Text and arrays | `string_agg`, `array_agg` |
| Boolean | `bool_and`, `bool_or` |
| Statistics | `stddev`, `stddev_samp`, `stddev_pop`, `variance`, `var_samp`, `var_pop` |
| Ordered set | `percentile_cont`, `percentile_disc`, `mode` |
| JSON | `json_agg`, `jsonb_agg`, `json_object_agg`, `jsonb_object_agg` |

`sum` and `avg` also take `interval` input: the sum adds months, days, and time separately and reports SQLSTATE `22008` when a field overflows, and the average divides that sum by the input count as interval division does, so the average of `1 mon` and `0` is `15 days`.

Aggregates support `DISTINCT`, aggregate-local `ORDER BY`, and `FILTER` where the function shape permits it; on an ordinary function each is `42809` (`FILTER specified, but abs is not an aggregate function`). `min` and `max` compare arrays and record-like map values lexicographically in addition to their scalar inputs.

The selected routine determines whether a call is an aggregate. `pg_catalog.count(*)` selects the system aggregate even when the search path contains a user scalar named `count`. The bare star is syntax for a zero-argument aggregate call; `count(q.*)` instead observes the whole row. A selected scalar invoked with `*` reports `42809`, while a missing zero-argument signature reports `42883`. Qualified built-ins retain the same grouping, filtering, ordering, window and bounded-state behavior as unqualified aggregate calls.

`mode() WITHIN GROUP (ORDER BY value [ASC | DESC])` returns the most frequent non-NULL value with the input's type, or NULL for empty or all-NULL input. SQL-equal values count together, including signed floating zero, equal intervals and equivalent JSONB representations. When frequencies tie, the first value in the requested ordering wins. Memory and spilled aggregate execution use the same equality and tie rules.

```sql
SELECT department,
       count(*) FILTER (WHERE active) AS active_count,
       string_agg(name, ', ' ORDER BY name) AS names
FROM employees
GROUP BY department;
```

`WITHIN GROUP` calls resolve the function using the direct arguments followed by the ordering expressions. A missing signature is `42883`; a selected scalar function or ordinary aggregate rejects `WITHIN GROUP` with `42809`. Direct and ordered children and the FILTER condition are analyzed before function selection, while implicit input conversions occur only after the selected call passes its modifier checks. Stored definitions preserve this syntax and the selected aggregate identity, and prepared percentile calls accept a typed fraction parameter.

Ordered-set examples use `WITHIN GROUP`:

```sql
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY latency_ms) AS median
FROM samples;
```

`string_agg(value, delimiter [ORDER BY ...])` evaluates both arguments for each input row. It skips NULL values, inserts each retained row's delimiter before that value except for the first retained row, and treats a NULL delimiter as empty. Text inputs return `text`, binary inputs return `bytea`, and an empty input returns NULL. `DISTINCT` considers both arguments, and ordering and bounded spill execution retain each value with its delimiter.

## Window functions

The window functions are `row_number`, `rank`, `dense_rank`, `percent_rank`, `cume_dist`, `ntile`, `lag`, `lead`, `first_value`, `last_value`, and `nth_value`, and every built-in or registered aggregate can be computed over a window, with `FILTER (WHERE condition)` leaving out the frame rows for which the condition is not true. [Window functions](03-queries-and-dml.md#window-functions) describes peers, frames, and exclusions. As in PostgreSQL, the function is resolved first, with a `WITHIN GROUP` call's ordering expressions after its arguments, and a function that does not exist is `42883`. Calling an ordinary function with `OVER` is `42809`, as is calling `count()` without `*`, an ordered-set aggregate without `WITHIN GROUP`, or any other function with it; an ordered-set aggregate cannot take `OVER` (`0A000`), and neither `DISTINCT`, an aggregate `ORDER BY`, nor `FILTER` on a function that is not an aggregate is implemented for window calls (`0A000`).

## General table functions

| Function | Implemented shape |
| --- | --- |
| `generate_series(start, stop [, step])` | Integer or exact numeric series with a default step of one |
| `generate_series(start, stop, step [, timezone])` | Timestamp series with an interval step. Only `timestamp with time zone` accepts an explicit time zone. |
| `unnest(array)` | One row per array element, in storage order |
| `unnest(multirange)` | One row per range, in ascending order |
| `unnest(tsvector)` | One row per lexeme with `lexeme text`, `positions smallint[]` and `weights text[]` |
| `regexp_matches(string, pattern [, flags])` | One `text[]` row per match |
| `regexp_split_to_table(string, pattern [, flags])` | One row per split value |
| `string_to_table(text, delimiter)` | One row per split value |
| JSON expansion functions | Key/value or element rows |
| Registered table callbacks | Schema returned by the callback |

In `FROM unnest(array_expression) AS u`, the argument is a SQL array expression. For a named composite element or a domain over one, the columns of `u` follow the live fields in declaration order, including their types and collations. An alias list renames the columns by position. A NULL element contributes one row of NULL fields. A NULL or empty array contributes no rows. A reference to the entire value `u` retains its element type. Adding `WITH ORDINALITY` or combining multiple functions in `ROWS FROM` makes the complete row an anonymous record.

An anonymous `record[]` argument needs a column definition list such as `AS u(x integer, y text)`. The column names are identifiers and the types describe the expected fields. Expanding an array does not change the input or the session.

Omitting the column definition list for anonymous records, or writing one for a named composite, raises `42601`. The first request for a row checks the returned records. Inconsistent descriptors, distinct named row types, a different field count or an incompatible field type raise `42804`.

```sql execute
SELECT u.x, u.y FROM unnest(ARRAY[ROW(1, 'east'::text)]) AS u(x integer, y text);
```

A column alias list can rename the output columns of `unnest(tsvector)`. The function already declares their types as OUT parameters, so supplying types in the alias list raises `42601`.

`generate_series` has separate two- and three-argument overloads for `integer` and `bigint`; the two-argument form is a distinct function rather than a default argument on the three-argument form. The selected overload determines the output type, so `generate_series(1, 3::bigint)` returns `bigint`. SQL routine bodies, stored views and `ROWS FROM` retain that selected identity across reopening and later search-path shadowing. The corresponding `pg_proc` rows expose the set-returning flag, argument types, result type, row estimate and planner support identity. A zero step reports `22023` `step size cannot equal zero`.

`regexp_matches(string, pattern [, flags])` is PostgreSQL's set-returning function over the `(text, text)` and `(text, text, text)` signatures, with the argument names `string`, `pattern` and `flags`. Each row is a `text[]` holding the pattern's parenthesized subexpressions, or the whole match when it has none, and a subexpression that does not participate in the match is NULL. Without the `g` flag the function returns at most the first match. With it, each search starts where the previous match ended, or one character later after an empty match, so `regexp_matches('aab', 'a*', 'g')` returns `{aa}`, `{""}` and `{""}`. No match and a NULL argument return no rows. The function can appear in `FROM`, `LATERAL`, `ROWS FROM` and `WITH ORDINALITY`, and in a select list, where its rows expand in lockstep with the list's other set-returning functions; every match is found when the first row is requested, as PostgreSQL's first call finds them, and the rows are then returned one at a time. It reports invalid flags with `22023` before any row and is rejected where PostgreSQL rejects a set-returning function, such as in `WHERE`, constraints, defaults and index expressions; it does not change database state. The single-result functions `regexp_match`, `regexp_like`, `regexp_count`, `regexp_instr` and `regexp_substr` validate every flag first and then reject `g` with `22023`, `regexp_match() does not support the "global" option`, which `regexp_match` follows with the hint `Use the regexp_matches function instead.`; only `regexp_matches` and `regexp_replace` accept it.

```sql execute
SELECT digits, n
FROM regexp_matches('a1b22', '[a-z]([0-9]+)', 'g') WITH ORDINALITY AS m(digits, n);
```

Set-returning functions are accepted where PostgreSQL's parse analysis accepts them: in a select list, at the top level of `FROM`, `LATERAL` and `ROWS FROM` items, and in the only row of an `INSERT ... VALUES`, which then inserts one row per produced row. Elsewhere a call reports PostgreSQL's diagnostic before the statement runs. `0A000` `set-returning functions are not allowed in WHERE` and its counterparts cover join conditions, `UPDATE` assignments, `RETURNING`, `ON CONFLICT`, `MERGE`, trigger `WHEN` and rule `WHERE` conditions, `EXECUTE` and `CALL` arguments, multi-row `VALUES` lists, constraints, defaults and index expressions. Calls inside `CASE`, `COALESCE`, aggregate arguments and window function arguments report `0A000` with the hint `You might be able to move the set-returning function into a LATERAL FROM item.`, a set-returning argument of a `FROM` function reports `set-returning functions must appear at top level of FROM`, and an argument of `NOT`, `AND`, `OR`, `IS TRUE`, `CASE`/`WHEN` or `IN` that returns a set reports `42804`, such as `argument of NOT must not return a set`, as does a row comparison with `row comparison operator must not return a set`. A view, materialized view, SQL-standard routine body, rule or other definition stored by an earlier release that calls a set-returning function in such a position keeps loading, and its catalog rows, `CREATE OR REPLACE` and `DROP` keep working. Its statements run as they were stored, without this analysis: a call in a select list expands into rows, and a call evaluated for a single value reports `0A000` `set-valued function called in context that cannot accept a set`.

A function in `FROM` starts when its first row is requested, so a query that requests no row does not call it, while its `EXECUTE` privilege is checked when the scan starts, as PostgreSQL checks it. A column definition list follows PostgreSQL's rules for the function's result: it is required for an anonymous `record` result, redundant for a function with `OUT` parameters or a named composite result, and otherwise only allowed for functions returning `record`, each violation reporting `42601`. `ROWS FROM` with several functions, multi-argument `UNNEST` and `WITH ORDINALITY` reject a list with PostgreSQL's hints, a `SETOF` column reports `42P16`, and more than 1,600 columns report `54011`.

Table functions accept a relation alias, positional output-column aliases, and a column definition list where the function contract requires one. PostgreSQL's `ROWS FROM (function_call [AS (column type, ...)], ...) [WITH ORDINALITY] [AS alias (column, ...)]` form preserves each member and its declared columns independently, while the relation alias, positional aliases, and ordinality apply to the complete group.

Each `ROWS FROM` member resolves as an ordinary table-function call against its own arguments and the active `search_path`. The group concatenates member columns in declaration order, emits as many rows as its longest member, and fills columns from exhausted members with SQL NULL. `WITH ORDINALITY` appends one group-wide, one-based `bigint` column after all member columns and resets for each correlated LATERAL invocation.

The group construct does not itself mutate database or session state; each member retains the state and volatility behavior of that function. Range-function groups are implicitly lateral where PostgreSQL permits an earlier `FROM` item to supply an argument, and a `LEFT JOIN LATERAL` null-extends an empty group.

Unary `unnest` participates in ordinary overload resolution. For example, a SQL function named `unnest(text)` accepts a text argument, while `unnest(ARRAY[1,2])` still expands the array. Use an explicit cast for an untyped string when more than one declaration matches.

PostgreSQL gives unqualified multi-argument `unnest(array1, array2, ...)` special syntax only in a `FROM` range-function position, including as a member of `ROWS FROM`: it expands to independent unary `pg_catalog.unnest` members, zips them to the longest array, and NULL-pads shorter arrays, so a visible user-defined two-argument `unnest` cannot intercept that syntax. A single unqualified `unnest(array)` remains an ordinary overload-resolved call, a schema-qualified `schema.unnest(array1, array2)` remains one ordinary function call, and `pg_catalog.unnest(array1, array2)` reports undefined function (`42883`) because the catalog has no such ordinary signature. Outside a `FROM` range-function position, a multi-argument `unnest` is also an ordinary function call rather than this syntax transform.

An outer positional alias list may rename any prefix of the concatenated output but cannot contain more names than the group exposes; an oversized list reports invalid column reference (`42P10`). A typed per-member column definition list supplies the required call-site row descriptor for an anonymous `record` or `SETOF record` routine, and execution validates the produced field count and declared source types before applying compatible coercions and type modifiers. Omitting that descriptor from an anonymous record source, attaching one to a scalar or single-output routine, or redundantly attaching one to a known multi-OUT result such as `json_each` reports syntax error (`42601`). Stored views retain every exact member binding across reopen, and missing or ambiguous ordinary member signatures report the corresponding PostgreSQL function-resolution SQLSTATE.

```sql execute
SELECT number, label, sequence
FROM ROWS FROM (
    pg_catalog.generate_series(1, 2),
    pg_catalog.unnest(ARRAY['a', 'b', 'c'])
) WITH ORDINALITY AS rows(number, label, sequence);
```

## Analyzer and index table functions

`create_analyzer`, `drop_analyzer`, `list_analyzers`, `set_table_analyzer`, and `fts_index_stats` manage or inspect full-text analyzers and indexes. Mutating analyzer functions participate in transaction state. The full JSON schema, phase semantics, diagnostics columns, persistence, and errors are documented in [Analyzer SQL](05-analyzers.md).

```sql
SELECT * FROM create_analyzer(
    'strict',
    '{"tokenizer":{"type":"keyword"}}'
);

SELECT * FROM set_table_analyzer(
    'documents', 'body', 'strict', 'both'
);

SELECT field, analyzer, indexed_doc_count, term_count
FROM fts_index_stats('documents');
```

## Retrieval and graph functions

Retrieval and graph names have plan-level semantics rather than ordinary row-by-row scalar semantics. They are documented separately in [Retrieval SQL](06-retrieval.md) and [Graph SQL and Cypher](07-graph.md).
