//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain column declarations and type references until their turn in statement analysis.

use super::{
    compile_column_type, compile_pg_type_reference, extract_string, parse_regtype_name_with_control,
};
use crate::{ColumnType, SQLError};
use pg_query::{
    protobuf::{LimitOption, Node, ResTarget, SelectStmt, SetOperation, TypeName},
    NodeEnum,
};
use uqa_core::memory::ProductionControl;

type TypeCompiler = fn(&TypeName, &str) -> Result<ColumnType, SQLError>;

pub(in crate::compiler) fn preserve_column_type(
    ty: &TypeName,
    column: &str,
) -> Result<ColumnType, SQLError> {
    preserve_type(ty, column, compile_column_type)
}

pub(in crate::compiler) fn preserve_type_reference(
    ty: &TypeName,
    column: &str,
) -> Result<ColumnType, SQLError> {
    preserve_type(ty, column, compile_pg_type_reference)
}

/// Keep a resolved type, including its modifiers, when it can be lowered directly. Otherwise retain the parser syntax so declaration analysis reports the error in column order, after earlier catalog lookups and clause checks.
fn preserve_type(
    ty: &TypeName,
    column: &str,
    compile: TypeCompiler,
) -> Result<ColumnType, SQLError> {
    if let Ok(compiled) = compile(ty, column) {
        return Ok(compiled);
    }
    let names = ty
        .names
        .iter()
        .map(extract_string)
        .collect::<Result<Vec<_>, _>>()?;
    let mut declaration = super::named_type_sql(&names, ty)?;
    declaration.push_str(&"[]".repeat(ty.array_bounds.len()));
    Ok(ColumnType::Named(declaration))
}

pub(super) fn modifier_sql(modifier: &Node) -> Result<String, SQLError> {
    if let Some(NodeEnum::AConst(value)) = &modifier.node {
        if let Some(pg_query::protobuf::a_const::Val::Ival(number)) = &value.val {
            return Ok(number.ival.to_string());
        }
    }
    let statement = NodeEnum::SelectStmt(Box::new(SelectStmt {
        target_list: vec![Node {
            node: Some(NodeEnum::ResTarget(Box::new(ResTarget {
                val: Some(Box::new(modifier.clone())),
                ..ResTarget::default()
            }))),
        }],
        op: SetOperation::SetopNone as i32,
        limit_option: LimitOption::Default as i32,
        ..SelectStmt::default()
    }));
    let sql = statement.deparse()?;
    sql.strip_prefix("SELECT ")
        .map(str::to_owned)
        .ok_or_else(|| {
            SQLError::Internal("type modifier did not deparse as a SELECT target".into())
        })
}

/// Replay a new column declaration, including its SERIAL expansion.
pub(crate) fn compile_retained_type_declaration(name: &str) -> Result<ColumnType, SQLError> {
    compile_retained_type(
        name,
        compile_column_type,
        &ProductionControl::uncontrolled(),
    )
}

pub(crate) fn compile_retained_type_reference(name: &str) -> Result<ColumnType, SQLError> {
    compile_retained_type(
        name,
        compile_pg_type_reference,
        &ProductionControl::uncontrolled(),
    )
}

/// Resolve expression type spellings with the SQL compiler's modifier grammar.
pub trait ExpressionTypeName: Sized {
    fn from_expression_type_name_with_control(
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, SQLError>;
}

impl ExpressionTypeName for ColumnType {
    fn from_expression_type_name_with_control(
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, SQLError> {
        Self::from_expression_type_name_with(
            |name, control| compile_retained_type(name, super::compile_type_element, control),
            name,
            control,
        )
    }
}

fn compile_retained_type(
    name: &str,
    compile: TypeCompiler,
    control: &ProductionControl<'_>,
) -> Result<ColumnType, SQLError> {
    let Some(projected) = parse_regtype_name_with_control(name, control)? else {
        return Err(SQLError::TypeMismatch(format!(
            "invalid type declaration `{name}`"
        )));
    };
    // An unqualified scalar identifier is complete in the type-name projection.
    // Keyword types can carry implicit modifiers, and the grammar qualifies them.
    if projected.names.len() == 1
        && !projected.has_type_modifiers
        && projected.array_dimensions == 0
    {
        let (mut projected, _names) = projected.into_parts();
        let _node = control.reserve(size_of::<Node>())?;
        let identifier = pg_query::protobuf::String {
            sval: projected.names.remove(0),
        };
        let ty = TypeName {
            names: vec![Node {
                node: Some(NodeEnum::String(identifier)),
            }],
            ..TypeName::default()
        };
        return compile(&ty, name);
    }
    drop(projected);
    let source = control.format(format_args!("SELECT NULL::{name}"))?;
    let parsed = crate::parser::parse(&source)?;
    control.check()?;
    let ty = parsed
        .protobuf
        .stmts
        .first()
        .and_then(|statement| statement.stmt.as_ref())
        .and_then(|node| match node.node.as_ref()? {
            NodeEnum::SelectStmt(select) => select.target_list.first(),
            _ => None,
        })
        .and_then(|node| match node.node.as_ref()? {
            NodeEnum::ResTarget(target) => target.val.as_ref(),
            _ => None,
        })
        .and_then(|node| match node.node.as_ref()? {
            NodeEnum::TypeCast(cast) => cast.type_name.as_ref(),
            _ => None,
        })
        .ok_or_else(|| SQLError::Internal("type declaration lost its parser type name".into()))?;
    compile(ty, name)
}

#[cfg(test)]
mod tests;
