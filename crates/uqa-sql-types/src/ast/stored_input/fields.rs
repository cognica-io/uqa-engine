//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Input, InputError, JSONToken};

impl<'a, 'c> AsMut<Input<'a, 'c>> for Input<'a, 'c> {
    fn as_mut(&mut self) -> &mut Self {
        self
    }
}

impl<'a> Input<'a, '_> {
    pub fn fields(
        &mut self,
        first: JSONToken<'a>,
        names: &[&str],
        required: u64,
        field: impl FnMut(&mut Self, usize, JSONToken<'a>) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        self.fields_with_defaults(first, names, required, (1 << names.len()) - 1, field)
    }

    /// Struct maps ignore unknown values; sequence forms retain every declared positional field.
    pub fn fields_with_defaults(
        &mut self,
        first: JSONToken<'a>,
        names: &[&str],
        required: u64,
        sequence_required: u64,
        field: impl FnMut(&mut Self, usize, JSONToken<'a>) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        Self::field_set(
            self,
            first,
            names,
            [required, sequence_required],
            false,
            field,
        )
    }

    pub fn closed_fields(
        &mut self,
        first: JSONToken<'a>,
        names: &[&str],
        required: [u64; 2],
        field: impl FnMut(&mut Self, usize, JSONToken<'a>) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        Self::field_set(self, first, names, required, true, field)
    }

    pub fn field_set<T: AsMut<Self>>(
        input: &mut T,
        first: JSONToken<'a>,
        names: &[&str],
        [required, sequence_required]: [u64; 2],
        reject_unknown: bool,
        mut field: impl FnMut(&mut T, usize, JSONToken<'a>) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        let mut cursor = input.as_mut().field_cursor(
            first,
            names,
            [required, sequence_required],
            reject_unknown,
        )?;
        while let Some((index, token)) = cursor.next(input.as_mut())? {
            field(input, index, token)?;
        }
        Ok(())
    }

    pub(super) fn content_number_fields(&self, token: JSONToken<'_>) -> bool {
        let JSONToken::Number(text) = token else {
            return false;
        };
        self.content_numbers && uqa_core::json::IntegerToken::from_lexeme(text.as_bytes()).is_none()
    }
}
