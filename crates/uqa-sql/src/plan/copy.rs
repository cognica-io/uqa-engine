//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Destination admission for complete SQL syntax and executable query/mutation copies.

use super::mutable::memory::{RewriteField, RewriteMemory};
use super::{CommandPlan, ExpressionPlan, PlanRef, QueryPlan, UnifiedPlan};
use crate::{catalog::roles::RoleReference, SQLError, ScalarExpr};
use uqa_core::memory::{
    BudgetedVec, MemoryReservation, OwnedSet, Produced, ProductionControl, ProductionVec,
};

mod attached_queries;
mod command;
mod generated_sources;
mod lowering;
pub use lowering::{RetainedExecutablePlan, StoredStatementObserver};
mod owned_mutation;
mod production;
mod query;
pub use query::QueryBlockInput;
mod retained;
mod source;
mod specialization;
pub(crate) mod stored_plan;
mod syntax;
pub(crate) use production::{CollectSyntax, SyntaxProduction, SyntaxVector};
pub(crate) use specialization::copy_specialized_function;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, SQLError>;

/// Copy retained SQL syntax through its owning constructors, admitting each destination before allocation.
pub(crate) fn copy_syntax_with_control<T: syntax::SyntaxCopy + Clone>(
    value: &T,
    control: &ProductionControl<'_>,
) -> Result<Produced<T>> {
    control.check()?;
    let Some(mut copying) = Copying::new(*control) else {
        return Ok(control.finish(value.clone(), None)?);
    };
    let value = value.copy_syntax(&mut copying)?;
    copying.finish(value)
}

pub(crate) fn capture_definition_with_control<T: syntax::SyntaxCopy + Clone>(
    value: &T,
    control: &ProductionControl<'_>,
) -> Result<Produced<T>> {
    control.check()?;
    let mut copying = Copying::capture(*control, CopyPurpose::Definition);
    let value = value.copy_syntax(&mut copying)?;
    copying.finish(value)
}

impl super::CTEPlan {
    /// Copy only a declaration's scheduling metadata and transfer an independently admitted query body. The replaced body is never copied; the selected root retains its original allocation and lease.
    pub fn copy_with_query(
        &self,
        query: super::OwnedQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        let query = query.into_produced_box(control)?;
        let Some(mut copying) = Copying::new(*control) else {
            return Ok(control.finish(
                Self {
                    name: self.name.clone(),
                    columns: self.columns.clone(),
                    recursive: self.recursive,
                    materialization: self.materialization,
                    search: self.search.clone(),
                    cycle: self.cycle.clone(),
                    body: super::CTEPlanBody::Query(
                        query.into_uncontrolled().expect("ordinary CTE query"),
                    ),
                },
                None,
            )?);
        };
        let plan = copying.cte_using(self, |copying| {
            Ok(super::CTEPlanBody::Query(copying.take(query)))
        })?;
        copying.finish(plan)
    }

    /// Copy a complete CTE declaration under the selected allowance and cancellation scopes.
    pub fn clone_with_control(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>> {
        control.check()?;
        let Some(mut copying) = Copying::new(*control) else {
            return Ok(control.finish(self.clone(), None)?);
        };
        let plan = copying.cte(self)?;
        copying.finish(plan)
    }
}

impl super::QueryBlockPlan {
    /// Retain an immutable physical recheck input under the invoking request's allowance.
    pub fn clone_with_control(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>> {
        control.check()?;
        let Some(mut copying) = Copying::new(*control) else {
            return Ok(control.finish(self.clone(), None)?);
        };
        let block = copying.block(self)?;
        copying.finish(block)
    }
}

impl super::InsertPlan {
    /// Capture a retained INSERT executable before scheduling its source, admitting each private destination without evaluating expressions.
    pub fn clone_with_control(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>> {
        copy_syntax_with_control(self, control)
    }
}

impl QueryPlan {
    /// Make an independent, caller-owned executable copy for editing. Immutable
    /// analysis descriptors and retained literal owners stay shared.
    pub fn try_clone(&self) -> Result<Self> {
        let mut copying =
            Copying::capture(ProductionControl::uncontrolled(), CopyPurpose::Executable);
        copying.query(self)
    }

    /// Copy a relational executable and its query/mutation CTEs, admitting destination capacities and owned payloads before allocation. Immutable analysis descriptors and retained row/literal identities remain shared.
    pub fn clone_with_control(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>> {
        control.check()?;
        let mut copying = Copying::capture(*control, CopyPurpose::Executable);
        let plan = copying.query(self)?;
        copying.finish(plan)
    }
}

impl ExpressionPlan {
    /// Copy a scalar expression and its owned query arena under the same production allowance.
    pub fn clone_with_control(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>> {
        control.check()?;
        let Some(mut copying) = Copying::new(*control) else {
            return Ok(control.finish(self.clone(), None)?);
        };
        let expression = copying.expression(self)?;
        copying.finish(expression)
    }
}

impl UnifiedPlan {
    /// Copy complete analyzed syntax, including utility commands, admitting each owned destination before construction. Transient bindings and shared immutable input owners preserve their original identities.
    pub fn clone_with_control(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>> {
        control.check()?;
        let Some(mut copying) = Copying::new(*control) else {
            return Ok(control.finish(self.clone(), None)?);
        };
        let plan = syntax::SyntaxCopy::copy_syntax(self, &mut copying)?;
        copying.finish(plan)
    }

    /// Copy a query or INSERT/UPDATE/DELETE/MERGE executable. Utility commands have separate preparation and lifetime owners and are rejected by this executable-only operation.
    pub fn clone_executable_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        PlanRef::from(self).clone_executable_with_control(control)
    }
}

impl PlanRef<'_> {
    /// Copy the complete borrowed plan, including utility syntax, into admitted storage.
    pub fn clone_with_control(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<UnifiedPlan>> {
        control.check()?;
        let Some(mut copying) = Copying::new(*control) else {
            return Ok(control.finish(self.to_owned(), None)?);
        };
        let plan = match self {
            Self::Query(query) => {
                UnifiedPlan::Query(copying.boxed(|copying| copying.query(query))?)
            }
            Self::Command(command) => {
                UnifiedPlan::Command(copying.boxed(|copying| copying.command_syntax(command))?)
            }
        };
        copying.finish(plan)
    }

    /// Copy a borrowed query or mutation directly into its admitted executable owner, without first constructing a temporary statement wrapper.
    pub fn clone_executable_with_control(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<UnifiedPlan>> {
        control.check()?;
        let Some(mut copying) = Copying::new(*control) else {
            if let Self::Command(command) = self {
                require_mutation(command)?;
            }
            return Ok(control.finish(self.to_owned(), None)?);
        };
        let plan = match self {
            Self::Query(query) => {
                UnifiedPlan::Query(copying.boxed(|copying| copying.query(query))?)
            }
            Self::Command(command) => {
                UnifiedPlan::Command(copying.boxed(|copying| copying.command(command))?)
            }
        };
        copying.finish(plan)
    }
}

fn require_mutation(command: &CommandPlan) -> Result<()> {
    if matches!(
        command,
        CommandPlan::Insert(_)
            | CommandPlan::Update(_)
            | CommandPlan::Delete(_)
            | CommandPlan::Merge(_)
    ) {
        Ok(())
    } else {
        Err(SQLError::Internal(
            "utility command has no query execution copy".into(),
        ))
    }
}

type ParameterLookup<'a> = dyn Fn(&crate::ast::Expr) -> Option<usize> + Sync + 'a;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyPurpose {
    Executable,
    /// Independent executable subtree whose constructor also owns its retirement stack.
    Replacement,
    Definition,
    Stored,
    /// Construct a raw routine header field from its existing syntax shape. Its text and list entries advance in the stored declaration cursor.
    StoredHeader(HeaderText),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderText {
    BeforeBody,
    WhenSelected,
}

pub(crate) fn capture_stored_with_control<T: syntax::SyntaxCopy>(
    value: &T,
    control: &ProductionControl<'_>,
) -> Result<Produced<T>> {
    Ok(capture_stored_with_footprint(value, control)?.0)
}

pub(crate) fn capture_stored_with_footprint<T: syntax::SyntaxCopy>(
    value: &T,
    control: &ProductionControl<'_>,
) -> Result<(Produced<T>, usize)> {
    capture_stored(value, control, |copying| copying.retained_children)
}

fn capture_stored<T: syntax::SyntaxCopy, F>(
    value: &T,
    control: &ProductionControl<'_>,
    fields: impl FnOnce(&Copying<'_>) -> F,
) -> Result<(Produced<T>, F)> {
    control.check()?;
    let mut copying = Copying::capture(*control, CopyPurpose::Stored);
    let value = value.copy_syntax(&mut copying)?;
    let fields = fields(&copying);
    Ok((copying.finish(value)?, fields))
}

pub(crate) struct Copying<'a> {
    control: ProductionControl<'a>,
    purpose: CopyPurpose,
    memory: Option<MemoryReservation>,
    retained_children: usize,
    has_merge_targets: bool,
    fields: Option<BudgetedVec<RewriteField>>,
    scalar_items: Option<BudgetedVec<Option<super::scalar::ScalarMemory>>>,
    parameters: Option<&'a ParameterLookup<'a>>,
    plan_retirement: Option<super::retirement::construction::Context>,
}

trait CopyBuffer<T> {
    fn values_mut(&mut self) -> &mut BudgetedVec<T>;
    fn into_parts(self) -> (Vec<T>, MemoryReservation);
}
impl<T> CopyBuffer<T> for BudgetedVec<T> {
    fn values_mut(&mut self) -> &mut BudgetedVec<T> {
        self
    }
    fn into_parts(self) -> (Vec<T>, MemoryReservation) {
        self.into_parts()
    }
}

mod owned_assignments;
pub(crate) use owned_assignments::{assignment_vector, null_assignment};
mod owned_deferred;
mod owned_projection;
mod owned_query;
mod owned_scalar;
mod stored_routine;
pub use stored_routine::{
    StoredRoutineDefinition, StoredRoutineParameterEdit, StoredRoutineStatementEdit,
    StoredStatementCompilation,
};

impl<'a> Copying<'a> {
    fn new(control: ProductionControl<'a>) -> Option<Self> {
        control
            .budget()
            .map(|_| Self::capture(control, CopyPurpose::Executable))
    }

    fn capture(control: ProductionControl<'a>, purpose: CopyPurpose) -> Self {
        Self {
            control,
            purpose,
            memory: control.empty_reservation(),
            retained_children: 0,
            has_merge_targets: false,
            fields: None,
            scalar_items: None,
            parameters: None,
            plan_retirement: None,
        }
    }

    fn executable(&self) -> bool {
        matches!(
            self.purpose,
            CopyPurpose::Executable | CopyPurpose::Replacement
        )
    }

    pub(in crate::plan) fn track_replacement(
        &mut self,
        context: &super::retirement::construction::Context,
    ) {
        self.purpose = CopyPurpose::Replacement;
        self.plan_retirement = Some(context.clone());
    }

    fn reserve(&mut self, bytes: usize) -> Result<()> {
        if let Some(memory) = &mut self.memory {
            memory.grow(bytes)?;
        }
        Ok(())
    }

    fn absorb(&mut self, memory: Option<MemoryReservation>) {
        self.memory = self.control.combine(self.memory.take(), memory);
    }

    pub(super) fn for_rewrite(control: ProductionControl<'a>) -> Option<Self> {
        let mut copying = Self::new(control)?;
        copying.fields = Some(BudgetedVec::new(
            control.budget().expect("controlled rewrite"),
        ));
        Some(copying)
    }

    pub(super) fn into_rewrite_memory(self) -> RewriteMemory {
        let direct = self.memory.expect("controlled rewrite");
        let mut fields = self.fields.expect("mutable copy records fields");
        if let Some(items) = self.scalar_items {
            assert!(fields.is_empty(), "scalar vectors have indexed ownership");
            return RewriteMemory::Scalars { direct, items };
        }
        // A scalar-only field already owns its complete payload. Keep that owner directly instead of retaining a second one-element field vector for every cell.
        if direct.bytes() == 0 && fields.len() == 1 && fields[0].name == "scalar" {
            return fields
                .pop()
                .expect("single scalar field")
                .memory
                .take()
                .expect("scalar owner");
        }
        RewriteMemory::fields(direct, fields)
    }

    #[inline(never)]
    fn enter_rewrite_field(&mut self) -> Result<Option<Self>> {
        if self.fields.is_none() {
            return Ok(None);
        }
        self.control.check()?;
        self.fields.as_mut().expect("mutable copy").reserve(1)?;
        let mut child = Self::for_rewrite(self.control).expect("controlled rewrite");
        child.parameters = self.parameters;
        if self.purpose == CopyPurpose::Replacement {
            // Every structural edge of a copied block enters at least one
            // constructor field. Siblings reuse the same admitted frames.
            child.track_replacement(
                &self
                    .plan_retirement
                    .as_ref()
                    .expect("replacement owner")
                    .child(&self.control)?,
            );
        } else {
            child.plan_retirement.clone_from(&self.plan_retirement);
        }
        Ok(Some(child))
    }

    #[inline(never)]
    fn finish_rewrite_field(&mut self, name: &'static str, child: Self) -> Result<()> {
        self.fields
            .as_mut()
            .expect("mutable copy")
            .push(RewriteField {
                name,
                memory: Some(child.into_rewrite_memory()),
            })?;
        Ok(())
    }

    fn field<T>(
        &mut self,
        name: &'static str,
        copy: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let mut child = self.enter_rewrite_field()?;
        let value = copy(child.as_mut().unwrap_or(self))?;
        if let Some(child) = child {
            self.finish_rewrite_field(name, child)?;
        }
        Ok(value)
    }

    pub(super) fn command_syntax(&mut self, command: &CommandPlan) -> Result<CommandPlan> {
        syntax::SyntaxCopy::copy_syntax(command, self)
    }

    fn check(&self) -> Result<()> {
        Ok(self.control.check()?)
    }

    fn finish<T>(self, value: T) -> Result<Produced<T>> {
        Ok(self.control.finish(value, self.memory)?)
    }

    pub(in crate::plan) fn take<T>(&mut self, output: Produced<T>) -> T {
        let (value, memory) = output.into_parts();
        self.absorb(memory);
        value
    }

    fn reserve_slots<T>(&mut self, len: usize) -> Result<Vec<T>> {
        let mut slots = ProductionVec::new(self.control);
        slots.reserve(len)?;
        Ok(self.take(slots.finish()?))
    }

    pub(crate) fn map<I: ExactSizeIterator, T>(
        &mut self,
        items: I,
        copy: impl FnMut(&mut Self, I::Item) -> Result<T>,
    ) -> Result<Vec<T>> {
        self.map_with_buffer(items, copy, BudgetedVec::new)
    }

    fn map_with_buffer<I: ExactSizeIterator, T, B: CopyBuffer<T>>(
        &mut self,
        items: I,
        mut copy: impl FnMut(&mut Self, I::Item) -> Result<T>,
        buffer: impl FnOnce(&uqa_core::memory::MemoryBudget) -> B,
    ) -> Result<Vec<T>> {
        self.check()?;
        let Some(budget) = self.control.budget() else {
            return items
                .map(|item| {
                    self.check()?;
                    copy(self, item)
                })
                .collect();
        };
        let mut output = buffer(budget);
        output.values_mut().reserve(items.len())?;
        if let Some(fields) = &mut self.fields {
            fields.reserve(items.len())?;
        }
        for item in items {
            self.check()?;
            output
                .values_mut()
                .push(self.field("item", |copying| copy(copying, item))?)?;
        }
        let (output, memory) = output.into_parts();
        self.absorb(Some(memory));
        Ok(output)
    }

    pub(crate) fn set<K: Ord>(
        &mut self,
        keys: &OwnedSet<K>,
        mut copy: impl FnMut(&mut Self, &K) -> Result<K>,
    ) -> Result<OwnedSet<K>> {
        let mut output = OwnedSet::new();
        for key in keys {
            self.check()?;
            self.reserve(OwnedSet::<K>::entry_bytes())?;
            output.insert(copy(self, key)?);
        }
        Ok(output)
    }

    fn boxed<T>(&mut self, copy: impl FnOnce(&mut Self) -> Result<T>) -> Result<Box<T>> {
        self.boxed_with(copy, std::convert::identity, std::convert::identity)
    }

    fn boxed_with<T, O>(
        &mut self,
        copy: impl FnOnce(&mut Self) -> Result<T>,
        retain: impl FnOnce(T) -> O,
        take: impl FnOnce(O) -> T,
    ) -> Result<Box<T>> {
        self.admit_box::<T>()?;
        let value = retain(copy(self)?);
        self.finish_box(value, take)
    }

    #[inline(never)]
    fn admit_bytes(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        self.reserve(bytes)
    }

    fn admit_box<T>(&mut self) -> Result<()> {
        self.admit_bytes(size_of::<T>())
    }

    fn finish_box<T, O>(&self, value: O, take: impl FnOnce(O) -> T) -> Result<Box<T>> {
        self.check()?;
        Ok(Box::new(take(value)))
    }

    pub(crate) fn text(&mut self, value: &str) -> Result<String> {
        let output = self.control.copy_text(value)?;
        Ok(self.take(output))
    }

    fn optional_text(&mut self, value: Option<&str>) -> Result<Option<String>> {
        value.map(|value| self.text(value)).transpose()
    }

    pub(in crate::plan) fn texts(&mut self, values: &[String]) -> Result<Vec<String>> {
        self.map(values.iter(), |copying, value| copying.text(value))
    }

    fn scalar(&mut self, expression: &ScalarExpr) -> Result<ScalarExpr> {
        if let Some(fields) = &mut self.fields {
            self.control.check()?;
            fields.reserve(1)?;
            let copied = expression.copy_for_rewrite(&self.control)?;
            let (expression, memory) = copied.into_rewrite_parts();
            self.fields
                .as_mut()
                .expect("mutable copy")
                .push(RewriteField {
                    name: "scalar",
                    memory: Some(RewriteMemory::Scalar(memory)),
                })?;
            return Ok(expression);
        }
        let output = if self.executable() {
            expression.clone_with_control(&self.control)?
        } else {
            let (output, children) = expression.capture_with_footprint(&self.control)?;
            self.retained_children = self
                .retained_children
                .checked_add(children)
                .ok_or(uqa_core::memory::MemoryError::SizeOverflow)?;
            output
        };
        Ok(self.take(output))
    }

    fn optional_scalar(&mut self, expression: Option<&ScalarExpr>) -> Result<Option<ScalarExpr>> {
        expression
            .map(|expression| self.scalar(expression))
            .transpose()
    }

    fn scalar_box(&mut self, expression: &ScalarExpr) -> Result<Box<ScalarExpr>> {
        self.boxed(|copying| copying.scalar(expression))
    }

    fn optional_scalar_box(
        &mut self,
        expression: Option<&ScalarExpr>,
    ) -> Result<Option<Box<ScalarExpr>>> {
        expression
            .map(|expression| self.scalar_box(expression))
            .transpose()
    }

    fn expression(&mut self, expression: &ExpressionPlan) -> Result<ExpressionPlan> {
        Ok(ExpressionPlan {
            scalar: self.scalar(&expression.scalar)?,
            subqueries: self.field("subqueries", |copying| {
                copying.map(expression.subqueries.iter(), Self::query)
            })?,
        })
    }

    fn ty(&mut self, ty: &crate::ColumnType) -> Result<crate::ColumnType> {
        let output = ty.clone_with_control(&self.control)?;
        Ok(self.take(output))
    }

    fn role(&mut self, role: Option<&RoleReference>) -> Result<Option<RoleReference>> {
        role.map(|role| match role {
            RoleReference::Named(name) => Ok(RoleReference::Named(self.text(name)?)),
            RoleReference::Bound(binding) => {
                Ok(RoleReference::Bound(std::sync::Arc::clone(binding)))
            }
        })
        .transpose()
    }

    fn identity(&mut self, identity: &crate::ColumnIdentity) -> Result<crate::ColumnIdentity> {
        let output = identity.clone_with_control(&self.control)?;
        Ok(self.take(output))
    }
}
