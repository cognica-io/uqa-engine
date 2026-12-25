//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL syntax, shared plan and scalar models, static schema and type binding, catalog definitions, routine signatures, value expressions, and the FTS query language. The parser uses the imported `PostgreSQL` grammar through `libpg_query`; analysis has no engine or physical execution dependency.

#![allow(
    clippy::useless_format,
    clippy::manual_let_else,
    clippy::match_wildcard_for_single_variants,
    clippy::items_after_statements,
    clippy::needless_pass_by_value,
    clippy::unnecessary_wraps,
    clippy::match_same_arms,
    clippy::unnested_or_patterns,
    clippy::unnecessary_join,
    clippy::unnecessary_map_or,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::redundant_closure_for_method_calls,
    clippy::map_unwrap_or,
    clippy::manual_string_new,
    clippy::option_if_let_else,
    clippy::cast_lossless,
    clippy::format_collect
)]

pub mod ast;
pub mod binding;
pub mod catalog;
pub mod compiler;
pub use compiler::ExpressionTypeName;
mod construction;
pub mod copy;
pub use uqa_sql_types::error;
pub mod explain;
pub mod expr;
pub mod fts_query;
pub mod ir;
use uqa_sql_types::lexical;
pub mod notice;
pub mod params;
pub mod parser;
pub mod plan;
pub mod plpgsql;
pub mod postgres_sort;
use uqa_sql_types::production;
pub mod registry;
pub mod render;
pub mod result;
pub mod routines;
pub mod schema;
pub mod semantics;
mod sql_batch_error;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;
pub mod tsvector;
pub mod type_resolution;
pub mod xml;

pub use ast::{ColumnType, Statement};
pub use compiler::{
    compile, parse_regobject_name, parse_regobject_name_with_control,
    parse_regoperator_signature_with_control, parse_regprocedure_name,
    parse_regprocedure_name_with_control, parse_regprocedure_signature_with_control,
    parse_regtype_name, parse_regtype_name_from_input, parse_regtype_name_with_control,
    parse_statements, plan_only_for_test, resolve_deferred_create_foreign_table,
    resolve_deferred_create_table, ParsedRegprocedureName, ParsedRegtypeName, ParsedStatement,
    RegprocedureArgument,
};
pub use error::SQLError;
pub use fts_query::{parse_query_string as parse_fts_query_string, tokenize as fts_tokenize};
pub use fts_query::{FTSNode, FTSParser, FTSToken, FTSTokenType};
pub use notice::{NoticeLevel, SQLNotice};
pub use params::SQLParam;
pub use result::{ResultRow, SQLResult, SQLResultKind};
pub use sql_batch_error::SQLBatchError;
pub use uqa_sql_types::AsyncSQLEngine;

pub use ir::{
    scalar_call_argument, scalar_call_arguments, ScalarExpr, ScalarFrameBound, ScalarOrder,
    ScalarWindowFrame, ScalarWindowSpec, SubqueryId,
};
pub use schema::{ColumnIdentity, RowSchema, SetColumnCollation};

pub use type_resolution::*;
pub use uqa_core::RelationIdentity;

pub mod assignment;

pub mod maintenance;

pub mod retrieval;

pub mod prepared;
