//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared source and destination of a cast and the conversion requested by SQL.

use super::{RoutineTarget, WrittenType};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastTarget {
    pub source: WrittenType,
    pub target: WrittenType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CastContext {
    Explicit,
    Assignment,
    Implicit,
}

impl CastContext {
    pub const fn code(self) -> u8 {
        match self {
            Self::Explicit => b'e',
            Self::Assignment => b'a',
            Self::Implicit => b'i',
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        [Self::Explicit, Self::Assignment, Self::Implicit]
            .into_iter()
            .find(|context| context.code() == code)
    }

    pub const fn admits(self, use_site: Self) -> bool {
        matches!(
            (self, use_site),
            (Self::Implicit, _) | (_, Self::Explicit) | (Self::Assignment, Self::Assignment)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CastImplementation {
    Binary,
    InputOutput,
    Function(RoutineTarget),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateCast {
    pub types: CastTarget,
    pub implementation: CastImplementation,
    pub context: CastContext,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropCast {
    pub types: CastTarget,
    pub if_exists: bool,
    pub cascade: bool,
}
