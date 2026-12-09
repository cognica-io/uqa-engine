//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::DeferredSQLError {
    sqlstate,
    message,
    detail,
    hint
});

syntax_struct!(observe crate::ast::IdentitySequenceDeclaration {
    name,
    persistence,
    sequence,
    error
});

syntax_struct!(observe crate::ast::IdentitySequenceName { schema, name });
