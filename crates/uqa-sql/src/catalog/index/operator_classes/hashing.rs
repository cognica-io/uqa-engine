//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind hash operator classes to equality and their standard support procedure.

use crate::catalog::{
    access_methods::HASH,
    index::operator_families::{
        declared::IndexSupport, slots, FAMILY_OPERATORS, HASH_EQUAL_STRATEGY, SUPPORT_PROCEDURES,
    },
};
use crate::expr::{EngineHook, SQLValueCatalog};
use crate::SQLError;
use uqa_core::{memory::ProductionControl, Value};

/// Native keys use the engine's canonical SQL equality representation. A
/// declared class can instead assign a bucket with a stored routine.
#[derive(Clone, Copy)]
pub struct HashSupport {
    pub procedure: Option<u32>,
    pub equality: bool,
}

impl HashSupport {
    pub fn select(
        class: u32,
        index: &str,
        catalog: Option<&dyn SQLValueCatalog>,
    ) -> Result<Self, SQLError> {
        if super::catalog::native_hash_class(class) {
            return Ok(Self {
                procedure: None,
                equality: true,
            });
        }
        catalog
            .ok_or_else(|| SQLError::Internal("missing hash operator class catalog".into()))?
            .value_hash_support(class, index)
    }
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
        let equality = self.family_operators().any(|op| {
            op.family == row.family
                && op.strategy == HASH_EQUAL_STRATEGY
                && op.left_type == row.input
                && op.right_type == row.input
                && FAMILY_OPERATORS.iter().any(|n| {
                    n.method == HASH.oid.0
                        && n.operator == op.operator
                        && n.strategy == HASH_EQUAL_STRATEGY
                })
        });
        Ok(HashSupport {
            procedure: (!native).then_some(member.function),
            equality,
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
