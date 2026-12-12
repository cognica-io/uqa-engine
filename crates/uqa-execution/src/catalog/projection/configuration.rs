//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream one host snapshot through the view and its set-returning function.

use crate::catalog::services::CatalogSession;
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    Value,
};
use uqa_sql::{catalog::server_configuration::ConfigurationView, SQLError};

fn snapshot(
    session: &dyn CatalogSession,
    view: ConfigurationView,
    control: &ProductionControl<'_>,
) -> impl Iterator<Item = Result<Vec<Value>, SQLError>> + Send + use<> {
    let records = session.configuration_records(view);
    let resources = control.capture();
    records.indices().map(move |index| {
        let control = resources.control();
        control.check()?;
        let fields = &records[index];
        let mut row = ProductionVec::new(control);
        row.reserve(fields.len())?;
        for value in fields {
            row.push_produced(control.copy_value(value)?)?;
        }
        Ok(row.finish()?.into_parts().0)
    })
}

pub(super) fn rows(
    session: &dyn CatalogSession,
    view: ConfigurationView,
) -> Result<super::CatalogRowIterator, SQLError> {
    let resources = session.catalog_row_resources()?;
    let names = view.fields().names;
    Ok(Box::new(snapshot(session, view, &resources.control()).map(
        move |values| {
            Ok(super::helpers::rows::row(
                names.iter().copied().zip(values?),
            ))
        },
    )))
}

pub fn stream(
    session: &dyn CatalogSession,
    view: ConfigurationView,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    Ok(crate::SQLRowStream::new(
        snapshot(session, view, control).map(|values| Ok(crate::PhysicalRow::from_values(values?))),
    ))
}
