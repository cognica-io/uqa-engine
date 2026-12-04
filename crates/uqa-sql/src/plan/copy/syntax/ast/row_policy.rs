//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(crate::ast::RowPolicyStmt {
    table,
    name,
    action
});
syntax_struct!(crate::ast::RowPolicyClauses {
    roles,
    using,
    with_check
});
syntax_enum!(crate::ast::RowPolicyAction {
    Create { command, permissive, clauses }, Alter(value), Rename(value), Drop { if_exists, cascade }
});
