//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored SQL declarations consume one admitted JSON cursor in their original order.

mod error;
#[cfg(any(test, feature = "test-support"))]
pub mod test_control;
pub use error::InputError;

mod cursors;
mod metadata;
mod objects;
pub use values::{boolean, unit, unit_name};
mod fields;
mod values;
use uqa_core::{
    json::{decode_json_string_with_control, JSONReadError, JSONReader, JSONToken},
    memory::{Produced, ProductionControl},
};
pub struct Input<'a, 'c> {
    reader: JSONReader<'a, 'c>,
    text: &'a str,
    range: std::ops::Range<usize>,
    content_numbers: bool,
    pub control: ProductionControl<'c>,
    remaining_depth: usize,
}

pub fn invalid() -> InputError {
    InputError::Invalid
}

fn error(error: JSONReadError) -> InputError {
    match error {
        JSONReadError::Memory(error) => error.into(),
        JSONReadError::Cancelled(error) => error.into(),
        JSONReadError::InvalidJson | JSONReadError::Malformed { .. } => invalid(),
    }
}

impl<'a, 'c> Input<'a, 'c> {
    pub fn new(text: &'a str, control: ProductionControl<'c>) -> Self {
        Self::with_depth(text, control, uqa_core::json::SERDE_RECURSION_LIMIT)
    }

    pub fn with_depth(
        text: &'a str,
        control: ProductionControl<'c>,
        remaining_depth: usize,
    ) -> Self {
        Self {
            reader: JSONReader::with_control(text, &control).with_ignored_string_escapes(),
            text,
            range: 0..0,
            content_numbers: false,
            control,
            remaining_depth,
        }
    }

    /// Flattened and untagged fields are typed after Serde buffers their generic representation.
    pub fn from_content(text: &'a str, control: ProductionControl<'c>) -> Self {
        let mut input = Self::new(text, control);
        input.content_numbers = true;
        input
    }

    pub fn content_at_depth(
        text: &'a str,
        control: ProductionControl<'c>,
        remaining_depth: usize,
    ) -> Self {
        let mut input = Self::from_content(text, control);
        input.remaining_depth = remaining_depth;
        input
    }

    /// Revisit a borrowed field while retaining its original number projection and nesting allowance.
    pub fn replay_at(&self, text: &'a str, remaining_depth: usize) -> Self {
        let mut input = Self::new(text, self.control);
        input.content_numbers = self.content_numbers;
        input.remaining_depth = remaining_depth;
        input
    }

    /// Untagged representations inspect generic content before selecting their typed form.
    pub fn content_child(&mut self, token: JSONToken<'a>) -> Result<Self, InputError> {
        let (text, depth) = self.encoded(token)?;
        let mut input = Self::content_at_depth(text, self.control, depth);
        let token = input.next()?;
        input.content(token)?;
        input.end()?;
        Ok(Self::content_at_depth(text, self.control, depth))
    }

    /// Child syntax borrows its original range and the parent's remaining typed-container allowance.
    pub fn encoded(&mut self, first: JSONToken<'a>) -> Result<(&'a str, usize), InputError> {
        let start = self.range.start;
        self.skip(first)?;
        Ok((&self.text[start..self.range.end], self.remaining_depth))
    }

    #[expect(
        clippy::should_implement_trait,
        reason = "the required token reader distinguishes malformed input from the explicit end marker"
    )]
    pub fn next(&mut self) -> Result<JSONToken<'a>, InputError> {
        #[cfg(any(test, feature = "test-support"))]
        test_control::observe(&self.control);
        let event = self
            .reader
            .next_event()
            .map_err(error)?
            .ok_or_else(invalid)?;
        self.range = event.range;
        Ok(event.token)
    }

    pub fn end(&mut self) -> Result<(), InputError> {
        #[cfg(any(test, feature = "test-support"))]
        test_control::observe(&self.control);
        if self.reader.next_event().map_err(error)?.is_some() {
            return Err(invalid());
        }
        self.control.check()?;
        Ok(())
    }

    pub fn text(&self, token: JSONToken<'_>) -> Result<Produced<String>, InputError> {
        let (JSONToken::String(value) | JSONToken::Key(value)) = token else {
            return Err(invalid());
        };
        decode_json_string_with_control(value, &self.control).map_err(error)
    }

    pub fn tag(&mut self, first: JSONToken<'a>) -> Result<(Produced<String>, bool), InputError> {
        match first {
            JSONToken::String(_) => Ok((self.text(first)?, false)),
            JSONToken::StartObject => {
                self.enter()?;
                let token = self.next()?;
                if !matches!(token, JSONToken::Key(_)) {
                    return Err(invalid());
                }
                Ok((self.text(token)?, true))
            }
            _ => Err(invalid()),
        }
    }

    pub fn close_tag(&mut self, object: bool) -> Result<(), InputError> {
        if object {
            if self.next()? != JSONToken::EndObject {
                return Err(invalid());
            }
            self.remaining_depth += 1;
        }
        Ok(())
    }

    pub fn unit_tag(&mut self, first: JSONToken<'a>) -> Result<Produced<String>, InputError> {
        self.unit_tag_with(first, Ok)
    }

    pub fn unit_tag_with<T>(
        &mut self,
        first: JSONToken<'a>,
        read: impl FnOnce(Produced<String>) -> Result<T, InputError>,
    ) -> Result<T, InputError> {
        let (tag, object) = self.tag(first)?;
        let value = read(tag)?;
        if object && self.next()? != JSONToken::Null {
            return Err(invalid());
        }
        self.close_tag(object)?;
        Ok(value)
    }

    /// Serde's recognized containers consume recursion depth; ignored values do not.
    pub fn leave(&mut self) {
        self.remaining_depth += 1;
    }

    pub fn enter(&mut self) -> Result<(), InputError> {
        self.remaining_depth -= 1;
        if self.remaining_depth == 0 {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn skip(&mut self, first: JSONToken<'a>) -> Result<(), InputError> {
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

pub fn number<T: serde::de::DeserializeOwned>(token: JSONToken<'_>) -> Result<T, InputError> {
    let JSONToken::Number(text) = token else {
        return Err(invalid());
    };
    uqa_core::json::IntegerToken::from_lexeme(text.as_bytes())
        .ok_or_else(invalid)?
        .deserialize()
        .map_err(|_| invalid())
}

pub fn optional<T: serde::de::DeserializeOwned>(
    token: JSONToken<'_>,
) -> Result<Option<T>, InputError> {
    if token == JSONToken::Null {
        Ok(None)
    } else {
        number(token).map(Some)
    }
}
