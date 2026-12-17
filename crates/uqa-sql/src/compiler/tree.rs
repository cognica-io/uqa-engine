//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Statement-body AST lowering helpers for the SQL compiler.

use pg_query::protobuf::Node;
use pg_query::NodeEnum;
use uqa_core::Value;

use crate::ast::{
    BinaryOp, ColumnDef, CreateIndex, CreateTable, Expr, FromClause, InsertStmt, JoinKind, OrderBy,
    Projection, SelectStmt, SetOp, SetOpKind, TableKeyConstraint, TableKeyConstraintKind,
    WindowReference, WindowReferenceKind, WindowSpec, CTE,
};
use crate::error::{Result, SQLError};

use super::types::{
    compile_foreign_key_action, compile_foreign_key_match, compile_type_name, serial_column_type,
    validate_foreign_key_set_columns,
};
use super::{
    compile_qualified_name, compile_returning_clause, range_var_alias, range_var_name,
    render_relation_component,
};

pub(super) fn extract_string(node: &Node) -> Result<String> {
    let Some(inner) = node.node.as_ref() else {
        return Err(SQLError::Internal("missing string node".into()));
    };
    match inner {
        NodeEnum::String(s) => Ok(s.sval.clone()),
        _ => Err(SQLError::Internal(format!(
            "expected String node, got {inner:?}"
        ))),
    }
}

pub(super) fn extract_strings(nodes: &[Node]) -> Result<Vec<String>> {
    nodes.iter().map(extract_string).collect()
}

/// Interpret a scalar `DefElem` while preserving the distinction between a number and a quoted word.
pub(super) fn definition_value(
    element: &pg_query::protobuf::DefElem,
) -> Result<Option<crate::ast::DefinitionOptionValue>> {
    use crate::ast::DefinitionOptionValue as V;

    let value = match element.arg.as_deref().and_then(|node| node.node.as_ref()) {
        None => return Ok(None),
        Some(NodeEnum::Boolean(value)) => V::Boolean(value.boolval),
        Some(NodeEnum::Integer(value)) => V::Integer(value.ival),
        Some(NodeEnum::Float(value)) => V::Float(value.fval.clone()),
        Some(NodeEnum::String(value)) => V::String(value.sval.clone()),
        Some(NodeEnum::TypeName(name)) => V::String(super::routines::written_type_name(name)?),
        Some(NodeEnum::List(list)) => V::String(extract_strings(&list.items)?.join(".")),
        Some(NodeEnum::AStar(_)) => V::String("*".into()),
        other => {
            return Err(SQLError::TypeMismatch(format!(
                "option `{}` expects a scalar value, got {other:?}",
                element.defname
            )))
        }
    };
    Ok(Some(value))
}

pub(super) fn set_definition_option<T>(
    slot: &mut Option<T>,
    parse: impl FnOnce() -> Result<T>,
) -> Result<()> {
    if slot.is_some() {
        return Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: "conflicting or redundant options".into(),
        });
    }
    *slot = Some(parse()?);
    Ok(())
}

pub(super) fn definition_option(
    element: &pg_query::protobuf::DefElem,
) -> Result<crate::ast::DefinitionOption> {
    Ok(crate::ast::DefinitionOption {
        name: element.defname.clone(),
        value: definition_value(element)?,
    })
}

/// The separate identifiers of a namespaced object in a parsed DDL target.
pub(super) fn name_list_node(node: &Node) -> Result<Vec<String>> {
    match node.node.as_ref() {
        Some(NodeEnum::List(list)) => extract_strings(&list.items),
        _ => Err(SQLError::Internal("catalog object has no name".into())),
    }
}

pub(super) fn option_object_name(option: &pg_query::protobuf::DefElem) -> Result<Option<String>> {
    Ok(option_name_parts(option)?.map(|parts| {
        parts
            .iter()
            .map(|part| render_relation_component(part))
            .collect::<Vec<_>>()
            .join(".")
    }))
}

/// Object-valued options can carry a type name, an identifier list or one quoted string.
pub(super) fn option_name_parts(
    option: &pg_query::protobuf::DefElem,
) -> Result<Option<Vec<String>>> {
    match option.arg.as_deref().and_then(|node| node.node.as_ref()) {
        Some(NodeEnum::TypeName(name)) => extract_strings(&name.names).map(Some),
        Some(NodeEnum::String(name)) => Ok(Some(vec![name.sval.clone()])),
        Some(NodeEnum::List(list)) => extract_strings(&list.items).map(Some),
        _ => Ok(None),
    }
}

/// A large object address uses a numeric literal. The parser retains values above `i32::MAX` in its `Float` node.
pub(super) fn large_object_literal(node: &Node, command: &str) -> Result<String> {
    match node.node.as_ref() {
        Some(NodeEnum::Integer(value)) => Ok(value.ival.to_string()),
        Some(NodeEnum::Float(value)) => Ok(value.fval.clone()),
        _ => Err(SQLError::Internal(format!(
            "malformed {command} large object target"
        ))),
    }
}

// -------------------------------------------------------------------------
// CREATE TABLE
// -------------------------------------------------------------------------

mod column_declaration;
mod ddl;
mod expression_atoms;
mod expression_core;
mod expression_operators;
pub(crate) use expression_operators::OperatorLowering;
mod from;
mod insert;
mod locking;
mod select;
mod window;

pub(in crate::compiler) use column_declaration::compile_column_declaration;
pub(in crate::compiler) use ddl::*;
pub(in crate::compiler) use expression_atoms::*;
pub(in crate::compiler) use expression_core::*;
pub(in crate::compiler) use expression_operators::*;
pub(in crate::compiler) use from::*;
pub(in crate::compiler) use insert::*;
pub(in crate::compiler) use select::*;
pub(in crate::compiler) use window::*;

#[cfg(test)]
mod malformed_tree_tests;
