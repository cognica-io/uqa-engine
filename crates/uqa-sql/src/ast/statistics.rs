//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Extended statistics preserve column and expression declarations until the table is locked.

use super::{CommandTag, IndexKey, RoleSpecification};
use serde::{Deserialize, Serialize};

/// The selectable multivariate kinds, in catalog order. Expressions also collect their own univariate statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatisticsKind {
    NDistinct,
    Dependencies,
    MCV,
}

impl StatisticsKind {
    pub const ALL: [Self; 3] = [Self::NDistinct, Self::Dependencies, Self::MCV];

    pub const fn name(self) -> &'static str {
        match self {
            Self::NDistinct => "ndistinct",
            Self::Dependencies => "dependencies",
            Self::MCV => "mcv",
        }
    }

    pub const fn code(self) -> char {
        match self {
            Self::NDistinct => 'd',
            Self::Dependencies => 'f',
            Self::MCV => 'm',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatisticsSelection {
    Kinds(Vec<StatisticsKind>),
    /// Resolve the spelling once, then report an invalid kind only if the command creates an object.
    Unrecognized(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlterStatisticsAction {
    SetTarget(Option<i32>),
    RenameTo(String),
    SetSchema(String),
    OwnerTo(RoleSpecification),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StatisticsStmt {
    Create {
        name: Vec<String>,
        table: String,
        keys: Vec<IndexKey>,
        kinds: StatisticsSelection,
        if_not_exists: bool,
    },
    Alter {
        name: Vec<String>,
        action: AlterStatisticsAction,
        if_exists: bool,
    },
    Drop {
        names: Vec<Vec<String>>,
        if_exists: bool,
        cascade: bool,
    },
}

impl StatisticsStmt {
    /// Retain the full syntax while the command binds and publishes an owned definition.
    pub fn clone_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, crate::SQLError> {
        crate::plan::copy::capture_stored_with_control(self, control)
    }

    pub(crate) const fn command_tag(&self) -> CommandTag {
        match self {
            Self::Create { .. } => CommandTag::CreateStatistics,
            Self::Alter { .. } => CommandTag::AlterStatistics,
            Self::Drop { .. } => CommandTag::DropStatistics,
        }
    }
}
