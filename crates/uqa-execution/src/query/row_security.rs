//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare each policy in its declaring table's row scope and retain its scalar and subquery plans across rows.

use super::{
    catalog_expression::PreparedCatalogExpression, relational::QueryExpressionFactory,
    sources::SourceContext, CteScope,
};
use crate::{
    batch::RowSchemaExecution,
    catalog::{CatalogReadView, CatalogTableSnapshot},
    ExecResult, PhysicalRow, RowPredicate, RowSchema,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::RowCommand,
    catalog::{
        roles::memberships::role_inherits_with_control,
        row_security::{PolicyPredicate, PolicyQualifier, PolicyQualifiers},
    },
    SQLError,
};

pub(super) struct ReadPolicies<'a> {
    clauses: Produced<Vec<Vec<PreparedCatalogExpression<'a>>>>,
}

impl<'a> ReadPolicies<'a> {
    pub(super) fn prepare<S: Clone + 'static>(
        context: &SourceContext<'a, S>,
        table: &CatalogTableSnapshot,
        catalog: &CatalogReadView,
        scope: &CteScope<S>,
        schema: &RowSchema,
        locks_rows: bool,
    ) -> Result<Self, SQLError> {
        let factory = context.relational.expressions;
        let resources = factory.production_resources()?;
        let control = resources.control();
        let subject = scope.privilege_subject()?;
        let definitions = &catalog.snapshot().definitions;
        let select = |command| {
            table.row_security.qualifiers(
                command,
                PolicyPredicate::Using,
                |role| {
                    role_inherits_with_control(
                        &definitions.roles,
                        &definitions.role_memberships,
                        subject,
                        role,
                        &control,
                    )
                },
                &control,
            )
        };
        let update = locks_rows.then(|| select(RowCommand::Update)).transpose()?;
        let read = select(RowCommand::Select)?;
        let clauses = PolicyQualifiers::using_clauses(update.iter().chain([&read]), &control)?;
        let mut prepared = ProductionVec::new(control);
        for clause in clauses.iter() {
            prepared.push_produced(lower(factory, scope, schema, clause, &control)?)?;
        }
        Ok(Self {
            clauses: prepared.finish()?,
        })
    }
}

fn lower<'a, S: Clone + 'static>(
    factory: &'a dyn QueryExpressionFactory<S>,
    scope: &CteScope<S>,
    schema: &RowSchema,
    qualifiers: &[PolicyQualifier<'_>],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<PreparedCatalogExpression<'a>>>, SQLError> {
    let mut prepared = ProductionVec::new(*control);
    for qualifier in qualifiers {
        let expression = PreparedCatalogExpression::lower(
            factory,
            scope.copy_with_control(control)?,
            qualifier.expression,
            schema,
            &[],
        )?;
        prepared.push_produced(control.finish(expression, control.empty_reservation())?)?;
    }
    Ok(prepared.finish()?)
}

impl RowPredicate for ReadPolicies<'_> {
    fn keep_physical(&self, schema: &RowSchema, row: &PhysicalRow) -> ExecResult<bool> {
        let row = schema.view(row);
        for clause in self.clauses.iter() {
            let mut matches = false;
            for expression in clause {
                if uqa_sql::expr::truthy(&expression.evaluate_value(&row)?)? {
                    matches = true;
                    break;
                }
            }
            if !matches {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
