//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read a mapping under the storage caller's allocation budget.

use super::{ForeignServerReference, UserMapping, UserMappingKey, UserMappings};
use crate::{
    ast::stored_input::{number, Input, Parts},
    SQLError,
};
use uqa_core::{
    json::JsonToken,
    memory::{Budgeted, ProductionControl},
};

impl UserMappings {
    pub fn read_stored(
        &mut self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<UserMappingKey, SQLError> {
        let mut input = Input::new(text, *control);
        let mut parts = Parts::new(*control);
        let mut key = UserMappingKey {
            server: ForeignServerReference {
                oid: 0,
                object_id: [0; 16],
            },
            role: None,
        };
        let mut mapping = UserMapping {
            oid: 0,
            object_id: [0; 16],
            revision: 0,
            options: Vec::new(),
        };
        let first = input.next()?;
        input.closed_fields(
            first,
            &["server", "role", "oid", "object_id", "revision", "options"],
            [63, 63],
            |input, index, token| {
                match index {
                    0 => {
                        let id = input.catalog_identity(token)?;
                        key.server = ForeignServerReference {
                            oid: u32::try_from(id.oid)
                                .map_err(|_| crate::ast::stored_input::invalid())?,
                            object_id: id.object_id,
                        };
                    }
                    1 if token != JsonToken::Null => {
                        key.role = Some(input.stored_role_identity(token)?);
                    }
                    1 => (),
                    2 => mapping.oid = number(token)?,
                    3 => mapping.object_id = input.identity(token)?,
                    4 => mapping.revision = number(token)?,
                    _ => mapping.options = parts.take(input.text_pairs(token)?),
                }
                Ok(())
            },
        )?;
        input.end()?;
        mapping.validate_entry(&key, control)?;
        if self.contains_key(&key) {
            return Err(SQLError::Internal(
                "duplicate foreign user mapping key".into(),
            ));
        }
        let entry = parts.finish(mapping)?.into_budgeted().map_err(|_| {
            SQLError::Internal("user mapping input requires an admitted control".into())
        })?;
        self.insert_image_entry(Budgeted::new(key, self.budget().empty_reservation()), entry)?;
        Ok(key)
    }
}
