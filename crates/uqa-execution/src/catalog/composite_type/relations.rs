//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation row types share their owning relation's catalog identity and live columns.

use crate::catalog::{context::CatalogContext, CatalogReadView};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ColumnType, CompositeTypeReference},
    catalog::relation_oids::RelationCatalogOids,
    expr::composites::CompositeTypeDescriptor,
    SQLError,
};

mod production;
pub use production::{descriptor_input, descriptor_with_control};

// Catalog relations have fixed identities. Their live columns are produced
// from the same descriptors as pg_class, pg_type and pg_attribute.
struct CatalogRow {
    identity: RelationIdentity,
    descriptor: &'static uqa_sql::catalog::SystemCatalogDescriptor,
}

static CATALOG_ROWS: std::sync::LazyLock<Vec<CatalogRow>> = std::sync::LazyLock::new(|| {
    uqa_sql::catalog::catalog_descriptors()
        .map(|descriptor| {
            let relation = descriptor.relation;
            CatalogRow {
                identity: RelationIdentity::new(relation.namespace(), relation.name()),
                descriptor,
            }
        })
        .collect()
});

fn definitions(
    catalog: &CatalogReadView,
) -> impl Iterator<Item = (&RelationIdentity, RelationCatalogOids, Option<&str>)> {
    let snapshot = catalog.snapshot();
    snapshot
        .tables
        .iter()
        .map(|(identity, table)| {
            (
                identity,
                table.catalog_oids,
                table.row_type_array_name.as_deref(),
            )
        })
        .chain(snapshot.definitions.views.iter().map(|(identity, view)| {
            (
                identity,
                view.relation_oids(),
                view.definition.row_type_array_name.as_deref(),
            )
        }))
        .chain(
            snapshot
                .definitions
                .foreign_tables
                .iter()
                .map(|(identity, table)| {
                    (
                        identity,
                        table.relation_oids(),
                        table.row_type_array_name.as_deref(),
                    )
                }),
        )
        .chain(
            CATALOG_ROWS
                .iter()
                .map(|row| (&row.identity, row.descriptor.relation_oids(), None)),
        )
}

pub(crate) fn array_element(catalog: &CatalogReadView, oid: u32) -> Option<u32> {
    definitions(catalog).find_map(|(_, oids, _)| {
        (oids.array_type == Some(oid))
            .then_some(oids.row_type)
            .flatten()
    })
}

pub(crate) fn by_name(catalog: &CatalogReadView, schema: &str, name: &str) -> Option<ColumnType> {
    by_name_with_control(
        catalog,
        schema,
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary relation type projection cannot be cancelled or limited")
    .map(|value| value.into_uncontrolled().expect("ordinary type projection"))
}

pub(crate) fn by_oid_with_control(
    catalog: &CatalogReadView,
    oid: u32,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
    for (identity, oids, _) in definitions(catalog) {
        control.check()?;
        let array = if oids.row_type == Some(oid) {
            false
        } else if oids.array_type == Some(oid) {
            true
        } else {
            continue;
        };
        let Some(reference) = oids.row_type_reference_with_control(identity, control)? else {
            return Ok(None);
        };
        let (reference, memory) = reference.into_parts();
        let ty = control.finish(ColumnType::Composite(reference), memory)?;
        return if array {
            ColumnType::array_with_control(ty, control)
                .map(Some)
                .map_err(Into::into)
        } else {
            Ok(Some(ty))
        };
    }
    Ok(None)
}

pub(crate) fn by_name_with_control(
    catalog: &CatalogReadView,
    schema: &str,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
    let selected = crate::catalog::selection_work::inline(select_name_from(
        catalog,
        schema,
        name,
        control,
        &mut (),
    ))?;
    selected
        .map(|selected| selected.project(control))
        .transpose()
        .map(Option::flatten)
}

pub(in crate::catalog) struct NamedRelationType<'a> {
    pub identity: &'a RelationIdentity,
    pub oids: RelationCatalogOids,
    pub array: bool,
}
impl NamedRelationType<'_> {
    pub(in crate::catalog) fn project(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
        let Some(reference) = self
            .oids
            .row_type_reference_with_control(self.identity, control)?
        else {
            return Ok(None);
        };
        let (reference, memory) = reference.into_parts();
        let ty = control.finish(ColumnType::Composite(reference), memory)?;
        if self.array {
            ColumnType::array_with_control(ty, control)
                .map(Some)
                .map_err(Into::into)
        } else {
            Ok(Some(ty))
        }
    }
}

pub(in crate::catalog) async fn select_name_from<'a>(
    catalog: &'a CatalogReadView,
    schema: &str,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut impl crate::catalog::selection_work::Work,
) -> Result<Option<NamedRelationType<'a>>, SQLError> {
    use crate::catalog::selection_work::{checkpoint, equal};
    for (identity, oids, array) in definitions(catalog) {
        checkpoint(control, work).await?;
        if !equal(&identity.schema, schema, control, work).await? {
            continue;
        }
        let array = if equal(&identity.name, name, control, work).await? {
            false
        } else if oids.array_type.is_some()
            && match array {
                Some(array) => equal(array, name, control, work).await?,
                None => uqa_sql::catalog::array_type_names::default_array_type_name_matches(
                    &identity.name,
                    name,
                ),
            }
        {
            true
        } else {
            continue;
        };
        return Ok(Some(NamedRelationType {
            identity,
            oids,
            array,
        }));
    }
    Ok(None)
}

/// Selected relation descriptors and missing OIDs belong to one immutable read view.
#[derive(Default)]
pub(in crate::catalog) struct RelationDescriptorCache {
    entries: Mutex<DescriptorEntries>,
}

#[derive(Default)]
struct DescriptorEntries {
    known: BTreeMap<u32, Arc<CompositeTypeDescriptor>>,
    last_missing: Option<u32>,
}

pub fn descriptor(
    context: &CatalogContext<'_>,
    oid: u32,
) -> Result<Option<Arc<CompositeTypeDescriptor>>, SQLError> {
    let catalog = context.catalog_read_view();
    catalog
        .snapshot
        .relation_descriptors
        .get_or_try_init(oid, || descriptor_in(context, &catalog, oid))
}

impl RelationDescriptorCache {
    fn get_or_try_init(
        &self,
        oid: u32,
        build: impl FnOnce() -> Result<Option<Arc<CompositeTypeDescriptor>>, SQLError>,
    ) -> Result<Option<Arc<CompositeTypeDescriptor>>, SQLError> {
        {
            let entries = self.entries.lock();
            if let Some(descriptor) = entries.known.get(&oid) {
                return Ok(Some(Arc::clone(descriptor)));
            }
            if entries.last_missing == Some(oid) {
                return Ok(None);
            }
        }
        let descriptor = build()?;
        let mut entries = self.entries.lock();
        if let Some(descriptor) = descriptor {
            Ok(Some(Arc::clone(
                entries.known.entry(oid).or_insert(descriptor),
            )))
        } else {
            // Arbitrary absent OIDs must not grow the retained metadata cache.
            entries.last_missing = Some(oid);
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests;

fn descriptor_in(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    oid: u32,
) -> Result<Option<Arc<CompositeTypeDescriptor>>, SQLError> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let descriptor = crate::catalog::selection_work::inline(production::produce(
        context,
        catalog,
        oid,
        &control,
        &mut (),
    ))?;
    Ok(descriptor.map(|value| {
        Arc::new(
            value
                .into_uncontrolled()
                .expect("ordinary relation descriptor"),
        )
    }))
}

/// Live field positions of a named row type, including stable table numbers and a view's fixed public output positions.
pub(crate) fn attribute_numbers(
    catalog: &CatalogReadView,
    reference: &CompositeTypeReference,
) -> Result<Vec<i16>, SQLError> {
    if let Some(definition) = catalog
        .composites()
        .find(|definition| definition.oid == reference.oid)
    {
        return Ok(definition
            .live_attributes()
            .map(|attribute| attribute.number)
            .collect());
    }
    if let Some(row) = CATALOG_ROWS
        .iter()
        .find(|row| row.descriptor.row_type == reference.oid)
    {
        let names = row
            .descriptor
            .relation
            .column_names_with_control(&uqa_core::memory::ProductionControl::uncontrolled())?;
        return (0..names.len())
            .map(uqa_sql::catalog::relation_attributes::consecutive_number)
            .collect();
    }
    let identity = RelationIdentity::new(&reference.schema, &reference.name);
    let snapshot = catalog.snapshot();
    let columns = snapshot
        .tables
        .get(&identity)
        .map(|table| table.columns.as_slice())
        .or_else(|| {
            snapshot
                .definitions
                .foreign_tables
                .get(&identity)
                .map(|table| table.columns.as_slice())
        });
    if let Some(columns) = columns {
        return columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                column.attribute_number.map(Ok).unwrap_or_else(|| {
                    i16::try_from(index + 1).map_err(|_| {
                        SQLError::Internal("row type attribute number overflow".into())
                    })
                })
            })
            .collect();
    }
    if let Some(columns) = snapshot
        .definitions
        .views
        .get(&identity)
        .and_then(|view| view.output_columns.as_ref())
    {
        return (1..=columns.len())
            .map(|number| {
                i16::try_from(number)
                    .map_err(|_| SQLError::Internal("view attribute number overflow".into()))
            })
            .collect();
    }
    Err(SQLError::Internal(
        "composite constructor descriptor disappeared".into(),
    ))
}
