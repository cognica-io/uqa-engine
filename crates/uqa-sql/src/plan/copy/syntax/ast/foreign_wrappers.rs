//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::CreateForeignWrapper {
    name,
    functions,
    options
});

syntax_enum!(observe crate::ast::ForeignWrapperFunctionOption {
    Handler(value0),
    Validator(value0)
});
