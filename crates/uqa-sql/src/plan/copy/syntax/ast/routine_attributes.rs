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

syntax_struct!(observe crate::ast::CastTarget { source, target });
syntax_enum!(observe crate::ast::CastImplementation { Binary, InputOutput, Function(value0) });
syntax_enum!(observe crate::ast::CastContext { Explicit, Assignment, Implicit });
syntax_struct!(observe crate::ast::CreateCast { types, implementation, context });
syntax_struct!(observe crate::ast::DropCast { types, if_exists, cascade });

syntax_struct!(observe crate::ast::OperatorName { schema, symbol });
syntax_struct!(observe crate::ast::OperatorTarget { name, left, right });
syntax_struct!(observe crate::ast::CreateOperator {
    target, function, commutator, negator, restriction, join, hashes, merges, unrecognized
});
syntax_struct!(observe crate::ast::AlterOperator {target, action});
syntax_enum!(observe crate::ast::AlterOperatorAction { SetSchema(value0), OwnerTo(value0), Set(value0) });
syntax_enum!(observe crate::ast::OperatorAttribute { Commutator(value0), Negator(value0), Restriction(value0), Join(value0), Hashes(value0), Merges(value0) });
syntax_struct!(observe crate::ast::DropOperator { operators, if_exists, cascade });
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
syntax_struct!(observe crate::ast::IndexSupportTarget { kind, method, name });
syntax_struct!(observe crate::ast::IndexSupportCommand { target, action });
syntax_struct!(observe crate::ast::IndexClassDefinition { input, family, is_default, members });
syntax_struct!(observe crate::ast::IndexSupportOperator { signature, strategy, order_family });
syntax_struct!(observe crate::ast::IndexSupportFunction { signature, number, types });
syntax_struct!(observe crate::ast::IndexSupportSlot { kind, number, types });
syntax_struct!(observe crate::ast::IndexSupportDrop { if_exists, cascade });
syntax_enum!(observe crate::ast::IndexSupportKind { Class, Family });
syntax_enum!(observe crate::ast::IndexMemberKind { Operator, Function });
syntax_enum!(observe crate::ast::IndexSupportAction { CreateFamily, CreateClass(value0), Add(value0), Remove(value0), Rename(value0), SetSchema(value0), OwnerTo(value0), Drop(value0) });
syntax_enum!(observe crate::ast::IndexSupportMember { Operator(value0), Function(value0), Storage(value0) });
