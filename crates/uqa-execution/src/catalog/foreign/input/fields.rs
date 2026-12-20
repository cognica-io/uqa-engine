//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed field slices preserve duplicate rejection and original positional defaults.

use super::{
    invalid, json_error, retained, take, Budgeted, ProductionControl, StorageBackendResult,
};
use uqa_core::{
    json::{decode_json_string_with_control, JSONReader, JSONToken},
    memory::{BudgetedVec, OwnedMap},
};

pub(super) struct Reader<'a, 'c> {
    reader: JSONReader<'a, 'c>,
    text: &'a str,
    range: std::ops::Range<usize>,
    control: ProductionControl<'c>,
}

impl<'a, 'c> Reader<'a, 'c> {
    pub(super) fn new(text: &'a str, control: ProductionControl<'c>) -> Self {
        Self {
            reader: JSONReader::with_control(text, &control)
                .with_depth_limit(uqa_core::json::SERDE_CONTAINER_LIMIT),
            text,
            range: 0..0,
            control,
        }
    }

    pub(super) fn next(&mut self) -> StorageBackendResult<JSONToken<'a>> {
        let event = self
            .reader
            .next_event()
            .map_err(json_error)?
            .ok_or_else(invalid)?;
        self.range = event.range;
        Ok(event.token)
    }

    fn encoded(&mut self, first: JSONToken<'a>) -> StorageBackendResult<&'a str> {
        let start = self.range.start;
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
        Ok(&self.text[start..self.range.end])
    }

    pub(super) fn end(&mut self) -> StorageBackendResult<()> {
        if self.reader.next_event().map_err(json_error)?.is_some() {
            return Err(invalid());
        }
        self.control.check()?;
        Ok(())
    }

    pub(super) fn fields<const N: usize>(
        &mut self,
        names: [&str; N],
        required: &[usize],
        deny_unknown: bool,
    ) -> StorageBackendResult<[Option<&'a str>; N]> {
        let object = match self.next()? {
            JSONToken::StartObject => true,
            JSONToken::StartArray => false,
            _ => return Err(invalid()),
        };
        let mut fields = [None; N];
        let mut position = 0;
        loop {
            let token = self.next()?;
            if matches!(
                (object, token),
                (true, JSONToken::EndObject) | (false, JSONToken::EndArray)
            ) {
                break;
            }
            let (index, token) = if object {
                let JSONToken::Key(key) = token else {
                    return Err(invalid());
                };
                let key =
                    decode_json_string_with_control(key, &self.control).map_err(json_error)?;
                let index = names.iter().position(|name| *name == key.as_str());
                if index.is_none() && deny_unknown {
                    return Err(invalid());
                }
                (index, self.next()?)
            } else {
                if position == N {
                    return Err(invalid());
                }
                let index = position;
                position += 1;
                (Some(index), token)
            };
            let text = self.encoded(token)?;
            if let Some(index) = index {
                if fields[index].replace(text).is_some() {
                    return Err(invalid());
                }
            }
        }
        if required.iter().any(|index| fields[*index].is_none()) {
            return Err(invalid());
        }
        self.end()?;
        Ok(fields)
    }
}

pub(super) fn text(
    text: &str,
    control: ProductionControl<'_>,
) -> StorageBackendResult<Budgeted<String>> {
    let mut reader = Reader::new(text, control);
    let JSONToken::String(text) = reader.next()? else {
        return Err(invalid());
    };
    let value = retained(decode_json_string_with_control(text, &control).map_err(json_error)?);
    reader.end()?;
    Ok(value)
}

pub(super) fn number<T: serde::de::DeserializeOwned>(
    token: JSONToken<'_>,
) -> StorageBackendResult<T> {
    let JSONToken::Number(text) = token else {
        return Err(invalid());
    };
    uqa_core::json::IntegerToken::from_lexeme(text.as_bytes())
        .ok_or_else(invalid)?
        .deserialize()
        .map_err(|_| invalid())
}

pub(super) fn integer<T: serde::de::DeserializeOwned>(
    text: &str,
    control: ProductionControl<'_>,
) -> StorageBackendResult<T> {
    let mut reader = Reader::new(text, control);
    let value = number(reader.next()?)?;
    reader.end()?;
    Ok(value)
}

pub(super) fn identity(
    text: &str,
    control: ProductionControl<'_>,
) -> StorageBackendResult<[u8; 16]> {
    let mut reader = Reader::new(text, control);
    if reader.next()? != JSONToken::StartArray {
        return Err(invalid());
    }
    let mut value = [0; 16];
    for byte in &mut value {
        *byte = number(reader.next()?)?;
    }
    if reader.next()? != JSONToken::EndArray {
        return Err(invalid());
    }
    reader.end()?;
    Ok(value)
}

pub(super) fn texts(
    text: &str,
    control: ProductionControl<'_>,
) -> StorageBackendResult<Budgeted<Vec<String>>> {
    let budget = control.budget().expect("controlled foreign input");
    let mut memory = budget.empty_reservation();
    let mut values = BudgetedVec::new(budget);
    let mut reader = Reader::new(text, control);
    if reader.next()? != JSONToken::StartArray {
        return Err(invalid());
    }
    loop {
        let token = reader.next()?;
        if token == JSONToken::EndArray {
            break;
        }
        let JSONToken::String(text) = token else {
            return Err(invalid());
        };
        let value = retained(decode_json_string_with_control(text, &control).map_err(json_error)?);
        values.push(take(value, &mut memory))?;
    }
    reader.end()?;
    let (values, lease) = values.into_parts();
    memory.absorb(lease);
    Ok(Budgeted::new(values, memory))
}

pub(super) fn options(
    text: &str,
    control: ProductionControl<'_>,
) -> StorageBackendResult<Budgeted<OwnedMap<String, String>>> {
    let mut memory = control
        .budget()
        .expect("controlled foreign input")
        .empty_reservation();
    let mut values = OwnedMap::<String, String>::new();
    let mut reader = Reader::new(text, control);
    if reader.next()? != JSONToken::StartObject {
        return Err(invalid());
    }
    loop {
        let token = reader.next()?;
        if token == JSONToken::EndObject {
            break;
        }
        let JSONToken::Key(key) = token else {
            return Err(invalid());
        };
        let key = retained(decode_json_string_with_control(key, &control).map_err(json_error)?);
        let JSONToken::String(value) = reader.next()? else {
            return Err(invalid());
        };
        let value = retained(decode_json_string_with_control(value, &control).map_err(json_error)?);
        if let Some(previous) = values.get_mut(key.as_str()) {
            let bytes = previous.capacity();
            *previous = take(value, &mut memory);
            drop(memory.split(bytes));
        } else {
            memory.grow(OwnedMap::<String, String>::entry_bytes())?;
            values.insert(take(key, &mut memory), take(value, &mut memory));
        }
    }
    reader.end()?;
    Ok(Budgeted::new(values, memory))
}
