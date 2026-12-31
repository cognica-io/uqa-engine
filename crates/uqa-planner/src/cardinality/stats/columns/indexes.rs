//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A local heap sample supplies the population and expression distributions of its physical indexes.

use super::{ColumnStatistics, ProductionControl, SQLError};
use uqa_core::memory::{MemoryError, OwnedMap};

#[derive(Clone)]
pub struct IndexColumnStatistics {
    pub rows: u64,
    pub btree: Option<crate::cardinality::BTreeSample>,
    pub columns: ColumnStatistics,
}

impl IndexColumnStatistics {
    /// The shared statistics image and its JSON catalog use text keys. Index keys encode PostgreSQL's positive attribute number independently of the current display name.
    pub fn attribute_key(number: i16) -> String {
        number.to_string()
    }

    pub fn attribute(&self, number: i16) -> Option<&super::ColumnStats> {
        self.columns.get(&Self::attribute_key(number))
    }
}

pub(in crate::cardinality::stats) struct IndexPopulations {
    pub(super) entries: OwnedMap<[u8; 16], IndexColumnStatistics>,
    pub(super) bytes: usize,
}

impl Default for IndexPopulations {
    fn default() -> Self {
        Self {
            entries: OwnedMap::default(),
            bytes: size_of::<super::Produced<Self>>(),
        }
    }
}

impl IndexPopulations {
    pub(in crate::cardinality::stats) fn insert(
        &mut self,
        identity: [u8; 16],
        statistics: IndexColumnStatistics,
        control: ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        if statistics
            .btree
            .is_some_and(|tree| tree.pages == 0 || tree.levels == 0 || tree.levels > tree.pages)
        {
            return Err(SQLError::Internal("invalid B-tree sample".into()));
        }
        if statistics.columns.2.is_some() || self.entries.contains_key(&identity) {
            return Err(SQLError::Internal(
                "duplicate or nested ANALYZE index population".into(),
            ));
        }
        for (key, _) in statistics.columns.iter() {
            control.check()?;
            if !matches!(key.as_bytes().first(), Some(b'1'..=b'9')) || key.parse::<i16>().is_err() {
                return Err(SQLError::Internal(
                    "invalid index statistics attribute number".into(),
                ));
            }
        }
        let bytes = *statistics
            .columns
            .1
            .as_ref()
            .map_err(|error| (**error).clone())?;
        self.bytes = self
            .bytes
            .checked_add(OwnedMap::<[u8; 16], IndexColumnStatistics>::entry_bytes())
            .and_then(|total| total.checked_add(bytes))
            .ok_or(MemoryError::SizeOverflow)?;
        if let Some(budget) = control.budget() {
            self.entries.insert_budgeted(identity, statistics, budget)?;
        } else {
            self.entries.insert(identity, statistics);
        }
        Ok(())
    }
}

impl ColumnStatistics {
    /// Complete local analysis replaces the index populations together with the table columns.
    pub fn with_index_statistics(
        mut self,
        populations: impl IntoIterator<Item = Result<([u8; 16], IndexColumnStatistics), SQLError>>,
        control: ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut indexes = IndexPopulations::default();
        for result in populations {
            let (identity, statistics) = result?;
            indexes.insert(identity, statistics, control)?;
        }
        self.set_index_populations(indexes, control)?;
        Ok(self)
    }

    pub(in crate::cardinality::stats) fn set_index_populations(
        &mut self,
        indexes: IndexPopulations,
        control: ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        self.2 = if indexes.entries.is_empty() {
            None
        } else {
            Some(
                control
                    .finish(indexes, control.empty_reservation())?
                    .into_shared(&control)?,
            )
        };
        Ok(())
    }

    /// Retire a physical index while preserving the populations of the other indexes on its heap.
    pub fn without_index(
        &self,
        identity: &[u8; 16],
        control: ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        self.clone().with_index_statistics(
            self.index_statistics()
                .filter(|(key, _)| *key != identity)
                .map(|(key, index)| Ok((*key, index.clone()))),
            control,
        )
    }

    /// Attach the local indexes when combining heap and inherited distributions.
    #[must_use]
    pub fn with_indexes_from(mut self, local: &Self) -> Self {
        self.2.clone_from(&local.2);
        self
    }

    pub fn index_statistics(&self) -> impl Iterator<Item = (&[u8; 16], &IndexColumnStatistics)> {
        self.2.iter().flat_map(|indexes| indexes.entries.iter())
    }

    pub fn index_statistics_for(&self, identity: &[u8; 16]) -> Option<&IndexColumnStatistics> {
        self.2.as_ref()?.entries.get(identity)
    }
}
