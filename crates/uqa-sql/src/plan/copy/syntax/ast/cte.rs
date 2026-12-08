//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

native_struct!(observe crate::ast::CTE {
    name,
    columns,
    recursive,
    materialization,
    search,
    cycle,
    body
});

native_enum!(observe recursive, crate::ast::CTEBody {
    Query(value0),
    Insert(value0),
    Update(value0),
    Delete(value0),
    Merge(value0)
});

native_struct!(observe crate::ast::CTECycleClause {
    columns,
    mark_column,
    mark_value,
    mark_default,
    path_column
});

syntax_enum!(observe crate::ast::CTEMaterialization {
    Default,
    Materialized,
    NotMaterialized
});

native_struct!(observe crate::ast::CTESearchClause {
    columns,
    breadth_first,
    sequence_column
});
