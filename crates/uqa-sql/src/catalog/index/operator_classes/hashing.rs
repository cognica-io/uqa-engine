//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind hash operator classes to equality and their standard support procedure.

use crate::catalog::{
    access_methods::HASH,
    index::operator_families::{
        builtin_operators, declared::IndexSupport, slots, HASH_EQUAL_STRATEGY, SUPPORT_PROCEDURES,
    },
};
use crate::expr::{EngineHook, SQLValueCatalog};
use crate::{SQLError, ScalarExpr};
use uqa_core::{memory::ProductionControl, Value};

/// Native keys use the engine's canonical SQL equality representation. A
/// declared class can instead assign a bucket with a stored routine.
#[derive(Clone, Copy)]
pub struct HashSupport {
    pub procedure: Option<u32>,
    pub equality: bool,
    pub operator: Option<u32>,
}

impl HashSupport {
    /// A bound operator call must keep its identity through selection. A reversed
    /// comparison uses the commutator declared by the operator, when present.
    pub fn bound_comparison(expr: &ScalarExpr) -> Option<(u32, &str, &ScalarExpr)> {
        use crate::catalog::builtin_routines::AGEOperator;
        use crate::semantics::mutation_inputs::{expr_is_row_independent, top_level_column};
        let ScalarExpr::Func {
            binding: Some(binding),
            args,
            ..
        } = expr
        else {
            return None;
        };
        let [lhs, rhs] = args.as_slice() else {
            return None;
        };
        let oid = binding.operator_oid()?;
        let row = AGEOperator::operators().iter().find(|row| row.oid == oid)?;
        let (operator, column, key) = if let Some(name) = top_level_column(lhs) {
            (oid, name, rhs)
        } else {
            (row.links.commutator?, top_level_column(rhs)?, lhs)
        };
        (expr_is_row_independent(key) && hash_equality(operator.get())).then_some((
            operator.get(),
            column,
            key,
        ))
    }

    pub fn select(
        class: u32,
        index: &str,
        catalog: Option<&dyn SQLValueCatalog>,
    ) -> Result<Self, SQLError> {
        if super::catalog::native_hash_class(class) {
            return Ok(Self {
                procedure: None,
                equality: true,
                operator: None,
            });
        }
        catalog
            .ok_or_else(|| SQLError::Internal("missing hash operator class catalog".into()))?
            .value_hash_support(class, index)
    }
}

fn hash_equality(operator: u32) -> bool {
    builtin_operators().any(|member| {
        member.method == HASH.oid.0
            && member.operator == operator
            && member.strategy == HASH_EQUAL_STRATEGY
            && member.left_type == member.right_type
    })
}

impl IndexSupport {
    pub fn hash_for_class(&self, class: u32, index: &str) -> Result<HashSupport, SQLError> {
        let row = self
            .classes()
            .find(|row| row.identity.oid == class && row.identity.method == HASH.oid.0)
            .ok_or_else(|| SQLError::Internal(format!("invalid hash operator class {class}")))?;
        let slot = slots::HASH_STANDARD;
        let member = self
            .support_procedures()
            .find(|p| {
                p.family == row.family
                    && p.left_type == row.input
                    && p.right_type == row.input
                    && p.number == slot
            })
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "XX000".into(),
                message: format!(
                    "missing support function {slot} for attribute 1 of index \"{index}\""
                ),
            })?;
        let native = SUPPORT_PROCEDURES.iter().any(|p| {
            p.function == member.function
                && p.number == slot
                && p.left_type == row.input
                && p.right_type == row.input
                && super::super::operator_families::bootstrap_method(p.family) == HASH.oid.0
        });
        // A custom equality strategy need not implement SQL '='. Only use
        // this family to accelerate the native predicate if the operator agrees.
        let operator = self
            .family_operators()
            .find(|op| {
                op.family == row.family
                    && op.strategy == HASH_EQUAL_STRATEGY
                    && op.left_type == row.input
                    && op.right_type == row.input
            })
            .map(|op| op.operator);
        Ok(HashSupport {
            procedure: (!native).then_some(member.function),
            equality: operator.is_some_and(hash_equality),
            operator,
        })
    }
}

/// Use the same support binding for publication and for an equality probe.
pub fn hash_with_procedure(
    oid: u32,
    value: &Value,
    catalog: &dyn SQLValueCatalog,
    control: &ProductionControl<'_>,
) -> Result<i32, SQLError> {
    let binding = catalog.value_support_procedure(oid, control)?;
    catalog.invoke_index_hash(&binding, value, control)
}

/// Invoke one resolved hash support routine on a non-null key.
pub fn invoke_hash(
    engine: &dyn EngineHook,
    binding: &crate::ast::FunctionBinding,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<i32, SQLError> {
    use crate::catalog::builtin_routines::{AGEFunction, AGEIndexFunction};
    if matches!(
        AGEFunction::bound(binding.builtin_oid),
        Some(AGEFunction::Index(AGEIndexFunction::HashValue))
    ) {
        let decoded;
        let value = if let Value::Datum(datum) = value {
            decoded =
                crate::expr::datums::read_with_catalog_and_control(datum, Some(engine), control)?;
            &*decoded
        } else {
            value
        };
        return AGEIndexFunction::value_bucket(value, control);
    }
    let result = crate::expr::invoke_value_support(engine, binding, [value], control)?;
    match &*result {
        Value::Int(n) => {
            i32::try_from(*n).map_err(|_| SQLError::Internal("hash code outside int4".into()))
        }
        Value::Null => Err(SQLError::Internal(format!(
            "function {} returned NULL",
            binding.name
        ))),
        _ => Err(SQLError::Internal(
            "hash support did not return an integer".into(),
        )),
    }
}
