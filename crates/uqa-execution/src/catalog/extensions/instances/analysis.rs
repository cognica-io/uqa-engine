//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read the selected generation through the regular record visitor. A full
//! census needs just the current page boundary and one summary per section.
use super::{
    super::{runtime::models::RecordSource, ExtensionContext},
    error,
    records::{namespace, Records},
    ExtensionPublication, StoredModelInstance,
};
use crate::catalog::named_tuples;
use std::{num::NonZeroU32, ops::Bound};
use uqa_core::memory::BudgetedVec;
use uqa_sql::{
    catalog::extensions::{SectionStatistics, StoredModelStatistics},
    SQLError,
};
use uqa_storage::{
    model_records::{ModelRead, ModelSection},
    read_control::StorageReadControl,
};

fn add(counter: &mut i64, amount: usize) -> Result<(), SQLError> {
    *counter = i64::try_from(amount)
        .ok()
        .and_then(|delta| counter.checked_add(delta))
        .ok_or_else(|| error("22003", "model statistics exceed bigint"))?;
    Ok(())
}

fn measure(
    source: &RecordSource<'_>,
    section: ModelSection,
    control: &StorageReadControl,
) -> Result<SectionStatistics, SQLError> {
    let mut observation = SectionStatistics {
        section: section.section,
        records: 0,
        key_bytes: 0,
        value_bytes: 0,
    };
    let mut boundary: Option<BudgetedVec<u8>> = None;
    loop {
        let read = ModelRead {
            section,
            start: boundary
                .as_deref()
                .map_or(Bound::Unbounded, Bound::Excluded),
            end: Bound::Unbounded,
            limit: NonZeroU32::MAX,
        };
        let mut remaining = read.limit.get();
        let mut next = None;
        source.visit(read, control, |key, value| {
            control.production_control().check()?;
            add(&mut observation.records, 1)?;
            add(&mut observation.key_bytes, key.len())?;
            add(&mut observation.value_bytes, value.len())?;
            remaining -= 1;
            if remaining == 0 {
                let mut suffix = BudgetedVec::new(control.memory());
                suffix.extend_from_slice(key)?;
                next = Some(suffix);
            }
            Ok(remaining != 0)
        })?;
        if next.is_none() {
            return Ok(observation);
        }
        boundary = next;
    }
}

pub(super) fn publish(
    registry: &dyn ExtensionPublication,
    row: &StoredModelInstance,
    next: Option<StoredModelStatistics>,
) -> Result<(), SQLError> {
    let key = row.oid.to_string();
    let current = registry.model_statistics();
    let previous = current.contains_key(&key).then_some(key.as_str());
    if previous.is_none() && next.is_none() {
        return Ok(());
    }
    let rows = named_tuples::changed(
        current,
        registry.named_tuple_storage(),
        previous,
        next.map(|value| (key.as_str(), value)),
    )?;
    registry.publish_model_statistics(rows);
    Ok(())
}

impl ExtensionContext<'_> {
    pub(super) fn analyze_model(&self, row: &StoredModelInstance) -> Result<(), SQLError> {
        let view = self.objects.catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let runtime = definitions
            .packages
            .installed_model(&definitions.installed_extensions, row)
            .map_err(|err| error("58P01", err.to_string()))?;
        let format = runtime
            .descriptor
            .format(row.format_id())
            .ok_or_else(|| error("XX001", "missing model format"))?;
        let control = self.registry.model_resources()?;
        let mut current = Records::current(self.registry);
        let source = current.source()?;
        let owner = namespace(row)?;
        let mut sections = BudgetedVec::new(control.memory());
        sections.reserve(format.sections.len())?;
        for section in &format.sections {
            let selected = RecordSource::section(owner, section);
            sections.push(measure(&source, selected, &control)?)?;
        }
        let (sections, _allowance) = sections.into_parts();
        let stats = StoredModelStatistics {
            oid: row.oid,
            object_id: row.object_id,
            index_generation: row.index_generation,
            generation: super::commands::identity("statistics generation")?,
            sections,
        };
        publish(self.registry, row, Some(stats))
    }
}
