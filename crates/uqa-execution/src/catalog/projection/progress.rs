//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the transaction's backend statistics snapshot using the login role that owns each command.

use crate::catalog::{
    activity::{BackendConnection, CommandProgress},
    context::CatalogContext,
    CatalogReadView,
};
use uqa_core::Value;
use uqa_sql::{
    catalog::backend_progress::{
        view::{Column, View},
        ProgressCommand, PARAMETER_COUNT,
    },
    ResultRow, SQLError,
};

fn selected<T>(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    command: ProgressCommand,
    project: impl Fn(i32, &BackendConnection, Option<&CommandProgress>) -> T,
) -> Result<Vec<T>, SQLError> {
    let can_read = super::activity::can_read_details(context, catalog);
    let records = context
        .locks
        .backend_activity(context.session.backend_session_id())?;
    Ok(records
        .iter()
        .filter_map(|record| {
            let progress = record.activity.status.command.progress.as_deref()?;
            (progress.command == command).then(|| {
                let visible = can_read(record.activity.status.authenticated);
                project(
                    record.pid,
                    &record.activity.status.connection,
                    visible.then_some(progress),
                )
            })
        })
        .collect())
}

pub fn stream(
    context: &CatalogContext<'_>,
    command: ProgressCommand,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    let rows = selected(
        context,
        &context.catalog_read_view(),
        command,
        |pid, connection, progress| {
            let mut fields = Vec::with_capacity(3 + PARAMETER_COUNT);
            fields.push(Value::Int(i64::from(pid)));
            fields.push(Value::Int(connection.database().map_or(0, |(oid, _)| oid)));
            fields.push(progress.map_or(Value::Null, |p| Value::Int(i64::from(p.relation))));
            if let Some(progress) = progress {
                fields.extend(progress.parameters.into_iter().map(Value::Int));
            } else {
                fields.resize(3 + PARAMETER_COUNT, Value::Null);
            }
            crate::PhysicalRow::from_values(fields)
        },
    )?;
    Ok(crate::SQLRowStream::new(rows.into_iter().map(Ok)))
}

pub(super) fn rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    view: View,
) -> Result<Vec<ResultRow>, SQLError> {
    selected(
        context,
        catalog,
        view.command,
        |pid, connection, progress| {
            super::helpers::rows::row(view.columns.iter().map(|&column| {
                let value = match column {
                    Column::PID => Value::Int(i64::from(pid)),
                    Column::DatabaseOID => {
                        Value::Int(connection.database().map_or(0, |(oid, _)| oid))
                    }
                    Column::DatabaseName => connection
                        .database()
                        .map_or(Value::Null, |(_, name)| Value::Str(name.into())),
                    Column::RelationOID => {
                        progress.map_or(Value::Null, |p| Value::Int(i64::from(p.relation)))
                    }
                    Column::IndexBuildPhase => progress
                        .and_then(|p| {
                            uqa_sql::catalog::backend_progress::create_index::phase_name(
                                &p.parameters,
                            )
                        })
                        .map_or(Value::Null, Value::Str),
                    Column::Parameter { index, output, .. } => {
                        progress.map_or(Value::Null, |p| output.value(p.parameters[index]))
                    }
                };
                (column.name(), value)
            }))
        },
    )
}
