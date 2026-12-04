//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! View definition publication within the active catalog transaction.
pub mod context;
mod materialized;
mod publication;
mod registration;
pub use materialized::{
    explain_existing_target, refresh_materialized_view, register_materialized_view_plan,
};
pub use registration::{register_view, register_view_plan};
use uqa_sql::plan::QueryPlan;

pub struct ViewRegistration<'a> {
    pub name: &'a str,
    pub column_names: &'a [String],
    pub plan: QueryPlan,
    pub or_replace: bool,
    pub persistence: uqa_sql::ast::RelationPersistence,
    pub options: &'a [(String, String)],
    pub params: &'a [uqa_sql::SQLParam],
}

pub struct MaterializedViewRegistration<'a> {
    pub name: &'a str,
    pub placement: &'a uqa_sql::ast::RelationPlacement,
    pub column_names: &'a [String],
    pub plan: QueryPlan,
    /// EXPLAIN's selected executable; the unoptimized definition remains the stored view body.
    pub explained: Option<crate::query::measurement::ExplainedQuery<'a>>,
    pub if_not_exists: bool,
    pub with_no_data: bool,
    pub options: &'a [(String, String)],
    pub params: &'a [uqa_sql::SQLParam],
}
