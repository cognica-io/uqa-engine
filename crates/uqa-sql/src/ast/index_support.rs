//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Access method names and support signatures as declared in SQL.

use super::{OperatorTarget, RoleSpecification, RoutineTarget, WrittenType};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSupportTarget {
    pub kind: IndexSupportKind,
    pub method: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSupportCommand {
    pub target: IndexSupportTarget,
    pub action: IndexSupportAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexClassDefinition {
    pub input: WrittenType,
    pub family: Option<String>,
    pub is_default: bool,
    pub members: Vec<IndexSupportMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSupportOperator {
    pub signature: OperatorTarget,
    pub strategy: i32,
    pub order_family: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSupportFunction {
    pub signature: RoutineTarget,
    pub number: i32,
    pub types: Vec<WrittenType>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSupportSlot {
    pub kind: IndexMemberKind,
    pub number: i32,
    pub types: Vec<WrittenType>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSupportDrop {
    pub if_exists: bool,
    pub cascade: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexSupportKind {
    Class,
    Family,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexMemberKind {
    Operator,
    Function,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexSupportAction {
    CreateFamily,
    CreateClass(IndexClassDefinition),
    Add(Vec<IndexSupportMember>),
    Remove(Vec<IndexSupportSlot>),
    Rename(String),
    SetSchema(String),
    OwnerTo(RoleSpecification),
    Drop(IndexSupportDrop),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexSupportMember {
    Operator(IndexSupportOperator),
    Function(IndexSupportFunction),
    Storage(WrittenType),
}

impl IndexSupportCommand {
    #[must_use]
    pub fn command_tag(&self) -> super::CommandTag {
        use super::CommandTag as Tag;
        use IndexSupportAction as A;
        use IndexSupportKind as K;
        match (&self.action, self.target.kind) {
            (A::CreateClass(_), _) => Tag::CreateOperatorClass,
            (A::CreateFamily, _) => Tag::CreateOperatorFamily,
            (A::Drop(_), K::Class) => Tag::DropOperatorClass,
            (A::Drop(_), K::Family) => Tag::DropOperatorFamily,
            (_, K::Class) => Tag::AlterOperatorClass,
            (_, K::Family) => Tag::AlterOperatorFamily,
        }
    }
}
