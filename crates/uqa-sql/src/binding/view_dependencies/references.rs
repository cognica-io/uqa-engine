//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed relation references retain lexical CTE visibility without copying stored plans.

use crate::{
    binding::production::BindingNameSet,
    plan::{CTEPlan, CTEPlanBody, CommandPlan, PlanRef, RelationalPlan, SourcePlan},
    SQLError,
};
use std::collections::BTreeSet;
use uqa_core::{
    memory::{ProductionControl, ProductionMap, ProductionSmallVec},
    RelationIdentity, RelationName,
};

mod authority;
pub use authority::{visit_row_security_relations, RelationAuthority};

/// A table or an operator join's two table inputs. Operator inputs have their
/// own resolution rules and never denote CTEs or transition relations.
#[derive(Clone, Copy)]
pub enum RelationInput<'a> {
    Table {
        name: &'a str,
        include_descendants: bool,
    },
    OperatorJoin(&'a crate::ast::OperatorJoinRelations),
}

impl<'a> RelationInput<'a> {
    pub(crate) fn visit_names(
        self,
        control: &ProductionControl<'_>,
        mut visit: impl FnMut(&'a str, bool) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        match self {
            Self::Table {
                name,
                include_descendants,
            } => visit(name, include_descendants),
            Self::OperatorJoin(relations) => {
                visit(&relations.left, false)?;
                control.check()?;
                visit(&relations.right, false)
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Purpose<'a> {
    Dependencies,
    RowSecurity,
    Locking(&'a BindingNameSet),
}

impl Purpose<'_> {
    fn locks(self) -> bool {
        matches!(self, Self::Locking(_))
    }
}

/// Visit a mutation target before its CTEs, then each source in acquisition
/// order. A stored view starts its own walk without the caller's transition names.
pub fn visit_relation_lock_inputs<'a>(
    plan: PlanRef<'a>,
    transitions: &BindingNameSet,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(RelationInput<'a>, RelationAuthority<'a>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(walk_relations(
        plan,
        Purpose::Locking(transitions),
        control,
        &mut (),
        visit,
        &mut Immediate(|_: SourceMember<'_>| Ok(())),
    ))
}

#[derive(Clone, Copy)]
enum Task<'a> {
    Queries(&'a [crate::plan::QueryPlan]),
    Plan(PlanRef<'a>),
    Root(&'a RelationalPlan),
    Source(&'a SourcePlan),
    Command(&'a CommandPlan),
    CTEs(&'a [CTEPlan], usize, bool),
    Add(&'a str),
    Leave(&'a [CTEPlan]),
    Restore(RelationAuthority<'a>),
}

/// Visit concrete sources and mutation targets in a stored query or SQL-standard routine body. Nonrecursive CTE bodies see outer and preceding names; recursive bodies see all siblings. Operator-join inputs and mutation targets always name real relations. The callback observes original names and inheritance selection without rebinding or evaluating anything. Scratch and cancellation use the supplied control; task order is not an execution order.
pub fn visit_stored_plan_relation_references(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(&str, bool) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(visit_stored_plan_relation_references_with_work(
        plan,
        control,
        &mut (),
        visit,
    ))
}

/// Schedule the same lexical CTE scopes, concrete sources and mutation targets on the caller's work window.
pub async fn visit_stored_plan_relation_references_with_work<
    W: crate::catalog::work::Work + Send,
>(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut impl FnMut(&str, bool) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    visit_references_with_work(
        plan,
        control,
        work,
        visit,
        &mut Immediate(|_: SourceMember<'_>| Ok(())),
    )
    .await
}

/// Observe the function targets owned by FROM items, including ROWS FROM groups. Scalar arguments remain owned by the ordinary expression visitor; this traversal shares the stored relation visitor's admitted, iterative plan walk.
pub fn visit_stored_plan_function_bindings(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(&crate::ast::FunctionBinding) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    visit_table_function_calls(plan, control, &mut |_, binding| {
        if let Some(binding) = binding {
            visit(binding)?;
        }
        Ok(())
    })
}

pub(crate) trait StoredTableFunctionObserver {
    fn function<W: crate::catalog::work::Work + Send>(
        &mut self,
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send;
}

struct TableFunctions<'a, V>(&'a mut V);
impl<V: StoredTableFunctionObserver> SourceObserver for TableFunctions<'_, V> {
    fn source<W: crate::catalog::work::Work + Send>(
        &mut self,
        member: SourceMember<'_>,
        _: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send {
        let call = member
            .function()
            .map(|(name, binding)| self.0.function(name, binding, work));
        async move {
            if let Some(call) = call {
                call.await?;
            }
            Ok(())
        }
    }
}

#[derive(Clone, Copy)]
enum SourceMember<'a> {
    Source(&'a SourcePlan),
    Function(&'a crate::plan::TableFunctionPlan),
}

impl<'a> SourceMember<'a> {
    fn function(self) -> Option<(&'a str, Option<&'a crate::ast::FunctionBinding>)> {
        match self {
            Self::Source(SourcePlan::Function { name, binding, .. }) => {
                Some((name, binding.as_ref()))
            }
            Self::Function(function) => Some((&function.name, function.binding.as_ref())),
            Self::Source(_) => None,
        }
    }
}

trait SourceObserver {
    fn source<W: crate::catalog::work::Work + Send>(
        &mut self,
        member: SourceMember<'_>,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send;
}

struct Immediate<F>(F);
impl<F: FnMut(SourceMember<'_>) -> Result<(), SQLError>> SourceObserver for Immediate<F> {
    fn source<W: crate::catalog::work::Work + Send>(
        &mut self,
        member: SourceMember<'_>,
        _: &ProductionControl<'_>,
        _: &mut W,
    ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send {
        std::future::ready((self.0)(member))
    }
}

pub(crate) fn visit_table_function_calls(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(&str, Option<&crate::ast::FunctionBinding>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    struct Inline<'a, F>(&'a mut F);
    impl<F: FnMut(&str, Option<&crate::ast::FunctionBinding>) -> Result<(), SQLError>>
        StoredTableFunctionObserver for Inline<'_, F>
    {
        fn function<W: crate::catalog::work::Work + Send>(
            &mut self,
            name: &str,
            binding: Option<&crate::ast::FunctionBinding>,
            _: &mut W,
        ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send {
            std::future::ready((self.0)(name, binding))
        }
    }
    crate::catalog::work::inline(visit_table_function_calls_with_work(
        plan,
        control,
        &mut (),
        &mut Inline(visit),
    ))
}

pub(crate) async fn visit_table_function_calls_with_work<W: crate::catalog::work::Work + Send>(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut impl StoredTableFunctionObserver,
) -> Result<(), SQLError> {
    visit_references_with_work(
        plan,
        control,
        work,
        &mut |_, _| Ok(()),
        &mut TableFunctions(visit),
    )
    .await
}

/// The stored placement determines which application registry can supply an unresolved call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredFunctionSite {
    Expression,
    Window,
    From,
    ScalarOnly,
}

/// Visit calls whose stored selection still permits runtime lookup. A selected SQL object, builtin, structural operation or retained resolution error keeps its original authority. Window calls and FROM items keep their distinct SQL placement; scalar arguments are visited by the ordinary plan expression walker.
pub fn visit_stored_runtime_calls(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(runtime_calls(plan, control, &mut (), visit))
}

/// Observe the same original call sites with resumable plan, list and scalar work.
pub async fn visit_stored_runtime_calls_from(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    input: &mut (impl crate::catalog::CatalogWork + Send),
    visit: &mut (impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError> + Send),
) -> Result<(), SQLError> {
    runtime_calls(plan, control, input, visit).await
}

pub(crate) async fn visit_statement_runtime_calls(
    statement: &crate::ast::Statement,
    control: &ProductionControl<'_>,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
    visit: &mut (impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError> + Send),
) -> Result<(), SQLError> {
    let plan = crate::plan::UnifiedPlan::lower_executable_from_input(
        statement,
        &|_: &str| false,
        control,
        input,
    )
    .await?;
    visit_stored_runtime_calls_from(plan.as_plan_ref(), control, input, visit).await
}

pub(crate) async fn visit_expression_plan_runtime_calls(
    plan: &crate::plan::ExpressionPlan,
    control: &ProductionControl<'_>,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
    visit: &mut (impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError> + Send),
) -> Result<(), SQLError> {
    crate::ir::observation::visit_all(
        &plan.scalar,
        control,
        input,
        &mut RuntimeCalls {
            control: *control,
            visit,
        },
    )
    .await?;
    for query in &plan.subqueries {
        checkpoint(control, input).await?;
        visit_stored_runtime_calls_from(PlanRef::Query(query), control, input, visit).await?;
    }
    Ok(())
}

struct RuntimeCalls<'v, 'c, F> {
    control: ProductionControl<'c>,
    visit: &'v mut F,
}

impl<F: FnMut(&str, StoredFunctionSite) -> Result<(), SQLError>> RuntimeCalls<'_, '_, F> {
    fn call(
        &mut self,
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
        site: StoredFunctionSite,
    ) -> Result<(), SQLError> {
        self.control.check()?;
        if let Some(site) = site.with_stored_binding(binding) {
            (self.visit)(name, site)?;
        }
        Ok(())
    }
}

impl<F: FnMut(&str, StoredFunctionSite) -> Result<(), SQLError>>
    crate::ir::observation::ScalarObserver for RuntimeCalls<'_, '_, F>
{
    fn scalar<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &crate::ScalarExpr,
        _: &mut W,
    ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send {
        std::future::ready(match expression {
            crate::ScalarExpr::Func { name, binding, .. } => {
                self.call(name, binding.as_ref(), StoredFunctionSite::Expression)
            }
            crate::ScalarExpr::WindowCall { name, .. } => {
                self.call(name, None, StoredFunctionSite::Window)
            }
            _ => Ok(()),
        })
    }
}

impl<F: FnMut(&str, StoredFunctionSite) -> Result<(), SQLError>> SourceObserver
    for RuntimeCalls<'_, '_, F>
{
    fn source<W: crate::catalog::work::Work + Send>(
        &mut self,
        member: SourceMember<'_>,
        _: &ProductionControl<'_>,
        _: &mut W,
    ) -> impl std::future::Future<Output = Result<(), SQLError>> + Send {
        std::future::ready(match member.function() {
            Some((name, binding)) => self.call(name, binding, StoredFunctionSite::From),
            None => Ok(()),
        })
    }
}

async fn runtime_calls<W: crate::catalog::work::Work + Send>(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    scheduler: &mut W,
    visit: &mut impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut calls = RuntimeCalls {
        control: *control,
        visit,
    };
    crate::plan::visit_scalar_nodes_with_work(plan, control, scheduler, &mut calls).await?;
    visit_references_with_work(plan, control, scheduler, &mut |_, _| Ok(()), &mut calls).await
}

mod types;
pub use types::visit_stored_plan_output_types;
pub(crate) use types::{visit_plan_type_metadata, StoredPlanOutput, TypeObserver};

fn visit_references(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    visit: &mut impl FnMut(&str, bool) -> Result<(), SQLError>,
    source_visit: &mut impl FnMut(SourceMember<'_>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(visit_references_with_work(
        plan,
        control,
        &mut (),
        visit,
        &mut Immediate(source_visit),
    ))
}

async fn visit_references_with_work<W: crate::catalog::work::Work + Send>(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    scheduler: &mut W,
    visit: &mut impl FnMut(&str, bool) -> Result<(), SQLError>,
    source_visit: &mut impl SourceObserver,
) -> Result<(), SQLError> {
    walk_relations(
        plan,
        Purpose::Dependencies,
        control,
        scheduler,
        &mut |input, _| input.visit_names(control, &mut *visit),
        source_visit,
    )
    .await
}

async fn walk_relations<'a, W: crate::catalog::work::Work + Send>(
    plan: PlanRef<'a>,
    purpose: Purpose<'_>,
    control: &ProductionControl<'_>,
    scheduler: &mut W,
    visit: &mut impl FnMut(RelationInput<'a>, RelationAuthority<'a>) -> Result<(), SQLError>,
    source_visit: &mut impl SourceObserver,
) -> Result<(), SQLError> {
    any_relation(
        Task::Plan(plan),
        std::iter::empty(),
        purpose,
        control,
        scheduler,
        &mut |input, authority| {
            visit(input, authority)?;
            Ok(false)
        },
        source_visit,
    )
    .await
    .map(|_| ())
}

pub fn source_plan_references_relation(
    source: &SourcePlan,
    target: &RelationIdentity,
    inherited: &BTreeSet<String>,
) -> bool {
    references_relation(Task::Source(source), target, inherited)
}

pub fn query_plan_references_relation(
    query: &crate::plan::QueryPlan,
    target: &RelationIdentity,
    inherited: &BTreeSet<String>,
) -> bool {
    references_relation(Task::Plan(PlanRef::Query(query)), target, inherited)
}

fn references_relation(
    root: Task<'_>,
    target: &RelationIdentity,
    inherited: &BTreeSet<String>,
) -> bool {
    let control = ProductionControl::uncontrolled();
    crate::catalog::work::inline(any_relation(
        root,
        inherited.iter().map(String::as_str),
        Purpose::Dependencies,
        &control,
        &mut (),
        &mut |input, _| {
            let mut found = false;
            input.visit_names(&control, |name, _| {
                found |= super::relation_reference_matches(name, target);
                Ok(())
            })?;
            Ok(found)
        },
        &mut Immediate(|_: SourceMember<'_>| Ok(())),
    ))
    // DDL must retain the dependency if a stored input cannot be inspected.
    .unwrap_or(true)
}

/// Visit concrete inputs until one satisfies the predicate. Search and full
/// visitation share CTE visibility, command targets and failure handling.
async fn any_relation<'a, W: crate::catalog::work::Work + Send>(
    root: Task<'a>,
    inherited: impl Iterator<Item = &'a str>,
    purpose: Purpose<'_>,
    control: &ProductionControl<'_>,
    scheduler: &mut W,
    visit: &mut impl FnMut(RelationInput<'a>, RelationAuthority<'a>) -> Result<bool, SQLError>,
    source_visit: &mut impl SourceObserver,
) -> Result<bool, SQLError> {
    let mut work = Work {
        pending: ProductionSmallVec::new(*control),
        visible: ProductionMap::new(*control),
        control: *control,
    };
    let mut authority = RelationAuthority::default();
    for name in inherited {
        work.add(name)?;
    }
    work.pending.push(root)?;
    while let Some(task) = work.pending.pop() {
        checkpoint(control, scheduler).await?;
        match task {
            Task::Plan(plan) => {
                if !matches!(purpose, Purpose::Dependencies) {
                    let current = authority.enter(plan);
                    if authority != current {
                        work.pending.push(Task::Restore(authority))?;
                        authority = current;
                    }
                }
                let (ctes, body) = match plan {
                    PlanRef::Query(query) => (query.ctes.as_slice(), Task::Root(&query.root)),
                    PlanRef::Command(command) => {
                        if purpose.locks() && visit_target(command, authority, purpose, visit)? {
                            return Ok(true);
                        }
                        (command.ctes(), Task::Command(command))
                    }
                };
                work.enter(ctes, body, scheduler).await?;
            }
            Task::Restore(previous) => authority = previous,
            Task::CTEs(ctes, index, recursive) => {
                if let Some(cte) = ctes.get(index) {
                    work.pending.push(Task::CTEs(ctes, index + 1, recursive))?;
                    if !recursive {
                        work.pending.push(Task::Add(&cte.name))?;
                    }
                    work.pending.push(Task::Plan(match &cte.body {
                        CTEPlanBody::Query(query) => PlanRef::Query(query),
                        CTEPlanBody::Command(command) => PlanRef::Command(command),
                    }))?;
                }
            }
            Task::Queries(queries) => {
                let next = if purpose.locks() {
                    queries.split_first()
                } else {
                    queries.split_last()
                };
                if let Some((query, rest)) = next {
                    if !rest.is_empty() {
                        work.pending.push(Task::Queries(rest))?;
                    }
                    work.pending.push(Task::Plan(PlanRef::Query(query)))?;
                }
            }
            Task::Add(name) => work.add(name)?,
            Task::Leave(ctes) => work.leave(ctes, scheduler).await?,
            Task::Root(root) => work.root(root, purpose)?,
            Task::Source(source) => {
                source_visit
                    .source(SourceMember::Source(source), control, scheduler)
                    .await?;
                if let SourcePlan::FunctionGroup { functions, .. } = source {
                    for function in functions {
                        checkpoint(control, scheduler).await?;
                        source_visit
                            .source(SourceMember::Function(function), control, scheduler)
                            .await?;
                    }
                }
                if work
                    .source(
                        source,
                        purpose,
                        &mut |input| visit(input, authority),
                        scheduler,
                    )
                    .await?
                {
                    return Ok(true);
                }
            }
            Task::Command(command) => {
                if !purpose.locks() && visit_target(command, authority, purpose, visit)? {
                    return Ok(true);
                }
                work.command(command, purpose)?;
            }
        }
    }
    control.check()?;
    Ok(false)
}

fn visit_target<'a>(
    command: &'a CommandPlan,
    authority: RelationAuthority<'a>,
    purpose: Purpose<'_>,
    visit: &mut impl FnMut(RelationInput<'a>, RelationAuthority<'a>) -> Result<bool, SQLError>,
) -> Result<bool, SQLError> {
    if let Some(target) = command.stored_mutation_target() {
        // INSERT writes only the named table. Its stored declaration still
        // carries the original inheritance flag for dependency consumers.
        let include_descendants = target.include_descendants
            && !(purpose.locks() && matches!(command, CommandPlan::Insert(_)));
        return visit(
            RelationInput::Table {
                name: target.name,
                include_descendants,
            },
            authority.target(command),
        );
    }
    if !purpose.locks() && !matches!(command, CommandPlan::Notify { .. } | CommandPlan::Empty) {
        return Err(SQLError::Internal(
            "unsupported stored command relation scope".into(),
        ));
    }
    Ok(false)
}

struct Work<'a, 'c> {
    pending: ProductionSmallVec<'c, [Task<'a>; 8]>,
    visible: ProductionMap<'c, RelationName<'a>, usize>,
    control: ProductionControl<'c>,
}

impl<'a> Work<'a, '_> {
    fn add(&mut self, name: &'a str) -> Result<(), SQLError> {
        let name = RelationName::decoded(name);
        let count = self.visible.get(&name).copied().unwrap_or(0);
        self.visible.insert_copy(
            name,
            count
                .checked_add(1)
                .ok_or_else(|| SQLError::Internal("CTE scope depth overflow".into()))?,
        )?;
        Ok(())
    }

    async fn leave<W: crate::catalog::work::Work>(
        &mut self,
        ctes: &'a [CTEPlan],
        scheduler: &mut W,
    ) -> Result<(), SQLError> {
        for cte in ctes {
            checkpoint(&self.control, scheduler).await?;
            let name = RelationName::decoded(&cte.name);
            let count = self.visible.remove(&name).expect("entered CTE scope");
            if count > 1 {
                self.visible.insert_copy(name, count - 1)?;
            }
        }
        Ok(())
    }

    async fn enter<W: crate::catalog::work::Work>(
        &mut self,
        ctes: &'a [CTEPlan],
        body: Task<'a>,
        scheduler: &mut W,
    ) -> Result<(), SQLError> {
        if ctes.is_empty() {
            self.pending.push(body)?;
            return Ok(());
        }
        let mut recursive = false;
        for cte in ctes {
            checkpoint(&self.control, scheduler).await?;
            recursive |= cte.recursive;
        }
        if recursive {
            for cte in ctes {
                checkpoint(&self.control, scheduler).await?;
                self.add(&cte.name)?;
            }
        }
        self.pending.push(Task::Leave(ctes))?;
        self.pending.push(body)?;
        self.pending.push(Task::CTEs(ctes, 0, recursive))?;
        Ok(())
    }

    // Dependencies and authorization retain their historical observation order.
    // Lock order is observable through waits, so push those inputs in reverse.
    fn schedule(
        &mut self,
        inputs: [Option<Task<'a>>; 3],
        purpose: Purpose<'_>,
    ) -> Result<(), SQLError> {
        let mut inputs = inputs;
        if purpose.locks() {
            inputs.reverse();
        }
        for input in inputs.into_iter().flatten() {
            self.pending.push(input)?;
        }
        Ok(())
    }

    fn command(&mut self, command: &'a CommandPlan, purpose: Purpose<'_>) -> Result<(), SQLError> {
        let (first, rest) = command.query_input_parts();
        self.schedule(
            [
                first.map(|query| Task::Plan(PlanRef::Query(query))),
                (!rest.is_empty()).then_some(Task::Queries(rest)),
                command.source_input().map(Task::Source),
            ],
            purpose,
        )
    }

    fn root(&mut self, root: &'a RelationalPlan, purpose: Purpose<'_>) -> Result<(), SQLError> {
        let (first, second, queries) = match root {
            RelationalPlan::QueryBlock(block) => (
                block.from.as_ref().map(Task::Source),
                None,
                &block.subqueries,
            ),
            RelationalPlan::SetOp {
                left,
                right,
                subqueries,
                ..
            } => (
                Some(Task::Plan(PlanRef::Query(left))),
                Some(Task::Plan(PlanRef::Query(right))),
                subqueries,
            ),
            RelationalPlan::Values { subqueries, .. } => (None, None, subqueries),
        };
        self.schedule(
            [
                first,
                second,
                (!queries.is_empty()).then_some(Task::Queries(queries)),
            ],
            purpose,
        )
    }

    async fn source<W: crate::catalog::work::Work>(
        &mut self,
        source: &'a SourcePlan,
        purpose: Purpose<'_>,
        visit: &mut impl FnMut(RelationInput<'a>) -> Result<bool, SQLError>,
        scheduler: &mut W,
    ) -> Result<bool, SQLError> {
        match source {
            SourcePlan::Table {
                name,
                include_descendants,
                ..
            } => {
                let reference = RelationIdentity::borrowed_reference(name).ok_or_else(|| {
                    SQLError::Internal("malformed stored relation reference".into())
                })?;
                let hidden = reference.schema.is_none()
                    && (self.visible.get(&reference.name).is_some()
                        || matches!(purpose, Purpose::Locking(names) if names.contains_name(reference.name)));
                if !hidden {
                    return visit(RelationInput::Table {
                        name,
                        include_descendants: *include_descendants,
                    });
                }
            }
            SourcePlan::Join { left, right, .. } => {
                self.pending.push(Task::Source(right))?;
                self.pending.push(Task::Source(left))?;
            }
            SourcePlan::Subquery { body, .. } => {
                self.pending.push(Task::Plan(PlanRef::Query(body)))?;
            }
            SourcePlan::Function { relations, .. } => {
                if let Some(relations) = relations {
                    return visit(RelationInput::OperatorJoin(relations));
                }
            }
            SourcePlan::FunctionGroup { functions, .. } => {
                for function in functions {
                    checkpoint(&self.control, scheduler).await?;
                    if let Some(relations) = &function.relations {
                        if visit(RelationInput::OperatorJoin(relations))? {
                            return Ok(true);
                        }
                    }
                }
            }
            SourcePlan::Values { .. } | SourcePlan::RetainedRows(_) => {}
        }
        Ok(false)
    }
}

async fn checkpoint<W: crate::catalog::work::Work>(
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<(), SQLError> {
    control.check()?;
    work.checkpoint().await?;
    control.check()?;
    Ok(())
}

#[cfg(test)]
mod native_tests;
#[cfg(test)]
mod tests;
