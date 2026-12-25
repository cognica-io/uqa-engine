//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::fmt;
/// The default name of a zero-based ROW constructor field.
pub struct AnonymousFieldName(pub usize);

impl AnonymousFieldName {
    const PREFIX: char = 'f';

    pub fn position(name: &str) -> Option<usize> {
        let position = name.strip_prefix(Self::PREFIX)?;
        if position.starts_with('0') || !position.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        position.parse::<usize>().ok()?.checked_sub(1)
    }
}

impl fmt::Display for AnonymousFieldName {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            output,
            "{}{}",
            Self::PREFIX,
            self.0.checked_add(1).ok_or(fmt::Error)?
        )
    }
}

/// The zero-based position of an anonymous row's `fN` field.
#[must_use]
pub fn anonymous_field_position(field: &str, width: usize) -> Option<usize> {
    AnonymousFieldName::position(field).filter(|position| *position < width)
}
