//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Input, InputError, JSONToken};

impl<'a> Input<'a, '_> {
    pub fn object(
        &mut self,
        first: JSONToken<'a>,
        mut field: impl FnMut(&mut Self, &str, JSONToken<'a>) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        let mut cursor = self.object_cursor(first)?;
        while let Some((key, token)) = cursor.next(self)? {
            field(self, &key, token)?;
        }
        Ok(())
    }

    /// Flattened Serde fields first validate generic content, then bind selected fields. Preserve that order without retaining a second owned JSON tree.
    pub fn content(&mut self, first: JSONToken<'a>) -> Result<&'a str, InputError> {
        let start = self.range.start;
        let mut token = first;
        let mut depth = 0;
        loop {
            match token {
                JSONToken::StartArray | JSONToken::StartObject => {
                    self.enter()?;
                    depth += 1;
                }
                JSONToken::EndArray | JSONToken::EndObject => {
                    depth -= 1;
                    self.remaining_depth += 1;
                }
                JSONToken::String(_) | JSONToken::Key(_) => {
                    // Generic content validates escapes even for fields that the flattened enum does not select.
                    self.text(token)?;
                }
                JSONToken::Null | JSONToken::Bool(_) | JSONToken::Number(_) => (),
            }
            if depth == 0 {
                break;
            }
            token = self.next()?;
        }
        Ok(&self.text[start..self.range.end])
    }
}
