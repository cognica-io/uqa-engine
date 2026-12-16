//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::RoutineTarget;
use serde::{Deserialize, Serialize};

/// SECURITY LABEL resolves the provider before looking up the target object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityLabelStmt {
    pub provider: Option<String>,
    pub target: CatalogObjectTarget,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CatalogObjectTarget {
    Table(String),
    Column { relation: String, column: String },
    View(String),
    MaterializedView(String),
    ForeignTable(String),
    Sequence(String),
    Type(String),
    Domain(String),
    Function(RoutineTarget),
    Procedure(RoutineTarget),
    Routine(RoutineTarget),
    Aggregate(RoutineTarget),
    Language(String),
    LargeObject(String),
    Schema(String),
    EventTrigger(String),
    Extension(String),
    Publication(String),
    Subscription(String),
    Database(String),
    Tablespace(String),
    Role(String),
    Unsupported,
    Collation(Vec<String>),
    Statistics(Vec<String>),
    ForeignWrapper(String),
    ForeignServer(String),
    TextSearchConfiguration(Vec<String>),
    Cast(super::CastTarget),
    Operator(super::OperatorTarget),
    Transform(super::TransformTarget),
    IndexSupport(super::IndexSupportTarget),
}

impl CatalogObjectTarget {
    /// Shared objects and event trigger definitions are outside the database DDL event scope.
    pub(crate) const fn supports_event_triggers(&self) -> bool {
        !matches!(
            self,
            Self::Database(_) | Self::Tablespace(_) | Self::Role(_) | Self::EventTrigger(_)
        )
    }
}

pub use CatalogObjectTarget as SecurityLabelTarget;

/// A comment belongs to the resolved object address and follows the object through renames.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectComment {
    pub target: CatalogObjectTarget,
    pub description: Option<String>,
}
