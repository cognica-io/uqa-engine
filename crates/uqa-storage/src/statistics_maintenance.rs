//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable statistics-maintenance state and evaluated concurrent counter changes.

use crate::{CatalogFacade, StorageBackendResult};
use serde::{Deserialize, Serialize};

mod image;
mod stored;
pub use image::StatisticsMaintenanceImageReader;

/// Resolved maintenance settings for one table. The snapshot owns the
/// settings and the durable counters continue to advance while disabled.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnalyzePolicy {
    pub enabled: bool,
    pub threshold: Option<i32>,
    pub scale_factor: Option<f64>,
}

impl Default for AnalyzePolicy {
    fn default() -> Self {
        Self {
            enabled: uqa_core::catalog_statistics::AUTOMATIC_ANALYZE_ENABLED,
            threshold: None,
            scale_factor: None,
        }
    }
}

impl AnalyzePolicy {
    fn change_threshold(self, rows: u64) -> u64 {
        // An empty sample has no distribution to reuse on the first insert.
        if rows == 0 && self.threshold.is_none() {
            return 0;
        }
        let base = self
            .threshold
            .unwrap_or(uqa_core::catalog_statistics::ANALYZE_THRESHOLD);
        let scale = self
            .scale_factor
            .unwrap_or(uqa_core::catalog_statistics::ANALYZE_SCALE_FACTOR);
        (f64::from(base) + scale * rows as f64) as u64
    }
}

#[cfg(test)]
mod tests;

/// Transactional maintenance metadata. Existing column statistics remain
/// available while this record tracks changes awaiting a replacement.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StatisticsMaintenance {
    object_id: Option<[u8; 16]>,
    generation: u64,
    changes: u64,
    dirty_since_ms: u64,
    analyzed_rows: Option<u64>,
    statistics_format: u32,
    /// The commit sequence the last analysis sampled at, where its provider numbers commits: every commit up to it is in the statistics. A record without it says nothing about what its analysis saw.
    #[serde(skip_serializing_if = "Option::is_none")]
    analyzed_at: Option<u64>,
    /// Identity of the last analysis, independent of later counter increments.
    /// Legacy records acquire it on their next completed analysis.
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis_generation: Option<u64>,
    /// Heap population observed by CREATE INDEX or a published ANALYZE. It is independent of the maintenance worker's dirty counters.
    #[serde(skip_serializing_if = "Option::is_none")]
    relation_rows: Option<u64>,
    /// Logical pages in the same heap sample as the tuple estimate.
    #[serde(skip_serializing_if = "Option::is_none")]
    relation_pages: Option<u32>,
    /// Cumulative changes included in the published sample. Adding the pending
    /// count gives the same total before and after a collection.
    covered_changes: u64,
}

impl StatisticsMaintenance {
    /// Capture the complete inline maintenance record without allocating or recomputing its eligibility or clock state.
    pub fn clone_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, uqa_core::ValueRetentionError> {
        control.finish(
            Self {
                object_id: self.object_id,
                generation: self.generation,
                changes: self.changes,
                dirty_since_ms: self.dirty_since_ms,
                analyzed_rows: self.analyzed_rows,
                statistics_format: self.statistics_format,
                analyzed_at: self.analyzed_at,
                analysis_generation: self.analysis_generation,
                relation_rows: self.relation_rows,
                relation_pages: self.relation_pages,
                covered_changes: self.covered_changes,
            },
            control.empty_reservation(),
        )
    }

    pub const KEY_PREFIX: &'static str = "uqa.statistics.maintenance.v1:";

    pub fn key(table: &str) -> String {
        format!("{}{table}", Self::KEY_PREFIX)
    }

    pub fn load(catalog: &dyn CatalogFacade, table: &str) -> StorageBackendResult<Self> {
        catalog
            .get_metadata(&Self::key(table))?
            .map(|json| serde_json::from_str(&json).map_err(Into::into))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    pub fn load_for(
        catalog: &dyn CatalogFacade,
        table: &str,
        object_id: [u8; 16],
    ) -> StorageBackendResult<Self> {
        let state = Self::load(catalog, table)?;
        Ok(state.for_object(object_id))
    }

    fn for_object(self, object_id: [u8; 16]) -> Self {
        if self.object_id.is_some_and(|stored| stored != object_id) {
            Self::default()
        } else {
            self
        }
    }

    pub fn save(&self, catalog: &dyn CatalogFacade, table: &str) -> StorageBackendResult<()> {
        catalog.save_statistics_maintenance(table, self)
    }

    pub fn relation_rows(&self) -> Option<u64> {
        self.relation_rows
    }

    pub fn record_relation_rows(&mut self, object_id: [u8; 16], rows: u64) {
        self.object_id = Some(object_id);
        self.relation_rows = Some(rows);
        self.relation_pages = None;
    }

    pub fn record_relation_size(&mut self, object_id: [u8; 16], rows: u64, pages: u32) {
        self.record_relation_rows(object_id, rows);
        self.relation_pages = Some(pages);
    }

    pub fn relation_pages(&self) -> Option<u32> {
        self.relation_pages
    }

    pub fn dirty(&self) -> bool {
        self.changes != 0
    }

    pub fn missing(&self, statistics_empty: bool) -> bool {
        self.analyzed_rows.is_none() && statistics_empty
    }

    pub fn invalidates_existing_statistics(&self) -> bool {
        // A heap or descriptor rewrite can retire an estimate without modifying a row. Older samples with no generation still use their modification count.
        self.analyzed_rows.is_some()
            && (self.dirty()
                || self
                    .analysis_generation
                    .is_some_and(|sample| sample != self.generation))
    }

    /// Whether statistics need collection at the given observation time.
    /// A pending change has no time-based expiry. The clock remains part of
    /// the public scheduling API and the record retains the first change time.
    pub fn due(&self, missing: bool, _now: u64, statistics_format: u32) -> bool {
        self.due_with(AnalyzePolicy::default(), missing, statistics_format)
    }

    pub fn due_with(&self, policy: AnalyzePolicy, missing: bool, statistics_format: u32) -> bool {
        policy.enabled
            && (self.statistics_format != statistics_format
                || missing
                || self.changes > policy.change_threshold(self.analyzed_rows.unwrap_or_default()))
    }

    /// The next opportunity is either immediate or requires a new publication
    /// or a committed change. A later poll cannot make a stable record due.
    pub fn next_due_at(&self, missing: bool, now: u64, statistics_format: u32) -> Option<u64> {
        self.due(missing, now, statistics_format).then_some(now)
    }

    /// A commit must always publish its count. The worker can defer attention
    /// when an already dirty table stays on the same side of the threshold.
    pub fn defers(&self, unrecorded: u64, _now: u64) -> bool {
        self.defers_with(AnalyzePolicy::default(), unrecorded)
    }

    pub fn defers_with(&self, policy: AnalyzePolicy, unrecorded: u64) -> bool {
        if !policy.enabled {
            return true;
        }
        let threshold = policy.change_threshold(self.analyzed_rows.unwrap_or_default());
        self.dirty()
            && (self.changes > threshold || self.changes.saturating_add(unrecorded) <= threshold)
    }

    pub fn analyzed_for(
        catalog: &dyn CatalogFacade,
        table: &str,
        object_id: [u8; 16],
        rows: u64,
        statistics_format: u32,
        sampled_at: Option<u64>,
    ) -> StorageBackendResult<()> {
        let mut state = Self::load_for(catalog, table, object_id)?;
        state.analyzed(object_id, rows, statistics_format, sampled_at)?;
        state.record_relation_rows(object_id, rows);
        state.save(catalog, table)
    }

    /// Record a completed analysis of `rows` rows, which covers every change counted before it. `sampled_at` is the commit sequence its sample read at, or `None` when that is not known.
    pub fn analyzed(
        &mut self,
        object_id: [u8; 16],
        rows: u64,
        statistics_format: u32,
        sampled_at: Option<u64>,
    ) -> StorageBackendResult<()> {
        let covered = u64::try_from(self.total_changes()).map_err(|_| {
            crate::StorageBackendError::Other("statistics change count overflow".into())
        })?;
        self.advance_generation()?;
        self.object_id = Some(object_id);
        self.covered_changes = covered;
        self.analysis_generation = Some(self.generation);
        self.changes = 0;
        self.dirty_since_ms = 0;
        self.analyzed_rows = Some(rows);
        self.statistics_format = statistics_format;
        self.analyzed_at = sampled_at;
        Ok(())
    }

    /// Whether the last analysis sampled every commit up to `through`.
    pub fn covers(&self, through: Option<u64>) -> bool {
        matches!((self.analyzed_at, through), (Some(at), Some(through)) if through <= at)
    }

    // Generation zero precedes every analysis. A legacy sample can acquire
    // that marker on invalidation without becoming a new publication.
    fn publication(&self) -> u64 {
        self.analysis_generation.unwrap_or_default()
    }

    /// Row changes retain the last statistics publication. Another analysis
    /// replaces it even when the resulting estimates happen to be identical.
    pub fn same_analysis(&self, other: &Self) -> bool {
        self.publication() == other.publication()
            && self.analyzed_at == other.analyzed_at
            && self.analyzed_rows == other.analyzed_rows
            && self.statistics_format == other.statistics_format
    }

    /// Publish this sample's reset over changes recorded since `before`. The caller
    /// must first verify that the relation and its last statistics publication
    /// still have the captured identities. A changed data generation can also
    /// represent writes retained privately by their sessions: keep one pending
    /// change in that case so their absence from the counter cannot mark the
    /// sampled statistics current. The counter is a maintenance estimate.
    pub fn merge_sample(
        &self,
        before: &Self,
        current: &Self,
        data_changed: bool,
        now: u64,
    ) -> StorageBackendResult<Option<Self>> {
        let Some(mut merged) = Self::merge(before, self, current)
            .map_err(crate::mvcc::VersionError::into_storage_error)?
        else {
            return Ok(None);
        };
        if data_changed && !merged.dirty() {
            merged.changes = 1;
            merged.dirty_since_ms = now;
        }
        Ok(Some(merged))
    }

    fn advance_generation(&mut self) -> StorageBackendResult<()> {
        self.generation = self.generation.checked_add(1).ok_or_else(|| {
            crate::StorageBackendError::Other("statistics generation space exhausted".into())
        })?;
        Ok(())
    }

    pub fn record_changes(
        &mut self,
        object_id: [u8; 16],
        count: u64,
        previous_rows: Option<u64>,
        now: u64,
    ) -> StorageBackendResult<()> {
        self.object_id = Some(object_id);
        if self.analyzed_rows.is_none() {
            self.analyzed_rows = previous_rows;
        }
        if self.analyzed_rows.is_some() {
            self.analysis_generation.get_or_insert_default();
        }
        self.advance_generation()?;
        if count != 0 && !self.dirty() {
            self.dirty_since_ms = now;
        }
        self.changes = self.changes.checked_add(count).ok_or_else(|| {
            crate::StorageBackendError::Other("statistics change count overflow".into())
        })?;
        Ok(())
    }

    /// Encode the fixed-size state under the same budget and cancellation control as its record.
    pub fn encode(
        &self,
        control: &crate::read_control::StorageReadControl,
    ) -> crate::mvcc::VersionResult<uqa_core::memory::BudgetedVec<u8>> {
        crate::key_value::record_json::encode(self, control)
    }

    fn total_changes(&self) -> u128 {
        u128::from(self.covered_changes) + u128::from(self.changes)
    }

    /// Publish the transaction's sample when it analyzed, otherwise retain the
    /// committed sample. The selected sample covers its own branch's writes up
    /// to collection. Add every write on the other branch since their common
    /// snapshot, including writes already covered by a competing collection.
    pub fn merge(
        before: &Self,
        after: &Self,
        current: &Self,
    ) -> crate::mvcc::VersionResult<Option<Self>> {
        use crate::mvcc::VersionError;
        if before
            .object_id
            .is_some_and(|id| Some(id) != after.object_id)
            || current
                .object_id
                .is_some_and(|id| Some(id) != after.object_id)
            || after.generation < before.generation
        {
            return Ok(None);
        }
        let generation = current
            .generation
            .checked_add(after.generation - before.generation)
            .ok_or(VersionError::InvalidEncoding(
                "statistics generation space exhausted",
            ))?;
        // A worker can collect before a writer commits, then save its
        // rebased sample in a transaction that already sees the write.
        // Compare publications, since writes alone advance the record clock.
        let published = after.publication() != before.publication();
        let (sample, other) = if published {
            (after, current)
        } else {
            (current, after)
        };
        let Some(additional) = other.total_changes().checked_sub(before.total_changes()) else {
            return Ok(None);
        };
        let changes = u64::try_from(u128::from(sample.changes) + additional)
            .map_err(|_| VersionError::InvalidEncoding("statistics change count overflow"))?;
        let population = if published
            || (after.relation_rows, after.relation_pages)
                != (before.relation_rows, before.relation_pages)
        {
            after
        } else {
            current
        };
        // Two independent analyses can have identical estimates and local
        // generations. Order their publications while retaining later writes.
        let analysis_generation =
            if published && current.publication() != before.publication() {
                let Some(elapsed) = current.generation.checked_sub(before.generation) else {
                    return Ok(None);
                };
                Some(after.publication().checked_add(elapsed).ok_or(
                    VersionError::InvalidEncoding("statistics generation space exhausted"),
                )?)
            } else {
                sample.analysis_generation.or(after.analysis_generation)
            };
        Ok(Some(Self {
            object_id: after.object_id,
            generation,
            changes,
            covered_changes: sample.covered_changes,
            dirty_since_ms: if changes == 0 {
                0
            } else {
                [after.dirty_since_ms, current.dirty_since_ms]
                    .into_iter()
                    .filter(|time| *time != 0)
                    .min()
                    .unwrap_or(0)
            },
            analyzed_rows: sample.analyzed_rows.or(after.analyzed_rows),
            statistics_format: sample.statistics_format,
            relation_rows: population.relation_rows,
            relation_pages: population.relation_pages,
            analyzed_at: sample.analyzed_at,
            analysis_generation,
        }))
    }
}
