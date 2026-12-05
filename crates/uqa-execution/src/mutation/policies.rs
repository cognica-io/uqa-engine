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
    DocId, Value,
};
use uqa_sql::{
    ast::RowCommand,
    catalog::{
        roles::RoleReference,
        row_security::{PolicyPredicate, PolicyQualifiers},
    },
    expr::RowLookup,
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
    visible: Option<row_security::ReadPolicies<'a>>,
    clauses: Produced<Vec<Clause<'a>>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Insert { updates: bool },
    Update,
    Delete,
}

/// Prepared for the effective privilege subject once per statement, including streaming inputs.
pub struct MutationPolicies<'a>(Option<TableChecks<'a>>);

impl<'a> MutationPolicies<'a> {
    pub(crate) fn prepare<S: Clone + 'static>(
        factory: &'a dyn QueryExpressionFactory<S>,
        scope: &CteScope<S>,
        table_name: &str,
        target_subject: Option<&RoleReference>,
        command: Command,
        reads_target: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let catalog = scope.catalog_read_view()?;
        let resolution = scope.relation_name_resolution_with_control(control)?;
        let subject = match target_subject {
            Some(subject) => subject,
            None => scope.privilege_subject()?,
        };
        let Some((relation, table)) = row_security::protected_table(
            &catalog,
            &resolution,
            table_name,
            subject,
            scope,
            control,
        )?
        else {
            return Ok(Self(None));
        };
        let mut scope = scope.returning_statement_snapshot_scope_with_control(control)?;
        if let Some(subject) = target_subject {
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
        let visibility_command = match command {
            Command::Delete => Some(RowCommand::Delete),
            Command::Update => Some(RowCommand::Update),
            Command::Insert { .. } => None,
        };
        let visible = match visibility_command {
            Some(command) => {
                let using = qualifiers(command, PolicyPredicate::Using)?;
                let clauses = PolicyQualifiers::using_clauses(
                    std::iter::once(&using).chain(select.iter()),
                    control,
                )?;
                Some(row_security::ReadPolicies::from_clauses(
                    factory, &scope, &schema, &clauses, control,
                )?)
            }
            None => None,
        };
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
        if let Command::Insert { .. } = command {
            add(
                Check::Insert,
                RowCommand::Insert,
                PolicyPredicate::WithCheck,
            )?;
        }
        if matches!(command, Command::Insert { updates: true }) {
            add(Check::Conflict, RowCommand::Update, PolicyPredicate::Using)?;
        }
        if matches!(command, Command::Update | Command::Insert { updates: true }) {
            add(
                Check::Update,
                RowCommand::Update,
                PolicyPredicate::WithCheck,
            )?;
        }
        Ok(Self(Some(TableChecks {
            qualifier: control.copy_text(&relation.name)?,
            visible,
            clauses: clauses.finish()?,
        })))
    }

    pub(crate) fn filters_target(&self) -> bool {
        self.0.as_ref().is_some_and(|table| table.visible.is_some())
    }

    pub(crate) fn allows_target(&self, row: &dyn RowLookup) -> Result<bool, SQLError> {
        let Some(table) = &self.0 else {
            return Ok(true);
        };
        let Some(policies) = &table.visible else {
            return Ok(true);
        };
        policies.allows(&PolicyTargetRow {
            relation: &table.qualifier,
            row,
        })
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

/// A policy binds the declaring relation even when the DML statement gives its target an alias.
struct PolicyTargetRow<'a> {
    relation: &'a str,
    row: &'a dyn RowLookup,
}

impl RowLookup for PolicyTargetRow<'_> {
    fn column(&self, name: &str) -> Option<&Value> {
        self.row.column(name)
    }

    fn qualified_column(&self, qualifier: &str, column: &str) -> Option<&Value> {
        (qualifier == self.relation)
            .then(|| self.row.column(column))
            .flatten()
    }

    fn visit_columns(&self, visitor: &mut dyn FnMut(&str, &Value)) {
        self.row.visit_columns(visitor);
    }
}
