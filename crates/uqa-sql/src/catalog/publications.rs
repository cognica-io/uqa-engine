//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publication members refer to their catalogs by OID and columns by attribute number.

use super::{
    named_definitions::{sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition},
    roles::RoleIdentity,
};
use crate::{
    ast::{
        stored_input::{invalid, Input, Values},
        Expr, PublicationOptions, PublishedActions,
    },
    plan::copy::capture_stored_with_control,
    SQLError,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{MemoryBudget, Produced, ProductionControl},
    CancellationToken,
};

pub type Publications = DefinitionRegistry<String, StoredPublication>;
pub type CapturedPublications = CapturedDefinitions<String, StoredPublication>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredPublication {
    pub oid: NonZeroU32,
    pub owner: RoleIdentity,
    pub all_tables: bool,
    pub actions: PublishedActions,
    pub via_root: bool,
    pub stored_generated: bool,
    pub tables: Vec<PublishedTable>,
    pub schemas: Vec<PublishedSchema>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedTable {
    pub oid: NonZeroU32,
    pub relation: NonZeroU32,
    pub columns: Vec<i16>,
    pub filter: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedSchema {
    pub oid: NonZeroU32,
    pub namespace: NonZeroU32,
}

impl StoredPublication {
    pub fn new(oid: NonZeroU32, owner: RoleIdentity, all_tables: bool) -> Self {
        Self {
            oid,
            owner,
            all_tables,
            actions: PublishedActions::ALL,
            via_root: false,
            stored_generated: false,
            tables: Vec::new(),
            schemas: Vec::new(),
        }
    }

    pub fn table_index(&self, relation: u32) -> Option<usize> {
        self.tables
            .binary_search_by_key(&relation, |member| member.relation.get())
            .ok()
    }

    pub fn apply_options(&mut self, options: PublicationOptions) {
        if let Some(actions) = options.actions {
            self.actions = actions;
        }
        if let Some(via_root) = options.via_root {
            self.via_root = via_root;
        }
        if let Some(stored_generated) = options.stored_generated {
            self.stored_generated = stored_generated;
        }
    }

    pub fn valid_name(name: &str) -> bool {
        super::name::valid_stored_identifier(name)
    }

    pub fn valid_definition(&self) -> bool {
        self.owner.is_valid()
            && self.actions.valid()
            && (!self.all_tables || self.tables.is_empty() && self.schemas.is_empty())
            && self
                .tables
                .windows(2)
                .all(|pair| pair[0].relation < pair[1].relation)
            && self
                .schemas
                .windows(2)
                .all(|pair| pair[0].namespace < pair[1].namespace)
            && self.tables.iter().all(|table| {
                (self.schemas.is_empty() || table.columns.is_empty())
                    && table.columns.first().is_none_or(|number| *number > 0)
                    && table.columns.windows(2).all(|pair| pair[0] < pair[1])
            })
    }

    pub fn to_catalog_record(&self) -> Result<String, SQLError> {
        serde_json::to_string(self)
            .map_err(|error| SQLError::Internal(format!("serialize publication: {error}")))
    }

    pub fn from_catalog_record(
        name: &str,
        text: &str,
        memory: &MemoryBudget,
        original: &CancellationToken,
        invoking: &CancellationToken,
    ) -> Result<Produced<Self>, SQLError> {
        let values = Values {
            memory,
            original,
            invoking,
        };
        let mut input = Input::new(text, values.control());
        let token = input.next()?;
        let row = input.publication_definition(token, &values)?;
        input.end()?;
        if !Self::valid_name(name) || !row.valid_definition() {
            return Err(invalid().into());
        }
        Ok(row)
    }
}

impl Publications {
    pub fn by_oid(&self, oid: u32) -> Option<(&str, &StoredPublication)> {
        self.iter()
            .find(|(_, row)| row.oid.get() == oid)
            .map(|(name, row)| (name.as_str(), row))
    }

    pub fn read_catalog_record(
        &mut self,
        name: &str,
        text: &str,
        memory: &MemoryBudget,
        original: &CancellationToken,
        invoking: &CancellationToken,
    ) -> Result<NonZeroU32, SQLError> {
        let row = StoredPublication::from_catalog_record(name, text, memory, original, invoking)?;
        let oid = row.oid;
        self.insert_named_record(
            name,
            row,
            &ProductionControl::new(memory, original, invoking),
        )?;
        Ok(oid)
    }
}

impl sealed::Definition for StoredPublication {}
impl StoredDefinition for StoredPublication {
    fn is_temporary(&self, _: &str) -> bool {
        false
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        capture_stored_with_control(self, control)
    }
}
