//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{walk_relations, Immediate, SourceMember};
use crate::{
    catalog::roles::RoleReference,
    plan::{CommandPlan, PlanRef},
    SQLError,
};
use uqa_core::memory::ProductionControl;

/// The namespace and effective role of a relation reference before optimization.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct RelationAuthority<'a> {
    pub bound: bool,
    pub subject: Option<&'a RoleReference>,
    pub is_target: bool,
}

impl<'a> RelationAuthority<'a> {
    fn with(self, bound: bool, subject: Option<&'a RoleReference>) -> Self {
        Self {
            bound,
            subject: subject.or(self.subject),
            is_target: false,
        }
    }

    pub(super) fn enter(self, plan: PlanRef<'a>) -> Self {
        let command = match plan {
            PlanRef::Query(query) => {
                return self.with(
                    query.relations_bound,
                    query.relation_privilege_subject.as_ref(),
                )
            }
            PlanRef::Command(command) => command,
        };
        match command {
            CommandPlan::Insert(plan) => self.with(
                plan.relations_bound,
                plan.statement_privilege_subject.as_ref(),
            ),
            CommandPlan::Update(plan) => self.with(
                plan.relations_bound,
                plan.statement_privilege_subject.as_ref(),
            ),
            CommandPlan::Delete(plan) => self.with(
                plan.relations_bound,
                plan.statement_privilege_subject.as_ref(),
            ),
            CommandPlan::Merge(plan) => self.with(false, plan.statement_privilege_subject.as_ref()),
            _ => self,
        }
    }

    pub(super) fn target(self, command: &'a CommandPlan) -> Self {
        let authority = match command {
            CommandPlan::Insert(plan) => self.with(
                plan.target_relation_bound,
                plan.target_privilege_subject.as_ref(),
            ),
            CommandPlan::Update(plan) => self.with(
                plan.target_relation_bound,
                plan.target_privilege_subject.as_ref(),
            ),
            CommandPlan::Delete(plan) => self.with(
                plan.target_relation_bound,
                plan.target_privilege_subject.as_ref(),
            ),
            CommandPlan::Merge(plan) => self.with(false, plan.target_privilege_subject.as_ref()),
            _ => self,
        };
        Self {
            is_target: true,
            ..authority
        }
    }
}

/// Visit the relations participating in query rewrite, including unused CTEs and scalar queries that the optimizer can later remove. A stored view or a WITH NO DATA destination defines a query without reading its input.
pub fn visit_row_security_relations<'a>(
    mut plan: PlanRef<'a>,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(&'a str, RelationAuthority<'a>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    while let PlanRef::Command(command) = plan {
        control.check()?;
        plan = match command {
            CommandPlan::Explain { body, .. } => body.as_ref().into(),
            CommandPlan::DeclareCursor { query, .. }
            | CommandPlan::CreateTableAs {
                query,
                with_no_data: false,
                ..
            }
            | CommandPlan::CreateMaterializedView {
                query,
                with_no_data: false,
                ..
            } => PlanRef::Query(query),
            command if command.mutation_target().is_some() => break,
            _ => return Ok(()),
        };
    }
    crate::catalog::work::inline(walk_relations(
        plan,
        super::Purpose::RowSecurity,
        control,
        &mut (),
        &mut |input, authority| input.visit_names(control, |name, _| visit(name, authority)),
        &mut Immediate(|_: SourceMember<'_>| Ok(())),
    ))
}
