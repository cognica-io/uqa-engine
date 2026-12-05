//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(crate::ast::RowPolicyClauses {
    roles,
    using,
    with_check
});

syntax_enum!(crate::catalog::row_security::PolicyRoles { Public, Roles(value) });
syntax_struct!(crate::catalog::row_security::PolicyRange {
    name,
    relation_oid,
    columns
});
syntax_struct!(crate::catalog::row_security::StoredPolicyPredicate {
    expression,
    catalog_node,
    owner,
    sources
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
