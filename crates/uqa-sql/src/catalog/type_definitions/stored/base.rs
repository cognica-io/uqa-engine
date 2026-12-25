//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read stored type properties directly from the admitted input buffer.

use super::{invalid, Input, InputError, JSONToken, Parts, Produced};
use crate::catalog::base_type::BaseTypeDefinition;

impl<'a> Input<'a, '_> {
    pub(super) fn stored_base(
        &mut self,
        first: JSONToken<'a>,
    ) -> Result<Produced<BaseTypeDefinition>, InputError> {
        let mut parts = Parts::new(self.control);
        let mut name = None;
        let mut metadata = None;
        let mut default = None;
        self.closed_fields(
            first,
            &["array_name", "metadata", "default"],
            [3, 3],
            |input, field, token| {
                match field {
                    0 => name = Some(parts.take(input.text(token)?)),
                    1 => metadata = Some(input.stored_type_metadata(token)?),
                    2 => default = parts.take(input.optional_text(token)?),
                    _ => unreachable!(),
                }
                Ok(())
            },
        )?;
        parts.finish(BaseTypeDefinition {
            array_name: name.ok_or_else(invalid)?,
            metadata: metadata.ok_or_else(invalid)?,
            default,
        })
    }
}
