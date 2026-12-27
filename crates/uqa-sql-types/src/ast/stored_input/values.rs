//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, number, Input, InputError, JSONToken};
use serde::de::{value::StrDeserializer, DeserializeOwned};

pub fn boolean(token: JSONToken<'_>) -> Result<bool, InputError> {
    let JSONToken::Bool(value) = token else {
        return Err(invalid());
    };
    Ok(value)
}

pub fn unit<T: DeserializeOwned>(tag: &str) -> Result<T, InputError> {
    unit_name(tag).map_err(|_| invalid())
}

/// Serde supplies the declared spellings, including renames. A string can select only a unit variant of an enum. Projected readers copy the rejected name under their own memory budget.
pub fn unit_name<T: DeserializeOwned>(tag: &str) -> Result<T, &'static [&'static str]> {
    T::deserialize(StrDeserializer::<ExpectedVariants>::new(tag)).map_err(|error| error.0)
}

#[derive(Debug)]
struct ExpectedVariants(&'static [&'static str]);

impl std::fmt::Display for ExpectedVariants {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("invalid stored enum variant")
    }
}

impl std::error::Error for ExpectedVariants {}

impl serde::de::Error for ExpectedVariants {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Self(&[])
    }

    fn unknown_variant(_: &str, expected: &'static [&'static str]) -> Self {
        Self(expected)
    }
}

impl<'a> Input<'a, '_> {
    pub fn identity(&mut self, first: JSONToken<'a>) -> Result<[u8; 16], InputError> {
        self.integer_array(first)
    }

    pub fn integer_array<T: DeserializeOwned + Copy + Default, const N: usize>(
        &mut self,
        first: JSONToken<'a>,
    ) -> Result<[T; N], InputError> {
        if first != JSONToken::StartArray {
            return Err(invalid());
        }
        self.enter()?;
        let mut value = [T::default(); N];
        for element in &mut value {
            *element = number(self.next()?)?;
        }
        if self.next()? != JSONToken::EndArray {
            return Err(invalid());
        }
        self.remaining_depth += 1;
        Ok(value)
    }
}
