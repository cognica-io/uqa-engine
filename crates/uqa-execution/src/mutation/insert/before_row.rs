//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare the row returned by BEFORE INSERT triggers for INSERT and MERGE.

use super::super::{
    assignment::refresh_stored_generated_columns,
    constraints::{partition_insert_target, ConstraintStatement},
    identity::{refresh_insert_identity_after_trigger, IdentityAllocationContext, IdentitySource},
    policies::{Check, MutationPolicies, PolicyRow},
    referential::ReferentialContext,
    triggers::fire_before_row,
};
use crate::batch::TupleSlot;
use uqa_core::DocId;
use uqa_sql::{ast::TriggerEvent, SQLError, SQLParam};
use uqa_storage::document_store::Document;

pub(crate) struct BeforeInsertRow<'a> {
    pub statement: ConstraintStatement<'a>,
    pub target: &'a str,
    pub storage: &'a str,
    pub include_descendants: bool,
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
        let destination = partition_insert_target(
            context.constraints,
            self.statement,
            self.target,
            &row.document,
            self.params,
            self.include_descendants,
        )?;
        if destination != self.storage {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "moving row to another partition during a BEFORE FOR EACH ROW trigger is not supported".into(),
            });
        }
        policies.check_document(
            Check::Insert,
            context.assignment.rows,
            self.target,
            self.storage,
            identity.0,
            PolicyRow::Proposed { row: &row, input },
        )?;
        Ok(Some(row.document))
    }
}
