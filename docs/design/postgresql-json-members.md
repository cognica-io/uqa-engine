# JSON member expansion

## Selection and shape

A call has one input, one selected procedure and a result descriptor. The catalog supplies the input type, output columns, strictness and operation for each procedure. This selection distinguishes an identically named user function and preserves its schema binding. Calls in a select list, a lateral source or a stored view use the selected procedure. A SQL NULL input returns no rows for a set and SQL NULL for an inspection. Conversion to the declared type precedes container checks. Thus invalid syntax fails at input and a valid scalar or mismatched container fails at the operation that requires a different shape.

## Input errors

The reader saves the byte offset, line and column at each token boundary after skipping whitespace. A failed partial read retains the same start as a complete token. The diagnostic can therefore show the token and its original line, including indentation and multibyte characters. If a separator is missing, the structural reader rejects the following token before reading it. The same lexer then reads just that token for the diagnostic. Cancellation and memory errors remain distinct from invalid syntax. The context excerpt starts and ends at character boundaries.

## Text and binary values

After consuming the opening token of a JSON array or object, the reader is at the beginning of the next element or key, or at the closing token. Each step consumes exactly one complete child with the same range operation as field extraction. Nested delimiters count toward the child's depth. Its span therefore preserves its original number, escapes, string delimiters and internal whitespace. The reader advances to the next sibling without inserting a key into a map. By induction the output retains the order and multiplicity of every top-level member. Object keys are decoded into text.

JSONB input uses the same normalized field sequence and key ordering as the JSONB writer. For each retained member, extraction and expansion share the typed renderer. Consequently equality, ordering, grouping, hashing and index lookup receive the same JSONB carrier as a scalar field access. A JSON null remains a non-NULL value. Text output alone decodes strings and maps JSON null to SQL NULL. Each row carries the reservation for its values into physical projection. A failed conversion or cancellation releases unpublished rows and scratch space. A consumer that stops early releases the unconsumed rows.

## Persistence

The operations have no write effects. A stored view reads the restored source bytes, the selected function identity and the result descriptor. Applying the same expansion to these three inputs after a full or incremental restore gives the same ordered sequence. The restoration tests compare unchanged, updated, added and deleted rows, including duplicate keys, nested spacing, escaped strings, binary nulls and an expression index.
