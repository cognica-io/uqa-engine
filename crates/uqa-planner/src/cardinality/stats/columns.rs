//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{BTreeMap, ColumnStats};
use std::sync::Arc;
use uqa_core::memory::{BudgetedMap, Produced, ProductionControl};
use uqa_sql::SQLError;

mod builder;
mod copy;
mod footprint;
mod image;
mod indexes;
pub(crate) use builder::Builder;
use builder::ColumnName;
pub use image::ColumnStatisticsImageReader;
pub use indexes::IndexColumnStatistics;
pub(super) use indexes::IndexPopulations;
#[cfg(test)]
mod tests;

type AdmittedColumns = BudgetedMap<ColumnName, Produced<ColumnStats>>;

/// Column statistics shared by cost estimators, relation descriptors and catalog readers. Empty collections allocate nothing. Captured catalog generations keep their original ownership, including producer reservations for newly collected distributions.
#[derive(Clone)]
pub struct ColumnStatistics(
    Columns,
    Result<usize, Arc<SQLError>>,
    Option<Arc<Produced<IndexPopulations>>>,
);

impl Default for ColumnStatistics {
    fn default() -> Self {
        Self(Columns::Empty, Ok(0), None)
    }
}

#[derive(Clone, Default)]
enum Columns {
    #[default]
    Empty,
    Ordinary(Arc<BTreeMap<String, ColumnStats>>),
    Admitted(Arc<Produced<AdmittedColumns>>),
}

impl From<BTreeMap<String, ColumnStats>> for ColumnStatistics {
    fn from(columns: BTreeMap<String, ColumnStats>) -> Self {
        if columns.is_empty() {
            Self::default()
        } else {
            Self::from(Arc::new(columns))
        }
    }
}

impl From<Arc<BTreeMap<String, ColumnStats>>> for ColumnStatistics {
    fn from(columns: Arc<BTreeMap<String, ColumnStats>>) -> Self {
        let bytes =
            footprint::ordinary(&columns, &ProductionControl::uncontrolled()).map_err(Arc::new);
        Self(Columns::Ordinary(columns), bytes, None)
    }
}

impl FromIterator<(String, ColumnStats)> for ColumnStatistics {
    fn from_iter<T: IntoIterator<Item = (String, ColumnStats)>>(columns: T) -> Self {
        BTreeMap::from_iter(columns).into()
    }
}

impl ColumnStatistics {
    /// Independently retain the immutable generation using its publication-time footprint. Capture never visits columns or distribution values and never copies the population.
    pub fn capture_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, SQLError> {
        control.check()?;
        let bytes = *self.1.as_ref().map_err(|error| (**error).clone())?;
        let bytes = bytes
            .checked_add(self.2.as_ref().map_or(0, |indexes| indexes.bytes))
            .ok_or(uqa_core::memory::MemoryError::SizeOverflow)?;
        let memory = control.reserve(bytes)?;
        Ok(control.finish(self.clone(), memory)?)
    }

    pub fn len(&self) -> usize {
        match &self.0 {
            Columns::Empty => 0,
            Columns::Ordinary(columns) => columns.len(),
            Columns::Admitted(columns) => columns.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A tree-wide distribution alone cannot describe a parent's heap.
    pub(crate) fn local(&self, name: &str) -> Option<&ColumnStats> {
        let stats = self.get(name)?;
        if stats.inherited == Some(true) {
            stats.local_stats.as_deref()
        } else {
            Some(stats)
        }
    }

    pub(crate) fn local_average_width(&self, name: &str) -> Option<u64> {
        u64::try_from(self.local(name)?.avg_width?)
            .ok()
            .filter(|width| *width > 0)
    }

    pub fn get(&self, name: &str) -> Option<&ColumnStats> {
        match &self.0 {
            Columns::Empty => None,
            Columns::Ordinary(columns) => columns.get(name),
            Columns::Admitted(columns) => columns.get(name).map(|value| &**value),
        }
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn get_key_value(&self, name: &str) -> Option<(&String, &ColumnStats)> {
        match &self.0 {
            Columns::Empty => None,
            Columns::Ordinary(columns) => columns.get_key_value(name),
            Columns::Admitted(columns) => columns
                .get_key_value(name)
                .map(|(name, value)| (&*name.0, &**value)),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &ColumnStats)> {
        let ordinary = match &self.0 {
            Columns::Ordinary(columns) => Some(columns.iter()),
            _ => None,
        };
        let admitted = match &self.0 {
            Columns::Admitted(columns) => Some(columns.iter()),
            _ => None,
        };
        ordinary.into_iter().flatten().chain(
            admitted
                .into_iter()
                .flatten()
                .map(|(name, value)| (&*name.0, &**value)),
        )
    }

    pub fn values(&self) -> impl Iterator<Item = &ColumnStats> {
        self.iter().map(|(_, value)| value)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.iter().map(|(name, _)| name)
    }

    /// Independent ordinary copy for legacy callers that explicitly request an owned map. Native planning retains this immutable handle instead.
    pub fn to_owned_map(&self) -> BTreeMap<String, ColumnStats> {
        self.iter()
            .map(|(name, stats)| (name.clone(), stats.clone()))
            .collect()
    }

    /// Construct a replacement generation before publication. Unchanged columns and new distributions are copied through their producer under the invoking allowance; no overwritten old snapshot is retained as an ownership placeholder.
    pub fn with_replacements(
        &self,
        replacements: &Self,
        control: ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        self.copy_entries(
            self.iter()
                .filter(|(name, _)| !replacements.contains_key(name))
                .chain(replacements.iter())
                .map(|(name, stats)| (name.as_str(), stats)),
            control,
        )
    }

    /// The distribution belongs to the attribute that produced it. Rebind
    /// its name on RENAME or retire it on DROP before the name can be reused.
    pub fn with_column_binding(
        &self,
        column: &str,
        renamed_to: Option<&str>,
        control: ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        if renamed_to == Some(column) || !self.contains_key(column) {
            return Ok(self.clone());
        }
        self.copy_entries(
            self.iter().filter_map(|(name, stats)| {
                if name == column {
                    renamed_to.map(|new_name| (new_name, stats))
                } else {
                    Some((name.as_str(), stats))
                }
            }),
            control,
        )
    }

    fn copy_entries<'a>(
        &self,
        entries: impl Iterator<Item = (&'a str, &'a ColumnStats)>,
        control: ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut output = Builder::new(control);
        for (name, stats) in entries {
            control.check()?;
            output.insert(name, copy::column(stats, control)?)?;
        }
        let mut output = output.finish()?;
        output.2.clone_from(&self.2);
        Ok(output)
    }

    /// Tag this generation's population inheritance provenance and merge local/prior distributions under the invoking allowance.
    /// When a sample is empty (`row_count == 0`), prior non-empty distributions are preserved with `row_count = 0` and `distribution_row_count = Some(prior_rows)` (matching PostgreSQL 18 while recording the newly observed empty relation size).
    /// When a non-empty hierarchy has a zero-row local sample, a prior entry is reused as local only when its provenance establishes that it was local (`local_stats` or `inherited == Some(false)`).
    pub fn with_population_metadata(
        &self,
        inherited: bool,
        local: Option<&Self>,
        previous: Option<&Self>,
        control: ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut output = Builder::new(control);
        for (name, stats) in self.iter() {
            control.check()?;
            if stats.row_count == 0 {
                if let Some(prior) = previous.and_then(|map| map.get(name)) {
                    if inherited {
                        let prior_dist = prior.effective_distribution_row_count();
                        if prior_dist > 0 || prior.local_stats.is_some() {
                            let (mut preserved_stats, memory) =
                                copy::column(prior, control)?.into_parts();
                            preserved_stats.row_count = 0;
                            preserved_stats.distribution_row_count =
                                (prior_dist > 0).then_some(prior_dist);
                            output.insert(name, control.finish(preserved_stats, memory)?)?;
                            continue;
                        }
                    } else if let Some(preserved) = prior
                        .local_stats
                        .as_deref()
                        .filter(|local_prior| local_prior.effective_distribution_row_count() > 0)
                        .or_else(|| {
                            (prior.inherited != Some(true)
                                && prior.local_stats.is_none()
                                && prior.effective_distribution_row_count() > 0)
                                .then_some(prior)
                        })
                    {
                        let prior_dist = preserved.effective_distribution_row_count();
                        let (mut preserved_stats, memory) =
                            copy::column(preserved, control)?.into_parts();
                        preserved_stats.row_count = 0;
                        preserved_stats.distribution_row_count = Some(prior_dist);
                        preserved_stats.inherited = Some(false);
                        preserved_stats.local_stats = None;
                        output.insert(name, control.finish(preserved_stats, memory)?)?;
                        continue;
                    }
                }
            }
            let mut copied = copy::column(stats, control)?;
            let (mut column_stats, mut memory) = copied.into_parts();
            column_stats.distribution_row_count = None;
            column_stats.inherited = Some(inherited);
            column_stats.local_stats = None;
            let chosen_local = local
                .and_then(|map| map.get(name))
                .filter(|local_stats| local_stats.row_count > 0)
                .or_else(|| {
                    if !inherited || stats.row_count == 0 || local.is_none() {
                        return None;
                    }
                    let prior = previous?.get(name)?;
                    if let Some(prior_local) = prior
                        .local_stats
                        .as_deref()
                        .filter(|prior_local| prior_local.effective_distribution_row_count() > 0)
                    {
                        Some(prior_local)
                    } else if prior.inherited == Some(false)
                        && prior.local_stats.is_none()
                        && prior.effective_distribution_row_count() > 0
                    {
                        Some(prior)
                    } else {
                        None
                    }
                });
            if let Some(local_stats) = chosen_local {
                let box_memory = control.reserve(size_of::<ColumnStats>())?;
                let local_copied = copy::column(local_stats, control)?;
                let (mut local_value, local_memory) = local_copied.into_parts();
                local_value.row_count = local_stats.effective_distribution_row_count();
                local_value.distribution_row_count = None;
                local_value.inherited = Some(false);
                local_value.local_stats = None;
                memory = control.combine(memory, box_memory);
                memory = control.combine(memory, local_memory);
                column_stats.local_stats = Some(Box::new(local_value));
            }
            copied = control.finish(column_stats, memory)?;
            output.insert(name, copied)?;
        }
        output.finish()
    }

    /// Standalone statistics builders detach before changing a shared generation. Native publication uses the admitted producer.
    pub(super) fn insert(&mut self, name: String, stats: ColumnStats) {
        if !matches!(self.0, Columns::Ordinary(_)) {
            *self = Self::from(Arc::new(self.to_owned_map())).with_indexes_from(self);
        }
        let Columns::Ordinary(columns) = &mut self.0 else {
            unreachable!()
        };
        let detached = Arc::strong_count(columns) != 1;
        let columns = Arc::make_mut(columns);
        if let Some(bytes) = self.1.as_ref().ok().copied().filter(|_| !detached) {
            use std::collections::btree_map::Entry;
            self.1 = match columns.entry(name) {
                Entry::Occupied(mut entry) => {
                    let bytes =
                        footprint::replacement(bytes, entry.key(), Some(entry.get()), &stats);
                    entry.insert(stats);
                    bytes
                }
                Entry::Vacant(entry) => {
                    let bytes = footprint::replacement(bytes, entry.key(), None, &stats);
                    entry.insert(stats);
                    bytes
                }
            }
            .map_err(Arc::new);
            return;
        }
        columns.insert(name, stats);
        self.1 = footprint::ordinary(columns, &ProductionControl::uncontrolled()).map_err(Arc::new);
    }
}

impl std::ops::Index<&str> for ColumnStatistics {
    type Output = ColumnStats;
    fn index(&self, name: &str) -> &Self::Output {
        self.get(name).expect("missing column statistics")
    }
}

impl std::fmt::Debug for ColumnStatistics {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}
