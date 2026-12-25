//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::IntegerWidth;
use crate::error::{Result, SQLError};
pub fn integer_from_text(text: &str, target: IntegerWidth) -> Result<i64> {
    use crate::expr::integer_input::{parse_int8, IntegerInputError};
    let out_of_range = || SQLError::Routine {
        sqlstate: "22003".into(),
        message: format!(
            "value \"{text}\" is out of range for type {}",
            crate::ColumnType::from(target).regtype_name()
        ),
    };
    let value = parse_int8(text).map_err(|error| match error {
        IntegerInputError::OutOfRange => out_of_range(),
        IntegerInputError::InvalidSyntax => SQLError::Routine {
            sqlstate: "22P02".into(),
            message: format!(
                "invalid input syntax for type {}: \"{text}\"",
                crate::ColumnType::from(target).regtype_name()
            ),
        },
    })?;
    if target.contains(value) {
        Ok(value)
    } else {
        Err(out_of_range())
    }
}
