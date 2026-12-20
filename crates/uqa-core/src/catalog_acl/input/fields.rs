//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve the shared serde struct shapes without retaining an intermediate value tree.

use super::{decode_json_string, invalid, Input, JSONToken, Result};

impl<'a, 'c> Input<'a, 'c, '_> {
    pub(super) fn fields<const N: usize>(
        &mut self,
        first: JSONToken<'a>,
        names: [&str; N],
        required: [bool; N],
        field: impl for<'s, 'r> FnMut(&mut Input<'s, 'c, 'r>, usize, JSONToken<'s>) -> Result<()>,
    ) -> Result<()> {
        self.fields_with_unknown(first, names, required, false, field)
    }

    pub(super) fn fields_with_unknown<const N: usize>(
        &mut self,
        first: JSONToken<'a>,
        names: [&str; N],
        required: [bool; N],
        deny_unknown: bool,
        mut field: impl for<'s, 'r> FnMut(&mut Input<'s, 'c, 'r>, usize, JSONToken<'s>) -> Result<()>,
    ) -> Result<()> {
        let object = match first {
            JSONToken::StartObject => true,
            JSONToken::StartArray => false,
            _ => return Err(invalid("expected an authority struct")),
        };
        if object && self.projection.is_some() {
            return self.projected_fields(first, names, required, deny_unknown, field);
        }
        let mut seen = [false; N];
        let mut position = 0;
        loop {
            let token = self.next()?;
            if matches!(
                (object, token),
                (true, JSONToken::EndObject) | (false, JSONToken::EndArray)
            ) {
                break;
            }
            let selected = if object {
                let JSONToken::Key(key) = token else {
                    return Err(invalid("expected an authority field name"));
                };
                let key = decode_json_string(key, self.memory, self.cancellation)?;
                let selected = names.iter().position(|name| *name == key.as_str());
                if deny_unknown && selected.is_none() {
                    return Err(invalid(format!("unknown field `{}`", key.as_str())));
                }
                selected
            } else {
                if position == N {
                    return Err(invalid("too many positional authority fields"));
                }
                let index = position;
                position += 1;
                Some(index)
            };
            if let Some(index) = selected.filter(|index| seen[*index]) {
                return Err(invalid(format!("duplicate field `{}`", names[index])));
            }
            let value = if object { self.next()? } else { token };
            if let Some(index) = selected {
                seen[index] = true;
                field(self, index, value)?;
            } else {
                self.skip(value)?;
            }
        }
        for (index, name) in names.into_iter().enumerate() {
            if required[index] && !seen[index] {
                return Err(invalid(format!("missing field `{name}`")));
            }
        }
        Ok(())
    }

    pub(super) fn skip(&mut self, first: JSONToken<'a>) -> Result<()> {
        let mut depth = usize::from(matches!(
            first,
            JSONToken::StartArray | JSONToken::StartObject
        ));
        while depth != 0 {
            match self.next()? {
                JSONToken::StartArray | JSONToken::StartObject => depth += 1,
                JSONToken::EndArray | JSONToken::EndObject => depth -= 1,
                _ => (),
            }
        }
        Ok(())
    }
}
