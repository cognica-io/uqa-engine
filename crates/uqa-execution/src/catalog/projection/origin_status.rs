//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The view and the record function project the same checkpoint and origin names.

use crate::catalog::context::CatalogContext;
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{catalog::record_function::CatalogRecord, SQLError};

fn snapshot(
    context: &CatalogContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<impl Iterator<Item = Result<[Value; 4], SQLError>> + Send + use<>, SQLError> {
    control.check()?;
    let (store, cancel) = context.session.replication_store()?;
    let positions = store.read(cancel)?;
    let memory = control.reserve(positions.retained_bytes())?;
    let catalog = context.catalog_read_view();
    let resources = control.capture();
    Ok(positions.into_positions().map(move |position| {
        let _retained = &memory;
        let control = resources.control();
        control.check()?;
        let mut external = Value::Null;
        for (name, id) in catalog.snapshot().definitions.replication_origins.iter() {
            control.check()?;
            if id.number() == position.origin {
                external = Value::Str(control.copy_text(name)?.into_parts().0);
                break;
            }
        }
        Ok([
            Value::Int(i64::from(position.origin.get())),
            external,
            Value::LogSequenceNumber(position.remote),
            Value::LogSequenceNumber(position.local),
        ])
    }))
}

pub(super) fn rows(context: &CatalogContext<'_>) -> Result<super::CatalogRowIterator, SQLError> {
    let resources = context.session.catalog_row_resources()?;
    Ok(Box::new(snapshot(context, &resources.control())?.map(
        |fields| {
            Ok(super::helpers::rows::row(
                CatalogRecord::ReplicationOriginStatus
                    .output_names()
                    .iter()
                    .copied()
                    .zip(fields?),
            ))
        },
    )))
}

pub fn stream(
    context: &CatalogContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    Ok(crate::SQLRowStream::new(snapshot(context, control)?.map(
        |fields| Ok(crate::PhysicalRow::from_values(Vec::from(fields?))),
    )))
}
