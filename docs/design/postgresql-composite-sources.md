# Composite function sources

## Scalar calls

For an ordinary scalar procedure, a range entry has arity one and cardinality one. The selected procedure determines the result type and the argument conversions. The source descriptor retains the procedure identity independently of its output name. Renaming the range or its column therefore changes only how a query refers to the result.

On demand the range scan evaluates that binding through the scalar evaluator against the current outer row. The produced datum and its memory reservation move into one physical row. Exhaustion follows that row even for a NULL datum. This distinguishes a single NULL result from the empty stream. The existing range executor adds ordinality and pads exhausted members of `ROWS FROM`. No new persistent representation is needed because stored calls use the same binding as other expressions.

## Range and multirange endpoints

The procedure declaration associates each overload with its range operation. Predicate procedures use the same catalog family lookup as polymorphic routines, so either a range or a multirange supplies its sibling type and the endpoint type. The signature assigns one member of this family to each unknown argument. A string literal passes through that member’s input function before predicate evaluation. Signature matching distinguishes a range from its associated multirange and discards a variadic expansion when a fixed declaration has the same input signature. After overload selection, the binding carries the operation and the concrete family. A built-in family supplies the subtype directly. A declared family supplies its catalog type identifier so the endpoint, range and multirange share the stored type descriptor.

For each invocation, the scan uses this binding for both the column descriptor and the value. A NULL argument, empty range or infinite endpoint changes only the value. It cannot change the column type or the one-row cardinality. An alias affects only the output name, and ordinality adds a separate bigint column. A stored view resolves the same type identifier after either a full or an incremental restore.

## Result identity

Let T be the result type of a call or the element type of an array. Removing the domain wrappers from T gives the type that supplies the tuple descriptor. The ordered live attributes of that descriptor define the range columns. Binding preserves T for references to the complete value. A one-field composite therefore has one output slot and a distinct whole-row type. Aliases replace the labels on these slots without changing the descriptor.

A function returning a domain checks a single value against its declaration before the range scan reads its fields. Expanding the fields of its body as independent return expressions would lose the domain check. This is why the result layout records a value return even when the range entry has several columns.

## Row production

For each array position, the scan produces the live fields of that element in descriptor order. A null element emits one null for every field. The empty prefix produces no rows. Extending the prefix by one element therefore extends the result by exactly one row of the same width. A null or empty array has no positions. The same argument applies to each function of a grouped source, where the existing group scan supplies nulls for exhausted members and appends the ordinal after combining their outputs.

For anonymous records, the caller supplies a descriptor. All non-null records must first agree on a descriptor. The function result check compares the returned arity and tests each field for binary compatibility with the declared type. Equal type identities and implicit binary casts preserve the existing value. Type modifiers do not transform a whole returned tuple. A conversion that calls a function would change the representation and fails this check. Empty input requires a valid declaration but has no record to compare. A scan whose rows are never requested performs no value comparison.

## Stored expressions and recovery

A field of a whole range entry resolves to the same visible slot as a qualified column. Renaming or exchanging two column labels therefore affects both spellings in the same way, including in stored views.

The selected array call retains the underlying composite type OID. A stored definition can recover its live attributes by this identity and obtains the declared element type, including domains, from the argument. The catalog image, stored expression reader and plan copy preserve the identity. Restoring the catalog and array data from a full snapshot or from its incremental chain therefore supplies the same inputs to the row construction above. No per-scan state participates in recovery.

## Geometric points

The point constructor returns a single base type. The value carrier stores one canonical pair of round-trippable double precision strings. Lists denote array dimensions, so the pair stays atomic in an array. Fixed-width fields contain the two binary coordinates in tuple order. The wire representation uses network byte order for each coordinate. The result descriptor carries the catalog identity of `point`, so an array of points has one array dimension per enclosing SQL array dimension. Neither coordinate becomes a separate range column. The constructor formats x and y once with the same double precision formatter as each scalar coordinate. Output copies the canonical pair. For a NULL point the SQL null indicator is sufficient.

The catalog image encodes the point type independently of the row payload. Restoring the image selects the same descriptor, and each coordinate is retained by the ordinary value codec. An unchanged row supplies both coordinates from the parent snapshot. In a changed row the replacement supplies the complete pair. Removing a row removes both coordinates. These cases exhaust the transitions between a full snapshot and its successor, which gives the same projection and formatted output after either restore path.

## SQL value expressions and variadic null counts

A SQL value expression has an operation and a type modifier. The operation selects a result type and a clock or session value. The catalog encodes the operation and modifier together, so distinct expressions that read the same session value remain distinct on deparse. The stored expression reads the current transaction when evaluated. Restoring its declaration cannot freeze the clock at backup time.

For the two variadic null counts, each positional argument or element of a supplied array contributes one exactly when its nullness matches the selected operation. Induction on the number of arguments gives the count for the entire input. An explicit NULL variadic array has no argument sequence and returns NULL. The selected procedure identity determines the same operation after replay of a full image or application of its incremental delta.

## Numeric and temporal series

The selected PostgreSQL procedure fixes the input types and the output type. The first state holds the coerced start, stop and step. Strict evaluation returns no rows if any argument is null. A finite nonzero step fixes the ordering used for the stop test. In a time zone aware series the captured zone is either the fourth argument or the session zone at initialization.

For each request, the stream first compares its current value with the inclusive stop in that ordering. If the value is in bounds, it computes the next state and transfers the current value to one output row. Induction on the number of rows gives the same prefix as successive additions in the selected type. An integer addition outside the carrier ends the stream because all legal bounds are inside that carrier. Numeric addition uses the two operand scales on each request, so the first term retains its initial scale and each successor has the scale of the sum. Calendar addition applies months, days and elapsed microseconds in order and resolves the local offset at each calendar boundary. The prefix property also holds for early termination by a consumer.

A view persists the selected procedure and argument expressions. Restoration reads the same declarations and reconstructs the stream for each invocation. At a common snapshot the restored source rows and view definitions are identical for a full image and an incremental chain. With the same session settings both therefore produce the same prefixes, including after changes to lateral bounds.

## SQL/JSON path results

A selected JSON path procedure owns its arity, result type and set property. Its invocation maps written arguments to declared slots, so a supplied `silent` flag leaves the default `vars` object intact. A member step emits the matching field of each input object. An array step emits the indicated elements in subscript order. A filter retains exactly the elements for which its predicate yields true. Starting from the document, a variable or a literal, induction over the steps gives the same ordered sequence for all consumers. A comparison uses exact decimal values for numbers. A predicate produces one logical value even when that value is false or unknown.

The set consumer formats each selected item as an individual `jsonb` value. The scalar consumers count the presence of items, check a single logical result, serialize the sequence as an array or take the first item. A SQL NULL input bypasses selection, preserving the difference between an empty set, a null scalar and an item whose JSON value is null. No consumer converts a JSON number or boolean to a bare SQL number or boolean when a `jsonb` result is declared.

The catalog stores the path type and the typed operator or procedure together with the query. The canonical text retains keys, subscript order, predicates and strict mode. Re-reading that text resolves the same selectors over the same snapshot. An unchanged document and path therefore yield identical rows after a full restore and an incremental restore, while replacing either input uses the version visible to the restored transaction.

## Stored path constants

A path in a catalog expression has the same binary layout as a PostgreSQL 18 jsonpath Datum. The header carries the format version and evaluation mode. Each item carries its tag and offsets relative to the tag. Writing an expression reserves its links, emits its children in order and then emits the next selector. Reading an item checks that each nonzero link starts at the first unread byte. For a leaf, the payload length consumes exactly the encoded value. Applying the same argument to each child and then the next selector proves by induction that a complete read recovers the ordered program. A link into an earlier item, a gap, a truncated payload or trailing data fails the read. The enclosing constant owns the outer length header.

The original operator syntax identifies the call site when a stored expression is bound. The selected operator and procedure identify the executable call. Matching the original site and copying that binding preserves both the dependency and its behavior when the parser represents the operator as a function call. Reopening the catalog and restoring either backup therefore enforce the same constraint on a given input.

## JSON record conversion

Let a row descriptor $D$ consist of the live attributes $(n_i,t_i)$ in declaration order. Let $B$ be the base row, with absent fields interpreted as SQL NULL. For an object $x$, let $x[n]$ select the last occurrence of a key. The field at position $i$ in $R_D(B,x)$ is $B_i$ for an absent key, SQL NULL for JSON null, and the input conversion for $t_i$ applied to $x[n_i]$ otherwise. Domain checks apply to the converted input, including a missing field with no base. The result is partial because input or domain checks may fail.

The member visitor retains source spans in order. Looking up a field from the end selects the last occurrence without reading a superseded value as the target type. Each primitive uses the selected type's input function. For a nested row, the same rule applies to the selected subdescriptor and its previous field. For an array, the constructor checks equal child dimensions and preserves element order. Induction over the finite input and the nested descriptor therefore gives the same typed value at each position as an independent conversion of that field. No intermediate floating-point approximation is needed for JSONB numbers.

The set operation maps $R_D(B,\cdot)$ over the input sequence. For two valid sequences $X$ and $Y$, conversion of their concatenation is the concatenation of their conversions because the base stays fixed and no element changes another. This establishes order, multiplicity and ordinal positions, including repeated elements. A lateral call repeats this construction for each outer row. Existing row grouping, joins and index comparisons receive the same typed JSONB values as direct input. A rewrite that removes a potentially failing field conversion or changes which error occurs first is not justified by this identity.

The stored view retains the selected function and the row type or its declared column list. If a restored catalog has the same definitions, keys and input rows, the field rule and the sequence identity give the same output and failures. The restore comparison observes a changed array, an unchanged row with a missing field, deletion, insertion, a domain rejection and indexed JSONB equality.

## JSONB hash consistency

For a fixed seed, a scalar contributes its type's hash. A finite, nonzero numeric value contributes a hash of its significant base-10000 digits combined with their leading weight. Dropping a zero group on the fractional end changes neither input. Zero and special values have separate contributions. The physical reader and the expression reader use the same numeric conversion and container order. JSONB equality therefore implies equal scalar contributions at each corresponding position.

The initial accumulator is zero, except that an empty root returns the seed. Beginning a container combines its array or object flag with the accumulator. Each scalar rotates the two words independently and combines the result with its contribution. An induction on the common event stream gives equal final hashes for equal JSONB values. The low word at seed zero is the ordinary hash because the high word never contributes to it. No reverse implication follows from equality of hashes.

## Composite expressions in lists

Fix a bound input schema, catalog snapshot and ordered list of scalar expressions. Each element has an output descriptor and an evaluation that can return rows, change state or fail. Define expansion into an ordered list of bound expressions. An ordinary element contributes itself. For a starred composite expression with live fields at positions $i_1 < \dots < i_n$, the contribution consists of selections of those positions from separate occurrences of the bound expression, in order. A whole-row reference contributes the corresponding bound columns. The descriptor of each selection supplies its type, modifier, collation and output label. A dropped position contributes nothing. A zero-field descriptor therefore contributes the empty list. An unknown shape or an illegal placement fails during analysis before evaluation.

Expansion of a concatenation is concatenation of the two expansions by the definition on elements. The empty list is the identity. By induction on the number of original elements, replacing each starred element at its position yields exactly the ordered descriptor and scalar inputs of the explicit list. Analysis retains the original positions until conversions and function identities have been applied. Copying each bound base preserves its parameter, subquery and correlation references. Selecting a field of a typed NULL produces that field's typed NULL. No equality of separate volatile evaluations is assumed.

For any fixed input and initial state the two plans now present identical scalar inputs to the same projection, row constructor, values or mutation operator. Induct on demanded evaluation steps. Identical inputs and state give the same next request, result or error, including a set-returning member's exhaustion and a volatile call's state transition. With the same external observations this gives the same row multiplicities, output order, NULLs, errors and transaction state. No selection changes a document identity, payload, graph value, score or rank apart from the effects of the explicit expressions. Thus composition with each unchanged consumer preserves its observations. The expansion introduces no independent stored state. Serialization of these selections through the existing expression representation preserves attribute identity and output aliases across reopen. Restoring the same catalog and rows from either a full image or the corresponding incremental chain supplies the same inputs to the argument above.

## Composite parameters in SQL bodies

Let a reference occur at a particular position in a statement. First consider the relations and visible outputs of that position, including the enclosing scopes. A selected column keeps its original identity. An unclaimed parameter name selects its input position. A field of such a parameter selects the same positional input followed by the same catalog attribute as explicit selection from the parenthesized input. Relation qualification takes precedence over function qualification. In a two-component reference the function-qualified input precedes selection of a field of an input with the function's name.

For each original reference, parameter binding records a decision at its syntax site. Replacing a selected reference by its positional input and any selected field therefore gives the value of that occurrence for every argument tuple, including NULL. Unselected occurrences and their scopes remain unchanged. Induction on the scalar expression gives the same argument order, types, collation, results and errors. Each expanded target then follows the list construction above. The stored body preserves the selected input position, attribute identity and output name. A full restore and an incremental restore to the same snapshot provide the same declaration, arguments and catalog identities, so the same reasoning applies on either restored database.
