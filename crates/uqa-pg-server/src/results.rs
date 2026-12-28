//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::{memory::ProductionControl, Value};
use uqa_engine::sql::{format_postgres_text, postgres_result_type};
use uqa_engine::Engine;
use uqa_pg_wire::{BackendMessage, ErrorOrNotice, FieldDescription, FormatCode, NoticeSeverity};
use uqa_sql::{ColumnType, NoticeLevel, SQLError, SQLResult, SQLResultKind};

use crate::transport::Transport;
use crate::ServerError;

pub(crate) fn fields(
    columns: &[String],
    types: &[Option<ColumnType>],
    formats: &[FormatCode],
) -> Result<Vec<FieldDescription>, SQLError> {
    columns
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let ty = field_type(types, index)?;
            let metadata = postgres_result_type(ty);
            Ok(FieldDescription {
                name: name.clone(),
                table_oid: 0,
                column_attribute_number: 0,
                type_oid: metadata.type_oid,
                type_size: metadata.type_size,
                type_modifier: metadata.type_modifier,
                format: format_at(formats, index),
            })
        })
        .collect()
}

fn format_at(formats: &[FormatCode], index: usize) -> FormatCode {
    formats.get(index).copied().unwrap_or(FormatCode::Text)
}

fn field_type(types: &[Option<ColumnType>], index: usize) -> Result<&ColumnType, SQLError> {
    types
        .get(index)
        .and_then(Option::as_ref)
        .ok_or_else(|| SQLError::Internal(format!("result column {index} has no bound SQL type")))
}

pub(crate) fn send_rows(
    transport: &mut Transport,
    engine: &Engine,
    result: &SQLResult,
    formats: &[FormatCode],
    rows: std::ops::Range<usize>,
) -> Result<(), ServerError> {
    let control = ProductionControl::uncontrolled();
    let catalog = uqa_sql::expr::EngineValueCatalog(engine);
    if rows.start == 0 && !rows.is_empty() {
        for (index, format) in formats.iter().enumerate() {
            if *format == FormatCode::Binary {
                uqa_sql::result::select_postgres_binary_output(
                    field_type(&result.column_types, index)?,
                    &control,
                )?;
            }
        }
    }
    for row in rows {
        let values = (0..result.columns.len())
            .map(|column| {
                let value = result.value_at(row, column).ok_or_else(|| {
                    SQLError::Internal("result row has no positional value".into())
                })?;
                if matches!(value, Value::Null) {
                    return Ok(None);
                }
                let ty = field_type(&result.column_types, column)?;
                let bytes = match format_at(formats, column) {
                    FormatCode::Text => format_postgres_text(value, ty, Some(engine))?.into_bytes(),
                    FormatCode::Binary => {
                        uqa_sql::result::format_postgres_binary_with_catalog_and_control(
                            value,
                            ty,
                            Some(&catalog),
                            &control,
                        )?
                        .into_uncontrolled()
                        .map_err(|_| SQLError::Internal("ordinary binary output owner".into()))?
                    }
                };
                Ok(Some(bytes))
            })
            .collect::<Result<Vec<_>, SQLError>>()?;
        transport.send(&BackendMessage::DataRow(values))?;
    }
    Ok(())
}

pub(crate) fn completion(result: &SQLResult) -> BackendMessage {
    match &result.command_tag {
        Some(tag) => BackendMessage::CommandComplete(tag.clone()),
        None => BackendMessage::EmptyQueryResponse,
    }
}

pub(crate) fn send_result(
    transport: &mut Transport,
    engine: &Engine,
    result: &SQLResult,
) -> Result<(), ServerError> {
    match result.kind {
        SQLResultKind::Rows => {
            transport.send(&BackendMessage::RowDescription(fields(
                &result.columns,
                &result.column_types,
                &[],
            )?))?;
            send_rows(transport, engine, result, &[], 0..result.rows.len())?;
        }
        SQLResultKind::Command => {}
        SQLResultKind::Unknown => {
            return Err(
                SQLError::Internal("SQL result descriptor presence is unknown".into()).into(),
            );
        }
    }
    transport.send(&completion(result))
}

pub(crate) fn send_notices(
    transport: &mut Transport,
    notices: Vec<uqa_sql::SQLNotice>,
) -> Result<(), ServerError> {
    for notice in notices {
        let mut response = ErrorOrNotice::error(notice.sqlstate, notice.message);
        response.severity = match notice.level {
            NoticeLevel::Debug => NoticeSeverity::Debug,
            NoticeLevel::Log => NoticeSeverity::Log,
            NoticeLevel::Info => NoticeSeverity::Info,
            NoticeLevel::Notice => NoticeSeverity::Notice,
            NoticeLevel::Warning => NoticeSeverity::Warning,
        };
        response.detail = notice.detail;
        response.hint = notice.hint;
        object_fields(&mut response, notice.objects.as_deref());
        transport.send(&BackendMessage::NoticeResponse(response))?;
    }
    Ok(())
}

fn object_fields(response: &mut ErrorOrNotice, names: Option<&uqa_sql::error::DiagnosticObjects>) {
    if let Some(names) = names {
        response.schema.clone_from(&names.schema);
        response.table.clone_from(&names.table);
        response.column.clone_from(&names.column);
        response.data_type.clone_from(&names.data_type);
        response.constraint.clone_from(&names.constraint);
    }
}

pub(crate) fn sql_error(error: &SQLError) -> ErrorOrNotice {
    let mut response = ErrorOrNotice::error(error.sqlstate().unwrap_or("XX000"), error.to_string());
    object_fields(&mut response, error.objects());
    response.detail = error.detail().map(str::to_owned);
    response.where_ = error.context().map(str::to_owned);
    response.hint = error.hint().map(str::to_owned);
    response.position = error.position().and_then(|value| value.try_into().ok());
    response.internal_position = error
        .internal_position()
        .and_then(|value| value.try_into().ok());
    response.internal_query = error.internal_query().map(str::to_owned);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routine_diagnostics_keep_internal_and_client_cursors_separate() {
        let error = SQLError::InternalPosition {
            source: Box::new(SQLError::UnknownColumn("missing".into())),
            position: 8,
            query: "SELECT missing".into(),
        }
        .with_context("SQL function");
        let response = sql_error(&error);
        assert_eq!(response.position, None);
        assert_eq!(response.internal_position, Some(8));
        assert_eq!(response.internal_query.as_deref(), Some("SELECT missing"));
        assert_eq!(response.where_.as_deref(), Some("SQL function"));
        let encoded = BackendMessage::ErrorResponse(response).encode().unwrap();
        assert!(encoded.windows(4).any(|bytes| bytes == b"p8\0q"));
        assert!(encoded
            .windows(16)
            .any(|bytes| bytes == b"qSELECT missing\0"));
    }

    #[test]
    fn preserves_parser_diagnostic_fields() {
        let mut error = uqa_sql::parse_statements("SELECT )").unwrap_err();
        let SQLError::ParseDiagnostic(diagnostic) = &mut error else {
            panic!("expected original parser diagnostic");
        };
        diagnostic.detail = Some("parser detail".into());
        diagnostic.hint = Some("parser hint".into());
        let error = error
            .with_context("SQL function \"inner\" statement 1")
            .with_context("PL/pgSQL function outer(integer) line 3 at RETURN");
        let response = sql_error(&error);
        assert_eq!(response.detail.as_deref(), Some("parser detail"));
        assert_eq!(response.hint.as_deref(), Some("parser hint"));
        assert_eq!(response.position, Some(8));
        assert_eq!(response.code, "42601");
        assert_eq!(
            response.where_.as_deref(),
            Some(
                "SQL function \"inner\" statement 1\nPL/pgSQL function outer(integer) line 3 at RETURN"
            )
        );
    }
}
