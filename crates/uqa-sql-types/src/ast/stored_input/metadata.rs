//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JSONToken};
use crate::catalog::base_type::{BaseTypeMetadata, TypeFields};
impl<'a> Input<'a, '_> {
    pub fn stored_type_metadata(
        &mut self,
        first: JSONToken<'a>,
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
