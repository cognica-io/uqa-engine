//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower transform DDL while preserving exact support-function signatures for catalog binding.

use super::{
    extract_string,
    routines::{compile_object_with_args, compile_transform_type},
    NodeEnum, Result, SQLError,
};
use crate::ast::{CreateTransform, DropTransform, TransformTarget};
use pg_query::protobuf::{CreateTransformStmt, DropBehavior, DropStmt};

pub(super) fn create(statement: &CreateTransformStmt) -> Result<CreateTransform> {
    let ty = statement
        .type_name
        .as_ref()
        .ok_or_else(|| SQLError::Internal("CREATE TRANSFORM has no type".into()))?;
    let routine = |arg| compile_object_with_args(arg, "CREATE TRANSFORM");
    Ok(CreateTransform {
        target: TransformTarget {
            data_type: compile_transform_type(ty)?,
            language: statement.lang.clone(),
        },
        replace: statement.replace,
        from_sql: statement.fromsql.as_ref().map(routine).transpose()?,
        to_sql: statement.tosql.as_ref().map(routine).transpose()?,
    })
}

pub(super) fn drop_target(statement: &DropStmt) -> Result<DropTransform> {
    let malformed = || SQLError::Internal("DROP TRANSFORM requires a type and a language".into());
    let [object] = statement.objects.as_slice() else {
        return Err(malformed());
    };
    let Some(NodeEnum::List(target)) = object.node.as_ref() else {
        return Err(malformed());
    };
    let [ty, language] = target.items.as_slice() else {
        return Err(malformed());
    };
    let Some(NodeEnum::TypeName(ty)) = ty.node.as_ref() else {
        return Err(malformed());
    };
    Ok(DropTransform {
        target: TransformTarget {
            data_type: compile_transform_type(ty)?,
            language: extract_string(language)?,
        },
        if_exists: statement.missing_ok,
        cascade: statement.behavior() == DropBehavior::DropCascade,
    })
}
