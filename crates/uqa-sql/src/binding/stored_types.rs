//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored plans and syntax keep selected type identities: user-defined types by OID and builtins by qualified catalog identifier, so renames, schema moves and `search_path` changes cannot reinterpret a binding.

use crate::ast::{ColumnType, Expr, Statement, UserTypeIdentity};
use crate::catalog::stored_ast::StoredASTVisitor;
use crate::ir::ScalarExpr;
use crate::plan::{QueryPlan, SourcePlan};
use crate::SQLError;
use std::collections::BTreeSet;

pub(crate) use super::composite_inputs::owned::canonical_type;

/// Resolve a type name as the statement's binding did.
pub type TypeNameResolver<'a> = dyn FnMut(&str) -> Result<Option<ColumnType>, SQLError> + 'a;

/// Resolve the name of a user-defined type, with any array suffixes, to its identity; `None` leaves the name as it is.
pub type TypeIdentityResolver<'a> =
    dyn FnMut(&str, TypeNameSite) -> Result<Option<String>, SQLError> + 'a;

/// How a stored type name was spelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeNameSite {
    /// As written or as its type's SQL name renders it, quoted where the name needs it: casts, typed constants and routine declarations.
    Written,
    /// Folded to lower case even inside quotes, as routine bindings and routine dependencies record argument types.
    Canonical,
}

fn identity(name: &str, resolve: &mut TypeNameResolver<'_>) -> Result<Option<String>, SQLError> {
    if UserTypeIdentity::parse(name).is_some() {
        return Ok(None);
    }
    Ok(resolve(name)?
        .map(|ty| ty.catalog_name())
        .filter(|selected| selected != name))
}

/// Resolve each written type once and preserve the first diagnostic from an infallible plan visitor.
fn bind_names(
    resolve: &mut TypeNameResolver<'_>,
    visit: impl FnOnce(&mut dyn FnMut(&mut String)) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut failure = None;
    visit(&mut |ty| {
        if failure.is_none() {
            match identity(ty, resolve) {
                Ok(Some(identity)) => *ty = identity,
                Ok(None) => {}
                Err(error) => failure = Some(error),
            }
        }
    })?;
    failure.map_or(Ok(()), Err)
}

/// Retain selected catalog identities in the casts and typed constants of a stored scalar expression.
pub fn bind_scalar_type_identities(
    expression: &mut ScalarExpr,
    resolve: &mut TypeNameResolver<'_>,
) -> Result<(), SQLError> {
    bind_names(resolve, |rename| {
        crate::plan::rewrite_scalar_expression(expression, &mut |node| {
            if let Some(ty) = node.written_type_name_mut() {
                rename(ty);
            }
        });
        Ok(())
    })
}

/// Retain type identities in scalar expressions and table function output declarations.
pub fn bind_query_plan_type_identities(
    plan: &mut QueryPlan,
    resolve: &mut TypeNameResolver<'_>,
) -> Result<(), SQLError> {
    bind_plan_type_identities(
        plan,
        QueryPlan::rewrite_scalar_expressions,
        QueryPlan::visit_sources_mut,
        resolve,
    )
}

/// Retain type identities in expressions and table functions of a compiled statement.
pub fn bind_unified_plan_type_identities(
    plan: &mut crate::plan::UnifiedPlan,
    resolve: &mut TypeNameResolver<'_>,
) -> Result<(), SQLError> {
    use crate::plan::UnifiedPlan;
    bind_plan_type_identities(
        plan,
        UnifiedPlan::rewrite_scalar_expressions,
        UnifiedPlan::visit_sources_mut,
        resolve,
    )
}

fn bind_plan_type_identities<P>(
    plan: &mut P,
    expressions: impl FnOnce(&mut P, &mut dyn FnMut(&mut ScalarExpr)),
    sources: impl FnOnce(&mut P, &mut dyn FnMut(&mut SourcePlan)),
    resolve: &mut TypeNameResolver<'_>,
) -> Result<(), SQLError> {
    bind_names(resolve, |rename| {
        expressions(plan, &mut |expression| {
            if let Some(ty) = expression.written_type_name_mut() {
                rename(ty);
            }
        });
        sources(plan, &mut |source| {
            visit_function_types(source, |_| {}, rename);
        });
        Ok(())
    })
}

fn visit_function_types(
    source: &mut SourcePlan,
    mut routine: impl FnMut(&mut crate::ast::FunctionBinding),
    rename: &mut dyn FnMut(&mut String),
) {
    let mut visit = |binding: Option<&mut crate::ast::FunctionBinding>, columns: &mut [String]| {
        if let Some(binding) = binding {
            routine(binding);
        }
        for ty in columns {
            rename(ty);
        }
    };
    match source {
        SourcePlan::Function {
            binding,
            column_types,
            ..
        } => visit(binding.as_mut(), column_types),
        SourcePlan::FunctionGroup { functions, .. } => {
            for function in functions {
                visit(function.binding.as_mut(), &mut function.column_types);
            }
        }
        _ => {}
    }
}

fn visit_type_names(
    resolve: &mut TypeNameResolver<'_>,
    visit: impl FnOnce(
        &mut StoredASTVisitor<
            '_,
            fn(&mut String) -> Result<(), SQLError>,
            fn(
                &mut String,
                Option<&mut Option<crate::ast::FunctionBinding>>,
            ) -> Result<(), SQLError>,
        >,
    ) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut relation: fn(&mut String) -> Result<(), SQLError> = |_| Ok(());
    let mut routine: fn(
        &mut String,
        Option<&mut Option<crate::ast::FunctionBinding>>,
    ) -> Result<(), SQLError> = |_, _| Ok(());
    bind_names(resolve, |rename| {
        visit(&mut StoredASTVisitor {
            source: None,
            merge: None,
            expression: None,
            projection: None,
            ty: Some(rename),
            relation: &mut relation,
            routine: &mut routine,
        })
    })
}

/// Retain selected catalog identities in the casts and typed constants of stored syntax.
pub fn bind_stored_expression_type_identities(
    expression: &mut Expr,
    resolve: &mut TypeNameResolver<'_>,
) -> Result<(), SQLError> {
    visit_type_names(resolve, |visitor| {
        visitor.bind_expr(expression, &BTreeSet::new())
    })
}

/// Retain selected catalog identities in the casts and typed constants of a stored statement.
pub fn bind_stored_statement_type_identities(
    statement: &mut Statement,
    resolve: &mut TypeNameResolver<'_>,
) -> Result<(), SQLError> {
    visit_type_names(resolve, |visitor| visitor.bind_statement(statement))
}

/// Replace a user-defined type name spelled as `site` records it with its identity; returns whether it changed.
pub fn upgrade_type_name(
    name: &mut String,
    site: TypeNameSite,
    resolve: &mut TypeIdentityResolver<'_>,
) -> Result<bool, SQLError> {
    let upgrade = TypeNameUpgrade::new(resolve);
    upgrade.rename_at(name, site);
    upgrade.finish()
}

/// Replace the user-defined type names a routine binding records with their identities; returns whether anything changed.
pub fn upgrade_function_binding_type_names(
    binding: &mut crate::ast::FunctionBinding,
    resolve: &mut TypeIdentityResolver<'_>,
) -> Result<bool, SQLError> {
    let upgrade = TypeNameUpgrade::new(resolve);
    upgrade.binding(binding);
    upgrade.finish()
}

/// A name-to-identity rewrite over one stored definition, shared by the callbacks that find its type names, which records whether anything changed and the first resolution failure.
struct TypeNameUpgrade<'r, 'a> {
    resolve: std::cell::RefCell<&'r mut TypeIdentityResolver<'a>>,
    changed: std::cell::Cell<bool>,
    failure: std::cell::RefCell<Option<SQLError>>,
}

impl<'r, 'a> TypeNameUpgrade<'r, 'a> {
    fn new(resolve: &'r mut TypeIdentityResolver<'a>) -> Self {
        Self {
            resolve: std::cell::RefCell::new(resolve),
            changed: std::cell::Cell::new(false),
            failure: std::cell::RefCell::new(None),
        }
    }

    fn rename(&self, name: &mut String) {
        self.rename_at(name, TypeNameSite::Written);
    }

    fn rename_at(&self, name: &mut String, site: TypeNameSite) {
        if self.failure.borrow().is_some() {
            return;
        }
        if UserTypeIdentity::parse(name).is_some() || ColumnType::from_sql_name(name).is_ok() {
            return;
        }
        match (self.resolve.borrow_mut())(name, site) {
            Ok(Some(identity)) => {
                *name = identity;
                self.changed.set(true);
            }
            Ok(None) => {}
            Err(error) => *self.failure.borrow_mut() = Some(error),
        }
    }

    /// A routine binding's argument types and its invocation's coercion targets, source types, parameter types and result type.
    fn binding(&self, binding: &mut crate::ast::FunctionBinding) {
        let canonical = |name: &mut String| self.rename_at(name, TypeNameSite::Canonical);
        binding.argument_types.iter_mut().for_each(canonical);
        if let Some(invocation) = &mut binding.invocation {
            invocation.argument_targets.iter_mut().for_each(canonical);
            invocation
                .argument_sources
                .iter_mut()
                .flatten()
                .for_each(canonical);
            invocation.parameter_types.iter_mut().for_each(canonical);
            invocation.return_type.iter_mut().for_each(canonical);
        }
    }

    fn finish(self) -> Result<bool, SQLError> {
        match self.failure.into_inner() {
            Some(error) => Err(error),
            None => Ok(self.changed.get()),
        }
    }
}

/// Replace the names of user-defined types that earlier releases recorded in stored syntax, in casts, typed constants and routine bindings, with their identities. Returns whether anything changed.
pub fn upgrade_stored_statement_type_names(
    statement: &mut Statement,
    resolve: &mut TypeIdentityResolver<'_>,
) -> Result<bool, SQLError> {
    let upgrade = TypeNameUpgrade::new(resolve);
    upgrade_syntax(&upgrade, |visitor| visitor.bind_statement(statement))?;
    upgrade.finish()
}

/// [`upgrade_stored_statement_type_names`] for one stored expression.
pub fn upgrade_stored_expression_type_names(
    expression: &mut Expr,
    resolve: &mut TypeIdentityResolver<'_>,
) -> Result<bool, SQLError> {
    let upgrade = TypeNameUpgrade::new(resolve);
    upgrade_syntax(&upgrade, |visitor| {
        visitor.bind_expr(expression, &BTreeSet::new())
    })?;
    upgrade.finish()
}

/// The routine callback of an upgrade, which rewrites each call's binding.
type BindingCallback<'a> = &'a mut dyn FnMut(
    &mut String,
    Option<&mut Option<crate::ast::FunctionBinding>>,
) -> Result<(), SQLError>;

fn upgrade_syntax(
    upgrade: &TypeNameUpgrade<'_, '_>,
    visit: impl FnOnce(
        &mut StoredASTVisitor<'_, fn(&mut String) -> Result<(), SQLError>, BindingCallback<'_>>,
    ) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut relation: fn(&mut String) -> Result<(), SQLError> = |_| Ok(());
    let mut rewrite_binding =
        |_: &mut String, binding: Option<&mut Option<crate::ast::FunctionBinding>>| {
            if let Some(Some(binding)) = binding {
                upgrade.binding(binding);
            }
            Ok(())
        };
    let mut routine: BindingCallback<'_> = &mut rewrite_binding;
    let mut ty = |name: &mut String| upgrade.rename(name);
    visit(&mut StoredASTVisitor {
        source: None,
        merge: None,
        expression: None,
        projection: None,
        ty: Some(&mut ty),
        relation: &mut relation,
        routine: &mut routine,
    })
}

/// [`upgrade_stored_statement_type_names`] for scalar expressions, table function bindings and output declarations in a stored query plan.
pub fn upgrade_query_plan_type_names(
    plan: &mut QueryPlan,
    resolve: &mut TypeIdentityResolver<'_>,
) -> Result<bool, SQLError> {
    let upgrade = TypeNameUpgrade::new(resolve);
    plan.rewrite_scalar_expressions(&mut |expression| upgrade_scalar(&upgrade, expression));
    plan.visit_sources_mut(&mut |source| {
        visit_function_types(source, |binding| upgrade.binding(binding), &mut |ty| {
            upgrade.rename(ty);
        });
    });
    upgrade.finish()
}

/// [`upgrade_query_plan_type_names`] for a stored expression plan and its subqueries.
pub fn upgrade_expression_plan_type_names(
    plan: &mut crate::plan::ExpressionPlan,
    resolve: &mut TypeIdentityResolver<'_>,
) -> Result<bool, SQLError> {
    let mut changed = false;
    for subquery in &mut plan.subqueries {
        changed |= upgrade_query_plan_type_names(subquery, resolve)?;
    }
    let upgrade = TypeNameUpgrade::new(resolve);
    crate::plan::rewrite_scalar_expression(&mut plan.scalar, &mut |expression| {
        upgrade_scalar(&upgrade, expression);
    });
    Ok(upgrade.finish()? || changed)
}

fn upgrade_scalar(upgrade: &TypeNameUpgrade<'_, '_>, expression: &mut ScalarExpr) {
    match expression {
        ScalarExpr::Cast { ty, .. }
        | ScalarExpr::TypedLiteral { ty, .. }
        | ScalarExpr::CompositeRow {
            binding: crate::ast::CompositeRowBinding { ty, .. },
            ..
        } => upgrade.rename(ty),
        ScalarExpr::Func {
            binding: Some(binding),
            ..
        } => upgrade.binding(binding),
        _ => {}
    }
}
