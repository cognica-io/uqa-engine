//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Support procedures for one retained index generation.

use super::{
    builtin_btree_operator_class, builtin_btree_operator_classes, BuiltinBTreeOperatorClass,
};
use crate::{
    ast::FunctionBinding,
    catalog::{
        access_methods::BTREE,
        index::operator_families::{declared::IndexSupport, slots},
    },
    expr::{EngineHook, SQLValueCatalog},
    SQLError,
};
use std::cmp::Ordering;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

/// A missing comparison is diagnosed on the first real comparison. An empty
/// index can be built before its family receives a loose support procedure.
pub enum BTreeComparator {
    Builtin(&'static BuiltinBTreeOperatorClass),
    Procedure(Produced<Box<FunctionBinding>>),
    Missing,
}

impl IndexSupport {
    pub fn comparison_for_class(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
        resolve: impl FnOnce(u32) -> Result<Produced<FunctionBinding>, SQLError>,
    ) -> Result<BTreeComparator, SQLError> {
        control.check()?;
        if let Some(class) = builtin_btree_operator_class(oid) {
            return Ok(BTreeComparator::Builtin(class));
        }
        let row = self
            .classes()
            .find(|row| row.identity.oid == oid && row.identity.method == BTREE.oid.0)
            .ok_or_else(|| SQLError::Internal(format!("invalid B-tree operator class {oid}")))?;
        let Some(procedure) = self.support_procedures().find(|p| {
            p.family == row.family
                && p.left_type == row.input
                && p.right_type == row.input
                && p.number == slots::COMPARISON
        }) else {
            return Ok(BTreeComparator::Missing);
        };
        if let Some(class) = builtin_btree_operator_classes().iter().find(|class| {
            class.comparison_oid == procedure.function && class.input_type_oid == row.input
        }) {
            return Ok(BTreeComparator::Builtin(class));
        }
        let (binding, memory) = resolve(procedure.function)?.into_parts();
        let allocation = control.reserve(size_of::<FunctionBinding>())?;
        Ok(BTreeComparator::Procedure(control.finish(
            Box::new(binding),
            control.combine(memory, allocation),
        )?))
    }
}

/// Invoke a catalog-selected comparison on non-null, already evaluated inputs.
pub fn compare_procedure(
    engine: &dyn EngineHook,
    binding: &FunctionBinding,
    values: (&Value, &Value),
    control: &ProductionControl<'_>,
) -> Result<Ordering, SQLError> {
    let mut inputs = ProductionVec::new(*control);
    for value in [values.0, values.1] {
        let (value, memory) = control.copy_value(value)?.into_parts();
        inputs.push_produced(control.finish((None, value), memory)?)?;
    }
    let result = crate::expr::invoke_support(engine, binding, inputs.finish()?, control)?;
    control.check()?;
    match &*result {
        Value::Int(n) => Ok(n.cmp(&0)),
        Value::Null => Err(SQLError::Internal(format!(
            "function {} returned NULL",
            binding.name
        ))),
        _ => Err(SQLError::Internal(
            "B-tree comparison did not return an integer".into(),
        )),
    }
}

impl BTreeComparator {
    pub fn select(
        oid: u32,
        catalog: Option<&dyn SQLValueCatalog>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        if let Some(class) = builtin_btree_operator_class(oid) {
            return Ok(Self::Builtin(class));
        }
        catalog
            .ok_or_else(|| SQLError::Internal("missing operator class catalog".into()))?
            .value_btree_comparator(oid, control)
    }
}
