//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow command expressions directly, including plans retained by utility commands.

use super::{try_visit_ctes, CommandPlan, QueryPlan, ScalarExpr};
fn subqueries<'a, E>(
    values: impl IntoIterator<Item = &'a QueryPlan>,
    visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    for query in values {
        query.try_visit_scalar_expressions(visit)?;
    }
    Ok(())
}

impl crate::plan::ExpressionPlan {
    pub(crate) fn try_visit_scalar_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        visit(&self.scalar)?;
        subqueries(&self.subqueries, visit)
    }
}

/// The retained input of a utility command is distinct from its parsed, unplanned syntax.
enum ScalarInputs<'a> {
    Mutation,
    Query(&'a QueryPlan),
    Body(&'a crate::plan::UnifiedPlan),
    Arguments(&'a [crate::plan::ExpressionPlan]),
    None,
}

impl CommandPlan {
    /// Visit scalar roots without copying the plan or collecting its children. Mutations retain their analysis order: CTEs, direct expressions, query inputs, then source inputs. Query-bearing utilities share the scalar rewrite's ownership boundary.
    pub fn visit_scalar_expressions(&self, visit: &mut dyn FnMut(&ScalarExpr)) {
        let Ok(()) = self.try_visit_scalar_expressions(&mut |expression| {
            visit(expression);
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// Stop at the first callback error, without copying syntax or visiting later inputs.
    pub fn try_visit_scalar_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        match self.scalar_inputs() {
            ScalarInputs::Mutation => self.try_visit_dml_expressions(visit),
            ScalarInputs::Query(query) => query.try_visit_scalar_expressions(visit),
            ScalarInputs::Body(plan) => plan.try_visit_scalar_expressions(visit),
            ScalarInputs::Arguments(plans) => plans
                .iter()
                .try_for_each(|plan| plan.try_visit_scalar_expressions(visit)),
            ScalarInputs::None => Ok(()),
        }
    }

    fn scalar_inputs(&self) -> ScalarInputs<'_> {
        match self {
            Self::Insert(_) | Self::Update(_) | Self::Delete(_) | Self::Merge(_) => {
                ScalarInputs::Mutation
            }
            Self::CreateView { query, .. }
            | Self::CreateMaterializedView { query, .. }
            | Self::CreateTableAs { query, .. }
            | Self::DeclareCursor { query, .. } => ScalarInputs::Query(query),
            Self::Explain { body, .. } | Self::Prepare { body, .. } => ScalarInputs::Body(body),
            Self::Execute { params, .. } | Self::Call { args: params, .. } => {
                ScalarInputs::Arguments(params)
            }
            Self::CreateTable(_)
            | Self::CreateTableIfNotExists(_)
            | Self::CreateIndex(_)
            | Self::RenameIndex(_)
            | Self::Drop(_)
            | Self::AlterTable(_)
            | Self::AlterForeignTable(_)
            | Self::AlterView(_)
            | Self::RefreshMaterializedView { .. }
            | Self::CreateSchema { .. }
            | Self::AlterSchemaOwner { .. }
            | Self::RenameSchema { .. }
            | Self::Notify { .. }
            | Self::Listen { .. }
            | Self::Unlisten { .. }
            | Self::SetVariable { .. }
            | Self::ResetVariable { .. }
            | Self::ResetAllVariables
            | Self::SetConstraints { .. }
            | Self::ShowVariable { .. }
            | Self::Discard { .. }
            | Self::Load { .. }
            | Self::Analyze { .. }
            | Self::AnalyzeTargets(_)
            | Self::AnalyzeWithOptions { .. }
            | Self::Vacuum(_)
            | Self::Cluster(_)
            | Self::Reindex(_)
            | Self::LockTable(_)
            | Self::Truncate { .. }
            | Self::Transaction(_)
            | Self::FetchCursor(_)
            | Self::CloseCursor { .. }
            | Self::CreateSequence(_)
            | Self::CreateDomain(_)
            | Self::AlterDomain(_)
            | Self::CommentType(_)
            | Self::CreateShellType(_)
            | Self::CreateEnum(_)
            | Self::CreateRange(_)
            | Self::CreateTransform(_)
            | Self::TextSearch(_)
            | Self::Collation(_)
            | Self::EventTrigger(_)
            | Self::DropTransform(_)
            | Self::SecurityLabel(_)
            | Self::CommentObject(_)
            | Self::CreateCompositeType(_)
            | Self::AlterEnum(_)
            | Self::AlterTypeObject(_)
            | Self::GrantType(_)
            | Self::AlterSequence(_)
            | Self::Deallocate { .. }
            | Self::CreateForeignWrapper(_)
            | Self::CreateForeignServer(_)
            | Self::AlterForeignServer(_)
            | Self::UserMapping(_)
            | Self::GrantForeignUsage(_)
            | Self::CreateForeignTable(_)
            | Self::CreateForeignTableDefinition(_)
            | Self::CreateFunction(_)
            | Self::DropFunction(_)
            | Self::AlterRoutine(_)
            | Self::AlterRoutineOwner(_)
            | Self::RenameRoutine(_)
            | Self::GrantRoutine(_)
            | Self::GrantTable(_)
            | Self::GrantSequence(_)
            | Self::GrantDatabase(_)
            | Self::GrantSchema(_)
            | Self::GrantRole(_)
            | Self::CreateRole(_)
            | Self::AlterRole(_)
            | Self::AlterRoleSetting(_)
            | Self::RenameRole(_)
            | Self::DropRole(_)
            | Self::AlterDefaultPrivileges(_)
            | Self::DropOwned(_)
            | Self::ReassignOwned(_)
            | Self::CreateTrigger(_)
            | Self::DropTrigger(_)
            | Self::CreateRule(_)
            | Self::RowPolicy(_)
            | Self::DropRule(_)
            | Self::DoBlock { .. }
            | Self::Empty => ScalarInputs::None,
        }
    }

    fn try_visit_dml_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        try_visit_mutation_expressions(
            self.ctes(),
            self.expressions(),
            self.query_inputs(),
            self.source_input(),
            visit,
        )
    }
}

/// Visit a mutation's borrowed inputs in analysis order without rebuilding its command wrapper.
pub fn try_visit_mutation_expressions<'a, E>(
    ctes: &'a [super::CTEPlan],
    expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    queries: impl IntoIterator<Item = &'a QueryPlan>,
    source: Option<&'a super::SourcePlan>,
    visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    try_visit_ctes(ctes, visit)?;
    for expression in expressions {
        visit(expression)?;
    }
    subqueries(queries, visit)?;
    if let Some(source) = source {
        source.try_visit_scalar_expressions(visit)?;
    }
    Ok(())
}
