//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar `PostgreSQL` definition options retain the parser's argument type until execution.

use crate::SQLError;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefinitionOptionValue {
    Boolean(bool),
    Integer(i32),
    Float(String),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionOption {
    pub name: String,
    pub value: Option<DefinitionOptionValue>,
}

impl DefinitionOption {
    pub fn text(&self) -> Result<Cow<'_, str>, SQLError> {
        Ok(match &self.value {
            Some(DefinitionOptionValue::String(value) | DefinitionOptionValue::Float(value)) => {
                value.as_str().into()
            }
            Some(DefinitionOptionValue::Integer(value)) => value.to_string().into(),
            Some(DefinitionOptionValue::Boolean(value)) => {
                if *value { "true" } else { "false" }.into()
            }
            None => return Err(self.syntax_error("requires a parameter")),
        })
    }

    pub fn boolean(&self) -> Result<bool, SQLError> {
        match &self.value {
            None => return Ok(true),
            Some(DefinitionOptionValue::Boolean(value)) => return Ok(*value),
            Some(DefinitionOptionValue::Integer(0)) => return Ok(false),
            Some(DefinitionOptionValue::Integer(1)) => return Ok(true),
            Some(DefinitionOptionValue::String(value)) => {
                if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("on") {
                    return Ok(true);
                }
                if value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("off") {
                    return Ok(false);
                }
            }
            _ => {}
        }
        Err(self.syntax_error("requires a Boolean value"))
    }

    fn syntax_error(&self, message: &str) -> SQLError {
        SQLError::Routine {
            sqlstate: "42601".into(),
            message: format!("{} {message}", self.name),
        }
    }
}
