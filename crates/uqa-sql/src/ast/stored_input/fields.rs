//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Input, InputError, JSONToken, TypeInput};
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
        TypeInput::field_set(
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
        TypeInput::field_set(self, first, names, required, true, field)
    }
}
