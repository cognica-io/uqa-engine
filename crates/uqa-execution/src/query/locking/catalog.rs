//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Recheck catalog tuple images from the two immutable generations visible to a locking statement.

use std::sync::Arc;

use crate::catalog::{context::CatalogContext, CatalogReadView, RelationNameResolution};
use crate::row_locks::shared_objects::CatalogTupleKey;
use uqa_core::memory::{OwnedMap, Produced, ProductionControl, ProductionVec};
use uqa_core::Value;
use uqa_sql::{catalog::VirtualRelation, ResultRow, SQLError};

pub(super) type CatalogImage = Arc<Produced<Vec<(String, Value)>>>;

#[derive(Default)]
pub(super) struct CatalogTupleImages {
    snapshot: Option<CatalogReadView>,
    relations: OwnedMap<i64, OwnedMap<CatalogTupleKey, CatalogImage>>,
}

impl CatalogTupleImages {
    /// Index a relation once per retained generation, only when tuple substitution needs its full contents.
    pub(super) fn get(
        &mut self,
        projection: &CatalogContext<'_>,
        view: &CatalogReadView,
        resolution: &RelationNameResolution,
        storage: &str,
        key: &CatalogTupleKey,
        control: &ProductionControl<'_>,
    ) -> Result<Option<CatalogImage>, SQLError> {
        control.check()?;
        if self
            .snapshot
            .as_ref()
            .is_none_or(|old| !std::ptr::eq(old.snapshot(), view.snapshot()))
        {
            self.relations = OwnedMap::new();
            self.snapshot = Some(view.clone());
        }
        let relation = VirtualRelation::from_qualified_name(storage)
            .ok_or_else(|| SQLError::Internal(format!("unknown catalog tuple source {storage}")))?;
        let oid = relation.oid();
        if let Some(rows) = self.relations.get(&oid) {
            return Ok(rows.get(key).cloned());
        }
        let columns = relation
            .tuple_key_columns()
            .expect("catalog tuple descriptor");
        let projected = crate::catalog::projection::build_info_schema_rows(
            projection,
            view,
            resolution,
            projection.session,
            storage,
        )?
        .ok_or_else(|| SQLError::Internal(format!("catalog {storage} has no projection")))?;
        let mut rows = OwnedMap::new();
        for row in projected {
            control.check()?;
            let key = CatalogTupleKey::from_row(relation, columns, &row)?;
            // Each map node owns the retained bytes of its composite key through its row image.
            let key_memory = match &key {
                CatalogTupleKey::Oid { .. } => control.empty_reservation(),
                CatalogTupleKey::Named { name, .. } => {
                    control.reserve(name.len() + 2 * size_of::<usize>())?
                }
            };
            let image = retain_image(row, key_memory, control)?;
            if let Some(budget) = control.budget() {
                rows.insert_budgeted(key, image, budget)?;
            } else {
                rows.insert(key, image);
            }
        }
        let selected = rows.get(key).cloned();
        if let Some(budget) = control.budget() {
            self.relations.insert_budgeted(oid, rows, budget)?;
        } else {
            self.relations.insert(oid, rows);
        }
        Ok(selected)
    }
}

fn retain_image(
    row: ResultRow,
    key_memory: Option<uqa_core::memory::MemoryReservation>,
    control: &ProductionControl<'_>,
) -> Result<CatalogImage, SQLError> {
    let mut fields = ProductionVec::new(*control);
    fields.reserve(row.len())?;
    for (name, value) in row {
        let name_memory = control.reserve(name.capacity())?;
        let (value, value_memory) = control.retain_external_value(value)?.into_parts();
        fields.push_produced(
            control.finish((name, value), control.combine(name_memory, value_memory))?,
        )?;
    }
    let (fields, memory) = fields.finish()?.into_parts();
    Ok(control
        .finish(fields, control.combine(memory, key_memory))?
        .into_shared(control)?)
}
