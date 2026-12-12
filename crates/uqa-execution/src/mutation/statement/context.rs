//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read generation and writable services for mutation command orchestration.
use super::MutationExecutionContext;
use crate::mutation::insert::source::InsertSourceContext;
use crate::query::statement::context::{QueryContext, SnapshotSource};
use uqa_sql::SQLError;

pub trait MutationSnapshots<S: Clone + 'static>: SnapshotSource<S> {
    fn with_snapshot(
        &self,
        snapshot: &S,
        operation: &mut dyn ScopedMutationOperation<S>,
    ) -> Result<(), SQLError>;
}
pub trait ScopedMutationOperation<S: Clone + 'static> {
    fn run(&mut self, context: &MutationStatementContext<'_, S>) -> Result<(), SQLError>;
}
#[derive(Clone)]
pub struct MutationStatementContext<'a, S: Clone + 'static> {
    pub query: QueryContext<'a, S>,
    pub mutation: MutationExecutionContext<'a, S>,
    pub snapshots: &'a dyn MutationSnapshots<S>,
}
impl<S: Clone + 'static> Copy for MutationStatementContext<'_, S> {}

impl<'a, S: Clone + 'static> MutationStatementContext<'a, S> {
    pub(crate) fn change_targets(
        &self,
        relation: &str,
        descendants: bool,
        changes: impl IntoIterator<Item = crate::catalog::publications::Change>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Vec<String>>, SQLError> {
        let referential = &self.mutation.preparation.referential;
        let relations = referential
            .locking
            .catalog
            .hierarchy_scan_tables_with_control(relation, descendants, control)?;
        let catalog = referential.triggers.projection.catalog_read_view();
        for change in changes {
            change.admit(&catalog, &relations, control)?;
        }
        Ok(relations)
    }

    /// Row preparation can share a physical publication while all output stays inside the command. A completed prefix is durable even when a later row fails.
    pub(crate) fn with_tuple_retirements<'expr, T>(
        &self,
        private_rows: bool,
        mut expressions: impl Iterator<Item = &'expr crate::ScalarExpr>,
        tables: &[String],
        event: uqa_sql::ast::TriggerEvent,
        prepare: impl FnOnce(&MutationStatementContext<'_, S>) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        if !private_rows {
            return prepare(self);
        }
        let Some(command) = self
            .mutation
            .preparation
            .staging
            .commands
            .begin_retirements()
        else {
            return prepare(self);
        };
        if expressions.any(|expression| {
            uqa_sql::semantics::volatility::expr_contains_volatile_function(
                self.query.source.volatility,
                expression,
            )
        }) {
            return prepare(self);
        }
        let triggers = self.mutation.preparation.referential.triggers.catalog;
        for table in tables {
            if triggers.has_row_triggers(table, event)? {
                return prepare(self);
            }
        }
        let mut scoped = *self;
        scoped.mutation.preparation.staging.retirements = Some(&command);
        let result = prepare(&scoped);
        command.finish().map_err(|error| {
            crate::storage_errors::storage_error(
                "publish prepared tuple headers",
                &error.into_storage_error(),
            )
        })?;
        result
    }

    pub fn with_destination<'b>(
        self,
        destination: Option<crate::mutation::returning::ReturningDestination<'b>>,
    ) -> MutationStatementContext<'b, S>
    where
        'a: 'b,
    {
        let mut context = self;
        context.mutation.preparation.returning.destination = destination;
        context
    }

    pub(crate) fn with_domain_defaults<'b>(
        self,
        defaults: Option<&'b uqa_sql::prepared::defaults::DomainDefaultExpressions>,
    ) -> MutationStatementContext<'b, S>
    where
        'a: 'b,
    {
        let mut context = self;
        context.mutation.preparation = context.mutation.preparation.with_domain_defaults(defaults);
        context
    }

    pub(crate) fn with_snapshot<T>(
        &self,
        snapshot: &S,
        action: impl for<'scope> FnOnce(&MutationStatementContext<'scope, S>) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let defaults = self
            .mutation
            .preparation
            .referential
            .assignment
            .domain_defaults;
        with_mutation_snapshot(self.snapshots, snapshot, |read| {
            action(&read.with_domain_defaults(defaults))
        })
    }

    pub fn insert_source(&self) -> InsertSourceContext<'a, S> {
        InsertSourceContext {
            rows: self.mutation.preparation,
            identities: self.mutation.identities,
            runtime: self.query.source.relational.runtime,
        }
    }
}

pub fn with_mutation_snapshot<S: Clone + 'static, T>(
    snapshots: &dyn MutationSnapshots<S>,
    snapshot: &S,
    action: impl for<'scope> FnOnce(&MutationStatementContext<'scope, S>) -> Result<T, SQLError>,
) -> Result<T, SQLError> {
    struct Operation<F, T> {
        action: Option<F>,
        result: Option<T>,
    }
    impl<S: Clone + 'static, F, T> ScopedMutationOperation<S> for Operation<F, T>
    where
        F: for<'scope> FnOnce(&MutationStatementContext<'scope, S>) -> Result<T, SQLError>,
    {
        fn run(&mut self, context: &MutationStatementContext<'_, S>) -> Result<(), SQLError> {
            let action = self.action.take().ok_or_else(|| {
                SQLError::Internal("statement snapshot operation was invoked more than once".into())
            })?;
            self.result = Some(action(context)?);
            Ok(())
        }
    }
    let mut operation = Operation {
        action: Some(action),
        result: None,
    };
    snapshots.with_snapshot(snapshot, &mut operation)?;
    operation
        .result
        .ok_or_else(|| SQLError::Internal("statement snapshot operation was not invoked".into()))
}
