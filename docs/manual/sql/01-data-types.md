# SQL Data Types

UQA Engine maps PostgreSQL 18 type identities to the value carriers implemented by `uqa-core` and the SQL engine. Casts and assignments retain the selected type and its modifiers; retained PostgreSQL scalar and composite datums are read through their declared physical codecs when SQL observes them.

## Type matrix

| SQL declaration | UQA Engine representation and notes |
| --- | --- |
| `SMALLINT`, `INTEGER`, `BIGINT` | Distinct declared widths with checked PostgreSQL ranges over a signed 64-bit runtime carrier |
| `INT2`, `INT4`, `INT8`, `INT` | PostgreSQL aliases preserving the corresponding declared width |
| `SMALLSERIAL`, `SERIAL2`, `SERIAL`, `SERIAL4`, `BIGSERIAL`, `SERIAL8` | Width-preserving integer column with generated sequence behavior |
| `OID`, `XID`, `CID` | Unsigned 32-bit PostgreSQL object, transaction and command identifiers |
| `TID` | Tuple identifier written as `(block,offset)`, ordered by unsigned 32-bit block number and then unsigned 16-bit item offset |
| `INT2VECTOR`, `OIDVECTOR` | Distinct catalog-vector carriers with one zero-based dimension, including empty values; atomic elements inside an outer SQL array |
| `REGTYPE` | Type-catalog OID over the integer carrier; cast to text or use PostgreSQL result formatting for its visible SQL name |
| `REGCOLLATION` | Collation-catalog OID over the integer carrier; supports numeric casts, quoted catalog names, arrays and durable values |
| User-defined domains | A distinct catalog type over its base value, with [declaration defaults and conversion-time constraints](02-ddl.md#domain-declarations-and-deletion) |
| User-defined enum types | A distinct catalog type whose values keep an immutable label identity; [labels, their order and renames](#enum-types) come from the [enum declaration](02-ddl.md#enum-types) |
| User-defined composite types and relation row types | Named records with a durable type identity, ordered attributes and a generated array type; see [composite types](#composite-types) |
| `REAL`, `FLOAT4` | IEEE 754 single-precision inputs, arithmetic, and sums over a widened floating runtime carrier |
| `FLOAT8`, `DOUBLE PRECISION` | Double-precision declaration over the floating runtime carrier |
| `NUMERIC(p,s)`, `DECIMAL(p,s)` | Exact decimal carrier with declared precision and scale checks |
| `TEXT`, `VARCHAR(n)`, `NAME`, `UUID` | Distinct declared identities over text-compatible carriers; length and UUID input are validated |
| `CHARACTER(n)`, `CHAR(n)` | Blank-padded fixed-length character value; default length is 1 |
| `pg_catalog."char"` | PostgreSQL internal unsigned-byte identity with signed integer conversion and octal output for high bytes |
| `BOOLEAN`, `BOOL` | Boolean carrier |
| `DATE` | Calendar date |
| `TIME[(p)]` | Time without timezone, with optional fractional-second precision |
| `TIMETZ[(p)]`, `TIME[(p)] WITH TIME ZONE` | Time with timezone and optional fractional-second precision |
| `TIMESTAMP[(p)]` | Timestamp without timezone and optional fractional-second precision |
| `TIMESTAMPTZ[(p)]`, `TIMESTAMP[(p)] WITH TIME ZONE` | Timestamp with timezone semantics and optional fractional-second precision |
| `INTERVAL [fields] [(p)]` | Calendar/time interval with optional stored-field restriction and fractional-second precision |
| `JSON` | Validated JSON value |
| `JSONB` | Canonical JSON value with JSONB operations |
| `XML` | Validated XML document or content with its original stored spelling and a distinct SQL type identity |
| `BYTEA` | Byte string |
| `PG_LSN` | Unsigned 64-bit [write-ahead log position](#log-sequence-numbers) |
| `BIT(n)`, `BIT VARYING(n)`, `VARBIT(n)` | Packed bit sequence with an exact logical length; [bit-string support](#bit-strings) |
| `REFCURSOR` | PostgreSQL cursor-name identity over a text-compatible carrier for PL/pgSQL session portals |
| `type[]`, `ARRAY` | Homogeneous array of a supported element type |
| `INT4RANGE`, `INT8RANGE`, `NUMRANGE`, `DATERANGE`, `TSRANGE`, `TSTZRANGE` | PostgreSQL built-in range identities with canonical text I/O over their scalar subtype |
| `INT4MULTIRANGE`, `INT8MULTIRANGE`, `NUMMULTIRANGE`, `DATEMULTIRANGE`, `TSMULTIRANGE`, `TSTZMULTIRANGE` | PostgreSQL built-in multirange identities whose members are normalized, ordered, and merged |
| `VECTOR(n)` | One finite fixed-dimensional numeric vector |
| `TENSOR(n)` | A row-level list of finite vectors with fixed element dimension |

## Type names and catalog selection

SQL keyword types such as `integer`, `double precision` and `character varying` name PostgreSQL builtin types. Identifiers such as `int4`, `text` and `record` use the effective `search_path`, so an earlier user-defined type with the same name is selected and its domain constraints apply. Explicit `pg_catalog` qualification selects an actual catalog identifier: `pg_catalog.int4` is valid, while `pg_catalog.integer` raises `42704`. Quoted identifiers preserve their case. Arrays keep the selected element identity, including domains and generated array names.

A selected type keeps its identity through generated coercions, `pg_typeof`, prepared parameters, stored views and routines, and persistent reopening. Changing the caller's `search_path` changes visible name output without reinterpreting an already-bound builtin or user-defined type. Stored identity casts use the exact selected type and modifier; a cast that changes a character length remains a conversion.

PostgreSQL's internal `"char"` differs from `CHAR(n)`: empty text denotes byte zero, other text supplies its first UTF-8 byte, and a backslash followed by three octal digits denotes that byte. Byte zero prints as empty text, ASCII bytes print directly, and bytes 128–255 print as backslash plus three octal digits. Integer conversion uses signed eight-bit values and raises `22003` outside −128–127; comparison uses unsigned byte order. Arrays, composite fields and stored values preserve these rules.

`pg_node_tree` is a catalog pseudotype. A non-NULL external string cast reports `0A000`, `cannot accept a value of type pg_node_tree`; incompatible typed casts report `42846`. NULL and values already declared as `pg_node_tree` retain that type, and a typed value can be rendered as text. PostgreSQL defines no array type for it: `pg_node_tree[]` reports `42704`. User table and domain declarations retain PostgreSQL pseudotype restrictions.

## Integer and serial behavior

`SMALLINT`, `INTEGER`, and `BIGINT` retain distinct declared identities and enforce PostgreSQL's signed 16-bit, 32-bit, and 64-bit ranges at casts, writes, schema rewrites, and supported migration boundaries. `OID` casts preserve the source integer width, including PostgreSQL's sign extension for negative `SMALLINT` and `INTEGER`. A negative `BIGINT` cast to `OID` raises `22003`. `XID` and `CID` accept PostgreSQL's unsigned identifier text syntax. A cast from an integer or `OID` to either type raises `42846`. Command identifiers support equality and print in unsigned decimal.

Text input to an integer type reads what PostgreSQL's `int2in`, `int4in` and `int8in` read: surrounding whitespace, an optional sign, and decimal digits or `0x`, `0o` and `0b` digits that single underscores may separate, so `'0x1F'::integer` is 31 and `' 1_000 '::bigint` is 1000. A text outside the type's range reports `22003`, `value "40000" is out of range for type smallint`, and any other text `22P02`.

Serial declarations allocate generated integer values through an owned sequence. `GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY` creates an identity-owned sequence; `ALTER TABLE ... ALTER COLUMN` can add, change, restart or remove that identity declaration. Sequence functions `nextval`, `currval`, `lastval`, and `setval` and standalone sequences are available. See [sequence and identity behavior](02-ddl.md#sequences) for options, write rules and transaction effects.

## Log sequence numbers

Use `'high/low'::pg_lsn` to specify a byte position in a write-ahead log. Each word contains one to eight hexadecimal digits. Add or subtract a `numeric` offset to move by a number of bytes, or subtract one position from another to measure their distance.

A position sorts as an unsigned 64-bit integer. Output uses uppercase digits and omits leading zeroes. Applying an offset returns a `pg_lsn` rounded to the nearest byte. Subtracting two positions returns their exact signed difference as a `numeric`. Rust represents a position as `Value::LogSequenceNumber(LogSequenceNumber(u64))`. C reports `UQA_TYPE_PG_LSN`. Use `uqa_value_format_sql` to read its text or `pg_lsn_send` to produce eight bytes in network order.

These operations do not write to the log, advance replication progress or change transaction state. Invalid text raises `22P02`. A result outside the unsigned range raises `22023`.

The following query advances by one byte across a word boundary and returns `1/0` and `1`.

```sql execute
SELECT '0/FFFFFFFF'::pg_lsn + 1 AS next_position,
       '1/0'::pg_lsn - '0/FFFFFFFF'::pg_lsn AS bytes;
```

## Bit strings

UQA Engine 0.8.5 supports `BIT(n)`, `BIT VARYING(n)` and its alias `VARBIT(n)`. The length is a number of bits. An omitted length on the `BIT` keyword means one bit; unmodified quoted `"bit"` or catalog-qualified `pg_catalog.bit` has no length constraint. An omitted varying length also has no declared bound. Binary literals use `B'101'`, hexadecimal literals use `X'9a'`, and both produce a `bit` value with the literal's exact length, including an empty literal.

Assignment to `BIT(n)` requires exactly `n` bits, while assignment to `BIT VARYING(n)` accepts at most `n`. An explicit cast to `BIT(n)` truncates excess bits on the right or pads with zeroes on the right; a varying-length cast truncates excess bits without padding. Text output contains exactly the logical binary digits, preserving leading zeroes and empty values. Arrays and composite fields retain that value and their declared fixed/varying type. Equality compares the bit sequence; ordering is lexicographic with zero before one and a shorter prefix before its extension. Grouping, joins and indexes preserve the same equality classes.

Bit-string operators preserve the length of the left operand and return `bit`. Prefix `~` complements each bit, so `~B'101'` yields `B'010'`. AND (`&`), OR (`|`) and XOR (`#`) require equal lengths and report `22026` for unequal lengths. Shifts (`<<` and `>>`) accept an integer count and fill vacated positions with zero. A negative count reverses the direction. A NULL operand yields NULL.

Writes retain the ordinary transaction and rollback contract, including persistent reopening. Existing databases require the [0.6.0 all-owner upgrade](../reference/10-upgrading.md#060). The declared length must be from 1 through 83,886,080; invalid lengths report `22023`. A fixed-length assignment mismatch reports `22026`, an overlong varying assignment reports `22001`, and an invalid binary or hexadecimal digit reports `22P02`. Explicit casts validate the entire input before truncating it.

```sql execute
SELECT B'101' AS b, X'9a' AS x, B'' AS empty,
       pg_typeof(B'101')::text AS type;
```

The result is `101`, `10011010`, an empty string, and `bit`. Rust exposes `Value::BitString(BitStringValue)` with packed bytes and an exact bit length; the [0.6.0 upgrade notes](../reference/10-upgrading.md#060) describe adapter requirements. Python, Node.js and WASM SQL results render binary text. HTTP text parameters require an explicit SQL cast to select the bit type.

## Array dimensions and input

Array values retain their actual dimensions and lower bounds. Repeated brackets such as `integer[][]` record a declaration's dimensions but do not enforce the value's rank; both `integer[]` and `integer[][]` accept `{{1,2},{3,4}}` and convert each leaf to integer. Explicit bounds such as `[-2:-1][4:5]={{1,2},{3,4}}` survive compatible casts, assignment and reopen. Element modifiers apply to each scalar value, so `{{1.235,NULL}}` cast to `numeric(5,2)[][]` becomes `{{1.24,NULL}}`. Invalid integer leaves report `22P02` with the integer input diagnostic. Routine argument identity also ignores declaration rank: `integer[]` and `integer[][]` select the same array overload. This applies to named element types as well, while the element type identity remains distinct and each value retains its own dimensions.

Each complete array element is converted before the next token is read, so an element input error or domain check precedes a later syntax or shape error; those checks run once per reached element. Malformed array text reports `22P02`, with the original literal in the primary message and the PostgreSQL reason in `DETAIL`. Dimension declarations accept `[length]` and `[lower:upper]`, allow whitespace between declarations but not inside them, and must match the contents. Text input admits at most six dimensions; dimension and bound overflow report `54000`. Quoted and escaped elements preserve their contents, unquoted `NULL` is a null element, and empty nested arrays normalize to an ordinary empty array. Only PostgreSQL scanner whitespace is ignored outside elements; non-ASCII whitespace remains data.

## Catalog vectors

`int2vector` and `oidvector` accept space-separated integer text and preserve their declared identity through domains, assignment, prepared parameters and persistence. Elements are non-NULL signed 16-bit integers or unsigned 32-bit OIDs, respectively. Text input creates exactly one dimension with lower bound zero; an empty text vector has bounds `[0:-1]`, length zero and cardinality zero. `anyarray` functions preserve the vector type while changing its array metadata: `trim_array` and `array_sample` return nonempty results with lower bound one, or dimensionless empty results. The `anycompatiblearray` functions `array_cat`, `array_append`, `array_prepend`, `array_remove` and `array_replace` return ordinary arrays, with the common element type selected from their arguments; for example, appending a `smallint` to an `int2vector` returns `smallint[]`, while appending an `integer` returns `integer[]`. An outer `int2vector[]` or `oidvector[]` treats each vector as one element, even when its contents are empty or have different lengths.

`int2vector` equality and ordering include array dimensions and lower bounds after comparing elements lexicographically. `oidvector` scalar operators ignore lower bounds and compare length before elements; they reject dimensionless arrays with `42804`. SQL equality, grouping, joins and unique indexes use those same declared semantics. PostgreSQL resolves `MIN` and `MAX` over these types to its array aggregate, which compares elements before dimensions; consequently `MIN(oidvector)` can choose a different value from ascending scalar `ORDER BY`. A cast to the corresponding `smallint[]` or `oid[]` preserves bounds, including the empty vector dimension. Element-converting casts can change empty-array shape: `''::int2vector::integer[]` is dimensionless, while the binary-compatible `''::oidvector::integer[]` retains `[0:-1]`. Catalog-dependent targets follow the same element rules: `proargtypes::regtype[]` retains its zero-based bounds and selected type names, and casting to a domain array checks each converted element. `''::oidvector::regtype[]` retains `[0:-1]`; `''::int2vector::regtype[]` and an empty vector cast to domain elements are dimensionless. NULL vectors cast to NULL arrays.

Casting an ordinary array to either vector type fails with `42846`, including a NULL array. Comparing a vector directly with an ordinary array fails with `42883`. Invalid integer input reports `22P02`; out-of-range elements report `22003`. Converting a dimensionless vector to text reports `42804` with `array is not a valid int2vector` or `array is not a valid oidvector`; array introspection and JSON conversion can still consume that value.

Ordered and DISTINCT aggregates, sorting, and unique or nonunique B-tree keys propagate vector comparison errors. An index can retain one dimensionless `oidvector` without comparing it; a later key comparison fails with `42804`. Composite keys compare earlier fields first. UPDATE retains index entries only when all indexed inputs keep their stored representations, including expression, predicate and included-column dependencies. SQL equality alone does not establish unchanged storage: signed zero, numeric scale and interval fields can require new index comparisons even when the values compare equal.

```sql execute
SELECT '1 2'::int2vector AS items,
       array_dims(''::oidvector) AS empty_bounds,
       array_dims(ARRAY[''::int2vector, '1 2'::int2vector]) AS outer_bounds;
```

The result is `1 2`, `[0:-1]`, and `[1:2]`. Rust exposes `Value::LegacyVector(LegacyVectorValue)` with an explicit `LegacyVectorKind`; it is distinct from an ordinary `Value::Array` or untyped `Value::List`. See the [upgrade contract](../reference/10-upgrading.md#040-catalog-vector-carriers) for existing stored values.

## Floating point

`REAL` (`FLOAT4`) converts inputs directly to IEEE 754 single precision. Widening the stored value to the engine's 64-bit carrier preserves that rounded value; casting it to `DOUBLE PRECISION` does not restore discarded precision. `FLOAT8` (`DOUBLE PRECISION`) uses double precision. Arrays, domain bases, column assignment, and declared prepared parameters apply the same conversions. PostgreSQL text output and character casts use the declared floating width.

The `+`, `-`, `*`, and `/` operators use single precision when both operands are `REAL`. Mixing `REAL` with an integer, `NUMERIC`, or `DOUBLE PRECISION` selects double precision. `SUM(real)` rounds at each single-precision addition, while `AVG(real)` returns double precision. Aggregate `ORDER BY` controls the addition order. Grouped, window, and spilled aggregate state retain the selected width.

Numeric comparisons apply the operand conversions selected by PostgreSQL's operator signatures. For example, `1.0 > 0` is true, and `9007199254740993::bigint = 9007199254740992::double precision` is also true because the integer is rounded to double precision for that comparison. Comparing the same integer against `9007199254740992::numeric` is false. Internal ordered and hash keys compare the represented values exactly after SQL coercion; they do not replace a binary float with its shortest display text.

Invalid floating text reports `22P02`; overflow or underflow outside the representable range reports `22003`. Representable subnormal values, signed zero, NaN, and infinity are retained. Division by zero reports `22012`, except that a NaN numerator remains NaN. Vector inputs still reject non-finite values.

```sql execute
SELECT 16777217::real::double precision AS rounded_input,
       (16777216::real + 1::real)::double precision AS real_sum,
       16777216::real + 1 AS mixed_sum;
```

The result is `16777216`, `16777216`, and `16777217`, respectively. The [compatibility ledger](09-compatibility.md) tracks the remaining complete floating-point regression and I/O matrix.

## Exact decimal

`NUMERIC` and `DECIMAL` enforce declared precision and scale. Declarations and casts accept precision from 1 through 1000 and scale from -1000 through 1000. Invalid precision, scale or modifier count reports PostgreSQL's `22023` diagnostic during type analysis, even for NULL inputs, empty results or an unselected CASE branch. A value whose rounded magnitude does not fit the declared precision reports `22003` `numeric field overflow` with PostgreSQL's DETAIL, `A field with precision 3, scale 1 must round to an absolute value less than 10^2.`, in casts, `INSERT` and `UPDATE` alike. Unconstrained finite values support up to 131,072 digits before the decimal point and 16,383 fractional digits. Decimal storage and comparisons preserve their exact base-10 value, including values beyond binary floating-point precision.

```sql
CREATE TABLE invoices (
    invoice_id INTEGER PRIMARY KEY,
    amount NUMERIC(18, 2) NOT NULL CHECK (amount >= 0)
);
```

Use exact decimal for financial values. Do not substitute floating point where exact base-10 arithmetic is an invariant.

## Text and character types

`TEXT`, `VARCHAR(n)`, `NAME`, and `UUID` retain distinct declared identities while using text-compatible carriers. `VARCHAR(n)` rejects overlength assignment except for discarded trailing spaces, explicit casts follow PostgreSQL truncation behavior, `NAME` preserves its catalog identity, and UUID input is validated and emitted canonically.

`CHARACTER(n)` pads shorter values with ASCII spaces to its fixed width; `CHAR` and `CHARACTER` without a modifier use length one. The catalog type name `bpchar` without a modifier preserves the input length, including in table and composite declarations. A cast to `TEXT` removes trailing ASCII spaces; array and composite text output preserve them and quote fields as required.

## Temporal types

Temporal types support comparisons, extraction, truncation, construction, formatting, parsing, age calculation, and current-time functions. The default session timezone is `UTC`, and `SET timezone` changes session behavior where timezone conversion applies.

`SET DateStyle = 'ISO, DMY'` makes `'02/03/2020'::date` read 2 March; `ISO, MDY` reads 3 February. ISO years with at least three digits and compact numeric dates keep year-first interpretation. Partial settings preserve the omitted field, aliases normalize to the canonical style and order, and conflicting or malformed settings report `22023` with PostgreSQL's DETAIL. `SET LOCAL`, savepoints, rollback and function settings follow the session parameter lifecycle. Unknown literals in prepared statements and stored definitions are read at their existing analysis boundary; a typed text parameter or column is converted with the order active when its cast executes. Stored values survive reopen without reinterpretation. The same input order applies to temporal arrays, domains and range bounds; a short BC year stays a BC year instead of using the modern two-digit-year adjustment.

Text reaches a temporal type through PostgreSQL's input functions. `DATE`, `TIMESTAMP` and `TIMESTAMPTZ` read ISO 8601 dates (`2024-01-02`, `20240102`, `2024/01/02`, `2024.01.02`) and numeric dates whose first field has fewer than three digits in the session `DateStyle` order (`MDY`, `DMY` or `YMD`), an optional time of day with `am` or `pm`, a sixtieth second and `24:00:00`, fractional seconds rounded past six digits, and a UTC offset (`+05`, `+0530`, `+05:30:15`, `Z`, `UTC`, `GMT`); `TIME` reads the time of day and ignores a date before it or an offset after it, and `TIMETZ` keeps the offset. The special values resolve against the transaction start, as `GetCurrentTransactionStartTimestamp` supplies it to the input functions, so `'now'::timestamp = now()::timestamp` and `'today'::date = current_date` hold within one statement: `now` names the current instant for every type, `today`, `tomorrow` and `yesterday` midnight of those days and accept a time of day after them (`'tomorrow 10:00+02'::timestamptz`), `epoch` is `1970-01-01 00:00:00+00` for `DATE`, `TIMESTAMP` and `TIMESTAMPTZ`, and `allballs` is `00:00:00` for `TIME` and `TIMETZ`; `'epoch'::time`, `'today'::time`, `'allballs'::timestamp`, `'now 10:00'::timestamp` and `'now'::interval` report `22007`. A default of `'now'` or `'today'` is read when the table is created and stored as the creation time, as `cookDefault` stores the coerced constant, and `pg_get_expr` prints it through the output function (`'2026-10-05 12:22:51.549461'::timestamp without time zone`), as it prints every stored temporal constant (`'01:00:00'::interval` for a default written `'1 hour'`). The input diagnostics are PostgreSQL's: `22007` `invalid input syntax for type time: "x"` for text that is not a value, `22008` `date/time field value out of range: "25:00"` for a field past its range with the hint `Perhaps you need a different "DateStyle" setting.` when a month or day field is the cause, `22008` `timestamp out of range: "294277-01-01"` past the type's range, `22009` `time zone displacement out of range` for an offset past 15 hours or with a minute or second field past its range, `22023` `time zone "nowhere/zone" not recognized` for a zone name that is not an offset, and `22015` `interval field value out of range: "1-13"` for an interval field or quantity that does not fit, while `'1 2'`, `'ago'` and `'1 dayx'` are `22007` as `DecodeInterval` rejects them. An operator reads an `unknown` operand with the operand type it selects, so `timestamp '2024-01-01' - '1 day'` reads `'1 day'` as a timestamp and reports `22007`, and a generation expression selects the same operator (`ts + '1 day'` reads an interval and is stored as `(ts + '1 day'::interval)`, `d + '1'` on a date is `42725`). `time + date` and `date + time` produce a `TIMESTAMP` and `timetz + date` and `date + timetz` a `TIMESTAMPTZ` at the instant the offset names, as `datetime_pl` and `datetimetz_pl` do. Years before the common era read and print with the `BC` era (`'0001-01-01 BC'::date`, and `'0001-01-01'::date - 1` is `0001-12-31 BC`), `AD` leaves the year as written, there is no year zero (`'0000-01-01'` is `22008`), and years past 9999 print without a sign (`99999-01-01`). Interval input applies its declared fields before the constant is stored, so `'1-2'::interval year` stores one year. A written cast of a literal in a stored expression prints as the constant the input function read, with `format_type`'s spelling of the cast's type: `CHECK (t < '11:00'::time(3))` prints `(t < '11:00:00'::time(3) without time zone)` and `'y'::bytea` prints `'\x79'::bytea`. A value of a non-temporal, non-text type has no cast to a temporal type: `1::time` reports `42846` `cannot cast type integer to time without time zone`. Finite DATE input spans `4714-11-24 BC` through `5874897-12-31`; finite TIMESTAMP and TIMESTAMPTZ input spans `4714-11-24 00:00:00 BC` through `294276-12-31 23:59:59.999999`, with the TIMESTAMPTZ bounds applied after conversion to UTC. Native timestamp input, output and calendar arithmetic use the complete PostgreSQL microsecond carrier. TIMETZ retains offsets through ±15:59:59, including their seconds. Remaining datetime lexical forms are tracked by the compatibility manifest.

Timestamp input also checks PostgreSQL's minimum Julian instant, `4714-11-24 00:00:00 BC`. Earlier `timestamp` values report `22008`; `timestamptz` applies its UTC offset before checking that boundary, so `4714-11-23 12:00:00-12 BC` is accepted as exactly the minimum instant.

`DATE`, `TIMESTAMP`, `TIMESTAMPTZ` and `INTERVAL` accept and print `infinity` and `-infinity`; `TIME` and `TIMETZ` do not. These endpoints sort outside the finite values, retain their sign through precision modifiers and survive storage and reopening. Arithmetic, justification, extraction, range bounds and RANGE window offsets preserve PostgreSQL's values and diagnostics, including undefined combinations of infinities. Interval `sum` and `avg` return the present infinity sign when only one sign occurs and report `interval out of range` when both occur; later input errors and finite accumulation overflow remain observable.

Comparing `DATE` with `TIMESTAMP` treats the date as civil midnight; comparing it with `TIMESTAMPTZ` interprets midnight in the invoking session's `TimeZone`, including its gap/fold rules. The six comparison operators preserve this behavior in either operand order, through joins, membership predicates, prepared queries and persistent reopening. A finite date outside the timestamp range remains finite for comparison: `DATE '400000-01-01' > TIMESTAMP '2000-01-01'` is true and the same date remains below positive timestamp infinity. Comparison does not first narrow the date through an ordinary timestamp cast.

Date-only timestamp inputs can carry an adjacent positive offset or `Z`, such as `2024-01-01+05:30` or `2024-01-01Z`. A negative offset after a hyphenated date requires a separating space (`2024-01-01 -05:30`). Compact numeric offsets use hours and minutes; seconds require the colon form. Zone displacement validation precedes calendar validity, and BC leap-day validation uses the final calendar year.

Casting a typed `DATE` or `TIMESTAMP` to `TIMESTAMPTZ` interprets the local date or time in the invoking session's `TimeZone`; a date supplies midnight. Gaps use the pre-transition offset and folds use the post-transition offset. Implicit argument and assignment casts use the same conversion, including prepared statements and stored defaults evaluated after a timezone change. This conversion is stable, so an immutable generated expression cannot acquire it implicitly.

Casting `TIMESTAMPTZ` to `TIMESTAMP` or `DATE` first observes the instant in the invoking `TimeZone`, then applies the target precision or selects its civil day. A `DATE` cast to a string uses the live `DateStyle` (`ISO`, `SQL`, `Postgres` or `German`) before the target's length and padding rules. These conversions retain the same settings inside predicates, prepared statements and array-element casts; already analyzed temporal constants retain their original values.

```sql execute
SET TIME ZONE 'Asia/Seoul';
SELECT extract(epoch FROM timestamp '2024-01-02 03:04:05'::timestamptz) AS utc_seconds;
RESET TimeZone;
```

When an input is read, temporal coercion, comparison and date or timestamp range bounds use the same transaction clock as an explicit cast. Simple Query batches refresh that clock after `COMMIT`, `ROLLBACK` and their `AND CHAIN` forms; previously read constants retain their values.

`TIME(p)`, `TIMESTAMP(p)`, and their timezone variants retain a fractional-second precision from 0 through 6 in column declarations, casts, function-source column definitions, array elements, result metadata, and persistent catalogs. Values are rounded when a cast or assignment applies the declaration. Rounding at the end of a day can produce `24:00:00`, which remains distinct from `00:00:00` as a time value. `pg_attribute.atttypmod` and `information_schema.columns.datetime_precision` expose the declared modifier after reopen.

`TIME` compares the stored time without wrapping the day, so `24:00:00` sorts after `00:00:00`. `TIMETZ` first compares UTC-adjusted time without day wrapping, then the original timezone offset in PostgreSQL's seconds-west order. Consequently, `12:00:00+00` sorts after and is unequal to `13:00:00+01`, even though their UTC-adjusted times match. DISTINCT, grouping, uniqueness and ordered indexes use the same equality and order. Time arithmetic retains its separate day-wrapping behavior.

`INTERVAL` supports the fields `YEAR`, `MONTH`, `DAY`, `HOUR`, `MINUTE`, and `SECOND`, plus `YEAR TO MONTH`, `DAY TO HOUR`, `DAY TO MINUTE`, `DAY TO SECOND`, `HOUR TO MINUTE`, `HOUR TO SECOND`, and `MINUTE TO SECOND`. The least significant field determines truncation: for example, `INTERVAL HOUR TO MINUTE` preserves years, months, days, hours, and minutes while discarding seconds. `INTERVAL(p)` and ranges ending in `SECOND(p)` round fractional seconds. `information_schema.columns.interval_type` exposes an explicit field restriction, including its precision when present.

`SET IntervalStyle = 'iso_8601'` selects interval input/output conventions; the other values are `postgres` (the default), `postgres_verbose` and `sql_standard`. The style applies to SQL result text, text casts and assignments, arrays, records, JSON functions and JSON aggregates. SQL-standard input applies an initial minus sign to all fields when later fields have no explicit sign: `'-1 1:00:00'` then means negative one day and negative one hour. Unknown literals retain the style active when analysis reads them; text parameters and columns use the style active when their cast executes. Stored interval fields, comparisons and arithmetic do not change. `SET LOCAL`, function settings, savepoints and rollback follow the ordinary parameter lifecycle, and invalid settings report `22023` with the available values in HINT.

For `timestamptz + interval`, reversed addition and `timestamptz - interval`, month and day fields move through the invoking session's local calendar; the microsecond field adds elapsed time. Each month step resolves its local time before a day step begins. Consequently, `interval '1 day'` and `interval '24 hours'` can produce different instants across a daylight-saving transition. Prepared statements, SQL functions and `RANGE` window offsets retain this session dependence. Timestamp-without-time-zone arithmetic uses its local fields without consulting the session zone.

```sql execute
SET IntervalStyle = 'iso_8601';
SELECT interval '-1 days 1 hour'::text AS interval_text;
RESET IntervalStyle;
```

The result is `P-1DT1H`. Explicit field signs preserve this mixed-sign carrier across styles.

```sql execute
SELECT '23:59:59.9995'::time(3) AS midnight,
       '1 year 2 mons 3 days 04:05:06.789'::interval hour to minute AS whole_minutes;
```

```sql
CREATE TABLE events (
    event_id INTEGER PRIMARY KEY,
    event_date DATE NOT NULL,
    starts_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

SELECT event_id, date_trunc('day', starts_at) AS day
FROM events;
```

Use `TIMESTAMPTZ` for instants and `TIMESTAMP` for timezone-independent wall-clock values. Store the original zone identifier separately when it is a business value.

## Range and multirange types

The six PostgreSQL built-in range families are implemented as declared SQL identities: `INT4RANGE` / `INT4MULTIRANGE`, `INT8RANGE` / `INT8MULTIRANGE`, `NUMRANGE` / `NUMMULTIRANGE`, `DATERANGE` / `DATEMULTIRANGE`, `TSRANGE` / `TSMULTIRANGE`, and `TSTZRANGE` / `TSTZMULTIRANGE`. Range literals use PostgreSQL bound notation, including unbounded and `empty` values, and multirange literals use braces around comma-separated range members.

Use `CREATE TYPE ... AS RANGE` to define a range over a subtype with B-tree ordering. The declaration creates the range, its multirange, both array types, the constructor functions and an explicit cast from the range to its multirange in one transaction. The subtype supplies the default collation and operator class. Use `collation` or `subtype_opclass` to select a different one and `multirange_type_name` to choose the multirange name.

The selected B-tree class determines the order of finite bounds. A descending class can make `[8,4)` a valid interval. An unqualified class name follows the search path. The catalog records the selected class in `pg_range.rngsubopc`, so renaming the class or reusing its old name leaves existing ranges unchanged. The range and multirange share this comparison.

```sql execute
CREATE SCHEMA range_order;
CREATE FUNCTION range_order.reverse_int(a integer, b integer) RETURNS integer
LANGUAGE SQL IMMUTABLE STRICT AS $$ SELECT btint4cmp(b, a) $$;
CREATE OPERATOR CLASS range_order.descending FOR TYPE integer USING btree AS
  OPERATOR 1 >, OPERATOR 2 >=, OPERATOR 3 =, OPERATOR 4 <=, OPERATOR 5 <,
  FUNCTION 1 range_order.reverse_int(integer, integer);
CREATE TYPE countdown AS RANGE (
  subtype = integer,
  subtype_opclass = range_order.descending,
  multirange_type_name = countdowns
);
SELECT countdown(8, 4) @> 6 AS contains_six,
       countdowns(countdown(5, 3), countdown(8, 5)) AS joined;
DROP TYPE countdown;
DROP SCHEMA range_order CASCADE;
```

A schema-qualified `multirange_type_name` creates the multirange and its array in the named schema. All five constructor functions belong to the range’s schema. A string literal for `subtype` names one type and preserves its case and punctuation.

```sql execute
CREATE TYPE wordrange AS RANGE (subtype = text, multirange_type_name = wordranges);
SELECT wordrange('a', 'b'), wordrange('x', 'z', '[]')::wordranges;
DROP TYPE wordrange;
```

Range constructors accept two bounds and an optional flags string: `[]`, `[)`, `(]` or `()`. Omitted flags mean `[)`, and a NULL endpoint is unbounded. An explicit NULL flags argument raises `22000`; invalid flags raise `42601` with PostgreSQL's valid-flags HINT. Multirange normalization preserves PostgreSQL's selected numeric endpoint spelling, including equal bounds with different display scales.

Multirange constructors accept individual ranges or a one-dimensional `VARIADIC` range array. NULL members raise `22004`, and a multidimensional array raises `21000`. A single NULL range or NULL variadic array produces SQL NULL; zero ranges or an empty array produce an empty multirange. Nondefault array lower bounds do not change the result.

Range structure is validated before either bound is converted, then the lower and upper bounds use their selected scalar input functions in that order. Integer bounds accept PostgreSQL base prefixes and digit separators; overflow reports `22003`. Temporal bounds retain the scalar SQLSTATE, message and DateStyle hint. Malformed range structure reports `22P02` with its specific DETAIL. In a multirange, an earlier member's input error precedes a malformed later separator or member. Quoted segments, doubled quotes and backslash escapes are decoded before scalar input. See the [input acceptance record](../../plans/0018-range-input-acceptance.md) for the independent reference and resource contract.

```sql execute
SELECT '[1,4]'::int4range AS canonical_integer_range,
       '{[1,3),[3,5),[10,12)}'::int4multirange AS normalized_multirange;
```

Discrete integer and date ranges canonicalize inclusive upper bounds and exclusive lower bounds to PostgreSQL's inclusive-lower, exclusive-upper form when the adjacent subtype value exists. Multiranges discard empty members, order members, and merge overlapping or adjacent members. The declared range or multirange identity survives storage, query planning, generated expressions, schema rewrites, foreign-table boundaries, reopen, and `pg_typeof`; `pg_type` and `pg_range` expose the corresponding PostgreSQL 18 built-in OIDs and subtype relationships.

Record fields and array elements use the declared range subtype's comparison rather than the text spelling. Empty ranges precede nonempty ranges; nonempty ranges compare their lower bound and then their upper bound, including inclusivity. Multiranges compare their normalized members in order. Equal numeric bounds with different decimal scales remain equal in record/array comparisons, grouping, joins, recursive UNION/CYCLE, IN membership, UNIQUE reservations and foreign-key actions. SQL spill keys preserve those equality classes. Concurrent writers must all use the corrected reservation implementation; predecessor reservation addresses preserve existing physical-key coordination but cannot supply missing semantics to an older writer.

Built-in range and multirange DEFAULT values, including array and composite fields, retain PostgreSQL catalog Datum representation and `pg_get_expr` output through persistent reopening. Reading an admitted physical field preserves its original bounds and payload type identity without rerunning type input or canonicalization. Selected comparison, grouping, joins and spill keys continue to observe those bounds after a composite attribute type changes. A missing payload type OID reports `42704`; an existing type of the wrong range/multirange kind or incompatible physical range families report PostgreSQL's `XX000` diagnostic. Quota failure (`53200`), cancellation (`57014`) and malformed owned bytes (`XX001`) retain the existing physical-read contract.

This implemented surface is limited to PostgreSQL's six built-in range families. User-defined range types, wire-protocol binary range I/O, range indexes and exclusion-index planning, and complete comparison ordering remain open compatibility bugs.

## Shell types and descriptions

`CREATE TYPE schema.name;` reserves an undefined type name and one type OID. The name is an SQL identifier. The statement returns a `CREATE TYPE` completion with no result columns; its `pg_type` row has `typisdefined = false` and no array type. A later enum, domain or composite declaration with that name completes the same OID in the same catalog transaction model. Completion requires the completing role itself to own the shell and resets the type ACL to PostgreSQL's default. Creation, completion, ownership, privileges, descriptions and removal obey transactions, savepoints, peer-session visibility and persistent reopening.

Creating a shell requires superuser authority. A shell cannot yet hold values or declare columns; named `regtype` input, explicit type rename and explicit schema movement report `42704`. SQL functions reject shell parameters and results with `42P13`. PL/pgSQL first reports the shell notices, then rejects those types with `0A000`, including when `check_function_bodies` is off. Renaming its containing schema preserves the shell identity.

`COMMENT ON TYPE schema.name IS 'description';` and `COMMENT ON DOMAIN schema.name IS 'description';` store a text value for the addressed type and return `COMMENT` with no result columns. `IS NULL` or an empty description removes it. `obj_description(type_oid, 'pg_type')` returns the stored description as `TEXT`, or NULL when no description exists; its one-argument form also looks up an object by OID. `pg_description` exposes the object OID, catalog class OID, subobject number and description. Type ownership is required to change a description. Descriptions follow type identity through completion, rename, schema movement and owner changes; dropping a type or a table owning a row type removes its descriptions and those of its generated array.

```sql execute
CREATE TYPE pending_state;
COMMENT ON TYPE pending_state IS 'Processing state';
CREATE TYPE pending_state AS ENUM ('new', 'done');
SELECT obj_description('pending_state'::regtype, 'pg_type');
DROP TYPE pending_state;
```

## Enum types

An enum type is a catalog-defined list of labels. A value's text is exactly one of its type's labels: input is case-sensitive, keeps surrounding spaces, and reports `22P02` for any other text. Ordered comparisons, `ORDER BY`, `min` and `max` use the labels' declaration order, not their spelling. Equality, `DISTINCT`, grouping, joins and set operations compare label identities. Distinct enum types never compare with each other or with text; such comparisons report `42883` like PostgreSQL. A string literal or untyped parameter compared with an enum value, listed in `IN`, used as a `BETWEEN` bound or passed where a function expects the enum type is converted to that type once, as PostgreSQL's parse analysis converts it, so an unknown label is rejected even when no row is read.

```sql execute
CREATE TYPE ticket_state AS ENUM ('new', 'triaged', 'closed');
CREATE TABLE tickets (id integer, state ticket_state, history ticket_state[]);
INSERT INTO tickets VALUES (1, 'closed', '{new,closed}'), (2, 'new', NULL), (3, 'triaged', '{new}');
SELECT id, state, state > 'new' AS progressed, enum_range(NULL::ticket_state) AS all_states
FROM tickets
WHERE state IN ('new', 'closed')
ORDER BY state;
```

Casts from the string types (`text`, `varchar`, `char`, `name`) convert through the label, and casts to them produce the label; there are no other casts to or from an enum type (`42846`). Output functions of containers and text or JSON builders use the current label: `||`, `concat`, `concat_ws`, `format`, `quote_literal`, `quote_nullable`, `to_json`, `to_jsonb`, `row_to_json`, `array_to_json`, `json_build_object`, `json_build_array`, their JSONB forms, `json_agg`, `jsonb_agg` and the JSON object aggregates. Arrays of an enum type use its generated array type, named like PostgreSQL's `_name` with a numeric suffix when that name is taken.

`enum_first(anyenum)`, `enum_last(anyenum)` and `enum_range(anyenum)` read only their argument's type, so a typed NULL such as `NULL::ticket_state` selects the type; `enum_range(lower, upper)` returns the labels between two values inclusively, treating a NULL bound as open and returning an empty array when the lower bound follows the upper bound. `enum_first` and `enum_last` of a type without labels report `55000`. `enum_cmp`, `enum_eq`, `enum_ne`, `enum_lt`, `enum_le`, `enum_gt`, `enum_ge`, `enum_smaller` and `enum_larger` compare two values of one type, `hashenum` and `hashenumextended` hash the label's OID, and SQL routines may declare `anyenum` parameters and results. An `anyenum` argument must be an enum type rather than a domain over one, and every `anyenum` argument of a call must have the same type. Budgeted calls use the same catalog and comparison state as ordinary calls. Selected values and enum-range buffers must fit the active allowance before allocation; quota failure (`53200`) or cancellation (`57014`) releases partial results.

A value stores an immutable label key, not its text. `ALTER TYPE ... RENAME VALUE` therefore changes the text of existing values without rewriting them, and `ALTER TYPE ... ADD VALUE ... BEFORE | AFTER` places a new label between existing ones without changing any stored order. A label that a transaction adds to a type the same transaction did not create cannot be read, compared or returned until the transaction commits (`55P04`); labels of a type created in the same transaction are usable at once. `pg_enum.enumsortorder` follows PostgreSQL's float4 midpoint positions, including its renumbering when a midpoint cannot be represented, while value order is unaffected. Embedded clients receive enum values as labels: see [host result labels](../reference/02-rust-engine-api.md#enum-labels-in-results).

Equality and inequality compare enum label identities inside arrays and records without converting them to labels. A retained value whose physical label OID is no longer valid for output can still compare equal to the same identity. Equality between two uncast ROW constructors keeps SQL UNKNOWN for undecided NULL fields; record-valued operands and arrays treat corresponding NULL members as equal. An identity cast to the same enum type preserves the retained value without reading its label. Array and named-record ordering share comparison state for each declared enum type within a session, including across failed statements and rollback; a new session starts with fresh state. Scalar fields in ROW constructor comparisons keep independent expression state, while a row-valued field uses the record operator and its total NULL rules. External sorting and Top-K retain each scalar key's comparison state through disk spill and merge passes. DISTINCT keys, FETCH WITH TIES boundaries and window partition/peer boundaries use enum identity equality without converting labels or invoking a scalar ordering function. Window ranking and peer frames therefore preserve matching retained identities, including nested array and record keys. MIN/MAX transitions and aggregate ORDER BY, DISTINCT, mode and discrete percentile use the same catalog-bound comparison owners, including spilled values. Each aggregate call retains its scalar comparison state across groups and window-frame restarts; nested array and record keys use the session type state. Aggregate DISTINCT sorts with its declared ordering operator before eliminating equal identities.

## Composite types

[Standalone composite declarations](02-ddl.md#composite-types) and [relation row types](02-ddl.md#relation-row-type-catalogs) give records a durable type identity and ordered, declared attributes. Composite values support typed record input/output, positional ROW coercion, field selection, nested composites and arrays. Type and attribute metadata come from the catalog rather than the record's displayed name.

A session assigns a type modifier to each distinct anonymous record layout. The layout includes the field names in order, their SQL types, type modifiers and collations. A `ROW` constructor names its fields `f1`, `f2` and so on. An equivalent projection with those names reuses the same modifier. Assigned modifiers survive transaction rollback. Each new session, including one that opens a restored database, assigns its own modifiers.

A whole-row reference also exists for a derived relation with zero columns: `q` in `FROM (SELECT) q` is an anonymous empty record. `ROW(q)` contains that record as one field, while `ROW(q.*)` expands its zero fields. An unmatched outer-join input instead supplies a NULL whole-row value; `COUNT(q)` therefore counts present empty records and excludes absent inputs. Aliases, CTEs, correlation, stored views and prepared queries preserve that distinction.

Retained arrays use the element OID in their physical header for decoding, comparison and output, including enum, domain and named-composite elements after an enclosing attribute changes type. Enum output resolves the current label; composite output uses the current attributes, including renamed, added and dropped fields. Reading an admitted domain element does not repeat its input constraints. Array dimensions, bounds and cardinality inspect only the header and do not read element values.

Named composite values retain the actual tuple type OID separately from an enclosing expression's declared type. Output uses the tuple's current descriptor. A field selector checks its bound attribute number and result type before reading that field; a changed physical type reports SQLSTATE `42804`. Record equality and ordering compare live fields in order, checking each reached pair's type and selected field operator even for NULL fields. An earlier deciding field suppresses errors in a later pair; equal prefixes with different field counts report `42804`. An unsupported reached field, such as `json`, reports `42883` rather than receiving equality or ordering from its displayed text. A cast to the resolved `record` pseudotype preserves a named composite or composite domain's declared type and original value without reading its physical fields; anonymous rows and NULL records retain the pseudotype.

Named constructors, relation whole-row references and returned composite values retain physical tuples before a later expression or callback can change their descriptors. Ordinary, prepared and cursor results therefore preserve their original bytes across subsequent catalog changes. Relation column aliases affect lookup names without renaming the attributes of the whole-row type. Reading a selected field uses the current descriptor and leaves unreached fields unread; a read outside the owned tuple reports `XX001`. Existing physical tuples are copied without decoding their fields or repeating input and domain checks. Anonymous rows retain their producer's field type OIDs and modifiers.

Procedural record variables also retain their assignment-time field names, types and physical layout. Copying a record variable preserves that binding after catalog changes; direct variable-field access still uses its original fields. SQL field selection checks its requested result type against the retained field type and reports `42804` when they disagree. Whole-value text output uses the current catalog. Assigning the record to a table flattens the procedural binding without rewriting the original tuple bytes, so later table-field reads use the table value's current descriptor.

Ordinary comparison operators between two uncast ROW constructors use SQL three-valued row comparison. Record-valued columns, parameters, casts and function results instead use record operators: corresponding NULL fields compare equal, while outer NULL records still yield UNKNOWN. This distinction survives constant folding and conditional or function simplification. Joins select hash keys only for declared hashable, nonvolatile equality operands; anonymous records and unsupported later fields retain reached-field comparison. FULL JOIN preserves PostgreSQL's requirement for hashable equality or entirely merge-joinable conditions, including its `0A000` diagnostic. Enum join keys retain physical label identity through the statement catalog, including nested and spilled values.

A comparison such as `ROW(a, b) < (SELECT x, y FROM t)` pairs each left field with the subquery output in the same position. The column counts must match after expanding `*`. Comparisons visit fields from left to right and stop when the result is known. An empty subquery produces SQL NULL, and a second row raises SQLSTATE `21000`.

`ROW(a, b) IN (SELECT x, y FROM t)` compares each pair of fields for equality. It returns true if any row matches. If no row matches and at least one comparison is unknown, the result is NULL. An empty subquery yields false even when the left row contains NULLs. `NOT IN` negates the result and preserves NULL.

`pg_attribute.attndims` counts the array bounds in a column declaration. For example, `integer[][]` declares two bounds. An array returned by a query has no declared bounds, so an output column of a view or `CREATE TABLE AS` has zero. Use `array_ndims(value)` to inspect a particular value.

`ARRAY(subquery)` collects one output column in the order produced by the subquery. Specify `ORDER BY` inside the subquery when order matters. For example, `ARRAY(SELECT x FROM (VALUES (2), (1)) AS v(x) ORDER BY x)` yields `{1,2}`. The subquery can refer to the current outer row. An empty result yields an empty array of the selected type. A scalar NULL contributes a NULL element.

An array-valued output column adds a leading dimension starting at one. All inner arrays must have identical dimensions and lower bounds. PostgreSQL reports `22004` for a NULL inner array and `2202E` for an empty inner array or incompatible dimensions. A subquery with zero or multiple columns raises `42601`.

With an array, `ANY` and its synonym `SOME` stop at the first true result. `ALL` stops at the first false result. The operator takes the left value and one array element and must produce a Boolean. For example, `'abc' ILIKE ANY (ARRAY['A%', NULL])` is true and `'abc' LIKE ALL (ARRAY['a%', NULL])` is NULL. A NULL array yields NULL. On an empty array, `ANY` returns false and `ALL` returns true even with a NULL left value. A NULL result from an element comparison propagates only when no comparison decides the result.

With a subquery, `ANY` and its synonym `SOME` return true at the first true comparison. `ALL` returns false at the first false comparison. If no row decides the result and a comparison yielded NULL, the result is NULL. On an empty subquery, `ANY` returns false and `ALL` returns true, including for a NULL left operand. For example, `ROW(1, 2) < ANY (VALUES (1, 3), (0, 9))` returns true. Scalar operands can also use Boolean operators such as `LIKE`.

Query analysis checks a named composite's declared field capabilities before DISTINCT, grouping, ordering, aggregate DISTINCT, window keys and duplicate-eliminating set operations, including on empty inputs. Domains, arrays and nested composites preserve these requirements. Equality does not imply ordering: composites containing `xid` support DISTINCT and grouping, including spilled grouping, but ORDER BY fails with `42883`; aggregate DISTINCT also requires ordering and reports its aggregate-specific DETAIL. Anonymous records retain reached-field comparisons instead of eagerly checking every field through hashing. A complete key combining types that only support hashing with types that only support sorting reports `0A000` when neither strategy can implement it. Assigning an anonymous ROW to a named composite retains each admitted field's source type; fresh unknown inputs still undergo conversion.

Exact document and transaction-overlay lookups use record equality and retain typed field descriptors even when fields contain NULL. B-tree probes use their ordering support function, including for an equality predicate, so an indexed record can require ordering that a direct equality comparison does not. [Foreign-key actions](02-ddl.md#constraint-lifecycle) separately observe changes to a referenced key's stored representation, including SQL-equal numeric scale changes.

`IS [NOT] DISTINCT FROM` between ROW constructors selects an equality operator for each field after constructor coercions, validates every selected operator before reading rows, and stops evaluation at the first differing field. A nested record field remains one record comparison. Whole-record DISTINCT predicates, ANY/ALL, simple CASE, NULLIF, GREATEST and LEAST preserve record equality and ordering, including corresponding NULL fields. Comparing with a bare NULL instead tests only the outer value: a non-NULL record whose fields are all NULL remains distinct from NULL, and no equality operator is required. Stored definitions retain the selected field operations and their actual type dependencies; a constructor type removed by ROW expansion does not remain a dependency. Reconstructed SQL preserves predicate grouping when DISTINCT and NULL tests are comparison operands.

[ADD ATTRIBUTE](02-ddl.md#adding-composite-attributes) appends NULL fields to existing non-NULL records while preserving outer NULLs, array bounds and existing field identities. Stored ROW constructors, composite input constants and prepared values retain their original fields; fresh inputs use the current descriptor. [DROP ATTRIBUTE](02-ddl.md#removing-composite-attributes) removes fields while preserving surviving attribute identities, nested values and transaction atomicity. [RENAME ATTRIBUTE](02-ddl.md#renaming-composite-attributes) preserves field numbers and values while updating stored references and catalog names. [ALTER ATTRIBUTE TYPE](02-ddl.md#changing-composite-attribute-types) replaces permitted attribute descriptors with dependency checks and atomic rollback. Retained physical-layout verification and complete record comparison through each field's order remain active work in the [type implementation plan](../../plans/0018-extension-packages-and-types.md#composite-types).

## Text search values

A `tsvector` holds ordered lexemes with optional positions and weights. A `tsquery` combines lexemes with `&` (and), `|` (or), `!` (not), `<->` (adjacent) and `<N>` (exactly N positions apart). A query lexeme can require a weight such as `'query':A` or match prefixes with `'quer':*`. A cast reads the lexemes as written. Use `to_tsvector('simple', 'Red apple')` to parse a document. Use `to_tsquery('simple', 'red <-> apple')` to normalize the operands of a query. See [Matching text search values](04-expressions-and-functions.md#matching-text-search-values) for the argument types and query syntax.

`regconfig` identifies a text search configuration and `regdictionary` identifies a dictionary. An unqualified name follows the search path. Use a schema-qualified name to select a specific object.

```sql execute
SELECT 'a:1A b:2'::tsvector @@ 'a:A <-> b'::tsquery AS adjacent;
SELECT to_tsvector('pg_catalog.simple', 'Red apple')
       @@ ANY (SELECT to_tsquery('pg_catalog.simple', 'red <-> apple')) AS matches;
```

## JSON and JSONB

JSON values must be syntactically valid. JSONB provides canonical object behavior and containment, path, update, insertion, deletion, key, and expansion functions.

```sql
CREATE TABLE records (
    id INTEGER PRIMARY KEY,
    payload JSONB NOT NULL
);

INSERT INTO records (id, payload)
VALUES (1, '{"kind":"manual","tags":["sql","rust"]}'::jsonb);

SELECT jsonb_extract_path_text(payload, 'kind') AS kind
FROM records;
```

Object key order and formatting are not an application contract for JSONB. Use JSON text only when original textual representation matters. JSONB numeric comparisons use numeric magnitude, so zero precedes positive fractions and follows negative values regardless of scale or exponent spelling. The same rule applies to numeric members of arrays and objects. Equality, grouping, uniqueness and ordered index lookups agree on these numeric values.

## XML

`XMLPARSE(DOCUMENT expression)` requires a single XML document. `XMLPARSE(CONTENT expression)` accepts an XML fragment. The explicit choice applies independently of the session's `xmloption`. Both forms accept `PRESERVE WHITESPACE` and `STRIP WHITESPACE`. Stored expressions retain the option, which defaults to `STRIP WHITESPACE`.

```sql execute
SELECT XMLPARSE(DOCUMENT '<root><item/></root>') AS doc,
       XMLPARSE(CONTENT 'before <item/> after' PRESERVE WHITESPACE) AS part;
```

Use `XMLEXISTS(path PASSING document)` to test whether an XPath 1.0 expression returns any items. A node selection returns false for an empty set. An XPath scalar counts as one item, so even `false()` and `0` return true. A null argument produces SQL NULL. The second argument must be an XML document with a single root element.

```sql execute
SELECT XMLEXISTS('/order/item' PASSING XMLPARSE(DOCUMENT '<order><item/></order>')) AS has_item,
       XMLEXISTS('/order/item' PASSING XMLPARSE(DOCUMENT '<order/>')) AS missing_item;
```

The optional `BY REF` and `BY VALUE` clauses have the same effect. A stored definition prints the standard form with `PASSING` when the expression used that syntax. A regular function call such as `pg_catalog.xmlexists('/r', '<r/>'::xml)` retains function-call syntax.

`CAST(text AS xml)` and `'literal'::xml` read XML using the current `xmloption` setting. `SET xmloption TO CONTENT` accepts XML content, including empty text, text mixed with elements and multiple top-level elements. `SET xmloption TO DOCUMENT` requires one XML document. A content input with a document type declaration is parsed as a document. Input is UTF-8; external entities and document type references do not read files or fetch network resources.

The result has XML type OID 142; XML arrays have OID 143. Stored values retain the admitted bytes. XML-to-TEXT casts preserve those bytes, while PostgreSQL text result serialization removes the encoding declaration and an unnecessary default version declaration. Array-to-text output serializes each element through its own SQL output function. XML has no equality or ordering operators.

An unknown literal is read during analysis and a prepared definition retains that admitted value. A runtime TEXT-to-XML cast reads the invoking session's current setting. Assignment of an already typed XML value preserves it across setting changes. `SET LOCAL xmloption` follows the ordinary transaction and savepoint restoration rules. Invalid document and content inputs report `2200M` and `2200N`, respectively, with parser details; malformed content declarations have a distinct primary diagnostic. Parser warnings enter the session notice queue. Native parser allocations use the invoking operation's memory allowance, and input scanning checks cancellation between bounded reads. Resource failure releases the parser and its temporary diagnostics; contextual input retains ordinary statement and savepoint recovery. The private parser does not share allocator or error-handler state with a host application's XML library.

```sql execute
SET xmloption TO CONTENT;
SELECT 'text<item/>'::xml AS fragment,
       ARRAY['<item/>'::xml, NULL] AS items;
```

## BYTEA

`BYTEA` carries arbitrary bytes. `encode` and `decode` convert supported textual encodings. Text input reads PostgreSQL's two formats, as `byteain` does, whether a cast, a literal or parameter written to a column, or `COPY` supplies it: the hex format, `\x` followed by pairs of hex digits that spaces, tabs and line breaks may separate, as in `'\x01 02'`, and the escape format, in which a backslash introduces another backslash or three octal digits, as in `'a\\b\001'`. An odd number of hex digits reports `22023`, `invalid hexadecimal data: odd number of digits`, another character among them `22023`, `invalid hexadecimal digit: "g"`, and any other backslash in the escape format `22P02`, `invalid input syntax for type bytea`. A typed text or integer expression is not written to a `BYTEA` column without a cast and reports `42804`. When an integer expression has an explicit `SMALLINT`, `INTEGER`, or `BIGINT` source type, its PostgreSQL 18 cast to `BYTEA` emits a signed two-, four-, or eight-byte network-order representation; an unannotated integer expression defaults to `INTEGER`, while boolean, numeric, and floating sources are rejected with PostgreSQL cast SQLSTATEs. `BYTEA`-to-integer casts zero-extend shorter inputs before interpreting the target-width sign bit. Language bindings map byte values to their native byte container, such as Python `bytes` or Node.js `Buffer` and `Uint8Array`.

## REFCURSOR

`REFCURSOR` retains PostgreSQL type identity while carrying a session portal name. PL/pgSQL routines can accept and return it, an explicit text-like cast can name an existing portal, and `pg_typeof(value)::text` reports `refcursor`. An open portal remains fetchable by later routine calls in the same session and transaction until it is closed or the outer transaction ends.

## Arrays

Create arrays with `ARRAY[...]` and inspect them with `array_length`, `array_lower`, `array_upper`, and `cardinality`. Functions also concatenate, append, prepend, remove, replace, sort, reverse, search, format, fill, trim, sample, and unnest arrays.

The array overloads of `||` select a common element type before evaluating either input. Array/array concatenation and scalar append/prepend retain that selected operation even for NULL values: `ARRAY[1] || NULL::integer` produces `{1,NULL}`, while `ARRAY[1] || NULL` treats the unknown NULL as an array and produces `{1}`. A bigint scalar beside an integer array promotes the result to bigint[]. An incompatible typed pair such as `ARRAY[1] || ARRAY['a']` reports `42883` with PostgreSQL's operator signature and explicit-cast hint. Concatenation preserves array lower bounds and checks dimensional compatibility; append/prepend require an empty or one-dimensional array.

```sql
SELECT array_length(ARRAY[10, 20, 30], 1) AS length;
SELECT * FROM unnest(ARRAY['sql', 'graph']) AS item(value);
```

Use `a[index]` for an element and `a[lower:upper]` for a slice. A missing endpoint selects the original dimension boundary, while an explicitly supplied NULL endpoint makes the result NULL. Bounds use integer assignment coercion, including rounding numeric input; incompatible bound types report `42804`, and more than six indexed dimensions report `54000` after bound analysis. If any dimension uses a colon, every indexed dimension is treated as a slice. Result slices use lower bounds of one. At execution the array is evaluated once; a NULL array skips runtime bound evaluation. Otherwise every upper bound is evaluated in dimension order, then every lower bound, including after a bound yields NULL. Static input and constant-expression errors still precede execution.

```sql execute
SELECT (ARRAY[10, 20, 30])[:2] AS prefix,
       (ARRAY[10, 20, 30])[NULL:2] AS null_slice;
```

Array values are homogeneous under SQL coercion. A SQL `NULL` element remains distinct from an empty array.

An unknown string cast to an array of domains is read by the array and element-domain input functions during analysis. Element CHECK and NOT NULL constraints therefore apply even under `WHERE false`, in an unselected CASE arm, or when a statement is prepared. The converted array retains its domain identity, dimensions and lower bounds, and execution does not repeat those input checks. A prepared array constant keeps its accepted value after domain constraints change; an explicitly typed text expression or parameter is converted against the current domain when it executes. A NULL array differs from an array containing a NULL domain element. Column and routine defaults, stored CHECK expressions and ALTER TABLE USING retain the same typed input values; default assignment and column backfill preserve their source type. A scalar domain cast retains its outer domain checks for execution after its base input is read, including a NULL cast in a default.

## VECTOR and TENSOR

The dimension must be a positive integer:

```sql
CREATE TABLE embeddings (
    id INTEGER PRIMARY KEY,
    document_embedding VECTOR(384),
    token_embeddings TENSOR(384)
);
```

A vector input must contain exactly `n` finite numeric values. A tensor contains zero or more vectors, each with exactly `n` finite values. Explicit casts from numeric arrays and column assignment share float32 conversion and dimension checks; a tensor uses a two-dimensional input array or an empty array. KNN uses cosine similarity, and tensor matching assigns the row its best element score.

Only one physical IVF or HNSW index may own a vector column at a time. Brute force remains available when no physical vector index exists.

## NULL

SQL `NULL` represents an unknown or absent value and follows three-valued logic. Use `IS NULL` and `IS NOT NULL`, not equality with `NULL`.

```sql
SELECT id
FROM records
WHERE payload IS NOT NULL;
```

`COALESCE` selects the first non-NULL value, and `NULLIF` produces NULL when its two arguments compare equal. Aggregate functions normally ignore NULL inputs except where their stated contract differs; `count(*)` counts rows and `count(expression)` counts non-NULL values.

## Casts and type inspection

An explicit cast to `"any"`, `anyelement` or `anycompatible` preserves the operand’s type, including a domain. The non-array variants also preserve the operand but reject array inputs. For example, `pg_typeof(NULL::anyelement)` returns `unknown`, while `pg_typeof(NULL::anyarray)` returns `anyarray`. An unknown string or NULL projected directly by `SELECT` resolves to `text`. Pseudo-type names follow the normal schema search path. A stored table column requires a concrete type.

Use either cast syntax:

```sql
SELECT CAST('42' AS INTEGER) AS value;
SELECT '42'::INTEGER AS value;
SELECT pg_typeof(42) AS type_name;
```

Conversions can fail on invalid syntax, overflow, non-finite vector values, dimension mismatch, decimal precision or scale violation, invalid JSON, or incompatible assignment. Treat a conversion failure as an input error instead of silently substituting a default.

A string literal or untyped parameter has PostgreSQL's `unknown` type until its context selects one. Every operator gives it the operand type of the selected operator and reads it with that type's input function before the statement runs, as `make_op` and `coerce_type` do, so `true = 't'`, `'a'::bytea = 'a'` and `ARRAY[1, 2] = '{1,2}'` compare typed values, `1 + '1'` reads `'1'` as an integer, and `1.5 + 'x'` and `true = 'x'` report `22P02` `invalid input syntax for type numeric: "x"` and `invalid input syntax for type boolean: "x"`. The operator is selected as `oper_select_candidate` and `func_select_candidate` select it: when the candidates disagree on the category of an `unknown` position, the known operand's type is assumed for it and the one candidate every operand reaches by implicit casts is taken, so `time '10:00' + '1 hour'` selects `time + interval` through the implicit cast from `time` to `interval` and `rk(1, 'x')` selects `rk(numeric, numeric)` over `rk(numeric, boolean)`, while `date '2024-01-01' + 'x'`, `-'1'`, `'1' + '2'` and a prepared `$1 + '1'` report `42725` `operator is not unique` with the hint `Could not choose a best candidate operator. You might need to add explicit type casts.`. `||` exists for a text operand with any non-array operand, compatible arrays or an array and a compatible scalar, two `bytea` values and two `jsonb` values, so `1 || 2` and `'x'::bytea || 1` report `42883` `operator does not exist` with the hint `No operator matches the given name and argument types. You might need to add explicit type casts.`, and an `unknown` operand of `||` takes the typed operand's type: `'x'::bytea || 'y'` joins the bytes as `\x7879`, `'{}'::jsonb || '{"a":1}'` concatenates `jsonb`, `ARRAY[1] || '{2}'` appends the array, and `'x'::bytea || 'y'::text` concatenates the output texts as `anytextcat` does. An `IN` list groups multiple items that do not reference the current query row into one scalar-array comparison when their common type has an array type; references to an enclosing query do not count as current-row variables. Remaining items use individual comparisons with their own selected operator inputs, as `transformAExprIn` does, in queries and in `INSERT`, `UPDATE` and `DELETE` alike; each `BETWEEN` bound takes the type of its comparison, `op ANY (array)` and `op ALL (array)` give an untyped array literal the array type of the selected operator, and `NULLIF` and `IS DISTINCT FROM` resolve their equality operator the same way. The inputs that `VALUES`, `CASE`, `COALESCE`, `UNION`, `ARRAY` and `GREATEST` unify take PostgreSQL's common type, as `select_common_type` selects it: types of one category meet at the first input's type unless that type is not the category's preferred type and coerces implicitly to a later input's type that does not coerce back, and every input must then coerce implicitly to the type selected. `oid` is the preferred type of the numeric category, so `oid` and an OID alias type such as `regclass` meet at `oid` when `oid` comes first and at the alias otherwise; an integer and an OID alias type meet at the alias; `time` and `timetz` meet at `timetz`; and `CASE` considers its `ELSE` result before its `THEN` results. A conflict names its construct as PostgreSQL does: inputs of different categories report `42804` `UNION types integer and date cannot be matched`, `VALUES types ...`, `CASE types ...`, `COALESCE types ...`, `ARRAY types ...`, `GREATEST types ...`, `LEAST types ...`, `IN types ...`, `JOIN/USING types ...` or `CYCLE types ...`, and an input of the selected type's category without an implicit cast to it reports `42846` `VALUES could not convert type regclass to regtype`, `CASE/WHEN could not convert type ...` for a `CASE`. Inputs that are all `unknown` resolve to `text`, in set operations and subquery outputs as in `CASE`, `COALESCE`, `ARRAY`, `GREATEST` and `VALUES`, so `SELECT NULL UNION SELECT NULL` has a `text` column and an integer column cannot take `DEFAULT (CASE WHEN random() < 2 THEN NULL END)`. An `unknown` literal among typed inputs is read by the selected type's input function before the statement runs, as `coerce_to_common_type` reads it, so `CASE WHEN true THEN 1 ELSE 'x' END`, `COALESCE(1, 'x')`, `1 IN (1, 'x')`, `GREATEST(1, 'x')` and `VALUES (1), ('x')` report `22P02` `invalid input syntax for type integer: "x"` even when the literal's branch would not be evaluated. The `anycompatible` array functions `array_append`, `array_prepend`, `array_cat`, `array_remove`, `array_replace`, `array_position` and `array_positions` convert untyped arguments to the element or array type chosen by their typed arguments.

SELECT outputs whose type remains `unknown` resolve to `text` before a derived-table or view consumer binds its expressions; an all-unknown VALUES column also resolves to `text`. Constant propagation preserves that resolved type. A bare `pg_typeof(NULL)` or `pg_typeof('label')` still returns `unknown`, while `pg_typeof` of the corresponding derived output returns `text`. Explicitly typed NULLs retain their declared types.

Stored membership expressions preserve that analyzed form and its input conversions. Singleton `IN` uses its selected binary comparison; array comparisons retain whole-array conversions, including `regclass[]` to `oid[]`. A scalar-array comparison evaluates its array inputs before comparing, while each reached individual comparison owns its left operand and any scalar-subquery initialization. `NOT IN` keeps SQL NULL behavior. View, generated-column and SQL-standard routine definitions retain these distinctions through rename and reopen; grouping and expression-index matching compare the same analyzed structure.

Ordinary statement analysis resolves FROM sources before target-list inputs and reads target expressions in order, before constant optimization. For example, `SELECT 'absent'::regclass FROM missing_source` reports the missing source relation, while `SELECT 'absent'::regclass, missing_column` reports the missing regclass relation. The same input boundary applies within nested queries and command queries; typed runtime casts keep their evaluation semantics. A declared cursor retains the catalog metadata needed for a regclass reference even when it does not scan that relation.

```sql execute
SELECT 5 IN ('5', '6') AS in_list,
       '5' = ANY (ARRAY[5, 6]) AS any_array,
       nullif(5, '5') IS NULL AS nullif_equal,
       array_position(ARRAY[1, 2, 1], '1', '2') AS position_from_two;
```
