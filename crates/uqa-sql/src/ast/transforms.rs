//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Written type, language and support-function identities of a transform declaration.

use super::{RoutineTarget, RoutineTransformType};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransformTarget {
    pub data_type: RoutineTransformType,
    pub language: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTransform {
    pub target: TransformTarget,
    pub replace: bool,
    pub from_sql: Option<RoutineTarget>,
    pub to_sql: Option<RoutineTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropTransform {
    pub target: TransformTarget,
    pub if_exists: bool,
    pub cascade: bool,
}
