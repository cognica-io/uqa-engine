//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::SQLError;
use serde::{Deserialize, Serialize};

/// An error a statement found while compiling, which it raises later, where `PostgreSQL` raises it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredSQLError {
    pub sqlstate: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl From<&SQLError> for DeferredSQLError {
    fn from(error: &SQLError) -> Self {
        Self {
            sqlstate: error.sqlstate().unwrap_or("XX000").to_string(),
            message: error.to_string(),
            detail: error.detail().map(str::to_owned),
            hint: error.hint().map(str::to_owned),
        }
    }
}

impl From<DeferredSQLError> for SQLError {
    fn from(error: DeferredSQLError) -> Self {
        if error.detail.is_some() || error.hint.is_some() {
            return Self::Diagnostic {
                sqlstate: error.sqlstate,
                message: error.message,
                detail: error.detail,
                hint: error.hint,
            };
        }
        Self::Routine {
            sqlstate: error.sqlstate,
            message: error.message,
        }
    }
}
