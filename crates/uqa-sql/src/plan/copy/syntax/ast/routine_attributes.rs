//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_enum!(observe crate::ast::RoutineAttributeClause {
    As,
    Language,
    Transform,
    Window,
    Volatility,
    Strict,
    Security,
    Leakproof,
    Set,
    Cost,
    Rows,
    Support,
    Parallel
});

syntax_struct!(observe crate::ast::RoutineAttributeClauses {
    clauses,
    invalid_parallel,
    transform_types,
    body_error
});

syntax_enum!(observe crate::ast::RoutineBodyError {
    Missing,
    Duplicate,
    ExtraAsItems
});

syntax_struct!(observe crate::ast::RoutineTransformType { type_name, written });

syntax_struct!(observe crate::ast::TransformTarget {
    data_type,
    language
});
syntax_struct!(observe crate::ast::CreateTransform {
    target,
    replace,
    from_sql,
    to_sql
});
syntax_struct!(observe crate::ast::DropTransform {
    target,
    if_exists,
    cascade
});
