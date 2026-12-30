//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stage candidate row images and capture trigger events before durable publication.
use super::overlay::CommandStoredDocument;
use super::triggers::events::AfterRowEventSink;
use super::{
    constraints::{
        context::ConstraintContext, validate_document_non_key_constraints_with_old,
        validate_insert_row, ConstraintStatement, KeyChecks,
    },
    prepared::{PreparedDocumentDelete, PreparedDocumentRewrite},
    triggers::context::TriggerContext,
};
use uqa_core::DocId;
use uqa_sql::{SQLError, SQLParam};
use uqa_storage::{document_store::Document, DocumentMetadata, StoredDocument};

/// The heap being updated retains its old version. A cross-partition move retires the source as a deletion.
pub enum TupleRetirement<'a> {
    Delete,
    Update {
        old: Option<&'a Document>,
        new: &'a Document,
        header: &'a mut DocumentMetadata,
    },
}

/// Heap-only updates do not change an index input and stay on their source page.
/// A move always needs a fresh index entry regardless of the values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdatePlacement {
    HeapOnly,
    Indexed,
    NewPage,
}

impl UpdatePlacement {
    pub(super) fn same_page(inputs_unchanged: bool) -> Self {
        if inputs_unchanged {
            Self::HeapOnly
        } else {
            Self::Indexed
        }
    }

    /// Heap-only updates leave all index entries pointing at the first
    /// version on this page. An indexed input change starts a new chain.
    pub fn position(
        self,
        previous: DocumentMetadata,
        next: DocumentMetadata,
    ) -> Result<DocumentMetadata, SQLError> {
        if self != Self::HeapOnly {
            return Ok(next);
        }
        let root = previous
            .scan_location(uqa_storage::document_store::TupleScan::Index)
            .ok_or_else(|| SQLError::Internal("heap-only update lacks an index root".into()))?;
        next.with_index_root_offset(root.offset()).map_err(|error| {
            crate::storage_errors::storage_error("retain the heap-only index root", &error)
        })
    }

    /// Direct replacements enter the heap without a staged SQL constraint check.
    /// Use the same index inputs and page decision as a staged replacement.
    pub fn replacement(
        constraints: ConstraintContext<'_>,
        table: &str,
        previous: DocumentMetadata,
        document: &Document,
        next: DocumentMetadata,
        field_changed: impl Fn(&str, &uqa_core::Value) -> Result<bool, SQLError>,
        compare_row: impl FnOnce(&dyn Fn(&Document) -> bool) -> Result<bool, SQLError>,
    ) -> Result<Self, SQLError> {
        Self::between(previous, next, || {
            KeyChecks::prepare(constraints, table, document)?
                .stored_inputs_unchanged(field_changed, compare_row)
        })
    }

    pub(crate) fn between(
        previous: DocumentMetadata,
        next: DocumentMetadata,
        inputs_unchanged: impl FnOnce() -> Result<bool, SQLError>,
    ) -> Result<Self, SQLError> {
        let block = |header: DocumentMetadata| {
            header
                .tuple_location()
                .map(uqa_core::TupleLocation::block)
                .ok_or_else(|| SQLError::Internal("updated tuple has no heap location".into()))
        };
        if block(previous)? == block(next)? {
            Ok(Self::same_page(inputs_unchanged()?))
        } else {
            Ok(Self::NewPage)
        }
    }
}

pub trait MutationCommandRows {
    fn begin_retirements(&self) -> Option<uqa_storage::mvcc::TupleRetirementCommand>;

    /// Close the header of the selected source version before publishing its replacement or deletion.
    fn retire_tuple(
        &self,
        table: &str,
        doc_id: DocId,
        operation: TupleRetirement<'_>,
        retirements: Option<&uqa_storage::mvcc::TupleRetirementCommand>,
    ) -> Result<DocumentMetadata, SQLError>;

    /// Put the physical row version in its reserved heap slot. Later index or view checks can still reject this row.
    fn install_tuple(
        &self,
        table: &str,
        doc_id: DocId,
        fields: &Document,
        metadata: DocumentMetadata,
        update: Option<UpdatePlacement>,
        command: Option<&uqa_storage::mvcc::TupleRetirementCommand>,
    ) -> Result<(), SQLError>;

    /// Form the index entries while subqueries can still observe the command's previous rows.
    fn index_command_row(
        &self,
        table: &str,
        fields: std::sync::Arc<Document>,
        metadata: DocumentMetadata,
    ) -> Result<CommandStoredDocument, SQLError>;

    /// Expose the prepared row to subsequent inputs after its index and view checks succeed.
    fn update_command_overlay(
        &self,
        table: &str,
        doc_id: DocId,
        document: Option<CommandStoredDocument>,
    ) -> Result<(), SQLError>;

    fn stage_shared_command_document(
        &self,
        table: &str,
        doc_id: DocId,
        document: Option<(std::sync::Arc<Document>, DocumentMetadata)>,
    ) -> Result<(), SQLError> {
        let document = document
            .map(|(fields, metadata)| {
                self.install_tuple(table, doc_id, &fields, metadata, None, None)?;
                self.index_command_row(table, fields, metadata)
            })
            .transpose()?;
        self.update_command_overlay(table, doc_id, document)
    }
    fn stage_command_document(
        &self,
        table: &str,
        doc_id: DocId,
        document: Option<StoredDocument>,
    ) -> Result<(), SQLError> {
        let shared = document.map(|row| {
            let (fields, metadata) = row.into_parts();
            (std::sync::Arc::new(fields), metadata)
        });
        self.stage_shared_command_document(table, doc_id, shared)
    }
}
#[derive(Clone, Copy)]
pub struct MutationStagingContext<'a> {
    pub commands: &'a dyn MutationCommandRows,
    pub retirements: Option<&'a uqa_storage::mvcc::TupleRetirementCommand>,
    pub constraints: ConstraintContext<'a>,
    pub triggers: TriggerContext<'a>,
}

impl MutationStagingContext<'_> {
    /// The heap accepts a row before its indexes. A rewrite compares its new key with every row except its own previous version.
    pub(super) fn install_indexed_tuple(
        &self,
        table: &str,
        id: DocId,
        fields: std::sync::Arc<Document>,
        metadata: DocumentMetadata,
        previous: Option<(DocId, &Document, DocumentMetadata)>,
    ) -> Result<
        (
            CommandStoredDocument,
            Vec<crate::mutation::referential::checks::RowConstraintCheck>,
        ),
        SQLError,
    > {
        let checks = KeyChecks::prepare(self.constraints, table, &fields)?;
        let update = previous
            .map(|(_, row, header)| {
                UpdatePlacement::between(header, metadata, || Ok(checks.inputs_unchanged(row)))
            })
            .transpose()?;
        let metadata = match (update, previous) {
            (Some(placement), Some((_, _, header))) => placement.position(header, metadata)?,
            _ => metadata,
        };
        self.commands
            .install_tuple(table, id, &fields, metadata, update, self.retirements)?;
        let rechecks = checks.validate(previous.map(|(id, _, _)| id), update, Some(id))?;
        Ok((
            self.commands.index_command_row(table, fields, metadata)?,
            rechecks,
        ))
    }
}

/// Stage the row that `statement` writes in place of a row, and queue the events of the change.
pub fn stage_prepared_document_rewrite(
    context: MutationStagingContext<'_>,
    prepared: &mut PreparedDocumentRewrite,
    params: &[SQLParam],
    statement: ConstraintStatement<'_>,
    root_updated_columns: Option<&[String]>,
    after_row_events: &mut dyn AfterRowEventSink,
) -> Result<DocId, SQLError> {
    stage_rewrite_with_header(
        &context,
        prepared,
        params,
        statement,
        root_updated_columns,
        after_row_events,
        |_, _, _| Ok(()),
    )
    .map(|(id, _)| id)
}

/// Return the destination identity together with the source header observed by `OLD`.
#[expect(clippy::too_many_lines, reason = "preserves DML lock and event order")]
pub(crate) fn stage_rewrite_with_header(
    context: &MutationStagingContext<'_>,
    prepared: &mut PreparedDocumentRewrite,
    params: &[SQLParam],
    statement: ConstraintStatement<'_>,
    root_updated_columns: Option<&[String]>,
    after_row_events: &mut dyn AfterRowEventSink,
    check_view: impl FnOnce(&PreparedDocumentRewrite, &str, DocId) -> Result<(), SQLError>,
) -> Result<(DocId, DocumentMetadata), SQLError> {
    let trigger_updated_columns = root_updated_columns
        .or_else(|| prepared.referential_columns())
        .map(<[String]>::to_vec);
    if let Some(delete) = prepared.partition_move_delete.as_deref() {
        let old_metadata = stage_document_delete(
            context,
            delete,
            crate::mutation::referential::checks::moved_row_delete_checks(
                context.constraints,
                &delete.table,
                &delete.document,
            )?,
            after_row_events,
        )?;
        if prepared.capture_partition_move_update_transition {
            if let Some(updated_columns) = trigger_updated_columns.as_deref() {
                if let Some(event) =
                    crate::mutation::triggers::AfterRowTriggerEvent::prepare_transition_capture(
                        &context.triggers,
                        crate::mutation::triggers::AfterRowTriggerInput {
                            table: &prepared.table,
                            event: uqa_sql::ast::TriggerEvent::Update,
                            old_doc_id: prepared.doc_id,
                            new_doc_id: prepared.doc_id,
                            old_document: Some((&prepared.old_document, old_metadata)),
                            new_document: None,
                            updated_columns,
                            constraint_checks: Vec::new(),
                        },
                    )?
                {
                    after_row_events.push_event(event, &context.triggers)?;
                }
            }
        }
        return Ok((prepared.doc_id, old_metadata));
    }
    let (destination_table, rewritten_doc_id) =
        if let Some((destination_table, destination_doc_id)) = prepared.destination.as_ref() {
            validate_insert_row(
                context.constraints,
                &context.triggers,
                statement,
                destination_table,
                &prepared.new_document,
                params,
            )?;
            (destination_table, *destination_doc_id)
        } else {
            validate_document_non_key_constraints_with_old(
                context.constraints,
                Some(statement),
                &prepared.table,
                &prepared.new_document,
                params,
                Some(&prepared.old_document),
            )?;
            (
                &prepared.table,
                prepared.relocation.unwrap_or(prepared.doc_id),
            )
        };
    let same_table = destination_table == &prepared.table;
    let operation = if same_table {
        TupleRetirement::Update {
            old: Some(&prepared.old_document),
            new: &prepared.new_document,
            header: &mut prepared.new_metadata,
        }
    } else {
        TupleRetirement::Delete
    };
    let old_metadata = context.commands.retire_tuple(
        &prepared.table,
        prepared.doc_id,
        operation,
        context.retirements,
    )?;
    let (row, mut constraint_checks) = context.install_indexed_tuple(
        destination_table,
        rewritten_doc_id,
        std::sync::Arc::new(prepared.new_document.clone()),
        prepared.new_metadata,
        same_table.then_some((prepared.doc_id, &prepared.old_document, old_metadata)),
    )?;
    prepared.new_metadata = row.metadata;
    check_view(prepared, destination_table, rewritten_doc_id)?;
    prepared.index_values = row.capture_index_values();
    if !same_table || rewritten_doc_id != prepared.doc_id {
        context
            .commands
            .stage_command_document(&prepared.table, prepared.doc_id, None)?;
    }
    context
        .commands
        .update_command_overlay(destination_table, rewritten_doc_id, Some(row))?;
    if let Some((destination_table, _)) = prepared.destination.as_ref() {
        if let Some(event) = crate::mutation::triggers::AfterRowTriggerEvent::prepare(
            &context.triggers,
            crate::mutation::triggers::AfterRowTriggerInput {
                table: &prepared.table,
                event: uqa_sql::ast::TriggerEvent::Delete,
                old_doc_id: prepared.doc_id,
                new_doc_id: prepared.doc_id,
                old_document: Some((&prepared.old_document, old_metadata)),
                new_document: None,
                updated_columns: &[],
                // The table the UPDATE names checks the keys of its foreign keys that the moved row held.
                constraint_checks: crate::mutation::referential::checks::moved_row_delete_checks(
                    context.constraints,
                    &prepared.table,
                    &prepared.old_document,
                )?,
            },
        )? {
            after_row_events.push_event(event, &context.triggers)?;
        }
        constraint_checks.extend(crate::mutation::referential::checks::referencing_checks(
            context.constraints,
            destination_table,
            rewritten_doc_id,
            &prepared.new_document,
            None,
        )?);
        if let Some(event) = crate::mutation::triggers::AfterRowTriggerEvent::prepare(
            &context.triggers,
            crate::mutation::triggers::AfterRowTriggerInput {
                table: destination_table,
                event: uqa_sql::ast::TriggerEvent::Insert,
                old_doc_id: rewritten_doc_id,
                new_doc_id: rewritten_doc_id,
                old_document: None,
                new_document: Some((&prepared.new_document, prepared.new_metadata)),
                updated_columns: &[],
                constraint_checks,
            },
        )? {
            after_row_events.push_event(event, &context.triggers)?;
        }
        if prepared.capture_partition_move_update_transition {
            if let Some(updated_columns) = trigger_updated_columns.as_deref() {
                if let Some(event) =
                    crate::mutation::triggers::AfterRowTriggerEvent::prepare_transition_capture(
                        &context.triggers,
                        crate::mutation::triggers::AfterRowTriggerInput {
                            table: &prepared.table,
                            event: uqa_sql::ast::TriggerEvent::Update,
                            old_doc_id: prepared.doc_id,
                            new_doc_id: rewritten_doc_id,
                            old_document: Some((&prepared.old_document, old_metadata)),
                            new_document: Some((&prepared.new_document, prepared.new_metadata)),
                            updated_columns,
                            constraint_checks: Vec::new(),
                        },
                    )?
                {
                    after_row_events.push_event(event, &context.triggers)?;
                }
            }
        }
        // `PostgreSQL` fires the update triggers of the UPDATE's root for the referenced keys of a row it moved, after the row's insert into its new partition.
        if let Some(event) = crate::mutation::triggers::AfterRowTriggerEvent::constraint_checks(
            prepared.moved_through.as_deref().unwrap_or(&prepared.table),
            uqa_sql::ast::TriggerEvent::Update,
            crate::mutation::referential::checks::referenced_checks(
                context.constraints,
                &prepared.table,
                &prepared.old_document,
                Some(&prepared.new_document),
                prepared.moved_through.as_deref(),
            )?,
        ) {
            after_row_events.push_event(event, &context.triggers)?;
        }
    } else {
        constraint_checks.extend(crate::mutation::referential::checks::referenced_checks(
            context.constraints,
            &prepared.table,
            &prepared.old_document,
            Some(&prepared.new_document),
            None,
        )?);
        constraint_checks.extend(crate::mutation::referential::checks::referencing_checks(
            context.constraints,
            &prepared.table,
            rewritten_doc_id,
            &prepared.new_document,
            Some(&prepared.old_document),
        )?);
        let event = match trigger_updated_columns.as_deref() {
            Some(updated_columns) => crate::mutation::triggers::AfterRowTriggerEvent::prepare(
                &context.triggers,
                crate::mutation::triggers::AfterRowTriggerInput {
                    table: &prepared.table,
                    event: uqa_sql::ast::TriggerEvent::Update,
                    old_doc_id: prepared.doc_id,
                    new_doc_id: rewritten_doc_id,
                    old_document: Some((&prepared.old_document, old_metadata)),
                    new_document: Some((&prepared.new_document, prepared.new_metadata)),
                    updated_columns,
                    constraint_checks,
                },
            )?,
            None => crate::mutation::triggers::AfterRowTriggerEvent::constraint_checks(
                &prepared.table,
                uqa_sql::ast::TriggerEvent::Update,
                constraint_checks,
            ),
        };
        if let Some(event) = event {
            after_row_events.push_event(event, &context.triggers)?;
        }
    }
    Ok((rewritten_doc_id, old_metadata))
}

/// Stage a rewrite that a referential action prepared, which writes as a statement of its own that names the foreign key's table and sets its columns.
pub fn stage_referential_rewrite(
    context: MutationStagingContext<'_>,
    action: &mut PreparedDocumentRewrite,
    params: &[SQLParam],
    after_row_events: &mut dyn AfterRowEventSink,
) -> Result<DocId, SQLError> {
    let referential = action.referential_action.clone().ok_or_else(|| {
        SQLError::Internal("a referential action rewrite does not name its foreign key".into())
    })?;
    stage_prepared_document_rewrite(
        context,
        action,
        params,
        ConstraintStatement::referential_action(&referential.relation, &referential.columns),
        None,
        after_row_events,
    )
}

/// Stage the delete of a row, and queue the events of the change.
pub fn stage_prepared_document_delete(
    context: MutationStagingContext<'_>,
    prepared: &PreparedDocumentDelete,
    after_row_events: &mut dyn AfterRowEventSink,
) -> Result<(), SQLError> {
    stage_delete_with_header(&context, prepared, after_row_events).map(|_| ())
}

pub(crate) fn stage_delete_with_header(
    context: &MutationStagingContext<'_>,
    prepared: &PreparedDocumentDelete,
    after_row_events: &mut dyn AfterRowEventSink,
) -> Result<DocumentMetadata, SQLError> {
    let constraint_checks = crate::mutation::referential::checks::referenced_checks(
        context.constraints,
        &prepared.table,
        &prepared.document,
        None,
        None,
    )?;
    stage_document_delete(context, prepared, constraint_checks, after_row_events)
}

fn stage_document_delete(
    context: &MutationStagingContext<'_>,
    prepared: &PreparedDocumentDelete,
    constraint_checks: Vec<crate::mutation::referential::checks::RowConstraintCheck>,
    after_row_events: &mut dyn AfterRowEventSink,
) -> Result<DocumentMetadata, SQLError> {
    let old_metadata = context.commands.retire_tuple(
        &prepared.table,
        prepared.doc_id,
        TupleRetirement::Delete,
        context.retirements,
    )?;
    context
        .commands
        .stage_command_document(&prepared.table, prepared.doc_id, None)?;
    if let Some(event) = crate::mutation::triggers::AfterRowTriggerEvent::prepare(
        &context.triggers,
        crate::mutation::triggers::AfterRowTriggerInput {
            table: &prepared.table,
            event: uqa_sql::ast::TriggerEvent::Delete,
            old_doc_id: prepared.doc_id,
            new_doc_id: prepared.doc_id,
            old_document: Some((&prepared.document, old_metadata)),
            new_document: None,
            updated_columns: &[],
            constraint_checks,
        },
    )? {
        after_row_events.push_event(event, &context.triggers)?;
    }
    Ok(old_metadata)
}
