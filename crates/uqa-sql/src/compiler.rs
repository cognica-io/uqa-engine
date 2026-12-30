//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lift a `PostgreSQL` parse tree into the internal [`Statement`] AST.
//!
//! The facade exposes compilation while statement-family modules own
//! validation and lowering. Tree-shaped SELECT/DDL/expression lowering remains
//! in the private `tree` module, and `PostgreSQL` type interpretation remains
//! in the private `types` module.

use crate::ast::{
    AlterTableAction, AlterTableStmt, AlterViewAction, AlterViewKind, AlterViewStmt, DeleteStmt,
    DropKind, DropStmt, Expr, Statement, TableKeyConstraint, TableKeyConstraintKind,
    TransactionStmt, UpdateStmt,
};
use crate::error::{Result, SQLError};
use pg_query::protobuf::{Node, RangeVar};
use pg_query::NodeEnum;

mod administrative;
mod casts;
mod collations;
mod composites;
mod cursors;
mod dispatch;
mod dml;
mod domains;
mod drop_alter;
mod enums;
mod event_triggers;
mod events;
mod extensions;
mod foreign_servers;
mod foreign_tables;
mod foreign_wrappers;
mod hierarchy;
mod index_support;
mod locking;
mod merge;
mod names;
mod operator_declarations;
mod publications;
mod ranges;
mod relations;
mod returning;
mod routines;
mod row_policy;
mod schema_moves;
mod security_labels;
mod sequences;
mod source;
pub(crate) use source::expression_position;
mod statistics;
mod subscriptions;
mod text_search;
mod transforms;
mod tree;
pub(crate) use tree::OperatorLowering;
mod type_lifecycle;
mod types;
pub use types::ExpressionTypeName;

pub use dispatch::{
    compile, parse_statements, parse_statements_with_control, plan_only_for_test,
    resolve_deferred_create_table, ParsedStatement,
};
pub use foreign_tables::resolve_deferred_create_foreign_table;
pub(crate) use types::compile_retained_type_declaration;
pub use types::parse_regobject_name_with_control;
pub(crate) use types::{compile_retained_type_reference, fixed_type_name_with_control};
pub use types::{
    parse_regobject_name, parse_regoperator_signature_with_control, parse_regprocedure_name,
    parse_regprocedure_name_with_control, parse_regprocedure_signature_with_control,
    parse_regtype_name, parse_regtype_name_from_input, parse_regtype_name_with_control,
    ParsedRegprocedureName, ParsedRegtypeName, RegprocedureArgument,
};

pub(crate) fn compile_pg_expression(node: &Node) -> Result<Expr> {
    compile_expr(node)
}

pub(crate) fn compile_pg_projections(nodes: &[Node]) -> Result<Vec<crate::ast::Projection>> {
    compile_projections(nodes)
}

pub(crate) fn compile_pg_select(
    select: &pg_query::protobuf::SelectStmt,
) -> Result<crate::ast::SelectStmt> {
    compile_select(select)
}

pub(in crate::compiler) use hierarchy::compile_table_hierarchy;
pub(crate) use names::{check_relation_database, local_relation_name, render_relation_component};
pub(super) use names::{
    compile_on_commit, compile_qualified_name, range_var_alias, range_var_name,
    relation_persistence, validate_create_table_envelope,
};

fn declaration_tokens(sql: &str) -> Result<Vec<pg_query::protobuf::Token>> {
    use pg_query::protobuf::Token;
    let scanned = crate::parser::scan(sql)?;
    Ok(scanned
        .tokens
        .iter()
        .map(|token| token.token())
        .filter(|token| !matches!(token, Token::SqlComment | Token::CComment))
        .collect())
}
pub(in crate::compiler) use returning::compile_returning_clause;

use tree::{
    compile_create_index, compile_create_table, compile_expr, compile_from_node, compile_insert,
    compile_projections, compile_select, compile_values_lists, compile_with_clause, extract_string,
    extract_strings,
};

#[cfg(test)]
mod tests;
