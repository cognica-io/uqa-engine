//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publication members refer to their catalogs by OID and columns by attribute number.

use super::{
    named_definitions::{CapturedDefinitions, DefinitionRegistry},
    roles::RoleIdentity,
};
use crate::ast::{Expr, PublicationOptions, PublishedActions};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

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

    pub(crate) fn validate_record(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), crate::SQLError> {
        control.check()?;
        if !self.valid_definition() {
            return Err(crate::ast::stored_input::invalid().into());
        }
        Ok(())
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
}
