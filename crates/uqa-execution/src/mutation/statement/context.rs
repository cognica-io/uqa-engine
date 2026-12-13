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

/// The hierarchy scan visits each parent first. Keep the statement target,
/// ordinary inheritance and the original order of the remaining result relations.
fn prune_targets(
    catalog: &crate::catalog::CatalogReadView,
    context: &uqa_sql::semantics::partition::PartitionContext<'_>,
    relations: uqa_core::memory::Produced<Vec<String>>,
    qualifier: &str,
    predicate: &uqa_sql::ScalarExpr,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Vec<String>>, SQLError> {
    let tables = &catalog.snapshot().tables;
    let table = |name: &str| {
        let key = uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        tables
            .get(&key)
            .ok_or_else(|| SQLError::UnknownTable(name.into()))
    };
    let (mut names, lease) = relations.into_parts();
    // A directly named result relation is opened even for an empty scan.
    let mut retained = 1;
    for index in 1..names.len() {
        control.check()?;
        let child = &names[index];
        let hierarchy = &table(child)?.hierarchy;
        if let Some((parent, bound)) = uqa_sql::semantics::partition::parent_bound(hierarchy)? {
            if !names[..retained].iter().any(|name| name == parent) {
                continue;
            }
            let definition = table(parent)?;
            let spec = definition
                .hierarchy
                .partition_spec
                .as_ref()
                .ok_or_else(|| {
                    SQLError::Internal("partition parent has no partition key".into())
                })?;
            let candidate = uqa_sql::semantics::partition::PartitionCandidate {
                parent,
                child,
                columns: &definition.columns,
                spec,
                bound,
            };
            if !candidate.may_match(context, qualifier, predicate, control)? {
                continue;
            }
        }
        names.swap(retained, index);
        retained += 1;
    }
    names.truncate(retained);
    Ok(control.finish(names, lease)?)
}

impl<'a, S: Clone + 'static> MutationStatementContext<'a, S> {
    pub(crate) fn change_targets(
        &self,
        relation: &str,
        descendants: bool,
        restriction: Option<(&str, &uqa_sql::ScalarExpr)>,
        changes: impl IntoIterator<Item = crate::catalog::publications::Change>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Vec<String>>, SQLError> {
        let referential = &self.mutation.preparation.referential;
        let relations = referential
            .locking
            .catalog
            .hierarchy_scan_tables_with_control(relation, descendants, control)?;
        let catalog = referential.triggers.projection.catalog_read_view();
        let relations =
            if let Some((qualifier, predicate)) = restriction.filter(|_| relations.len() > 1) {
                prune_targets(
                    &catalog,
                    &referential.constraints.partitions,
                    relations,
                    qualifier,
                    predicate,
                    control,
                )?
            } else {
                relations
            };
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
