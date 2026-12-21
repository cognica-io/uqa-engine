//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Eliminate partitions whose bounds cannot satisfy a mutation's static restrictions.
//! Row qualification remains responsible for all runtime expressions.

use super::{
    compare_values, partition_bound_matches, select_partition, stored_datum, PartitionContext,
};
use crate::{
    ast::{
        ColumnDef, ComparisonOperator as Op, Expr, PartitionBound, PartitionRangeDatum,
        PartitionSpec, Quantifier,
    },
    expr::QuantifiedTruth,
    ir::{literal_value_with_control, ArrayComparison},
    SQLError, ScalarExpr,
};
use uqa_core::{
    memory::{ProductionControl, ProductionVec},
    Value,
};

/// The parent defines the key. Only a surviving parent can contribute a child.
pub struct PartitionCandidate<'a> {
    pub parent: &'a str,
    pub child: &'a str,
    pub columns: &'a [ColumnDef],
    pub spec: &'a PartitionSpec,
    pub bound: &'a PartitionBound,
}

struct Restriction<'a> {
    context: &'a PartitionContext<'a>,
    candidate: &'a PartitionCandidate<'a>,
    qualifier: &'a str,
    control: &'a ProductionControl<'a>,
}

impl PartitionCandidate<'_> {
    pub fn may_match(
        &self,
        context: &PartitionContext<'_>,
        qualifier: &str,
        predicate: &ScalarExpr,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        Restriction {
            context,
            candidate: self,
            qualifier,
            control,
        }
        .matches(predicate)
    }
}

impl Restriction<'_> {
    fn matches(&self, expr: &ScalarExpr) -> Result<bool, SQLError> {
        self.control.check()?;
        match expr {
            ScalarExpr::And(terms) => {
                for term in terms {
                    if !self.matches(term)? {
                        return Ok(false);
                    }
                }
                self.matches_key(terms)
            }
            ScalarExpr::Or(terms) => {
                for term in terms {
                    if self.matches(term)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            ScalarExpr::Func {
                binding: Some(binding),
                args,
                ..
            } => {
                let Some(comparison) = ArrayComparison::native(binding, args) else {
                    return Ok(true);
                };
                self.array_matches(&comparison)
            }
            ScalarExpr::Binary { op, lhs, rhs } => {
                let Some(op) = op.comparison() else {
                    return Ok(true);
                };
                if let Some(value) = literal_value_with_control(rhs, self.control)?.as_deref() {
                    self.compare(lhs, op, value)
                } else if let Some(value) =
                    literal_value_with_control(lhs, self.control)?.as_deref()
                {
                    self.compare(rhs, op.commuted(), value)
                } else {
                    Ok(true)
                }
            }
            ScalarExpr::Between { expr, low, high } => {
                if let Some(value) = literal_value_with_control(low, self.control)?.as_deref() {
                    if !self.compare(expr, Op::GreaterEqual, value)? {
                        return Ok(false);
                    }
                }
                match literal_value_with_control(high, self.control)?.as_deref() {
                    Some(value) => self.compare(expr, Op::LessEqual, value),
                    None => Ok(true),
                }
            }
            ScalarExpr::InList {
                expr,
                list,
                negated: false,
            } => {
                for item in list {
                    self.control.check()?;
                    let Some(value) = literal_value_with_control(item, self.control)? else {
                        return Ok(true);
                    };
                    if self.compare(expr, Op::Equal, &value)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            ScalarExpr::IsNull { expr, negated } => {
                let [key] = self.candidate.spec.keys.as_slice() else {
                    return Ok(true);
                };
                if !self.is_key(key, expr) {
                    return Ok(true);
                }
                if !negated {
                    return self.point(&Value::Null);
                }
                if let PartitionBound::List(items) = self.candidate.bound {
                    for item in items {
                        self.control.check()?;
                        if !matches!(stored_datum(item)?, Value::Null) {
                            return Ok(true);
                        }
                    }
                    return Ok(false);
                }
                Ok(true)
            }
            _ => Ok(!matches!(
                literal_value_with_control(expr, self.control)?.as_deref(),
                Some(Value::Bool(false) | Value::Null)
            )),
        }
    }

    fn is_key(&self, key: &Expr, expr: &ScalarExpr) -> bool {
        let (Expr::Column(name) | Expr::QualifiedColumn { column: name, .. }) = key else {
            return false;
        };
        match expr {
            ScalarExpr::Column(column) => column == name,
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                qualifier == self.qualifier && column == name
            }
            ScalarExpr::Collated { expr, .. } => self.is_key(key, expr),
            _ => false,
        }
    }

    fn array_matches(&self, comparison: &ArrayComparison<'_>) -> Result<bool, SQLError> {
        let Some(array) = literal_value_with_control(comparison.array, self.control)? else {
            return Ok(true);
        };
        let Value::Array(array) = &*array else {
            return Ok(!matches!(*array, Value::Null));
        };
        let values = array.elements();
        let quantifier = comparison.quantifier;
        let op = comparison.operator;
        let operand = comparison.operand;
        if values.is_empty() {
            return Ok(quantifier == Quantifier::All);
        }
        // ALL requires a single key satisfying every comparison. Separate keys
        // in a LIST partition can satisfy individual terms but fail together.
        if let (Quantifier::All, PartitionBound::List(items), [key]) = (
            quantifier,
            self.candidate.bound,
            self.candidate.spec.keys.as_slice(),
        ) {
            if !self.is_key(key, operand) {
                return Ok(true);
            }
            for value in values {
                self.control.check()?;
                if !self.compatible(0, key, value)? {
                    return Ok(true);
                }
            }
            let ty = super::key::KeyType::select(
                self.candidate.spec,
                0,
                super::partition_key_type(self.context.types, key, self.candidate.columns)?,
            )?;
            for item in items {
                self.control.check()?;
                let key_value = stored_datum(item)?;
                if matches!(key_value, Value::Null) {
                    continue;
                }
                let mut truth = QuantifiedTruth::new(quantifier);
                for value in values {
                    self.control.check()?;
                    let result = if matches!(value, Value::Null) {
                        None
                    } else {
                        Some(op.accepts(compare_values(self.context, key_value, value, &ty)?))
                    };
                    if truth.observe(result).is_break() {
                        break;
                    }
                }
                if truth.value() == Some(true) {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let mut truth = QuantifiedTruth::new(quantifier);
        for value in values {
            self.control.check()?;
            if truth
                .observe(Some(self.compare(operand, op, value)?))
                .is_break()
            {
                break;
            }
        }
        Ok(truth.value() == Some(true))
    }

    fn point(&self, value: &Value) -> Result<bool, SQLError> {
        let mut values = ProductionVec::new(*self.control);
        values.push_produced(self.control.copy_value(value)?)?;
        self.routed_here(values)
    }

    fn routed_here(&self, values: ProductionVec<'_, Value>) -> Result<bool, SQLError> {
        let (values, _memory) = values.finish()?.into_parts();
        let candidate = self.candidate;
        let key = super::routing_key_from_values(
            self.context,
            candidate.spec,
            candidate.columns,
            values,
        )?;
        if matches!(candidate.bound, PartitionBound::Default) {
            return Ok(
                select_partition(self.context, candidate.parent, &key, &[])?.as_deref()
                    == Some(candidate.child),
            );
        }
        partition_bound_matches(self.context, candidate.bound, &key, &[])
    }

    fn compatible(&self, position: usize, key: &Expr, value: &Value) -> Result<bool, SQLError> {
        let (Expr::Column(name) | Expr::QualifiedColumn { column: name, .. }) = key else {
            return Ok(false);
        };
        let Some(column) = self.candidate.columns.iter().find(|c| c.name == *name) else {
            return Err(SQLError::UnknownColumn(name.to_string()));
        };
        if matches!(value, Value::Null)
            || (column.ty.is_integer() && matches!(value, Value::Int(_)))
        {
            return Ok(true);
        }
        // The predicate uses the source column's comparison. An override
        // may order or equate those inputs differently from the predicate.
        if self
            .candidate
            .spec
            .collations
            .get(position)
            .is_some_and(|selected| selected.overrides_collation)
            || column.collation_oid.is_some()
        {
            return Ok(false);
        }
        let ty = crate::type_resolution::runtime_value_type_with_control(
            value,
            Some(&crate::expr::EngineValueCatalog(self.context.assignment)),
            self.control,
        )?;
        Ok(ty.as_deref().is_some_and(|ty| *ty == column.ty))
    }

    fn matches_key(&self, terms: &[ScalarExpr]) -> Result<bool, SQLError> {
        let keys = &self.candidate.spec.keys;
        if keys.len() < 2 {
            return Ok(true);
        }
        let mut values = ProductionVec::new(*self.control);
        for (position, key) in keys.iter().enumerate() {
            self.control.check()?;
            for term in terms {
                self.control.check()?;
                match term {
                    ScalarExpr::Binary { op, lhs, rhs } if op.comparison() == Some(Op::Equal) => {
                        let operand = if self.is_key(key, lhs) {
                            rhs
                        } else if self.is_key(key, rhs) {
                            lhs
                        } else {
                            continue;
                        };
                        let Some(value) = literal_value_with_control(operand, self.control)? else {
                            continue;
                        };
                        if !self.compatible(position, key, &value)? {
                            return Ok(true);
                        }
                        values.push_produced(self.control.copy_value(&value)?)?;
                    }
                    ScalarExpr::IsNull {
                        expr,
                        negated: false,
                    } if self.is_key(key, expr) => {
                        values.push_produced(self.control.copy_value(&Value::Null)?)?;
                    }
                    _ => continue,
                }
                break;
            }
        }
        if values.len() != keys.len() {
            return Ok(true);
        }
        self.routed_here(values)
    }

    fn compare(&self, expr: &ScalarExpr, op: Op, value: &Value) -> Result<bool, SQLError> {
        if matches!(value, Value::Null) {
            return Ok(false);
        }
        let [key] = self.candidate.spec.keys.as_slice() else {
            return Ok(true);
        };
        if !self.is_key(key, expr) || !self.compatible(0, key, value)? {
            return Ok(true);
        }
        if op == Op::Equal {
            return self.point(value);
        }
        let ty = super::key::KeyType::select(
            self.candidate.spec,
            0,
            super::partition_key_type(self.context.types, key, self.candidate.columns)?,
        )?;
        let compare = |e: &Expr| compare_values(self.context, stored_datum(e)?, value, &ty);
        match self.candidate.bound {
            PartitionBound::List(items) => {
                for item in items {
                    self.control.check()?;
                    if matches!(stored_datum(item)?, Value::Null) {
                        continue;
                    }
                    if op.accepts(compare(item)?) {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            PartitionBound::Range { lower, upper } => {
                // Lower bounds are inclusive and upper bounds are exclusive.
                match (op, lower.first(), upper.first()) {
                    (Op::Less, Some(PartitionRangeDatum::Value(bound)), _) => {
                        Ok(compare(bound)?.is_lt())
                    }
                    (Op::LessEqual, Some(PartitionRangeDatum::Value(bound)), _) => {
                        Ok(compare(bound)?.is_le())
                    }
                    (
                        Op::Greater | Op::GreaterEqual,
                        _,
                        Some(PartitionRangeDatum::Value(bound)),
                    ) => Ok(compare(bound)?.is_gt()),
                    _ => Ok(true),
                }
            }
            PartitionBound::Default | PartitionBound::Hash { .. } => Ok(true),
        }
    }
}
