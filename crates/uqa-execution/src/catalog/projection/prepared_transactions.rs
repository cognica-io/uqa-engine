//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the database's live prepared transaction list independently of the
//! caller's heap snapshot. Only the view joins the role and database names.

use super::helpers::rows::{row, timestamp};
use crate::catalog::context::CatalogContext;
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{
    catalog::{
        databases::BOOTSTRAP_DATABASES, prepared_transactions::Field,
        roles::inquiry::lookup_role_name_by_oid,
    },
    SQLError,
};
use uqa_storage::two_phase::PreparedTransaction;

fn value(
    transaction: &PreparedTransaction,
    field: Field,
    catalog: Option<&crate::catalog::CatalogReadView>,
    control: &ProductionControl<'_>,
) -> Result<Value, SQLError> {
    let name = |name: Option<&str>| -> Result<Value, SQLError> {
        Ok(match name {
            Some(name) => Value::Str(control.copy_text(name)?.into_parts().0),
            None => Value::Null,
        })
    };
    Ok(match (field, catalog) {
        (Field::Transaction, _) => Value::Int(i64::from(transaction.transaction.get())),
        (Field::GlobalID, _) => {
            Value::Str(control.copy_text(&transaction.global_id)?.into_parts().0)
        }
        (Field::Prepared, _) => timestamp(transaction.prepared_at),
        (Field::OwnerID, None) => Value::Int(i64::from(transaction.owner)),
        (Field::DatabaseID, None) => Value::Int(i64::from(transaction.database)),
        (Field::OwnerID, Some(view)) => name(lookup_role_name_by_oid(
            &view.snapshot().definitions.roles,
            i64::from(transaction.owner),
        ))?,
        (Field::DatabaseID, Some(_)) => name(
            BOOTSTRAP_DATABASES
                .iter()
                .find(|d| d.oid == transaction.database)
                .map(|d| d.name),
        )?,
    })
}

fn snapshot(
    context: &CatalogContext<'_>,
    view: Option<crate::catalog::CatalogReadView>,
    control: &ProductionControl<'_>,
) -> Result<impl Iterator<Item = Result<Vec<Value>, SQLError>> + Send + use<>, SQLError> {
    control.check()?;
    let entries = context.locks.prepared_transactions(control)?;
    let resources = control.capture();
    Ok(entries.map(move |entry| {
        let control = resources.control();
        control.check()?;
        Field::OUTPUT
            .iter()
            .map(|&field| value(&entry, field, view.as_ref(), &control))
            .collect()
    }))
}

pub(super) fn rows(context: &CatalogContext<'_>) -> Result<super::CatalogRowIterator, SQLError> {
    let resources = context.session.catalog_row_resources()?;
    let rows = snapshot(
        context,
        Some(context.catalog_read_view()),
        &resources.control(),
    )?;
    Ok(Box::new(rows.map(|values| {
        Ok(row(Field::OUTPUT
            .iter()
            .map(|field| field.view_column().0)
            .zip(values?)))
    })))
}

pub fn stream(
    context: &CatalogContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    Ok(crate::SQLRowStream::new(
        snapshot(context, None, control)?.map(|values| values.map(crate::PhysicalRow::from_values)),
    ))
}
