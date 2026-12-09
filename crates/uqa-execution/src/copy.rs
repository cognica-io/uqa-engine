//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Execute COPY byte streams through the ordinary INSERT and SELECT statement paths.
use crate::{query::output::QueryRows, statement::plan_executor::StatementOutput};
use std::io::{Read, Write};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken, Value,
};
use uqa_sql::{
    ast::{InsertStmt, ReturningAliases},
    catalog::security::table::TableACLPrivilege,
    copy::stream::{bind_relation, BoundCopyRelation, CopyCatalog},
    copy::{compile_copy, CopyDecoder, CopyDirection, CopyEncoder, CopyTarget},
    expr::EngineHook,
    SQLError, SQLParam,
};
pub trait CopyPrivileges {
    fn ensure_any_column(&self, table: &str, privilege: TableACLPrivilege) -> Result<(), SQLError>;
    fn ensure_column(
        &self,
        table: &str,
        column: &str,
        privilege: TableACLPrivilege,
    ) -> Result<(), SQLError>;
}
pub trait CopyStatements {
    fn begin_copy(
        &self,
        direction: CopyDirection,
        relation: Option<u32>,
    ) -> Option<Box<dyn CopyProgress + '_>>;
    fn insert_from(&self, target: InsertStmt, rows: &mut CopyRows<'_>) -> Result<u64, SQLError>;
    fn execute_text_with_output(
        &self,
        text: &str,
        params: &[SQLParam],
        consume: &mut dyn FnMut(StatementOutput) -> Result<(), SQLError>,
    ) -> Result<(), SQLError>;
}
/// The session owns the progress slot until the COPY statement exits.
pub trait CopyProgress {
    fn received(&self, bytes: usize);
    fn inserted(&self, tuples: u64);
    fn sent(&self, bytes: u64, tuples: u64);
}

struct Input<'a, R> {
    source: &'a mut R,
    progress: Option<&'a dyn CopyProgress>,
}

impl<R: Read> Read for Input<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let count = self.source.read(out)?;
        if count != 0 && count <= out.len() {
            if let Some(progress) = self.progress {
                progress.received(count);
            }
        }
        Ok(count)
    }
}
pub struct CopyExecutionContext<'a> {
    pub catalog: &'a dyn CopyCatalog,
    pub privileges: &'a dyn CopyPrivileges,
    pub statements: &'a dyn CopyStatements,
    pub output: &'a dyn EngineHook,
    pub memory: &'a dyn crate::query::runtime::QueryMemorySettings,
    pub cancellation: &'a CancellationToken,
}
pub fn copy_from(
    context: &CopyExecutionContext<'_>,
    statement: &str,
    input: &mut impl Read,
) -> Result<u64, SQLError> {
    let copy = compile_copy(statement)?;
    uqa_sql::copy::stream::validate_stream(&copy, CopyDirection::From)?;
    let CopyTarget::Relation {
        name: relation,
        qualifier,
        columns: requested_columns,
    } = &copy.target
    else {
        return Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: "COPY FROM requires a relation target".into(),
        });
    };
    let BoundCopyRelation {
        name: canonical,
        oid,
        columns,
    } = bind_relation(
        context.catalog,
        relation,
        qualifier,
        requested_columns,
        false,
    )?;
    if columns.is_empty() {
        context
            .privileges
            .ensure_any_column(&canonical, TableACLPrivilege::Insert)?;
    } else {
        for column in &columns {
            context
                .privileges
                .ensure_column(&canonical, column, TableACLPrivilege::Insert)?;
        }
    }
    let memory = MemoryBudget::new(context.memory.work_mem_bytes()?);
    let control = ProductionControl::new(&memory, context.cancellation, context.cancellation);
    let progress = context.statements.begin_copy(copy.direction, oid);
    let input = Input {
        source: input,
        progress: progress.as_deref(),
    };
    let mut decoder = CopyDecoder::new(input, &copy.options, &columns, control)?;
    let mut rows = CopyRows {
        schema: crate::RowSchema::new(columns.clone()),
        read_record: &mut || decoder.read_input_record(),
        progress: progress.as_deref(),
    };
    context.statements.insert_from(
        InsertStmt {
            table: canonical,
            target_relation_bound: true,
            target_qualifier: qualifier.clone(),
            target_alias: None,
            include_descendants: true,
            columns: columns.iter().cloned().map(Into::into).collect(),
            // COPY supplies explicit identity values, including GENERATED ALWAYS identities.
            overriding: Some(uqa_sql::ast::OverridingKind::SystemValue),
            with: Vec::new(),
            rows: Vec::new(),
            select_source: None,
            on_conflict: None,
            returning: Vec::new(),
            returning_aliases: ReturningAliases::default(),
        },
        &mut rows,
    )
}

/// The source of a single COPY mutation. Fields enter ordinary assignment coercion as text input.
pub struct CopyRows<'a> {
    pub(crate) schema: crate::RowSchema,
    pub(crate) progress: Option<&'a dyn CopyProgress>,
    read_record: &'a mut dyn FnMut() -> Result<Option<uqa_sql::copy::CopyInputRecord>, SQLError>,
}

impl CopyRows<'_> {
    pub(crate) fn read(&mut self) -> Result<Option<(crate::OwnedPhysicalRow, usize)>, SQLError> {
        Ok((self.read_record)()?.map(|record| {
            let values = record
                .fields
                .into_iter()
                .map(|field| field.map_or(Value::Null, Value::Str))
                .collect();
            (
                crate::OwnedPhysicalRow::new(
                    self.schema.clone(),
                    crate::PhysicalRow::from_values(values),
                ),
                record.encoded_bytes,
            )
        }))
    }
}

pub fn copy_to(
    context: &CopyExecutionContext<'_>,
    statement: &str,
    output: &mut impl Write,
) -> Result<u64, SQLError> {
    let copy = compile_copy(statement)?;
    uqa_sql::copy::stream::validate_stream(&copy, CopyDirection::To)?;
    let (query, oid) = match &copy.target {
        CopyTarget::Relation {
            name: relation,
            qualifier,
            columns: requested_columns,
        } => {
            let BoundCopyRelation {
                name: canonical,
                oid,
                columns,
            } = bind_relation(
                context.catalog,
                relation,
                qualifier,
                requested_columns,
                true,
            )?;
            if columns.is_empty() {
                context
                    .privileges
                    .ensure_any_column(&canonical, TableACLPrivilege::Select)?;
            } else {
                for column in &columns {
                    context.privileges.ensure_column(
                        &canonical,
                        column,
                        TableACLPrivilege::Select,
                    )?;
                }
            }
            let projection = columns
                .iter()
                .map(|column| uqa_sql::expr::quote_ident(column))
                .collect::<Vec<_>>()
                .join(", ");
            (format!("SELECT {projection} FROM ONLY {relation}"), oid)
        }
        CopyTarget::Query(query) => (query.clone(), None),
    };
    let progress = context.statements.begin_copy(copy.direction, oid);
    let mut row_count = 0;
    context
        .statements
        .execute_text_with_output(&query, &[], &mut |result| {
            let memory = MemoryBudget::new(context.memory.work_mem_bytes()?);
            let control =
                ProductionControl::new(&memory, context.cancellation, context.cancellation);
            let report = |bytes, tuples| {
                if let Some(progress) = progress.as_deref() {
                    progress.sent(bytes, tuples);
                }
            };
            let mut encoder =
                CopyEncoder::new(&copy.options, output, Some(context.output), control)?;
            if progress.is_some() {
                encoder.report_to(&report);
            }
            row_count = write_statement_output(result, encoder, &control)?;
            Ok(())
        })?;
    Ok(row_count)
}

pub(crate) fn write_statement_output(
    result: StatementOutput,
    encoder: CopyEncoder<'_, '_, impl Write>,
    control: &ProductionControl<'_>,
) -> Result<u64, SQLError> {
    match result {
        StatementOutput::Command(result) => {
            let count = copy_row_count(result.rows.len())?;
            encoder.write_result(&result)?;
            Ok(count)
        }
        StatementOutput::Mutation(result) => {
            let count = copy_row_count(result.row_count())?;
            let schema = result.schema.clone();
            write_copy_batches(
                schema.columns(),
                schema.column_types(),
                result.into_batches(),
                encoder,
                control,
            )?;
            Ok(count)
        }
        StatementOutput::Query(result) => {
            let QueryRows::SharedSpill(rows) = result.rows else {
                return Err(SQLError::Internal(
                    "COPY query returned unbounded rows".into(),
                ));
            };
            let count = copy_row_count(rows.rows())?;
            let rows = rows
                .into_reader()
                .map_err(crate::physical::physical_exec_error)?;
            write_copy_batches(
                &result.columns,
                &result.column_types,
                rows.map(|batch| batch.map_err(crate::physical::physical_exec_error)),
                encoder,
                control,
            )?;
            Ok(count)
        }
    }
}

fn write_copy_batches(
    columns: &[String],
    column_types: &[Option<uqa_sql::ast::ColumnType>],
    mut batches: impl Iterator<Item = Result<crate::Batch, SQLError>>,
    mut encoder: CopyEncoder<'_, '_, impl Write>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    encoder.write_header(columns)?;
    loop {
        control.check()?;
        let Some(batch) = batches.next() else { break };
        let batch = batch?;
        for row in batch.rows {
            let row = crate::OwnedPhysicalRow::new(batch.schema.clone(), row);
            let view = row.view();
            encoder.write_row((0..columns.len()).map(|column| {
                (
                    view.value_at(column),
                    column_types.get(column).and_then(Option::as_ref),
                )
            }))?;
        }
    }
    encoder.finish()?;
    Ok(())
}

fn copy_row_count(rows: usize) -> Result<u64, SQLError> {
    u64::try_from(rows).map_err(|_| SQLError::Routine {
        sqlstate: "54000".into(),
        message: "COPY output row count exceeds u64".into(),
    })
}

#[cfg(test)]
mod tests;
