//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate row security on proposed tuple images before constraints and publication.

use crate::{
    mutation::rows::{self, context::MutationRowContext},
    query::{
        catalog_expression::PreparedCatalogExpression, relational::QueryExpressionFactory,
        row_security, CteScope,
    },
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    DocId,
};
use uqa_sql::{
    ast::RowCommand,
    catalog::row_security::{PolicyPredicate, PolicyQualifiers},
    plan::InsertPlan,
    ColumnType, SQLError,
};
use uqa_storage::document_store::Document;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    Insert,
    Conflict,
    Update,
}

struct Clause<'a> {
    kind: Check,
    policy: Option<Produced<String>>,
    alternatives: Produced<Vec<PreparedCatalogExpression<'a>>>,
}

struct TableChecks<'a> {
    qualifier: Produced<String>,
    clauses: Produced<Vec<Clause<'a>>>,
}

/// Prepared for the effective privilege subject once per statement, including streaming inputs.
pub struct MutationPolicies<'a>(Option<TableChecks<'a>>);

impl<'a> MutationPolicies<'a> {
    pub(crate) fn for_insert<S: Clone + 'static>(
        factory: &'a dyn QueryExpressionFactory<S>,
        scope: &CteScope<S>,
        statement: &InsertPlan,
        reads_target: bool,
        updates: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let catalog = scope.catalog_read_view()?;
        let resolution = scope.relation_name_resolution_with_control(control)?;
        let subject = match &statement.target_privilege_subject {
            Some(subject) => subject,
            None => scope.privilege_subject()?,
        };
        let Some((relation, table)) = row_security::protected_table(
            &catalog,
            &resolution,
            &statement.table,
            subject,
            scope,
            control,
        )?
        else {
            return Ok(Self(None));
        };
        let mut scope = scope.returning_statement_snapshot_scope_with_control(control)?;
        if let Some(subject) = &statement.target_privilege_subject {
            scope.set_privilege_subject_with_control(Some(subject), control)?;
        }
        let row_type = table
            .catalog_oids
            .row_type_reference_with_control(relation, control)?
            .map(|reference| {
                let (reference, memory) = reference.into_parts();
                (ColumnType::Composite(reference), memory)
            });
        let schema = uqa_sql::schema::constraints::row_policy_schema_with_control(
            &relation.name,
            &table.columns,
            row_type.as_ref().map(|(ty, _)| ty),
            control,
        )?;
        let qualifiers = |command, predicate| {
            row_security::qualifiers(table, &catalog, subject, command, predicate, control)
        };
        let select = reads_target
            .then(|| qualifiers(RowCommand::Select, PolicyPredicate::Using))
            .transpose()?;
        let mut clauses = ProductionVec::new(*control);
        let mut add = |kind, command, predicate| -> Result<(), SQLError> {
            let command = qualifiers(command, predicate)?;
            let checks = PolicyQualifiers::check_clauses(
                std::iter::once(&command).chain(select.iter()),
                control,
            )?;
            for check in checks.iter() {
                let clause = Clause {
                    kind,
                    policy: check
                        .policy
                        .map(|name| control.copy_text(name))
                        .transpose()?,
                    alternatives: row_security::lower(
                        factory,
                        &scope,
                        &schema,
                        check.alternatives,
                        control,
                    )?,
                };
                clauses.push_produced(control.finish(clause, control.empty_reservation())?)?;
            }
            Ok(())
        };
        add(
            Check::Insert,
            RowCommand::Insert,
            PolicyPredicate::WithCheck,
        )?;
        if updates {
            add(Check::Conflict, RowCommand::Update, PolicyPredicate::Using)?;
            add(
                Check::Update,
                RowCommand::Update,
                PolicyPredicate::WithCheck,
            )?;
        }
        Ok(Self(Some(TableChecks {
            qualifier: control.copy_text(&relation.name)?,
            clauses: clauses.finish()?,
        })))
    }

    pub(crate) fn check_document(
        &self,
        kind: Check,
        context: MutationRowContext<'_>,
        target: &str,
        storage: &str,
        id: DocId,
        document: &Document,
    ) -> Result<(), SQLError> {
        let Some(checks) = &self.0 else {
            return Ok(());
        };
        let row = match kind {
            Check::Conflict => rows::target_row_for_storage(
                context,
                target,
                storage,
                &checks.qualifier,
                id,
                document,
            )?,
            Check::Insert | Check::Update => rows::new_target_row_for_storage(
                context,
                target,
                storage,
                &checks.qualifier,
                id,
                document,
            )?,
        };
        for clause in checks.clauses.iter().filter(|clause| clause.kind == kind) {
            if !row_security::matches_any(&clause.alternatives, &row.view())? {
                let name = clause
                    .policy
                    .as_ref()
                    .map_or_else(String::new, |name| format!(" \"{}\"", name.as_str()));
                let using = if kind == Check::Conflict {
                    " (USING expression)"
                } else {
                    ""
                };
                return Err(SQLError::Routine {
                    sqlstate: "42501".into(),
                    message: format!(
                        "new row violates row-level security policy{name}{using} for table \"{}\"",
                        checks.qualifier.as_str()
                    ),
                });
            }
        }
        Ok(())
    }
}
