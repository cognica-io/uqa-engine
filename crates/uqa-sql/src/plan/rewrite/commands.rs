//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored mutations interleave target expressions, WITH queries, source rows and RETURNING fields.

use super::{CommandPlan, Field, Fields, PlanMut};

impl<'a, D> Fields<'a, D> {
    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive command selection preserves stored-definition order"
    )]
    pub(super) fn command(&mut self, command: &'a mut CommandPlan) {
        match command {
            CommandPlan::Insert(plan) => {
                self.slice(&mut plan.subqueries, Field::Queries);
                self.slice(&mut plan.view_checks, Field::Checks);
                self.slice(&mut plan.returning, Field::Projections);
                if let Some(conflict) = &mut plan.on_conflict {
                    self.pending.push(Field::Conflict(conflict));
                }
                if let Some(source) = &mut plan.source {
                    self.pending.push(Field::Plan(PlanMut::Query(source)));
                }
                self.slice(&mut plan.rows, Field::Rows);
                self.slice(&mut plan.ctes, Field::CTEs);
                self.slice(&mut plan.columns, Field::Targets);
            }
            CommandPlan::Update(plan) => {
                self.slice(&mut plan.subqueries, Field::Queries);
                self.slice(&mut plan.view_checks, Field::Checks);
                self.slice(&mut plan.returning, Field::Projections);
                self.optional(plan.predicate.as_mut());
                self.slice(&mut plan.assignments, Field::Assignments);
                if let Some(source) = &mut plan.source {
                    self.pending.push(Field::Source(source));
                }
                self.slice(&mut plan.ctes, Field::CTEs);
            }
            CommandPlan::Delete(plan) => {
                self.slice(&mut plan.subqueries, Field::Queries);
                self.slice(&mut plan.returning, Field::Projections);
                self.optional(plan.predicate.as_mut());
                if let Some(source) = &mut plan.source {
                    self.pending.push(Field::Source(source));
                }
                self.slice(&mut plan.ctes, Field::CTEs);
            }
            CommandPlan::Merge(plan) => {
                self.slice(&mut plan.subqueries, Field::Queries);
                self.slice(&mut plan.view_checks, Field::Checks);
                self.slice(&mut plan.returning, Field::Projections);
                self.slice(&mut plan.when_clauses, Field::Clauses);
                self.pending.push(Field::Scalar(&mut plan.join_condition));
                self.optional(plan.target_predicate.as_mut());
                self.pending.push(Field::Source(&mut plan.source));
                self.slice(&mut plan.ctes, Field::CTEs);
            }
            CommandPlan::CreateView { query, .. }
            | CommandPlan::CreateMaterializedView { query, .. }
            | CommandPlan::CreateTableAs { query, .. }
            | CommandPlan::DeclareCursor { query, .. } => {
                self.pending.push(Field::Plan(PlanMut::Query(query)));
            }
            CommandPlan::Explain { body, .. } | CommandPlan::Prepare { body, .. } => {
                self.pending.push(Field::Plan(PlanMut::Executable(body)));
            }
            CommandPlan::Execute { params, .. } | CommandPlan::Call { args: params, .. } => {
                self.slice(params, Field::Parameters);
            }
            CommandPlan::CreateTable(_)
            | CommandPlan::CreateTableIfNotExists(_)
            | CommandPlan::CreateIndex(_)
            | CommandPlan::RenameIndex(_)
            | CommandPlan::Drop(_)
            | CommandPlan::AlterTable(_)
            | CommandPlan::AlterForeignTable(_)
            | CommandPlan::AlterView(_)
            | CommandPlan::RefreshMaterializedView { .. }
            | CommandPlan::CreateSchema { .. }
            | CommandPlan::AlterSchemaOwner { .. }
            | CommandPlan::RenameSchema { .. }
            | CommandPlan::Notify { .. }
            | CommandPlan::Listen { .. }
            | CommandPlan::Unlisten { .. }
            | CommandPlan::SetVariable { .. }
            | CommandPlan::ResetVariable { .. }
            | CommandPlan::ResetAllVariables
            | CommandPlan::SetConstraints { .. }
            | CommandPlan::ShowVariable { .. }
            | CommandPlan::Discard { .. }
            | CommandPlan::Load { .. }
            | CommandPlan::Analyze { .. }
            | CommandPlan::AnalyzeTargets(_)
            | CommandPlan::AnalyzeWithOptions { .. }
            | CommandPlan::Vacuum(_)
            | CommandPlan::Cluster(_)
            | CommandPlan::Reindex(_)
            | CommandPlan::LockTable(_)
            | CommandPlan::Truncate { .. }
            | CommandPlan::Transaction(_)
            | CommandPlan::FetchCursor(_)
            | CommandPlan::CloseCursor { .. }
            | CommandPlan::CreateSequence(_)
            | CommandPlan::CreateDomain(_)
            | CommandPlan::AlterDomain(_)
            | CommandPlan::CommentType(_)
            | CommandPlan::CreateShellType(_)
            | CommandPlan::CreateEnum(_)
            | CommandPlan::CreateBaseType(_)
            | CommandPlan::CreateRange(_)
            | CommandPlan::CreateCast(_)
            | CommandPlan::IndexSupport(_)
            | CommandPlan::CreateOperator(_)
            | CommandPlan::CreateTransform(_)
            | CommandPlan::TextSearch(_)
            | CommandPlan::Collation(_)
            | CommandPlan::Statistics(_)
            | CommandPlan::Extension(_)
            | CommandPlan::Publication(_)
            | CommandPlan::Subscription(_)
            | CommandPlan::EventTrigger(_)
            | CommandPlan::DropCast(_)
            | CommandPlan::AlterOperator(_)
            | CommandPlan::DropOperator(_)
            | CommandPlan::DropTransform(_)
            | CommandPlan::SecurityLabel(_)
            | CommandPlan::CommentObject(_)
            | CommandPlan::CreateCompositeType(_)
            | CommandPlan::AlterEnum(_)
            | CommandPlan::AlterTypeObject(_)
            | CommandPlan::GrantType(_)
            | CommandPlan::AlterSequence(_)
            | CommandPlan::Deallocate { .. }
            | CommandPlan::CreateForeignWrapper(_)
            | CommandPlan::CreateForeignServer(_)
            | CommandPlan::AlterForeignServer(_)
            | CommandPlan::UserMapping(_)
            | CommandPlan::GrantForeignUsage(_)
            | CommandPlan::CreateForeignTable(_)
            | CommandPlan::CreateForeignTableDefinition(_)
            | CommandPlan::CreateFunction(_)
            | CommandPlan::DropFunction(_)
            | CommandPlan::AlterRoutine(_)
            | CommandPlan::AlterRoutineOwner(_)
            | CommandPlan::RenameRoutine(_)
            | CommandPlan::GrantRoutine(_)
            | CommandPlan::GrantTable(_)
            | CommandPlan::GrantSequence(_)
            | CommandPlan::GrantDatabase(_)
            | CommandPlan::GrantSchema(_)
            | CommandPlan::GrantRole(_)
            | CommandPlan::CreateRole(_)
            | CommandPlan::AlterRole(_)
            | CommandPlan::AlterRoleSetting(_)
            | CommandPlan::RenameRole(_)
            | CommandPlan::DropRole(_)
            | CommandPlan::AlterDefaultPrivileges(_)
            | CommandPlan::DropOwned(_)
            | CommandPlan::ReassignOwned(_)
            | CommandPlan::CreateTrigger(_)
            | CommandPlan::DropTrigger(_)
            | CommandPlan::CreateRule(_)
            | CommandPlan::RowPolicy(_)
            | CommandPlan::DropRule(_)
            | CommandPlan::DoBlock { .. }
            | CommandPlan::Empty => {}
        }
    }
}
