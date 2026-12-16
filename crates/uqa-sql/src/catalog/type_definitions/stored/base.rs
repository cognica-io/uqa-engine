//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read stored type properties directly from the admitted input buffer.

use super::{invalid, Input, InputError, JsonToken, Parts, Produced};
use crate::catalog::base_type::{BaseTypeDefinition, BaseTypeMetadata, TypeFields};

impl<'a> Input<'a, '_> {
    pub(super) fn stored_base(
        &mut self,
        first: JsonToken<'a>,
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

    pub(crate) fn stored_type_metadata(
        &mut self,
        first: JsonToken<'a>,
    ) -> Result<BaseTypeMetadata, InputError> {
        let mut fields = TypeFields::default();
        let names = ["attributes", "oids", "input", "output", "receive", "send"];
        let required = (1 << names.len()) - 1;
        self.closed_fields(first, &names, [required; 2], |input, index, token| {
            match index {
                0 => fields.attributes = input.integer_array(token)?,
                1 => fields.oids = input.integer_array(token)?,
                2 => fields.input = input.integer_array(token)?,
                3 => fields.output = input.integer_array(token)?,
                4 => fields.receive = input.integer_array(token)?,
                5 => fields.send = input.integer_array(token)?,
                _ => unreachable!(),
            }
            Ok(())
        })?;
        fields.try_into().map_err(|_| invalid())
    }
}
