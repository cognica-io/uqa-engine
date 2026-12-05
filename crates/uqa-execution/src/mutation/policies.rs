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
    MergeUpdate,
    MergeDelete,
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
    Merge { returning: bool },
}

impl Command {
    fn checks(self) -> &'static [Check] {
        match self {
            Self::Insert { updates: false } => &[Check::Insert],
            Self::Insert { updates: true } => &[Check::Insert, Check::Conflict, Check::Update],
            Self::Update => &[Check::Update],
            Self::Delete => &[],
            Self::Merge { .. } => &[
                Check::MergeUpdate,
                Check::Update,
                Check::MergeDelete,
                Check::Insert,
            ],
        }
    }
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
        let filter_command = match command {
            Command::Delete => Some(RowCommand::Delete),
            Command::Update => Some(RowCommand::Update),
            Command::Insert { .. } | Command::Merge { .. } => None,
        };
        let using = filter_command
            .map(|op| qualifiers(op, PolicyPredicate::Using))
            .transpose()?;
        let visible =
            if using.is_some() || matches!(command, Command::Merge { .. }) && select.is_some() {
                let clauses =
                    PolicyQualifiers::using_clauses(using.iter().chain(select.iter()), control)?;
                Some(row_security::ReadPolicies::from_clauses(
                    factory, &scope, &schema, &clauses, control,
                )?)
            } else {
                None
            };
        let mut clauses = ProductionVec::new(*control);
        for &kind in command.checks() {
            let (op, predicate, select) = match kind {
                Check::Insert => (
                    RowCommand::Insert,
                    PolicyPredicate::WithCheck,
                    select
                        .as_ref()
                        .filter(|_| !matches!(command, Command::Merge { returning: false })),
                ),
                Check::Update => (
                    RowCommand::Update,
                    PolicyPredicate::WithCheck,
                    select.as_ref(),
                ),
                Check::Conflict => (RowCommand::Update, PolicyPredicate::Using, select.as_ref()),
                Check::MergeUpdate => (RowCommand::Update, PolicyPredicate::Using, None),
                Check::MergeDelete => (RowCommand::Delete, PolicyPredicate::Using, None),
            };
            let group = qualifiers(op, predicate)?;
            let checks =
                PolicyQualifiers::check_clauses(std::iter::once(&group).chain(select), control)?;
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
            Check::Conflict | Check::MergeUpdate | Check::MergeDelete => {
                rows::target_row_for_storage(
                    context,
                    target,
                    storage,
                    &checks.qualifier,
                    id,
                    document,
                )?
            }
            Check::Insert | Check::Update => rows::new_target_row_for_storage(
                context,
                target,
                storage,
                &checks.qualifier,
                id,
                document,
            )?,
        };
        checks.check(kind, &row.view())
    }

    pub(crate) fn check_target(&self, kind: Check, row: &dyn RowLookup) -> Result<(), SQLError> {
        let Some(checks) = &self.0 else {
            return Ok(());
        };
        checks.check(
            kind,
            &PolicyTargetRow {
                relation: &checks.qualifier,
                row,
            },
        )
    }

    pub(crate) fn check_update_route(
        &self,
        context: MutationRowContext<'_>,
        target: &str,
        storage: &str,
        id: DocId,
        route: &super::referential::PartitionUpdateRoute,
    ) -> Result<(), SQLError> {
        if let super::referential::PartitionUpdateRoute::Rewrite {
            document,
            destination,
            ..
        } = route
        {
            self.check_document(
                Check::Update,
                context,
                target,
                destination.as_deref().unwrap_or(storage),
                id,
                document,
            )?;
        }
        Ok(())
    }
}

impl TableChecks<'_> {
    fn check(&self, kind: Check, row: &dyn RowLookup) -> Result<(), SQLError> {
        for clause in self.clauses.iter().filter(|clause| clause.kind == kind) {
            if !row_security::matches_any(&clause.alternatives, row)? {
                let name = clause
                    .policy
                    .as_ref()
                    .map_or_else(String::new, |name| format!(" \"{}\"", name.as_str()));
                let (image, using) = match kind {
                    Check::Insert | Check::Update => ("new", ""),
                    Check::Conflict => ("new", " (USING expression)"),
                    Check::MergeUpdate | Check::MergeDelete => ("target", " (USING expression)"),
                };
                return Err(SQLError::Routine {
                    sqlstate: "42501".into(),
                    message: format!(
                        "{image} row violates row-level security policy{name}{using} for table \"{}\"",
                        self.qualifier.as_str()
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
