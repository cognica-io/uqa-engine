//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare and stage INSERT row images before durable publication.
use crate::mutation::preparation::MutationPreparationContext;
use crate::{
    mutation::{
        assignment::{validate_view_checks, ViewCheckContext},
        conflict::update::{InsertConflictLocks, InsertConflictPreparation},
        constraints::{
            lock_document_key_dependencies, partition_insert_target, ConstraintStatement,
        },
        identity::IdentityAllocationContext,
        prepared::PreparedInsertConflict,
        returning::{build_returning_row, ReturningProjectionRow},
        row_images::{MutationRowImage, MutationRowImages},
        staging::{stage_rewrite_with_header, MutationStagingContext},
    },
    query::CTEScope,
};
use std::{borrow::Borrow, sync::Arc};
use uqa_core::DocId;
use uqa_sql::{plan::InsertPlan, SQLError, SQLParam};
use uqa_storage::document_store::Document;

/// Both VALUES and streamed input open the routed relation before preparing a row.
/// A conflict update can reach a leaf even when uniqueness finds no conflicting row.
pub(super) fn route_insert<S: Clone + 'static>(
    services: &MutationPreparationContext<'_, S>,
    stmt: &InsertPlan,
    statement: ConstraintStatement<'_>,
    document: &Document,
    params: &[SQLParam],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<String, SQLError> {
    let referential = &services.referential;
    let target = partition_insert_target(
        referential.constraints,
        statement,
        &stmt.table,
        document,
        params,
        stmt.include_descendants,
    )?;
    referential
        .locking
        .session
        .lock_relation(&target, crate::row_locks::RelationLockMode::RowExclusive)?;
    if target != stmt.table
        && matches!(
            stmt.on_conflict.as_ref().map(|conflict| &conflict.action),
            Some(uqa_sql::plan::ConflictActionPlan::Update { .. })
        )
    {
        crate::catalog::publications::Change::Update.admit(
            &referential.triggers.projection.catalog_read_view(),
            std::slice::from_ref(&target),
            control,
        )?;
    }
    Ok(target)
}

pub struct StagedInsertRow {
    pub target_table: String,
    pub document: Arc<Document>,
    pub prepared: PreparedInsertConflict,
    pub returning: Option<crate::OwnedPhysicalRow>,
    pub after_row_events: Vec<crate::mutation::triggers::AfterRowTriggerEvent>,
    pub prepared_effect: bool,
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps DML row-image inputs aligned"
)]
pub(super) fn prepare_insert_input<S: Clone + 'static>(
    services: &MutationPreparationContext<'_, S>,
    stmt: &InsertPlan,
    statement: ConstraintStatement<'_>,
    policies: &crate::mutation::policies::MutationPolicies<'_>,
    params: &[SQLParam],
    snapshot_scope: &CTEScope<S>,
    id_column: &str,
    identity_source: crate::mutation::identity::IdentitySource,
    target_table: String,
    document: Document,
    input_slot: &crate::batch::TupleSlot,
    mut insert_identity: (DocId, bool),
    conflict_locks: &mut InsertConflictLocks,
) -> Result<Option<super::codec::PreparedInsertSpillRow>, SQLError> {
    let target = super::before_row::BeforeInsertRow {
        statement,
        target: &stmt.table,
        storage: &target_table,
        params,
        id_column,
        identity_source,
    };
    let Some(document) = target.prepare(
        &services.referential,
        IdentityAllocationContext {
            identifiers: services.referential.identifiers,
            partitions: services.referential.constraints.partitions.catalog,
        },
        policies,
        document,
        input_slot,
        &mut insert_identity,
    )?
    else {
        return Ok(None);
    };
    let prepared = if let Some(on_conflict) = stmt.on_conflict.as_ref() {
        conflict_locks.prepare_document(InsertConflictPreparation {
            context: services.referential,
            target_table: &stmt.table,
            table: &target_table,
            target_qualifier: &stmt.target_qualifier,
            on_conflict,
            policies,
            document: &document,
            params,
            scope: snapshot_scope,
        })?
    } else {
        let _key_locks = lock_document_key_dependencies(
            services.referential.constraints,
            &target_table,
            &document,
            None,
        )?;
        PreparedInsertConflict::Unresolved
    };
    let conflict = attach_prepared_insert_identity(
        prepared,
        insert_identity,
        &target_table,
        services.referential.assignment.rows.tuples,
    )?;
    Ok(Some(super::codec::PreparedInsertSpillRow {
        target_table,
        document,
        conflict,
    }))
}

pub(super) fn stage_insert_input<S: Clone + 'static>(
    services: &MutationPreparationContext<'_, S>,
    stmt: &InsertPlan,
    statement: ConstraintStatement<'_>,
    params: &[SQLParam],
    snapshot_scope: &CTEScope<S>,
    conflict_update_columns: &[String],
    input: super::codec::PreparedInsertSpillRow,
) -> Result<StagedInsertRow, SQLError> {
    let super::codec::PreparedInsertSpillRow {
        target_table,
        document,
        conflict: mut prepared,
    } = input;
    let prepared_effect = !matches!(&prepared, PreparedInsertConflict::Skip);
    let document = Arc::new(document);
    let (returning, after_row_events) = stage_insert_effects(
        PreparedInsertRowContext {
            services,
            stmt,
            statement,
            storage_table: &target_table,
            document: document.as_ref(),
            shared_document: Some(&document),
            conflict_update_columns,
            params,
            scope: snapshot_scope,
        },
        &mut prepared,
    )?;
    Ok(StagedInsertRow {
        target_table,
        document,
        prepared,
        returning,
        after_row_events,
        prepared_effect,
    })
}

pub fn attach_prepared_insert_identity(
    prepared: PreparedInsertConflict,
    (doc_id, supplied): (DocId, bool),
    storage_table: &str,
    tuples: &dyn crate::mutation::rows::context::MutationTupleMetadata,
) -> Result<PreparedInsertConflict, SQLError> {
    Ok(match prepared {
        PreparedInsertConflict::Unresolved => PreparedInsertConflict::Insert {
            doc_id,
            supplied,
            metadata: tuples.allocate_tuple_version(storage_table)?,
            index_values: None,
        },
        resolved => resolved,
    })
}

type InsertEffects = (
    Option<crate::OwnedPhysicalRow>,
    Vec<crate::mutation::triggers::AfterRowTriggerEvent>,
);

pub(crate) struct StagedInsert {
    pub values: Option<Document>,
    pub checks: Vec<crate::mutation::referential::checks::RowConstraintCheck>,
}

/// Insert the physical tuple first. A rejected index key or view check leaves that tuple in the heap while the command continues to expose the previous row.
pub(crate) fn stage_heap_insert<S: Clone + 'static>(
    staging: &MutationStagingContext<'_>,
    check: ViewCheckContext<'_, S>,
    shared: Option<&Arc<Document>>,
) -> Result<StagedInsert, SQLError> {
    let table = check.storage_table;
    let id = check.doc_id;
    let metadata = check.metadata;
    let document = check.document;
    let fields = shared.map_or_else(|| Arc::new(document.clone()), Arc::clone);
    let (row, mut checks) = staging.install_indexed_tuple(table, id, fields, metadata, None)?;
    validate_view_checks(check)?;
    let values = row.capture_index_values();
    staging
        .commands
        .update_command_overlay(table, id, Some(row))?;
    checks.extend(crate::mutation::referential::checks::referencing_checks(
        staging.constraints,
        table,
        id,
        document,
        None,
    )?);
    Ok(StagedInsert { values, checks })
}

pub fn stage_prepared_insert_row<'a, S: Clone + 'static>(
    context: PreparedInsertRowContext<'a, S, impl Borrow<MutationPreparationContext<'a, S>>>,
    prepared: &mut PreparedInsertConflict,
) -> Result<InsertEffects, SQLError> {
    let referential = &context.services.borrow().referential;
    crate::mutation::constraints::validate_insert_row(
        referential.constraints,
        &referential.triggers,
        context.statement,
        context.storage_table,
        context.document,
        context.params,
    )?;
    stage_insert_effects(context, prepared)
}

#[expect(clippy::too_many_lines, reason = "preserves DML lock and event order")]
fn stage_insert_effects<'a, S: Clone + 'static>(
    context: PreparedInsertRowContext<'a, S, impl Borrow<MutationPreparationContext<'a, S>>>,
    prepared: &mut PreparedInsertConflict,
) -> Result<InsertEffects, SQLError> {
    let PreparedInsertRowContext {
        services,
        stmt,
        statement,
        storage_table,
        document,
        shared_document,
        conflict_update_columns,
        params,
        scope,
    } = context;
    let services = services.borrow();
    let (images, after_row_events) = match prepared {
        PreparedInsertConflict::Insert {
            doc_id,
            metadata,
            index_values,
            ..
        } => {
            let staged = stage_heap_insert(
                &services.staging,
                ViewCheckContext {
                    services: services.referential.assignment,
                    constraints: services.referential.constraints,
                    statement,
                    table: &stmt.table,
                    storage_table,
                    target_qualifier: &stmt.target_qualifier,
                    doc_id: *doc_id,
                    document,
                    metadata: *metadata,
                    checks: &stmt.view_checks,
                    params,
                    scope,
                },
                shared_document,
            )?;
            *index_values = staged.values;
            let mut after_row_events = Vec::new();
            if let Some(event) = crate::mutation::triggers::AfterRowTriggerEvent::prepare(
                &services.referential.triggers,
                crate::mutation::triggers::AfterRowTriggerInput {
                    table: storage_table,
                    event: uqa_sql::ast::TriggerEvent::Insert,
                    old_doc_id: *doc_id,
                    new_doc_id: *doc_id,
                    old_document: None,
                    new_document: Some((document, *metadata)),
                    updated_columns: &[],
                    constraint_checks: staged.checks,
                },
            )? {
                after_row_events.push(event);
            }
            (
                MutationRowImages {
                    old: None,
                    new: Some(MutationRowImage {
                        storage_table: storage_table.to_string(),
                        doc_id: *doc_id,
                        document,
                        metadata: *metadata,
                    }),
                },
                after_row_events,
            )
        }
        PreparedInsertConflict::Updated(prepared) => {
            let old_storage_table = prepared.table.clone();
            let new_storage_table = prepared
                .destination
                .as_ref()
                .map_or_else(|| old_storage_table.clone(), |(table, _)| table.clone());
            let old_doc_id = prepared.doc_id;
            let mut after_row_events = Vec::new();
            let (doc_id, old_metadata) = stage_rewrite_with_header(
                &services.staging,
                prepared,
                params,
                statement,
                Some(conflict_update_columns),
                &mut after_row_events,
                |row, storage_table, doc_id| {
                    validate_view_checks(ViewCheckContext {
                        services: services.referential.assignment,
                        constraints: services.referential.constraints,
                        statement,
                        table: &stmt.table,
                        storage_table,
                        target_qualifier: &stmt.target_qualifier,
                        doc_id,
                        document: &row.new_document,
                        metadata: row.new_metadata,
                        checks: &stmt.view_checks,
                        params,
                        scope,
                    })
                },
            )?;
            (
                MutationRowImages {
                    old: Some(MutationRowImage {
                        storage_table: old_storage_table,
                        doc_id: old_doc_id,
                        document: &prepared.old_document,
                        metadata: old_metadata,
                    }),
                    new: Some(MutationRowImage {
                        storage_table: new_storage_table,
                        doc_id,
                        document: &prepared.new_document,
                        metadata: prepared.new_metadata,
                    }),
                },
                after_row_events,
            )
        }
        PreparedInsertConflict::Skip => return Ok((None, Vec::new())),
        PreparedInsertConflict::Unresolved => {
            return Err(SQLError::Internal(
                "INSERT command overlay has no prepared document identity".into(),
            ))
        }
    };
    let returning = if stmt.returning.is_empty() {
        None
    } else {
        Some(build_returning_row(
            services.returning,
            ReturningProjectionRow {
                table: &stmt.table,
                target_qualifier: &stmt.target_qualifier,
                images,
                aliases: &stmt.returning_aliases,
                context: None,
            },
            &stmt.returning,
            params,
            scope,
        )?)
    };
    Ok((returning, after_row_events))
}

/// A batch can borrow the same preparation services when staging each row.
pub struct PreparedInsertRowContext<
    'a,
    S: Clone + 'static,
    Services = MutationPreparationContext<'a, S>,
> {
    pub services: Services,
    pub stmt: &'a InsertPlan,
    /// The statement as the row's constraint violations describe it.
    pub statement: ConstraintStatement<'a>,
    pub storage_table: &'a str,
    pub document: &'a Document,
    pub shared_document: Option<&'a Arc<Document>>,
    pub conflict_update_columns: &'a [String],
    pub params: &'a [SQLParam],
    pub scope: &'a CTEScope<S>,
}
