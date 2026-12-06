//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare the row returned by BEFORE INSERT triggers for INSERT and MERGE.

use super::super::{
    assignment::refresh_stored_generated_columns,
    constraints::{
        validate_document_non_key_constraints, validate_partition_constraint, ConstraintStatement,
    },
    identity::{refresh_insert_identity_after_trigger, IdentityAllocationContext, IdentitySource},
    policies::{Check, MutationPolicies, PolicyRow},
    referential::ReferentialContext,
    triggers::{fire_before_row, has_before_insert_row_trigger},
};
use crate::batch::TupleSlot;
use uqa_core::DocId;
use uqa_sql::{ast::TriggerEvent, SQLError, SQLParam};
use uqa_storage::document_store::Document;

pub(crate) struct BeforeInsertRow<'a> {
    pub statement: ConstraintStatement<'a>,
    pub target: &'a str,
    pub storage: &'a str,
    pub params: &'a [SQLParam],
    pub id_column: &'a str,
    pub identity_source: IdentitySource,
}

impl BeforeInsertRow<'_> {
    pub(crate) fn prepare<S: Clone + 'static>(
        &self,
        context: &ReferentialContext<'_, S>,
        allocation: IdentityAllocationContext<'_>,
        policies: &MutationPolicies<'_>,
        document: Document,
        input: &TupleSlot,
        identity: &mut (DocId, bool),
    ) -> Result<Option<Document>, SQLError> {
        let Some(mut row) = fire_before_row(
            &context.triggers,
            self.storage,
            TriggerEvent::Insert,
            identity.0,
            None,
            Some(&document),
            &[],
        )?
        else {
            return Ok(None);
        };
        drop(document);
        refresh_stored_generated_columns(context.assignment, self.storage, &mut row.document)?;
        refresh_insert_identity_after_trigger(
            allocation,
            self.storage,
            self.id_column,
            self.identity_source,
            &row.document,
            identity,
        )?;
        policies.check_document(
            Check::Insert,
            context.assignment.rows,
            self.target,
            self.storage,
            identity.0,
            PolicyRow::Proposed { row: &row, input },
        )?;
        validate_insert_row(
            context,
            self.statement,
            self.storage,
            &row.document,
            self.params,
        )?;
        Ok(Some(row.document))
    }
}

/// Check the proposed row after its policies and before resolving a conflict or writing an index entry.
pub(super) fn validate_insert_row<S: Clone + 'static>(
    context: &ReferentialContext<'_, S>,
    statement: ConstraintStatement<'_>,
    table: &str,
    document: &Document,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    validate_document_non_key_constraints(
        context.constraints,
        Some(statement),
        table,
        document,
        params,
    )?;
    // The ordinary row checks include a directly named partition. A routed row also needs its bound checked if its leaf has BEFORE ROW INSERT triggers (ExecInsert).
    if statement.relation != table && has_before_insert_row_trigger(&context.triggers, table)? {
        validate_partition_constraint(context.constraints, statement, table, document, params)?;
    }
    Ok(())
}
