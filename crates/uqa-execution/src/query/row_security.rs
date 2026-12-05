//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare each policy in its declaring table's row scope and retain its scalar and subquery plans across rows.

use super::{catalog_expression::PreparedCatalogExpression, sources::SourceContext, CTEScope};
use crate::{
    catalog::{CatalogReadView, CatalogTableSnapshot, RelationNameResolution},
    ExecResult, PhysicalRow, RowPredicate, RowSchema,
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    RelationIdentity,
};
use uqa_sql::{
    ast::RowCommand,
    catalog::{
        roles::{memberships::role_inherits_with_control, RoleReference},
        row_security::{
            PolicyPredicate, PolicyQualifier, PolicyQualifiers, PolicyRowBinding, RowSecurityMode,
            RowSecurityStatus,
        },
    },
    SQLError,
};

pub(crate) fn protected_table<'a, S: Clone>(
    catalog: &'a CatalogReadView,
    resolution: &RelationNameResolution,
    name: &str,
    subject: &RoleReference,
    scope: &CTEScope<S>,
    control: &ProductionControl<'_>,
) -> Result<Option<(&'a RelationIdentity, &'a CatalogTableSnapshot)>, SQLError> {
    let Some((relation, table)) =
        catalog.table_entry_resolved_with_control(resolution, name, control)?
    else {
        return Ok(None);
    };
    if !table.row_security.enabled {
        return Ok(None);
    }
    let status = catalog.table_row_security(table, subject, control)?;
    if scope.row_security == RowSecurityMode::RequireUnfiltered {
        status.require_unfiltered(&relation.name)?;
    }
    match status {
        RowSecurityStatus::Enforced { .. } => Ok(Some((relation, table))),
        RowSecurityStatus::Disabled | RowSecurityStatus::Bypassed => Ok(None),
    }
}

pub(crate) fn qualifiers<'p>(
    table: &'p CatalogTableSnapshot,
    catalog: &CatalogReadView,
    subject: &RoleReference,
    command: RowCommand,
    predicate: PolicyPredicate,
    control: &ProductionControl<'_>,
) -> Result<PolicyQualifiers<'p>, SQLError> {
    let definitions = &catalog.snapshot().definitions;
    table.row_security.qualifiers(
        command,
        predicate,
        |role| {
            role_inherits_with_control(
                &definitions.roles,
                &definitions.role_memberships,
                subject,
                role,
                control,
            )
        },
        control,
    )
}

pub(crate) struct ReadPolicies<'a> {
    clauses: Produced<Vec<Vec<PreparedPolicyExpression<'a>>>>,
}

impl<'a> ReadPolicies<'a> {
    pub(super) fn prepare<S: Clone + 'static>(
        context: &SourceContext<'a, S>,
        table: &CatalogTableSnapshot,
        catalog: &CatalogReadView,
        scope: &CTEScope<S>,
        schema: &RowSchema,
        locks_rows: bool,
    ) -> Result<Self, SQLError> {
        let factory = context.relational.expressions;
        let resources = factory.production_resources()?;
        let control = resources.control();
        let subject = scope.privilege_subject()?;
        let select = |command| {
            qualifiers(
                table,
                catalog,
                subject,
                command,
                PolicyPredicate::Using,
                &control,
            )
        };
        let update = locks_rows.then(|| select(RowCommand::Update)).transpose()?;
        let read = select(RowCommand::Select)?;
        let clauses = PolicyQualifiers::using_clauses(update.iter().chain([&read]), &control)?;
        Self::from_clauses(context, scope, schema, &clauses, &control)
    }

    pub(crate) fn from_clauses<S: Clone + 'static>(
        source: &SourceContext<'a, S>,
        scope: &CTEScope<S>,
        schema: &RowSchema,
        clauses: &[&[PolicyQualifier<'_>]],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut prepared = ProductionVec::new(*control);
        for clause in clauses {
            prepared.push_produced(lower(source, scope, schema, clause, control)?)?;
        }
        Ok(Self {
            clauses: prepared.finish()?,
        })
    }

    pub(crate) fn allows(&self, schema: &RowSchema, row: &PhysicalRow) -> Result<bool, SQLError> {
        for clause in self.clauses.iter() {
            if !matches_any(clause, schema, row)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub(crate) fn lower<'a, S: Clone + 'static>(
    source: &SourceContext<'a, S>,
    scope: &CTEScope<S>,
    schema: &RowSchema,
    qualifiers: &[PolicyQualifier<'_>],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<PreparedPolicyExpression<'a>>>, SQLError> {
    let catalog = scope.catalog_read_view()?;
    let context = crate::catalog::context::CatalogContext {
        catalog: &catalog,
        ..source.catalog
    };
    let mut prepared = ProductionVec::new(*control);
    for qualifier in qualifiers {
        let predicate = qualifier.expression;
        let resolve = |oid| context.stored_range_by_oid(i64::from(oid));
        let expression = predicate.execution_expression(resolve, control)?;
        let owner = predicate
            .owner
            .bind_row(&resolve(predicate.owner.relation_oid)?, control)?;
        let bound = match &owner {
            Some(binding) => binding.row_schema(schema, control)?,
            None => schema.clone(),
        };
        let expression = PreparedCatalogExpression::lower(
            source.relational.expressions,
            scope.copy_with_control(control)?,
            &expression,
            &bound,
            &[],
        )?;
        let predicate = PreparedPolicyExpression {
            expression,
            owner,
            input: schema.clone(),
            bound,
        };
        prepared.push_produced(control.finish(predicate, control.empty_reservation())?)?;
    }
    Ok(prepared.finish()?)
}

pub(crate) struct PreparedPolicyExpression<'a> {
    expression: PreparedCatalogExpression<'a>,
    owner: Option<PolicyRowBinding>,
    input: RowSchema,
    bound: RowSchema,
}

impl PreparedPolicyExpression<'_> {
    fn evaluate(&self, schema: &RowSchema, row: &PhysicalRow) -> Result<uqa_core::Value, SQLError> {
        let Some(owner) = &self.owner else {
            return self.expression.evaluate_physical(schema, row);
        };
        if self.input.shares_index(schema) {
            return self.expression.evaluate_physical(&self.bound, row);
        }
        let view = owner.row_schema(schema, &self.expression.production_control())?;
        self.expression.evaluate_physical(&view, row)
    }
}

pub(crate) fn matches_any(
    clause: &[PreparedPolicyExpression<'_>],
    schema: &RowSchema,
    row: &PhysicalRow,
) -> Result<bool, SQLError> {
    for expression in clause {
        if uqa_sql::expr::truthy(&expression.evaluate(schema, row)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

impl RowPredicate for ReadPolicies<'_> {
    fn keep_physical(&self, schema: &RowSchema, row: &PhysicalRow) -> ExecResult<bool> {
        Ok(self.allows(schema, row)?)
    }
}
