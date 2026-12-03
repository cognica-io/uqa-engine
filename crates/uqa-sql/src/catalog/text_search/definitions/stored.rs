//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode one persistent configuration under the input's allocation budget.

use super::{Configuration, TextSearchChange, TextSearchDefinitions};
use crate::catalog::dependencies::ObjectAddress;
use crate::{
    ast::stored_input::{invalid, number, Input, Parts},
    SQLError,
};
use uqa_core::{
    catalog_role::RoleIdentity,
    json::JsonToken,
    memory::{Budgeted, ProductionControl},
    RelationIdentity,
};

impl TextSearchDefinitions {
    pub fn read_stored(
        &mut self,
        key: ObjectAddress,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut input = Input::new(text, *control);
        let mut parts = Parts::new(*control);
        let first = input.next()?;
        let change = if first == JsonToken::Null {
            TextSearchChange::Removed
        } else {
            let mut config = Configuration {
                identity: RelationIdentity::new("", ""),
                owner: RoleIdentity::BOOTSTRAP,
                parser: 0,
                mappings: Vec::new(),
            };
            input.closed_fields(
                first,
                &["schema", "name", "owner", "parser", "mappings"],
                [31, 31],
                |input, index, token| {
                    match index {
                        0 => config.identity.schema = parts.take(input.text(token)?),
                        1 => config.identity.name = parts.take(input.text(token)?),
                        2 => config.owner = input.stored_role_identity(token)?,
                        3 => config.parser = number(token)?,
                        _ => {
                            let mut previous = None;
                            config.mappings = parts.take(input.array(token, |input, token| {
                                let mut pair = input.array_cursor(token)?;
                                let id = number(pair.next(input)?.ok_or_else(invalid)?)?;
                                let dictionary = number(pair.next(input)?.ok_or_else(invalid)?)?;
                                if pair.next(input)?.is_some()
                                    || Configuration::validate_mapping(previous, id, dictionary)
                                        .is_err()
                                {
                                    return Err(invalid());
                                }
                                previous = Some((id, dictionary));
                                Ok(input
                                    .control
                                    .finish((id, dictionary), input.control.empty_reservation())?)
                            })?);
                        }
                    }
                    Ok(())
                },
            )?;
            TextSearchChange::Configuration(config)
        };
        input.end()?;
        change.validate_header(key)?;
        if self.contains_key(&key) {
            return Err(super::invalid_definition(
                "duplicate text search object address",
            ));
        }
        let value = parts.finish(change)?.into_budgeted().map_err(|_| {
            SQLError::Internal("stored text search input requires a memory budget".into())
        })?;
        self.insert_image_entry(Budgeted::new(key, self.budget().empty_reservation()), value)
    }
}
