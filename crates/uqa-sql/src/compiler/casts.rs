//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve the spelling and identity of both types and the optional procedure signature.

use super::{
    routines::{compile_object_with_args, compile_written_type},
    NodeEnum, Result, SQLError,
};
use crate::ast::{CastContext, CastImplementation, CastTarget, CreateCast, DropCast};
use pg_query::protobuf::{CoercionContext, CreateCastStmt, DropBehavior, DropStmt, Node, TypeName};

fn types(source: &TypeName, target: &TypeName) -> Result<CastTarget> {
    Ok(CastTarget {
        source: compile_written_type(source)?,
        target: compile_written_type(target)?,
    })
}

pub(super) fn create(statement: &CreateCastStmt) -> Result<CreateCast> {
    let (Some(source), Some(target)) = (&statement.sourcetype, &statement.targettype) else {
        return Err(missing_types());
    };
    let context = match statement.context() {
        CoercionContext::CoercionExplicit => CastContext::Explicit,
        CoercionContext::CoercionAssignment => CastContext::Assignment,
        CoercionContext::CoercionImplicit => CastContext::Implicit,
        _ => return Err(SQLError::Internal("invalid cast context".into())),
    };
    let implementation = match (&statement.func, statement.inout) {
        (Some(function), false) => {
            CastImplementation::Function(compile_object_with_args(function, "CREATE CAST")?)
        }
        (None, true) => CastImplementation::InputOutput,
        (None, false) => CastImplementation::Binary,
        (Some(_), true) => return Err(SQLError::Internal("conflicting cast methods".into())),
    };
    Ok(CreateCast {
        types: types(source, target)?,
        context,
        implementation,
    })
}

pub(super) fn drop_target(statement: &DropStmt) -> Result<DropCast> {
    let [object] = statement.objects.as_slice() else {
        return Err(missing_types());
    };
    Ok(DropCast {
        types: cast_target(object)?,
        if_exists: statement.missing_ok,
        cascade: statement.behavior() == DropBehavior::DropCascade,
    })
}

pub(super) fn cast_target(object: &Node) -> Result<CastTarget> {
    let Some(NodeEnum::List(pair)) = object.node.as_ref() else {
        return Err(missing_types());
    };
    let [source, target] = pair.items.as_slice() else {
        return Err(missing_types());
    };
    let (Some(NodeEnum::TypeName(source)), Some(NodeEnum::TypeName(target))) =
        (source.node.as_ref(), target.node.as_ref())
    else {
        return Err(missing_types());
    };
    types(source, target)
}

fn missing_types() -> SQLError {
    SQLError::Internal("cast requires source and target types".into())
}
