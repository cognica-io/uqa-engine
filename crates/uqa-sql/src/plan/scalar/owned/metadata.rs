//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Analyzed metadata changes retain child payloads and admit only their new constructors.

use super::{OwnedScalarExpr, Result, ScalarExpr, ScalarMemory};
use crate::{catalog::collations::CollationSelection, ir::ResultCollation, ColumnType};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

impl OwnedScalarExpr {
    pub(crate) fn with_quantified_test(
        mut self,
        selected: Produced<crate::ir::BoundSubqueryTest>,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        self.assert_owner(control);
        // IN and equality ANY share an input node. Once resolution chooses a procedure, execute the quantified test instead of a native hash membership probe.
        if let ScalarExpr::InSubquery { negated, .. } = &self.expression {
            let (op, quantifier) = crate::ast::Quantifier::membership(*negated);
            let mut name = uqa_core::memory::ProductionVec::new(*control);
            name.push_produced(control.copy_text(op.sql())?)?;
            let (operator, memory) = name.finish()?.into_parts();
            let ScalarExpr::InSubquery { expr, subquery, .. } =
                std::mem::replace(&mut self.expression, ScalarExpr::Star)
            else {
                unreachable!()
            };
            self.expression = ScalarExpr::QuantifiedSubquery {
                expr,
                subquery,
                operator,
                quantifier,
                test: None,
            };
            if let Some(owner) = &mut self.memory {
                owner
                    .direct
                    .absorb(memory.expect("admitted subquery operator"));
            }
        }
        let ScalarExpr::QuantifiedSubquery { test, .. } = &mut self.expression else {
            unreachable!("quantified test belongs to its comparison expression");
        };
        let old = if self.memory.is_some() {
            uqa_core::memory::AllocationUsage::measure(test, control)?.allocated_bytes
        } else {
            0
        };
        let boxed = control.reserve(size_of::<crate::ir::BoundSubqueryTest>())?;
        let (value, memory) = selected.into_parts();
        *test = Some(Box::new(value));
        if let Some(owner) = &mut self.memory {
            drop(owner.direct.split(old));
            owner.direct.absorb(
                control
                    .combine(boxed, memory)
                    .expect("admitted quantified comparison"),
            );
        }
        Ok(self)
    }

    /// A string field has one backing allocation. The caller supplies its extent directly so replacement needs no scratch space to traverse the allocation graph.
    pub(super) fn replace_text_field<T>(
        mut self,
        text: Produced<T>,
        control: &ProductionControl<'_>,
        allocated_bytes: impl FnOnce(&T) -> usize,
        field: impl FnOnce(&mut ScalarExpr) -> &mut T,
    ) -> Result<Self> {
        self.assert_owner(control);
        control.check()?;
        let old = field(&mut self.expression);
        let bytes = allocated_bytes(old);
        let (text, lease) = text.into_parts();
        *old = text;
        if let Some(owner) = &mut self.memory {
            drop(owner.direct.split(bytes));
            owner.direct.absorb(lease.expect("admitted scalar text"));
        }
        control.check()?;
        Ok(self)
    }

    /// Wrap the surviving expression in the exact type and collation selected during ordered analysis.
    pub fn collated(
        child: Self,
        ty: Produced<ColumnType>,
        collation: ResultCollation,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        child.assert_owner(control);
        control.check()?;
        let mut memory = control.empty_reservation().map(ScalarMemory::new);
        if let Some(memory) = &mut memory {
            memory.reserve_children(1)?;
        }
        let boxed = control.reserve(size_of::<ScalarExpr>())?;
        let (ty, type_memory) = ty.into_parts();
        let (expression, child_memory) = child.into_rewrite_parts();
        let mut output = Self {
            expression: ScalarExpr::Literal(Value::Null),
            memory,
        };
        output.expression = ScalarExpr::Collated {
            expr: Box::new(expression),
            ty,
            collation,
        };
        if let Some(memory) = &mut output.memory {
            memory
                .push_child(child_memory)
                .expect("admitted collation child");
            memory.direct.absorb(
                control
                    .combine(boxed, type_memory)
                    .expect("admitted collation metadata"),
            );
        }
        control.check()?;
        Ok(output)
    }

    /// Set a selected call's inline collation identity without rebuilding its allocating metadata.
    pub fn set_call_input_collation(
        mut self,
        collation: Option<CollationSelection>,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        self.assert_owner(control);
        control.check()?;
        match &mut self.expression {
            ScalarExpr::Func {
                binding: Some(binding),
                ..
            } => binding.input_collation = collation,
            ScalarExpr::Binary { op, .. } => *op = op.with_input_collation(collation),
            _ => panic!("input collation requires a selected operation"),
        }
        Ok(self)
    }

    /// Set a typed literal's inline collation identity while retaining its exact value and type owners.
    pub fn set_literal_collation(
        mut self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        self.assert_owner(control);
        control.check()?;
        let ScalarExpr::TypedLiteral { collation_oid, .. } = &mut self.expression else {
            panic!("literal collation requires a typed literal")
        };
        *collation_oid = Some(oid);
        Ok(self)
    }
}

impl OwnedScalarExpr {
    /// Set only a cast's display origin; its destination spelling and complete child retain their existing owners.
    pub fn set_cast_implicit(
        mut self,
        implicit: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        self.assert_owner(control);
        control.check()?;
        let ScalarExpr::Cast {
            implicit: current, ..
        } = &mut self.expression
        else {
            panic!("cast origin requires a cast")
        };
        *current = implicit;
        Ok(self)
    }
}
