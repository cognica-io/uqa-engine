//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Set-returning call placement in analysis order, as `PostgreSQL`'s parse analysis checks it while it transforms each expression.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::{aggregate_levels::QueryField, Preparation, SQLError};
use crate::ast::FunctionBinding;
use crate::semantics::sets::placement::SetPlacement;
use crate::semantics::sets::placement_scope::placing_set_calls;

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    /// Analyze `clause` as the expression kind `placement`, then restore the enclosing kind.
    pub(super) fn in_placement<T>(
        &mut self,
        placement: SetPlacement,
        clause: impl FnOnce(&mut Self) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let previous = self.enter_placement(placement);
        let result = clause(self);
        self.restore_placement(previous);
        result
    }

    pub(super) fn enter_placement(
        &mut self,
        placement: SetPlacement,
    ) -> (SetPlacement, Option<QueryField>) {
        let previous = std::mem::replace(&mut self.scope.set_placement, placement);
        let field = self
            .schema_expression
            .aggregate_levels()
            .and_then(|levels| {
                QueryField::for_placement(placement).and_then(|field| levels.replace_field(field))
            });
        (previous, field)
    }

    pub(super) fn restore_placement(
        &mut self,
        (placement, field): (SetPlacement, Option<QueryField>),
    ) {
        self.scope.set_placement = placement;
        if let (Some(field), Some(levels)) = (field, self.schema_expression.aggregate_levels()) {
            levels.replace_field(field);
        }
    }

    /// Analyze a nested query or data-modifying statement as a level of its own, as `parse_sub_analyze` starts a new parse state: its clauses choose their own expression kinds, and its set-returning calls belong to no expression of the enclosing level.
    pub(super) fn in_query_level<T>(
        &mut self,
        level: impl FnOnce(&mut Self) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let saved = self.enter_query_level();
        let result = level(self);
        self.restore_query_level(saved);
        result
    }

    pub(super) fn enter_query_level(&mut self) -> (SetPlacement, usize, bool) {
        (
            std::mem::replace(&mut self.scope.set_placement, SetPlacement::Expanding),
            self.scope.set_calls,
            self.schema_expression.set_nested(true),
        )
    }

    pub(super) fn restore_query_level(
        &mut self,
        (placement, calls, nested): (SetPlacement, usize, bool),
    ) {
        self.schema_expression.set_nested(nested);
        self.scope.set_placement = placement;
        self.scope.set_calls = calls;
    }

    /// The set-returning calls analyzed so far at this query level.
    pub(super) fn set_calls(&self) -> usize {
        self.scope.set_calls
    }

    /// Reject a construct whose inputs, analyzed since the reading `before`, contain a set-returning call.
    pub(super) fn reject_set_inputs(
        &self,
        before: usize,
        error: impl FnOnce() -> SQLError,
    ) -> Result<(), SQLError> {
        if self.scope.set_calls == before || !placing_set_calls() {
            Ok(())
        } else {
            Err(error())
        }
    }

    /// Reject a set-returning call among the inputs, analyzed since the reading `before`, of a `COALESCE` or of an aggregate call, as `transformCoalesceExpr` and `check_agg_arguments` do. A set-returning call in an aggregate's FILTER was already rejected where it was analyzed.
    pub(super) fn check_set_inputs(
        &self,
        name: &str,
        selected: Option<&FunctionBinding>,
        before: usize,
    ) -> Result<(), SQLError> {
        if self.scope.set_calls == before || !placing_set_calls() {
            return Ok(());
        }
        if selected.is_none_or(|binding| binding.builtin)
            && crate::semantics::builtin_function_dispatch_name(name) == "coalesce"
        {
            return Err(crate::semantics::sets::placement::conditional_set_error(
                "set-returning functions are not allowed in COALESCE",
            ));
        }
        let scalar = selected
            .map(|binding| self.routines.is_scalar_function_binding(binding))
            .transpose()?
            .unwrap_or(false);
        if !scalar
            && (crate::semantics::is_builtin_aggregate_call(name, selected)
                || self.routines.has_registered_aggregate_function(name))
        {
            return Err(crate::semantics::sets::placement::conditional_set_error(
                "aggregate function calls cannot contain set-returning function calls",
            ));
        }
        Ok(())
    }

    /// Admit an analyzed call that returns a set where the current expression kind allows one, as `check_srf_call_placement` does, and record it. The reading `before` precedes the call's arguments. The routine analysis selected, or the catalog for an unselected call, classifies the call without analyzing its arguments again.
    pub(super) fn place_set_call(
        &mut self,
        name: &str,
        selected: Option<&FunctionBinding>,
        before: usize,
    ) -> Result<(), SQLError> {
        if placing_set_calls()
            && crate::semantics::sets::static_setness::function_may_return_set_statically(
                self.routines,
                name,
                selected,
            )
        {
            self.scope
                .set_placement
                .admit(self.scope.set_calls != before)?;
            self.scope.set_calls += 1;
        }
        Ok(())
    }
}
