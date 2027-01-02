//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Incoming constraints belong to the same immutable generation as their declarations.

use super::{CatalogReadSnapshot, CatalogReadView};
use std::{collections::BTreeMap, sync::OnceLock};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::ForeignKey,
    schema::constraint_views::{
        bind_stored_foreign_key_target, declared_foreign_keys, StoredTableNames,
    },
};

type Incoming = BTreeMap<RelationIdentity, Vec<(String, ForeignKey)>>;
pub(super) type Referrers = OnceLock<Result<Incoming, String>>;

impl StoredTableNames for CatalogReadSnapshot {
    fn stored_table_exists(&self, relation: &RelationIdentity) -> bool {
        self.tables.contains_key(relation)
    }

    fn stored_table_names(&self) -> Vec<RelationIdentity> {
        self.tables.keys().cloned().collect()
    }
}

impl CatalogReadSnapshot {
    fn index_referrers(&self) -> Result<Incoming, String> {
        let mut incoming = Incoming::new();
        for (source, table) in &self.tables {
            for mut key in declared_foreign_keys(&table.columns, &table.foreign_keys) {
                let target = bind_stored_foreign_key_target(self, &mut key)?;
                if key.enforced {
                    incoming
                        .entry(target)
                        .or_default()
                        .push((source.qualified_name(), key));
                }
            }
        }
        Ok(incoming)
    }
}

impl CatalogReadView {
    /// Enforced incoming references in declaration order within each referencing table.
    pub fn foreign_key_referrers(
        &self,
        target: &RelationIdentity,
    ) -> Result<&[(String, ForeignKey)], String> {
        let incoming = self
            .snapshot
            .referrers
            .get_or_init(|| self.snapshot().index_referrers())
            .as_ref()
            .map_err(Clone::clone)?;
        Ok(incoming.get(target).map_or(&[], Vec::as_slice))
    }
}
