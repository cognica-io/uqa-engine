//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow ORDER BY expressions until a physical operator needs its own bound evaluator state.

use super::SortKey;
use crate::{ExpressionEvaluator, PhysicalOrder, RowSchema, ScalarExpr};
use std::borrow::Borrow;
use uqa_core::memory::{OwnedProductionControl, Produced, ProductionControl, ProductionVec};
use uqa_sql::{ColumnType, SQLError};

pub(crate) type PreparedSortKeys = crate::scalar::PreparedExpressions<Produced<Vec<SortKey>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SortKeyType {
    pub(crate) ty: Option<ColumnType>,
    pub(crate) collation: u32,
}

impl Default for SortKeyType {
    fn default() -> Self {
        Self {
            ty: None,
            collation: uqa_sql::catalog::collations::DEFAULT_COLLATION_OID as u32,
        }
    }
}

impl SortKeyType {
    /// A comparison may use a default for an untyped value. An internal
    /// relation can declare a collation only for a collatable SQL type.
    pub(crate) fn column_metadata(&self) -> (Option<&ColumnType>, Option<u32>) {
        let ty = self.ty.as_ref();
        let oid = ty
            .filter(|ty| uqa_sql::schema::composites::type_is_collatable(ty))
            .map(|_| self.collation);
        (ty, oid)
    }

    pub(crate) fn encoding_collation(&self) -> Option<u32> {
        uqa_sql::catalog::collations::comparison_collation(self.ty.as_ref(), self.collation)
            .filter(|oid| i64::from(*oid) != uqa_sql::catalog::collations::DEFAULT_COLLATION_OID)
    }

    pub(crate) fn equal(
        &self,
        left: &uqa_core::Value,
        right: &uqa_core::Value,
        control: &ProductionControl<'_>,
        catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    ) -> Result<bool, SQLError> {
        uqa_sql::expr::equal_selected_values_with_catalog_and_collation(
            left,
            right,
            self.ty.as_ref(),
            self.collation,
            control,
            catalog,
        )
    }

    pub(crate) fn compare(
        &self,
        left: &uqa_core::Value,
        right: &uqa_core::Value,
        control: &ProductionControl<'_>,
        catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
        state: Option<&uqa_sql::expr::enums::EnumComparisonState>,
    ) -> Result<std::cmp::Ordering, SQLError> {
        uqa_sql::expr::compare_selected_values_with_catalog_and_collation(
            left,
            right,
            self.ty.as_ref(),
            self.collation,
            control,
            catalog,
            state,
        )
    }

    pub(crate) fn bound(
        ty: Option<ColumnType>,
        expression: &ScalarExpr,
        schema: &RowSchema,
    ) -> Self {
        Self {
            ty,
            collation: schema
                .input_collation(expression)
                .unwrap_or(uqa_sql::catalog::collations::DEFAULT_COLLATION_OID as u32),
        }
    }
}

/// The operator resolves key types when opened against its effective schema and evaluator.
pub(crate) struct SortKeyTypes {
    values: Option<Produced<Vec<SortKeyType>>>,
    resources: OwnedProductionControl,
}

impl SortKeyTypes {
    pub(crate) fn new(control: &ProductionControl<'_>) -> Self {
        Self {
            values: None,
            resources: control.capture(),
        }
    }

    pub(crate) fn resolve(
        &mut self,
        keys: &[SortKey],
        schema: &RowSchema,
        evaluator: &dyn ExpressionEvaluator,
    ) -> Result<(), SQLError> {
        self.resolve_expressions(keys.iter().map(|key| &key.expr), schema, evaluator)
    }

    pub(crate) fn resolve_expressions<'a>(
        &mut self,
        keys: impl IntoIterator<Item = &'a ScalarExpr>,
        schema: &RowSchema,
        evaluator: &dyn ExpressionEvaluator,
    ) -> Result<(), SQLError> {
        self.clear();
        let control = self.resources.control();
        let mut types = ProductionVec::new(control);
        for key in keys {
            types.reserve(1)?;
            let ty = if control.budget().is_none() {
                control.finish(evaluator.expression_type(key, schema)?, None)?
            } else if let Some(ty) =
                evaluator.expression_type_with_control(key, schema, &control)?
            {
                let (ty, memory) = ty.into_parts();
                control.finish(Some(ty), memory)?
            } else {
                control.finish(None, control.empty_reservation())?
            };
            let (ty, memory) = ty.into_parts();
            types.push_produced(control.finish(SortKeyType::bound(ty, key, schema), memory)?)?;
        }
        self.values = Some(types.finish()?);
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        self.values = None;
    }

    pub(crate) fn as_slice(&self) -> &[SortKeyType] {
        self.values.as_ref().map_or(&[], |types| types.as_slice())
    }

    pub(crate) fn control(&self) -> ProductionControl<'_> {
        self.resources.control()
    }

    pub(crate) fn equal(
        &self,
        left: &[uqa_core::Value],
        right: &[uqa_core::Value],
        catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    ) -> crate::ExecResult<bool> {
        super::equal_bound_sort_key_values(left, right, self.as_slice(), &self.control(), catalog)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SortTerm<E> {
    pub(crate) expr: E,
    pub(crate) descending: bool,
    pub(crate) nulls_first: Option<bool>,
}

pub(crate) type SortKeyRef<'a> = SortTerm<&'a ScalarExpr>;

impl SortKey {
    pub(crate) fn as_key_ref(&self) -> SortKeyRef<'_> {
        SortKeyRef {
            expr: &self.expr,
            descending: self.descending,
            nulls_first: self.nulls_first,
        }
    }
}

impl SortKeyRef<'_> {
    pub(crate) fn physical_order(self, schema: &RowSchema) -> Option<PhysicalOrder> {
        Some(PhysicalOrder {
            position: crate::order_expression_position(schema, self.expr)?,
            descending: self.descending,
            nulls_first: Some(self.nulls_first.unwrap_or(self.descending)),
            nullable: true,
        })
    }
}

impl PreparedSortKeys {
    pub(crate) fn bind_owned(
        mut keys: Vec<SortKey>,
        schema: &RowSchema,
        evaluator: &dyn ExpressionEvaluator,
    ) -> Self {
        for key in &mut keys {
            let expr = std::mem::replace(&mut key.expr, ScalarExpr::Literal(uqa_core::Value::Null));
            key.expr = evaluator.bind_type_introspection(expr, schema);
        }
        Self::sort_keys(keys)
    }

    pub(crate) fn bind_with_control<E: Borrow<ScalarExpr>>(
        keys: impl IntoIterator<Item = SortTerm<E>>,
        schema: &RowSchema,
        evaluator: &dyn ExpressionEvaluator,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut bound = ProductionVec::new(*control);
        for key in keys {
            bound.reserve(1)?;
            let expr = key.expr.borrow();
            let (expr, memory) = if control.budget().is_some() {
                let expression = expr.copy_for_rewrite(control)?;
                evaluator
                    .bind_type_introspection_owned(expression, schema, control)?
                    .finish(control)?
                    .into_parts()
            } else {
                (
                    evaluator.bind_type_introspection(expr.clone(), schema),
                    None,
                )
            };
            bound.push_produced(control.finish(
                SortKey {
                    expr,
                    descending: key.descending,
                    nulls_first: key.nulls_first,
                },
                memory,
            )?)?;
        }
        Self::produced_sort_keys(bound.finish()?, control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relational::DefaultExpressionEvaluator;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn reopening_reuses_the_budget_for_the_previous_key_types() {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let schema = RowSchema::with_types(vec!["n".into()], vec![Some(ColumnType::Text)]);
        let evaluator = DefaultExpressionEvaluator::shared(Vec::new());
        let keys = [SortKey {
            expr: ScalarExpr::Position(0),
            descending: false,
            nulls_first: None,
        }];
        let large = MemoryBudget::new(1 << 20);
        let resolve = |types: &mut SortKeyTypes| {
            types.resolve(&keys, &schema, evaluator.as_ref()).unwrap();
            assert_eq!(
                types.as_slice(),
                [SortKeyType {
                    ty: Some(ColumnType::Text),
                    ..SortKeyType::default()
                }]
            );
        };
        let mut first = SortKeyTypes::new(&ProductionControl::new(&large, &original, &invoking));
        resolve(&mut first);
        drop(first);
        assert_eq!(large.used(), 0);
        let exact = MemoryBudget::new(large.peak());
        let mut state = SortKeyTypes::new(&ProductionControl::new(&exact, &original, &invoking));
        resolve(&mut state);
        resolve(&mut state);
        drop(state);
        assert_eq!(exact.used(), 0);
    }
}
