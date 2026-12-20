# JSON member expansion

## Selection and shape

A call has one input, one selected procedure and a result descriptor. The catalog supplies the input type, output columns, strictness and operation for each procedure. This selection distinguishes an identically named user function and preserves its schema binding. Calls in a select list, a lateral source or a stored view use the selected procedure. A SQL NULL input returns no rows for a set and SQL NULL for an inspection. Conversion to the declared type precedes container checks. Thus invalid syntax fails at input and a valid scalar or mismatched container fails at the operation that requires a different shape.

## Input errors

The reader saves the byte offset, line and column at each token boundary after skipping whitespace. A failed partial read retains the same start as a complete token. The diagnostic can therefore show the token and its original line, including indentation and multibyte characters. If a separator is missing, the structural reader rejects the following token before reading it. The same lexer then reads just that token for the diagnostic. Cancellation and memory errors remain distinct from invalid syntax. The reader records the first invalid digit of a Unicode escape separately from the byte count it consumes. Even if a second backslash or part of a multibyte character lies within the attempted escape, the error ends at the first offending character. Both ends of the context excerpt are character boundaries.

## Text and binary values

Input validation for textual JSON checks escape syntax while preserving the original bytes. Type inspection, array length and raw array expansion share this policy. None needs the decoded contents of a string. A reader that produces text rejects a zero code point and requires paired surrogates, including inside nested values. The token reader applies one policy throughout each traversal, so an additional level of nesting cannot change which escapes it accepts.

After consuming the opening token of a JSON array or object, the reader is at the beginning of the next element or key, or at the closing token. Each step consumes exactly one complete child with the same range operation as field extraction. Nested delimiters count toward the child's depth. Its span therefore preserves its original number, escapes, string delimiters and internal whitespace. The reader advances to the next sibling without inserting a key into a map. By induction the output retains the order and multiplicity of every top-level member. Object keys are decoded into text.

JSONB input uses the same normalized field sequence and key ordering as the JSONB writer. For each retained member, extraction and expansion share the typed renderer. Consequently equality, ordering, grouping, hashing and index lookup receive the same JSONB carrier as a scalar field access. A JSON null remains a non-NULL value. Text output alone decodes strings and maps JSON null to SQL NULL. Each row carries the reservation for its values into physical projection. A failed conversion or cancellation releases unpublished rows and scratch space. A consumer that stops early releases the unconsumed rows.

## Range variables

The range entry keeps the declared result type of a single function without ordinality. A scalar return denotes the value at the function's single output position, so renaming that position changes neither its type nor its collation. Selecting the range name or using it in a comparison therefore reads the same value as selecting the renamed attribute. An input column of the same name still wins ordinary column lookup. A named composite carries its own descriptor even if it has just one attribute. Ordinality and multiple members instead describe a new record whose positions come from the concatenated output.

The same source descriptor accompanies the scan through qualification and joins. A missing outer-join row contributes SQL NULL before any field access. Thus a JSONB element, including the JSONB null value, remains distinguishable from an absent row. Rebinding a stored view after restore uses the same descriptor and the restored function identity.

## Persistence

The operations have no write effects. A stored view reads the restored source bytes, the selected function identity and the result descriptor. Applying the same expansion to these three inputs after a full or incremental restore gives the same ordered sequence. The restoration tests compare unchanged, updated, added and deleted rows, including duplicate keys, nested spacing, escaped strings, binary nulls and an expression index.
