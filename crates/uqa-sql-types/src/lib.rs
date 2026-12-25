//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL values and row descriptors shared by embedded and remote engines.

pub mod ast;
mod async_sql_engine;
pub mod catalog;
pub mod error;
pub mod expr;
pub mod lexical;
pub mod params;
pub mod production;
pub mod result;
pub mod schema;

pub use ast::ColumnType;
pub use async_sql_engine::AsyncSQLEngine;
pub use error::SQLError;
pub use params::SQLParam;
pub use result::{ResultRow, SQLResult, SQLResultKind};
pub use schema::{ColumnIdentity, RowSchema};
