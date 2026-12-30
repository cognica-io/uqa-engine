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
    copy::{
        compile_copy, BinaryCopyDecoder, CopyDecoder, CopyDirection, CopyEncoder, CopyEvent,
        CopyFormat, CopyStatement, CopyStream, CopyTarget,
    },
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
    fn bind_condition(
        &self,
        table: &str,
        qualifier: &str,
        condition: &uqa_sql::copy::CopyFilter,
    ) -> Result<uqa_sql::copy::stream::CopyCondition, SQLError>;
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
    fn excluded(&self);
    fn sent(&self, bytes: u64, tuples: u64);
}

struct Input<'a> {
    source: &'a mut dyn Read,
    progress: Option<&'a dyn CopyProgress>,
}

impl Read for Input<'_> {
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
/// Run an already parsed stream command on the same relation, privilege, and row pipeline as the host APIs.
pub fn copy_stream(
    context: &CopyExecutionContext<'_>,
    copy: &CopyStatement,
    stream: &mut impl CopyStream,
) -> Result<u64, SQLError> {
    match copy.direction {
        CopyDirection::From => receive(context, copy, stream, CopyStream::event),
        CopyDirection::To => send(context, copy, stream, Some(CopyStream::event)),
    }
}

pub fn copy_from(
    context: &CopyExecutionContext<'_>,
    statement: &str,
    input: &mut impl Read,
) -> Result<u64, SQLError> {
    receive(context, &compile_copy(statement)?, input, |_, _| Ok(()))
}

struct CopyInput<'a> {
    target: BoundCopyRelation,
    qualifier: &'a str,
    condition: Option<uqa_sql::copy::stream::CopyCondition>,
}

/// Finish analysis before requesting an out-of-band stream. A SQL client
/// without a data channel observes the same relation and predicate errors.
fn bind_input<'a>(
    context: &CopyExecutionContext<'_>,
    copy: &'a CopyStatement,
) -> Result<CopyInput<'a>, SQLError> {
    uqa_sql::copy::stream::validate_stream(copy, CopyDirection::From)?;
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
    let target = bind_relation(
        context.catalog,
        relation,
        qualifier,
        requested_columns,
        false,
    )?;
    let canonical = &target.name;
    let columns = &target.columns;
    let condition = copy
        .condition
        .as_ref()
        .map(|expr| {
            context
                .statements
                .bind_condition(canonical, qualifier, expr)
        })
        .transpose()?;
    if columns.is_empty() {
        context
            .privileges
            .ensure_any_column(canonical, TableACLPrivilege::Insert)?;
    } else {
        for column in columns {
            context
                .privileges
                .ensure_column(canonical, column, TableACLPrivilege::Insert)?;
        }
    }
    Ok(CopyInput {
        target,
        qualifier,
        condition,
    })
}

pub(crate) fn without_stream(
    context: Option<&CopyExecutionContext<'_>>,
    copy: &CopyStatement,
) -> Result<u64, SQLError> {
    if let (Some(context), CopyDirection::From) = (context, copy.direction) {
        bind_input(context, copy)?;
    }
    Err(uqa_sql::copy::stream_required())
}

fn receive<R: Read>(
    context: &CopyExecutionContext<'_>,
    copy: &CopyStatement,
    input: &mut R,
    event: fn(&mut R, CopyEvent) -> Result<(), SQLError>,
) -> Result<u64, SQLError> {
    let CopyInput {
        target:
            BoundCopyRelation {
                name: canonical,
                oid,
                columns,
                types,
            },
        qualifier,
        condition,
    } = bind_input(context, copy)?;
    let memory = MemoryBudget::new(context.memory.work_mem_bytes()?);
    let control = ProductionControl::new(&memory, context.cancellation, context.cancellation);
    let progress = context.statements.begin_copy(copy.direction, oid);
    event(
        input,
        CopyEvent::Begin {
            direction: copy.direction,
            format: copy.options.format,
            columns: columns.len(),
        },
    )?;
    let input = Input {
        source: input,
        progress: progress.as_deref(),
    };
    let (schema, decoder) = if copy.options.format == CopyFormat::Binary {
        let reader = BinaryCopyDecoder::new(input, &types, context.output, control)?;
        let schema = crate::RowSchema::with_types(
            columns.clone(),
            types.iter().cloned().map(Some).collect(),
        );
        (schema, Decoder::Binary(reader))
    } else {
        let reader = CopyDecoder::new(input, &copy.options, &columns, control)?;
        (
            crate::RowSchema::new(columns.clone()),
            Decoder::Text(reader),
        )
    };
    let mut rows = CopyRows {
        condition,
        schema,
        decoder,
        progress: progress.as_deref(),
        memory: None,
    };
    context.statements.insert_from(
        InsertStmt {
            table: canonical,
            target_relation_bound: true,
            target_qualifier: qualifier.to_owned(),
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

enum Decoder<'a> {
    Text(CopyDecoder<'a, 'a, Input<'a>>),
    Binary(BinaryCopyDecoder<'a, 'a, Input<'a>>),
}

/// Source of a single COPY mutation. Text enters assignment as unknown input.
/// Binary fields already have the receiving column's type and memory lease.
pub struct CopyRows<'a> {
    pub(crate) condition: Option<uqa_sql::copy::stream::CopyCondition>,
    pub(crate) schema: crate::RowSchema,
    pub(crate) progress: Option<&'a dyn CopyProgress>,
    decoder: Decoder<'a>,
    memory: Option<uqa_core::memory::MemoryReservation>,
}

impl CopyRows<'_> {
    pub(crate) fn read(&mut self) -> Result<Option<(crate::OwnedPhysicalRow, usize)>, SQLError> {
        // The insert operator has routed the previous row into its own batch.
        self.memory = None;
        let (values, bytes) = match &mut self.decoder {
            Decoder::Text(reader) => {
                let Some(record) = reader.read_input_record()? else {
                    return Ok(None);
                };
                let fields = record
                    .fields
                    .into_iter()
                    .map(|field| field.map_or(Value::Null, Value::Str))
                    .collect();
                (fields, record.encoded_bytes)
            }
            Decoder::Binary(reader) => {
                let Some(record) = reader.read_record()? else {
                    return Ok(None);
                };
                let (values, memory) = record.fields.into_parts();
                self.memory = memory;
                (values, record.encoded_bytes)
            }
        };
        let row = crate::OwnedPhysicalRow::new(
            self.schema.clone(),
            crate::PhysicalRow::from_values(values),
        );
        Ok(Some((row, bytes)))
    }
}

pub fn copy_to(
    context: &CopyExecutionContext<'_>,
    statement: &str,
    output: &mut impl Write,
) -> Result<u64, SQLError> {
    send(context, &compile_copy(statement)?, output, None)
}

type Frame<W> = fn(&mut W, CopyEvent) -> Result<(), SQLError>;

fn send<W: Write>(
    context: &CopyExecutionContext<'_>,
    copy: &CopyStatement,
    output: &mut W,
    frame: Option<Frame<W>>,
) -> Result<u64, SQLError> {
    uqa_sql::copy::stream::validate_stream(copy, CopyDirection::To)?;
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
                types: _,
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
            if let Some(event) = frame {
                encoder.frame_with(event);
            }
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
    encoder.write_typed_header(columns, column_types)?;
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
