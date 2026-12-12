//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admit each operation on the actual result relation before row qualification.
//! A publication can select a partition's ancestor while the row identity belongs to the leaf.

use super::{
    diagnostic,
    membership::{self, Membership},
};
use crate::catalog::{CatalogReadView, CatalogTableSnapshot};
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    ast::{Expr, TableKeyConstraintKind},
    catalog::relation_attributes::column_number,
    schema::dependencies::walk_schema_expr_with_control,
    SQLError,
};

#[derive(Clone, Copy)]
pub(crate) enum Change {
    Update,
    Delete,
}

impl Change {
    fn enabled(self, membership: Membership<'_>) -> bool {
        let actions = membership.publication.actions;
        match self {
            Self::Update => actions.contains(uqa_sql::ast::TriggerEvent::Update),
            Self::Delete => actions.contains(uqa_sql::ast::TriggerEvent::Delete),
        }
    }

    fn reject(self, name: &str, problem: Option<&str>) -> SQLError {
        let (command, action, verb) = match self {
            Self::Update => ("update", "updates", "updating"),
            Self::Delete => ("delete from", "deletes", "deleting from"),
        };
        let message = format!("cannot {command} table \"{name}\"");
        if let Some(detail) = problem {
            return diagnostic("42P10", message, detail);
        }
        SQLError::Diagnostic {
            sqlstate: "55000".into(),
            message: format!(
                "{message} because it does not have a replica identity and publishes {action}"
            ),
            detail: None,
            hint: Some(format!(
                "To enable {verb} the table, set REPLICA IDENTITY using ALTER TABLE."
            )),
        }
    }

    pub(crate) fn admit(
        self,
        catalog: &CatalogReadView,
        targets: &[String],
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let snapshot = catalog.snapshot();
        if snapshot.definitions.publications.is_empty() {
            return Ok(());
        }
        for target in targets {
            control.check()?;
            let identity =
                RelationIdentity::from_legacy_name(target).map_err(SQLError::Internal)?;
            let Some(table) = snapshot.tables.get(&identity) else {
                continue;
            };
            if !membership::publishable(table) || table.hierarchy.partition_spec.is_some() {
                continue;
            }
            let mut problem = None;
            for publication in snapshot.definitions.publications.values() {
                control.check()?;
                if let Some((selected, member)) =
                    membership::output(catalog, &identity, table, publication)?
                {
                    if self.enabled(member) {
                        problem = problem
                            .max(IdentityProblem::inspect(selected, table, member, control)?);
                    }
                }
            }
            if let Some(issue) = problem {
                return Err(self.reject(&identity.name, issue.detail()));
            }
        }
        Ok(())
    }
}

/// Match the order of the diagnostics when more than one publication applies.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum IdentityProblem {
    Missing,
    Generated,
    Columns,
    Filter,
}

impl IdentityProblem {
    fn inspect(
        selected: &CatalogTableSnapshot,
        table: &CatalogTableSnapshot,
        member: Membership<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, SQLError> {
        let mut problem = Some(Self::Missing);
        let primary = table
            .keys
            .iter()
            .find(|k| k.kind == TableKeyConstraintKind::PrimaryKey);
        let is_key = |name: &str| {
            primary.is_some_and(|key| key.columns.iter().any(|n| n == name))
                || table
                    .columns
                    .iter()
                    .any(|c| c.name == name && c.primary_key)
        };
        if let Some(expr) = member.declared.and_then(|m| m.filter.as_ref()) {
            walk_schema_expr_with_control(expr, control, &mut |node| {
                if let Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } = node {
                    if !is_key(name) {
                        problem = Some(Self::Filter);
                    }
                }
                Ok(())
            })?;
        }
        for (position, column) in selected.columns.iter().enumerate() {
            control.check()?;
            if !is_key(&column.name) {
                continue;
            }
            if problem == Some(Self::Missing) {
                problem = None;
            }
            if !member.publishes_column(column, column_number(column, position)?) {
                if member.declared.is_some_and(|m| !m.columns.is_empty()) {
                    problem = problem.max(Some(Self::Columns));
                } else {
                    problem = problem.max(Some(Self::Generated));
                }
            }
        }
        Ok(problem)
    }

    fn detail(self) -> Option<&'static str> {
        match self {
            Self::Filter => Some(
                "Column used in the publication WHERE expression is not part of the replica identity.",
            ),
            Self::Columns => Some(
                "Column list used by the publication does not cover the replica identity.",
            ),
            Self::Generated => Some(
                "Replica identity must not contain unpublished generated columns.",
            ),
            Self::Missing => None,
        }
    }
}
