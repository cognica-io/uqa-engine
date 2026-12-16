//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::routine_attributes::{
    RoutineAttributeClause, RoutineAttributeClauses, RoutineBodyError, RoutineTransformType,
};
use crate::ast::{
    CastContext, CastImplementation, CastTarget, CreateCast, CreateTransform, DropCast,
    DropTransform, TransformTarget,
};

stored_enum!(RoutineAttributeClause {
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
    Parallel,
});

stored_struct!(RoutineAttributeClauses {
    clauses: defaulted,
    invalid_parallel: defaulted,
    transform_types: defaulted,
    body_error: defaulted,
});

stored_enum!(RoutineBodyError {
    Missing,
    Duplicate,
    ExtraAsItems,
});

stored_struct!(RoutineTransformType {
    type_name: required,
    written: required,
});

stored_struct!(CastTarget {
    source: required,
    target: required
});
stored_enum!(CastImplementation { Binary, InputOutput, Function(value) });
stored_enum!(CastContext {
    Explicit,
    Assignment,
    Implicit
});
stored_struct!(CreateCast {
    types: required,
    implementation: required,
    context: required
});
stored_struct!(DropCast {
    types: required,
    if_exists: required,
    cascade: required
});

use crate::ast::{
    AlterOperator, AlterOperatorAction, CreateOperator, DropOperator, OperatorAttribute,
    OperatorName, OperatorTarget,
};
stored_struct!(OperatorName {
    schema: required,
    symbol: required
});
stored_struct!(OperatorTarget {
    name: required,
    left: required,
    right: required
});
stored_struct!(CreateOperator {
    target: required,
    function: required,
    commutator: required,
    negator: required,
    restriction: required,
    join: required,
    hashes: required,
    merges: required,
    unrecognized: required
});
stored_struct!(AlterOperator {
    target: required,
    action: required
});
stored_enum!(AlterOperatorAction { SetSchema(value), OwnerTo(value), Set(value), });
stored_enum!(OperatorAttribute { Commutator(value), Negator(value), Restriction(value), Join(value), Hashes(value), Merges(value), });
stored_struct!(DropOperator {
    operators: required,
    if_exists: required,
    cascade: required
});
stored_struct!(TransformTarget {
    data_type: required,
    language: required,
});

stored_struct!(CreateTransform {
    target: required,
    replace: required,
    from_sql: optional,
    to_sql: optional,
});

stored_struct!(DropTransform {
    target: required,
    if_exists: required,
    cascade: required,
});
