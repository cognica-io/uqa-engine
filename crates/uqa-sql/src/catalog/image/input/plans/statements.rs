//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored syntax shares native plan admission, suspended ownership and iterative retirement.

use super::{invalid, Fields, Input, PlanMemory, SQLError};
use crate::ast::{
    AssignmentStep, AssignmentTarget, AssignmentTargets, CTECycleClause, DeleteStmt, Expr,
    FrameBound, FromClause, InsertStmt, MergeStmt, MergeWhen, MultipleAssignmentTargets,
    OnConflict, OnConflictAction, OrderBy, Projection, SelectStmt, SetOp, Statement, TableFunction,
    UpdateStmt, WindowDefinition, WindowFrame, WindowSpec, CTE,
};
type Step = super::driver::Step<Kind>;

mod api;
pub use api::CapturedStatement;
pub(crate) use api::StoredSyntaxRetirement;
mod fields;
use fields::{Body, Empty, Field, Tree};
#[macro_use]
mod schema;
mod expressions;
#[macro_use]
mod metadata;
mod mutations;
mod queries;
mod row_security;
mod rules;
pub(crate) use row_security::{read_table_row_security_image, read_table_row_security_image_from};
pub(in crate::catalog::image) use rules::read as read_rules;
mod routines;
pub(in crate::catalog::image) use routines::read as read_routines;
mod sources;
#[cfg(test)]
mod tests;
mod validation;

syntax_nodes! {
    Statement: Statement, Query: SelectStmt, Source: FromClause, Expression: Expr,
    Set: SetOp, CTE: CTE, Cycle: CTECycleClause,
    Insert: InsertStmt, Update: UpdateStmt, Delete: DeleteStmt, Merge: MergeStmt,
    Conflict: OnConflict, ConflictConstraint: crate::ast::ConflictTargetConstraint, ConflictAction: OnConflictAction, MergeAction: MergeWhen,
    Target: AssignmentTarget, Targets: AssignmentTargets, Step: AssignmentStep<Expr>,
    MultipleTargets: MultipleAssignmentTargets<Expr>, Assignment: (AssignmentTargets, Expr),
    Projection: Projection, Order: OrderBy, Function: TableFunction,
    Window: WindowDefinition, WindowSpec: WindowSpec, WindowFrame: WindowFrame, Bound: FrameBound,
    Expressions: Vec<Expr>, Rows: Vec<Vec<Expr>>, CTEs: Vec<CTE>,
    Projections: Vec<Projection>, Orders: Vec<OrderBy>, Functions: Vec<TableFunction>,
    Windows: Vec<WindowDefinition>, Assignments: Vec<(AssignmentTargets, Expr)>,
    TargetsList: Vec<AssignmentTarget>, Steps: Vec<AssignmentStep<Expr>>, MergeActions: Vec<MergeWhen>,
    Rule: crate::ast::CreateRule, RowSecurity: crate::catalog::row_security::TableRowSecurity,
    Policy: crate::catalog::row_security::StoredRowPolicy, Policies: Vec<crate::catalog::row_security::StoredRowPolicy>,
    Address: crate::catalog::dependencies::ObjectAddress, Addresses: Vec<crate::catalog::dependencies::ObjectAddress>,
    PolicyPredicate: crate::catalog::row_security::StoredPolicyPredicate, PolicyRange: crate::catalog::row_security::PolicyRange, PolicyRanges: Vec<crate::catalog::row_security::PolicyRange>,
    PolicyRoles: crate::catalog::row_security::PolicyRoles, Routine: crate::ast::CreateFunction, RoutineParam: crate::ast::FunctionParam,
    RoutineBody: crate::ast::FunctionBody, ExternalFunction: crate::ast::ExternalFunction,
    RoutineSupport: crate::ast::RoutineSupport, BoundTypeFunction: crate::ast::BoundTypeFunction, RoutineParams: Vec<crate::ast::FunctionParam>, Statements: Vec<Statement>,
}

syntax_members! {
    crate::catalog::row_security::TableRowSecurity, crate::catalog::row_security::StoredRowPolicy, Vec<crate::catalog::row_security::StoredRowPolicy>, crate::catalog::row_security::PolicyRoles,
    crate::catalog::dependencies::ObjectAddress, Vec<crate::catalog::dependencies::ObjectAddress>,
    crate::catalog::row_security::StoredPolicyPredicate, crate::catalog::row_security::PolicyRange, Vec<crate::catalog::row_security::PolicyRange>,
    Statement, SelectStmt, FromClause, Expr, SetOp, CTECycleClause,
    InsertStmt, UpdateStmt, DeleteStmt, MergeStmt, OnConflict, crate::ast::ConflictTargetConstraint, OnConflictAction, MergeWhen,
    AssignmentTarget, AssignmentTargets, AssignmentStep<Expr>, MultipleAssignmentTargets<Expr>,
    (AssignmentTargets, Expr), Projection, OrderBy, TableFunction,
    WindowDefinition, WindowSpec, WindowFrame, FrameBound,
    Vec<Expr>, Vec<Vec<Expr>>, Vec<CTE>, Vec<Projection>, Vec<OrderBy>, Vec<TableFunction>,
    Vec<WindowDefinition>, Vec<(AssignmentTargets, Expr)>, Vec<AssignmentTarget>,
    Vec<AssignmentStep<Expr>>, Vec<MergeWhen>,
    crate::ast::CreateRule, crate::ast::CreateFunction, crate::ast::FunctionParam, crate::ast::FunctionBody,
    crate::ast::ExternalFunction, crate::ast::BoundTypeFunction, crate::ast::RoutineSupport,
    Vec<crate::ast::FunctionParam>, Vec<Statement>,
}

fn construct<T: Tree>(memory: &mut PlanMemory) -> Result<Node, SQLError> {
    Ok(<T as Body>::new(memory)?.into_node())
}

impl super::NativeNode for Node {
    type Kind = Kind;
    fn empty() -> Self {
        Self::Empty
    }
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
    fn new(kind: Kind, memory: &mut PlanMemory) -> Result<Self, SQLError> {
        kind.begin(memory)
    }
    fn read(
        frame: &mut super::Frame<Self>,
        input: &mut Input<'_>,
        memory: &mut PlanMemory,
    ) -> Result<Step, SQLError> {
        frame
            .node
            .body()
            .read(frame.position, &mut frame.count, input, memory)
    }
    fn validate(frame: &mut super::Frame<Self>, input: &Input<'_>) -> Result<(), SQLError> {
        validation::observe(&frame.node, &mut frame.references);
        validation::validate(&frame.node, &frame.references, input)
    }
    async fn read_fields(
        frame: &mut super::Frame<Self>,
        input: &mut Fields<'_>,
        memory: &mut PlanMemory,
    ) -> Result<Step, SQLError> {
        await_field!(frame
            .node
            .read_fields(frame.position, &mut frame.count, input, memory))
    }
    fn validate_step(frame: &mut super::Frame<Self>, position: usize) -> Result<bool, SQLError> {
        if position == 0 {
            validation::observe(&frame.node, &mut frame.references);
        }
        validation::validate_step(&frame.node, &frame.references, position)
    }
    fn attach(frame: &mut super::Frame<Self>, child: super::Frame<Self>) {
        if validation::carries_enclosing_references(&child.node) {
            frame.references.absorb(child.references);
        }
        frame.node.body().attach(&mut frame.position, child.node);
    }
    fn retire_scalars(_: &mut super::Frame<Self>) {}
    fn retire_child(frame: &mut super::Frame<Self>) -> crate::plan::retirement::RetiredChild<Self> {
        if let Node::RoutineParam(crate::ast::FunctionParam {
            default_type: Some(crate::ast::RoutineDefaultType::Concrete(ty)),
            ..
        }) = &mut frame.node
        {
            if !ty.retire_step() {
                return crate::plan::retirement::RetiredChild::Continue;
            }
        }
        frame.node.body().retire(&mut frame.position)
    }
}
