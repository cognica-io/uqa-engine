//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed SQL declarations of operators and references to their signatures.

use super::WrittenType;
use serde::{Deserialize, Serialize};

/// The symbol is an operator token. A schema identifier, if written, is a separate component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorName {
    pub schema: Option<String>,
    pub symbol: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorTarget {
    pub name: OperatorName,
    pub left: Option<WrittenType>,
    pub right: Option<WrittenType>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateOperator {
    pub target: OperatorTarget,
    pub function: Option<String>,
    pub commutator: Option<OperatorName>,
    pub negator: Option<OperatorName>,
    pub restriction: Option<String>,
    pub join: Option<String>,
    pub hashes: bool,
    pub merges: bool,
    pub unrecognized: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlterOperator {
    pub target: OperatorTarget,
    pub action: AlterOperatorAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlterOperatorAction {
    SetSchema(String),
    OwnerTo(super::RoleSpecification),
    Set(Vec<OperatorAttribute>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperatorAttribute {
    Commutator(OperatorName),
    Negator(OperatorName),
    Restriction(Option<String>),
    Join(Option<String>),
    Hashes(bool),
    Merges(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropOperator {
    pub operators: Vec<OperatorTarget>,
    pub if_exists: bool,
    pub cascade: bool,
}
