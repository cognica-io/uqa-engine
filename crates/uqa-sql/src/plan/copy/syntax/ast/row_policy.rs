//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::RowPolicyStmt {
    table,
    name,
    action
});
syntax_struct!(observe crate::ast::RowPolicyClauses {
    roles,
    using,
    with_check
});
syntax_enum!(observe crate::ast::RowPolicyAction {
    Create { command, permissive, clauses }, Alter(value), Rename(value), Drop { if_exists, cascade }
});

syntax_enum!(crate::catalog::row_security::PolicyRoles { Public, Roles(value) });
syntax_struct!(crate::catalog::row_security::PolicyRange {
    name,
    relation_oid,
    columns
});
syntax_struct!(crate::catalog::dependencies::ObjectAddress {
    class_id,
    object_id,
    sub_id
});
syntax_struct!(crate::catalog::row_security::StoredPolicyPredicate {
    expression,
    catalog_node,
    owner,
    sources,
    dependencies
});
syntax_struct!(crate::catalog::row_security::StoredRowPolicy {
    oid,
    name,
    command,
    permissive,
    roles,
    using,
    with_check
});
syntax_struct!(crate::catalog::row_security::TableRowSecurity {
    enabled,
    forced,
    policies
});
