//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JSONToken, Produced};
use uqa_core::memory::ProductionVec;
impl<'a> Input<'a, '_> {
    pub fn texts(&mut self, token: JSONToken<'a>) -> Result<Produced<Vec<String>>, InputError> {
        self.array(token, |input, token| input.text(token))
    }

    pub fn optional_text(
        &mut self,
        token: JSONToken<'a>,
    ) -> Result<Produced<Option<String>>, InputError> {
        self.maybe(token, |input, token| input.text(token))
    }

    pub fn scalar<T: Copy>(&self, value: T) -> Result<Produced<T>, InputError> {
        Ok(self
            .control
            .finish(value, self.control.empty_reservation())?)
    }

    pub fn maybe<T>(
        &mut self,
        token: JSONToken<'a>,
        read: impl FnOnce(&mut Self, JSONToken<'a>) -> Result<Produced<T>, InputError>,
    ) -> Result<Produced<Option<T>>, InputError> {
        if token == JSONToken::Null {
            return Ok(self
                .control
                .finish(None, self.control.empty_reservation())?);
        }
        let (value, memory) = read(self, token)?.into_parts();
        Ok(self.control.finish(Some(value), memory)?)
    }

    pub fn boxed<T>(
        &mut self,
        token: JSONToken<'a>,
        read: impl FnOnce(&mut Self, JSONToken<'a>) -> Result<Produced<T>, InputError>,
    ) -> Result<Produced<Box<T>>, InputError> {
        let value = read(self, token)?;
        let box_memory = self.control.reserve(size_of::<T>())?;
        let (value, memory) = value.into_parts();
        Ok(self
            .control
            .finish(Box::new(value), self.control.combine(memory, box_memory))?)
    }

    pub(crate) fn text_pairs(
        &mut self,
        first: JSONToken<'a>,
    ) -> Result<Produced<Vec<(String, String)>>, InputError> {
        self.array(first, |input, token| {
            let mut pair = input.array_cursor(token)?;
            let key = pair.next(input)?.ok_or_else(super::invalid)?;
            let key = input.text(key)?;
            let value = pair.next(input)?.ok_or_else(super::invalid)?;
            let value = input.text(value)?;
            if pair.next(input)?.is_some() {
                return Err(super::invalid());
            }
            let mut parts = super::Parts::new(input.control);
            let pair = (parts.take(key), parts.take(value));
            parts.finish(pair)
        })
    }

    pub fn array<T>(
        &mut self,
        first: JSONToken<'a>,
        mut read: impl FnMut(&mut Self, JSONToken<'a>) -> Result<Produced<T>, InputError>,
    ) -> Result<Produced<Vec<T>>, InputError> {
        let mut values = ProductionVec::new(self.control);
        self.visit_array(first, |input, token| {
            values.push_produced(read(input, token)?)?;
            Ok(())
        })?;
        Ok(values.finish()?)
    }

    /// Validate and visit each original array item without constructing a second collection.
    pub fn visit_array(
        &mut self,
        first: JSONToken<'a>,
        mut visit: impl FnMut(&mut Self, JSONToken<'a>) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        let mut cursor = self.array_cursor(first)?;
        while let Some(token) = cursor.next(self)? {
            visit(self, token)?;
        }
        Ok(())
    }

    pub fn set<T: Ord>(
        &mut self,
        first: JSONToken<'a>,
        mut read: impl FnMut(&mut Self, JSONToken<'a>) -> Result<T, InputError>,
    ) -> Result<Produced<uqa_core::memory::OwnedSet<T>>, InputError> {
        if first != JSONToken::StartArray {
            return Err(invalid());
        }
        self.enter()?;
        let mut memory = self.control.empty_reservation();
        let mut values = uqa_core::memory::OwnedSet::new();
        loop {
            let token = self.next()?;
            if token == JSONToken::EndArray {
                break;
            }
            let value = read(self, token)?;
            if !values.contains(&value) {
                let entry = self
                    .control
                    .reserve(uqa_core::memory::OwnedSet::<T>::entry_bytes())?;
                memory = self.control.combine(memory, entry);
                values.insert(value);
            }
        }
        self.leave();
        Ok(self.control.finish(values, memory)?)
    }
}
