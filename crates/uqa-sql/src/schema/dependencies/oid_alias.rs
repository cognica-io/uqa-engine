//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read OID alias constants at analysis as the `reg*` input functions read them: a `regclass`, `regtype`, `regproc`, `regprocedure` or `regnamespace` cast of a string literal, or a cast to an array of one of them, stores the OIDs the names resolve to, as parse analysis stores the constant, so a stored expression follows the objects through renames and a name no object has is reported where the expression is analyzed.

use crate::ast::{ColumnType, Expr};
use crate::expr::EngineHook;
use crate::plan::{QueryPlan, UnifiedPlan};
use crate::{SQLError, ScalarExpr};
use uqa_core::{memory::ProductionControl, Value};

mod production;
pub use production::read_prepared_oid_alias_constants_owned;
pub(crate) use production::read_unknown_constant_with_control;

/// A catalog that reads OID alias input: the object a name denotes for one alias type, resolved as the type's input function resolves it through the search path, with the input function's errors. `None` says the catalog has no such object; the reader then reports the input function's missing-object error.
pub trait OidAliasInput {
    fn resolve_oid_alias_input(&self, ty: &ColumnType, name: &str)
        -> Result<Option<i64>, SQLError>;

    /// Native catalogs admit parsed names and lookup workspace before allocation. External catalogs retain their existing callback.
    fn resolve_oid_alias_input_with_control(
        &self,
        ty: &ColumnType,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<i64>, SQLError> {
        control.check()?;
        let result = self.resolve_oid_alias_input(ty, name)?;
        control.check()?;
        Ok(result)
    }
}

impl<T: EngineHook + ?Sized> OidAliasInput for T {
    fn resolve_oid_alias_input_with_control(
        &self,
        ty: &ColumnType,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<i64>, SQLError> {
        EngineHook::resolve_oid_alias_input_with_control(self, ty, name, control)
    }

    fn resolve_oid_alias_input(
        &self,
        ty: &ColumnType,
        name: &str,
    ) -> Result<Option<i64>, SQLError> {
        EngineHook::resolve_oid_alias_input_with_control(
            self,
            ty,
            name,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
    }
}

/// Whether `ty` is an OID alias type whose input function reads a catalog name at analysis.
fn is_alias(ty: &ColumnType) -> bool {
    matches!(
        ty,
        ColumnType::Regclass
            | ColumnType::Regtype
            | ColumnType::Regproc
            | ColumnType::Regprocedure
            | ColumnType::Regoper
            | ColumnType::Regoperator
            | ColumnType::Regcollation
            | ColumnType::Regnamespace
    )
}

/// Read the OID alias constants of a stored schema expression: each `reg*` cast of a string literal becomes the typed constant of the OIDs the names resolve to, so the expression follows the objects through renames, and a name no object has reports the input function's error.
pub fn read_oid_alias_constants<C: OidAliasInput + ?Sized>(
    catalog: &C,
    expression: &mut Expr,
) -> Result<(), SQLError> {
    StoredExpressionScope::ScalarDeclaration
        .read_aliases(catalog, expression)
        .map(|_| ())
}

/// Stored scalar declarations reject nested queries. Policy predicates bind literals at every query level.
#[derive(Clone, Copy)]
pub(in crate::schema) enum StoredExpressionScope {
    ScalarDeclaration,
    QueryPredicate,
}

impl StoredExpressionScope {
    pub(in crate::schema) fn read_aliases<C: OidAliasInput + ?Sized>(
        self,
        catalog: &C,
        expression: &mut Expr,
    ) -> Result<bool, SQLError> {
        let mut changed = false;
        let mut visit = |node: &mut Expr| {
            let Expr::Cast { expr, ty, .. } = node else {
                return Ok(());
            };
            let Expr::Literal(Value::Str(text)) = expr.as_ref() else {
                return Ok(());
            };
            let control = ProductionControl::uncontrolled();
            let Some(alias) = production::alias_type(ty, &control)? else {
                return Ok(());
            };
            let value =
                production::read_unknown_constant_with_control(catalog, &alias, text, &control)?
                    .expect("selected OID alias type")
                    .into_uncontrolled()
                    .expect("ordinary OID input");
            **expr = Expr::TypedLiteral {
                collation_oid: None,
                composite_source: None,
                value,
                ty: alias.catalog_name(),
            };
            changed = true;
            Ok(())
        };
        match self {
            Self::ScalarDeclaration => super::walk::walk_mut(expression, &mut visit, &mut || {
                SQLError::Internal(super::SUBQUERY_DEPENDENCY_ERROR.into())
            })?,
            Self::QueryPredicate => {
                crate::catalog::stored_ast::visit_stored_expression(expression, &mut visit)?;
            }
        }
        Ok(changed)
    }
}

/// Bind a single literal operand after the owning plan has visited its children.
fn read_scalar_constant<C: OidAliasInput + ?Sized>(
    catalog: &C,
    expression: &mut ScalarExpr,
) -> Result<(), SQLError> {
    let control = ProductionControl::uncontrolled();
    if let Some(value) = production::read_scalar_input(catalog, expression, &control)? {
        let operand = expression
            .children_mut(crate::ir::children::Scope::Complete)
            .next()
            .expect("selected literal operand");
        *operand = value
            .finish(&control)?
            .into_uncontrolled()
            .expect("ordinary OID input");
    }
    Ok(())
}

/// [`read_oid_alias_constants`] over every scalar expression of a stored query, nested ones included: a view stores the OIDs its `reg*` constants name.
pub fn read_oid_alias_constants_in_plan<C: OidAliasInput + ?Sized>(
    catalog: &C,
    plan: &mut QueryPlan,
) -> Result<(), SQLError> {
    let mut result = Ok(());
    plan.rewrite_scalar_expressions(&mut |node| {
        if result.is_ok() {
            result = read_scalar_constant(catalog, node);
        }
    });
    result
}

/// Read a prepared statement's OID alias inputs once. Scalar regclass constants contribute relation dependencies separately; invalidation reads the retained original syntax again. A whole array constant retains its OIDs without becoming scalar relation dependencies.
pub fn read_prepared_oid_alias_constants<C: OidAliasInput + ?Sized>(
    catalog: &C,
    plan: &mut UnifiedPlan,
) -> Result<(), SQLError> {
    let mut result = Ok(());
    plan.rewrite_scalar_expressions(&mut |node| {
        if result.is_ok() {
            result = read_scalar_constant(catalog, node);
        }
    });
    result
}
