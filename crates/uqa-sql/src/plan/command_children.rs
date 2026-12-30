//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed inputs of utility and data-modifying commands.

use super::{
    CTEPlan, CommandPlan, DeletePlan, InsertPlan, MergePlan, ProjectionPlan, QueryPlan, SourcePlan,
    UpdatePlan,
};

/// Shared ownership boundary for borrowed scalar, source and resumable visitors.
/// DDL expressions such as statistics keys belong to schema binding. They are
/// not executable scalar inputs of a command.
pub(super) enum CommandInputs<'a> {
    Mutation(&'a CommandPlan),
    Plan(super::PlanRef<'a>),
    Arguments(&'a [super::ExpressionPlan]),
    None,
}

pub(crate) struct StoredMutationTarget<'a> {
    pub(crate) name: &'a str,
    pub(crate) lookup_descendants: bool,
    pub(crate) include_descendants: bool,
}

pub(crate) struct MutationChildrenMut<'a> {
    pub(crate) ctes: &'a mut Vec<CTEPlan>,
    pub(crate) source: Option<&'a mut SourcePlan>,
    pub(crate) query: Option<&'a mut QueryPlan>,
    pub(crate) subqueries: &'a mut [QueryPlan],
}

impl CommandPlan {
    #[expect(
        clippy::too_many_lines,
        reason = "the exhaustive command inventory makes each new plan declare its input traversal"
    )]
    pub(super) fn command_inputs(&self) -> CommandInputs<'_> {
        use CommandInputs::{Arguments, Mutation, Plan};
        match self {
            Self::Insert(_) | Self::Update(_) | Self::Delete(_) | Self::Merge(_) => Mutation(self),
            Self::CreateView { query, .. }
            | Self::CreateMaterializedView { query, .. }
            | Self::CreateTableAs { query, .. }
            | Self::DeclareCursor { query, .. } => Plan(super::PlanRef::Query(query)),
            Self::Explain { body, .. } | Self::Prepare { body, .. } => Plan(body.as_ref().into()),
            Self::Execute { params, .. } | Self::Call { args: params, .. } => Arguments(params),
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
            | Self::CreateBaseType(_)
            | Self::CreateRange(_)
            | Self::CreateCast(_)
            | Self::IndexSupport(_)
            | Self::CreateOperator(_)
            | Self::CreateTransform(_)
            | Self::TextSearch(_)
            | Self::Collation(_)
            | Self::Statistics(_)
            | Self::Extension(_)
            | Self::Publication(_)
            | Self::Subscription(_)
            | Self::EventTrigger(_)
            | Self::DropCast(_)
            | Self::AlterOperator(_)
            | Self::DropOperator(_)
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
            | Self::Empty => CommandInputs::None,
        }
    }

    /// Disjoint children allow a visitor to retain its remaining siblings while editing one input.
    pub(crate) fn mutation_children_mut(&mut self) -> Option<MutationChildrenMut<'_>> {
        let (ctes, source, query, subqueries) = match self {
            Self::Insert(plan) => (
                &mut plan.ctes,
                None,
                plan.source.as_deref_mut(),
                &mut plan.subqueries,
            ),
            Self::Update(plan) => (
                &mut plan.ctes,
                plan.source.as_deref_mut(),
                None,
                &mut plan.subqueries,
            ),
            Self::Delete(plan) => (
                &mut plan.ctes,
                plan.source.as_deref_mut(),
                None,
                &mut plan.subqueries,
            ),
            Self::Merge(plan) => (
                &mut plan.ctes,
                Some(plan.source.as_mut()),
                None,
                &mut plan.subqueries,
            ),
            _ => return None,
        };
        Some(MutationChildrenMut {
            ctes,
            source,
            query,
            subqueries,
        })
    }

    /// Keep the target lookup scope and the command's execution scope together during stored binding.
    pub(crate) fn stored_mutation_target(&self) -> Option<StoredMutationTarget<'_>> {
        let (name, lookup_descendants, include_descendants) = match self {
            Self::Update(plan) => (
                &plan.table,
                plan.include_descendants,
                plan.include_descendants,
            ),
            Self::Delete(plan) => (
                &plan.table,
                plan.include_descendants,
                plan.include_descendants,
            ),
            Self::Insert(plan) => (&plan.table, false, plan.include_descendants),
            Self::Merge(plan) => (&plan.target, false, plan.include_descendants),
            _ => return None,
        };
        Some(StoredMutationTarget {
            name,
            lookup_descendants,
            include_descendants,
        })
    }

    /// A stored CTE mutation binds its own target before binding its query inputs.
    pub(crate) fn mark_stored_cte_target_bound(&mut self) {
        match self {
            CommandPlan::Insert(plan) => {
                plan.target_relation_bound = true;
                plan.relations_bound = true;
            }
            CommandPlan::Update(plan) => {
                plan.target_relation_bound = true;
                plan.relations_bound = true;
            }
            CommandPlan::Delete(plan) => {
                plan.target_relation_bound = true;
                plan.relations_bound = true;
            }
            _ => {}
        }
    }

    /// WITH definitions owned by this command, in declaration order.
    pub fn ctes(&self) -> &[CTEPlan] {
        match self {
            Self::Insert(plan) => &plan.ctes,
            Self::Update(plan) => &plan.ctes,
            Self::Delete(plan) => &plan.ctes,
            Self::Merge(plan) => &plan.ctes,
            _ => &[],
        }
    }

    pub fn ctes_mut(&mut self) -> Option<&mut Vec<CTEPlan>> {
        self.mutation_children_mut().map(|inputs| inputs.ctes)
    }

    /// Borrow query children evaluated in the command's WITH scope without collecting a child list. INSERT's source precedes the scalar-query arena. Source-plan subqueries are owned by `source_input`; visitors should not traverse either owner twice.
    pub fn query_inputs(&self) -> impl Iterator<Item = &QueryPlan> {
        let (source, subqueries) = self.query_input_parts();
        source.into_iter().chain(subqueries)
    }

    pub(crate) fn query_input_parts(&self) -> (Option<&QueryPlan>, &[QueryPlan]) {
        match self {
            Self::Insert(plan) => (plan.source.as_deref(), &plan.subqueries),
            Self::Update(plan) => (None, &plan.subqueries),
            Self::Delete(plan) => (None, &plan.subqueries),
            Self::Merge(plan) => (None, &plan.subqueries),
            _ => (None, &[]),
        }
    }

    /// Borrow mutable query children in the same source-then-arena order, without allocating a reference vector.
    pub fn query_inputs_mut(&mut self) -> impl Iterator<Item = &mut QueryPlan> {
        let (source, subqueries): (_, &mut [QueryPlan]) = self
            .mutation_children_mut()
            .map_or((None, &mut []), |inputs| (inputs.query, inputs.subqueries));
        source.into_iter().chain(subqueries)
    }

    pub fn source_input(&self) -> Option<&SourcePlan> {
        match self {
            Self::Update(plan) => plan.source_input(),
            Self::Delete(plan) => plan.source_input(),
            Self::Merge(plan) => plan.source_input(),
            _ => None,
        }
    }

    pub fn source_input_mut(&mut self) -> Option<&mut SourcePlan> {
        self.source_and_subqueries_mut().map(|(source, _)| source)
    }

    /// The source is edited while all scalar subqueries keep their original positions.
    pub(crate) fn source_and_subqueries_mut(&mut self) -> Option<(&mut SourcePlan, &[QueryPlan])> {
        let inputs = self.mutation_children_mut()?;
        Some((inputs.source?, inputs.subqueries))
    }

    pub fn mutation_target(&self) -> Option<&str> {
        self.stored_mutation_target().map(|target| target.name)
    }

    pub fn mutation_target_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::Insert(plan) => Some(&mut plan.table),
            Self::Update(plan) => Some(&mut plan.table),
            Self::Delete(plan) => Some(&mut plan.table),
            Self::Merge(plan) => Some(&mut plan.target),
            _ => None,
        }
    }

    pub fn returning(&self) -> Option<&[ProjectionPlan]> {
        match self {
            Self::Insert(plan) => Some(&plan.returning),
            Self::Update(plan) => Some(&plan.returning),
            Self::Delete(plan) => Some(&plan.returning),
            Self::Merge(plan) => Some(&plan.returning),
            _ => None,
        }
    }

    pub fn returning_mut(&mut self) -> Option<&mut [ProjectionPlan]> {
        self.returning_projections_mut().map(Vec::as_mut_slice)
    }

    pub(in crate::plan) fn returning_projections_mut(
        &mut self,
    ) -> Option<&mut Vec<ProjectionPlan>> {
        match self {
            Self::Insert(plan) => Some(&mut plan.returning),
            Self::Update(plan) => Some(&mut plan.returning),
            Self::Delete(plan) => Some(&mut plan.returning),
            Self::Merge(plan) => Some(&mut plan.returning),
            _ => None,
        }
    }
}

impl CommandPlan {
    pub fn scalar_subqueries(&self) -> &[QueryPlan] {
        match self {
            Self::Insert(plan) => &plan.subqueries,
            Self::Update(plan) => &plan.subqueries,
            Self::Delete(plan) => &plan.subqueries,
            Self::Merge(plan) => &plan.subqueries,
            _ => &[],
        }
    }

    pub fn target_alias(&self) -> Option<&str> {
        match self {
            Self::Insert(plan) => plan.target_alias.as_deref(),
            Self::Update(plan) => plan.target_alias.as_deref(),
            Self::Delete(plan) => plan.target_alias.as_deref(),
            Self::Merge(plan) => plan.target_alias.as_deref(),
            _ => None,
        }
    }

    pub fn target_qualifier(&self) -> Option<&str> {
        match self {
            Self::Insert(plan) => Some(&plan.target_qualifier),
            Self::Update(plan) => Some(&plan.target_qualifier),
            Self::Delete(plan) => Some(&plan.target_qualifier),
            Self::Merge(plan) => Some(&plan.target_qualifier),
            _ => None,
        }
    }

    pub fn returning_aliases(&self) -> Option<&crate::ast::ReturningAliases> {
        match self {
            Self::Insert(plan) => Some(&plan.returning_aliases),
            Self::Update(plan) => Some(&plan.returning_aliases),
            Self::Delete(plan) => Some(&plan.returning_aliases),
            Self::Merge(plan) => Some(&plan.returning_aliases),
            _ => None,
        }
    }
}

impl InsertPlan {
    /// Query children evaluated in the command's WITH scope: the source query and every `subqueries` entry.
    pub fn query_inputs(&self) -> impl Iterator<Item = &QueryPlan> {
        self.source
            .iter()
            .map(Box::as_ref)
            .chain(self.subqueries.iter())
    }
}

impl UpdatePlan {
    /// Query children evaluated in the command's WITH scope, which are its `subqueries` entries.
    pub fn query_inputs(&self) -> impl Iterator<Item = &QueryPlan> {
        self.subqueries.iter()
    }

    /// The `FROM` relation the command joins to its target.
    pub fn source_input(&self) -> Option<&SourcePlan> {
        self.source.as_deref()
    }
}

impl DeletePlan {
    /// Query children evaluated in the command's WITH scope, which are its `subqueries` entries.
    pub fn query_inputs(&self) -> impl Iterator<Item = &QueryPlan> {
        self.subqueries.iter()
    }

    /// The `USING` relation the command joins to its target.
    pub fn source_input(&self) -> Option<&SourcePlan> {
        self.source.as_deref()
    }
}

impl MergePlan {
    /// Query children evaluated in the command's WITH scope, which are its `subqueries` entries.
    pub fn query_inputs(&self) -> impl Iterator<Item = &QueryPlan> {
        self.subqueries.iter()
    }

    /// The `USING` relation the command merges into its target.
    pub fn source_input(&self) -> Option<&SourcePlan> {
        Some(&self.source)
    }
}
