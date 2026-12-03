//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The initial versions of built-in relations and attributes occupy fixed slots in block zero of their respective heaps. The declaration records the start of each extent independently of its OID and of the order in which the catalog is traversed.

use super::SystemRelation;
use crate::catalog::{
    index::system::SystemKey, security::system_relations::SystemRelationSecurities,
};
use std::{collections::BTreeMap, sync::OnceLock};
use uqa_core::{RelationIdentity, TupleLocation};

pub struct BootstrapRelationTuple {
    identity: RelationIdentity,
    location: TupleLocation,
    columns: Vec<(String, TupleLocation)>,
}

impl BootstrapRelationTuple {
    /// The initialized pages are immutable and shared by database snapshots. Only a catalog write installs a later version.
    pub fn for_oid(oid: i64) -> Option<&'static Self> {
        static RELATIONS: OnceLock<BTreeMap<i64, BootstrapRelationTuple>> = OnceLock::new();
        RELATIONS.get_or_init(Self::initialize).get(&oid)
    }

    fn initialize() -> BTreeMap<i64, Self> {
        let relations = SystemRelation::all().map(|relation| {
            let columns = relation.column_names();
            (
                relation.oid(),
                Self::new(
                    relation.namespace(),
                    relation.name(),
                    relation.bootstrap_heap_offsets(),
                    columns,
                ),
            )
        });
        let indexes = SystemKey::ALL.iter().map(|index| {
            let columns = index.columns.iter().map(|column| column.name.to_owned());
            (
                index.index_oid,
                Self::new(
                    index.relation.namespace(),
                    index.name,
                    index.bootstrap_heap_offsets,
                    columns,
                ),
            )
        });
        relations.chain(indexes).collect()
    }

    fn new(
        schema: &str,
        name: &str,
        (row, first_attribute): (u16, u16),
        columns: impl IntoIterator<Item = String>,
    ) -> Self {
        let columns = columns
            .into_iter()
            .enumerate()
            .map(|(index, name)| {
                let offset = first_attribute
                    .checked_add(u16::try_from(index).expect("bootstrap column count"))
                    .expect("bootstrap attribute extent");
                (
                    name,
                    TupleLocation::new(0, offset).expect("bootstrap attribute slot"),
                )
            })
            .collect();
        Self {
            identity: RelationIdentity::new(schema, name),
            location: TupleLocation::new(0, row).expect("bootstrap relation slot"),
            columns,
        }
    }

    pub fn attribute_name(&self, index: usize) -> Option<&str> {
        self.columns.get(index).map(|(name, _)| name.as_str())
    }

    /// Read the captured replacement when present, otherwise the immutable bootstrap version.
    pub fn visible_location(
        &self,
        number: Option<i16>,
        securities: &SystemRelationSecurities,
    ) -> Option<TupleLocation> {
        let (name, initial) = match number {
            None => (None, self.location),
            Some(number) => {
                let index = usize::try_from(i32::from(number) - 1).ok()?;
                let (name, location) = self.columns.get(index)?;
                (Some(name.as_str()), *location)
            }
        };
        match securities
            .get(&self.identity)
            .and_then(|security| security.entry(name))
        {
            Some(replacement) => replacement.location,
            None => Some(initial),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn bootstrap_rows_and_attribute_extents_are_disjoint_in_their_own_heap() {
        let rows = BootstrapRelationTuple::initialize();
        assert_eq!(
            rows.len(),
            SystemRelation::all().count() + SystemKey::ALL.len()
        );
        let mut classes = BTreeSet::new();
        let mut attributes = BTreeSet::new();
        for (oid, row) in &rows {
            assert!(
                classes.insert(row.location),
                "duplicate bootstrap pg_class address at {oid}"
            );
            for (name, position) in &row.columns {
                assert!(
                    attributes.insert(*position),
                    "duplicate bootstrap pg_attribute address at {oid}.{name}"
                );
            }
        }
    }
}
