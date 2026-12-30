//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read-only binding decisions share type inference and resource propagation across scalar owners.

use super::{
    ColumnType, FunctionTypeResolver, LiteralBinding, SQLError, SQLParam, ScalarExpr,
    ScalarTypeSchema,
};
use crate::{
    ast::BinaryOp,
    type_resolution::{
        common::{base_type, unknown_input},
        operators::BinaryOperatorInput,
        scalar_type_inner_with_control,
    },
};
use uqa_core::memory::{Produced, ProductionControl};

#[derive(Default)]
pub(super) struct CastInputs {
    pub(super) source: Option<Produced<ColumnType>>,
    pub(super) function: Option<crate::type_resolution::SelectedCast>,
}

#[derive(Clone, Copy)]
pub(super) struct BinderContext<'a> {
    pub(super) schema: &'a dyn ScalarTypeSchema,
    pub(super) params: &'a [SQLParam],
    pub(super) resolver: Option<&'a dyn FunctionTypeResolver>,
    pub(super) control: ProductionControl<'a>,
    pub(super) literal_binding: LiteralBinding,
}

impl BinderContext<'_> {
    pub(super) fn semantic<T>(&self, result: Result<T, SQLError>) -> Result<Option<T>, SQLError> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error)
                if self.control.budget().is_some()
                    && matches!(error.sqlstate(), Some("53200" | "57014")) =>
            {
                Err(error)
            }
            Err(_) => Ok(None),
        }
    }

    pub(super) fn cast_target(&self, name: &str) -> Result<Option<Produced<ColumnType>>, SQLError> {
        Ok(self
            .semantic(super::super::inference::resolved_type_name(
                name,
                self.resolver,
                &self.control,
            ))?
            .flatten())
    }

    /// Select identity coercions from the resolved target and the operand's declared type.
    pub(super) fn cast_preserves_operand(
        &self,
        target: Option<&ColumnType>,
        operand: &ScalarExpr,
    ) -> Result<bool, SQLError> {
        crate::type_resolution::inference::polymorphic_cast_preserves_operand(
            target,
            operand,
            self.schema,
            self.params,
            self.resolver,
            &self.control,
        )
    }

    /// A bound column already supplies its declared type and modifier. An exact coercion keeps the column reference, including its physical slot and collation.
    pub(super) fn cast_keeps_column(
        &self,
        target: Option<&ColumnType>,
        operand: &ScalarExpr,
    ) -> Result<bool, SQLError> {
        let Some(target) = target else {
            return Ok(false);
        };
        if self.literal_binding != LiteralBinding::Ordinary
            || !crate::type_resolution::field_selection::is_column_reference(operand)
        {
            return Ok(false);
        }
        let source = self.semantic(self.infer(operand))?.flatten();
        Ok(source.as_deref() == Some(target))
    }

    pub(super) fn quantified_row_casts(
        &self,
        expr: &ScalarExpr,
    ) -> Result<Option<usize>, SQLError> {
        // Stored syntax pairs each written cast with its bound operand to retain the original composite layout.
        // Execution expands the retained constructor into the fields compared by the sublink.
        if self.literal_binding == LiteralBinding::Stored {
            return Ok(None);
        }
        crate::type_resolution::inference::quantified_row_casts(
            expr,
            self.schema,
            self.params,
            self.resolver,
            &self.control,
        )
    }

    pub(super) fn quantified_fields(
        &self,
        mut row: crate::plan::OwnedScalarExpr,
    ) -> Result<crate::plan::OwnedScalarExpr, SQLError> {
        if let Some(resolver) = self.resolver {
            row = super::super::composite_rows::bind_stored_row_owned(
                row,
                self.schema,
                self.params,
                resolver,
                &self.control,
            )?;
        }
        row.into_comparison_fields(&self.control)
    }

    pub(super) fn infer(
        &self,
        expression: &ScalarExpr,
    ) -> Result<Option<Produced<ColumnType>>, SQLError> {
        scalar_type_inner_with_control(
            expression,
            self.schema,
            self.params,
            self.resolver,
            &self.control,
        )
    }

    pub(super) fn common_type<'a>(
        &self,
        expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    ) -> Result<Option<Produced<ColumnType>>, SQLError> {
        let mut common = None;
        let mut saw_expression = false;
        let mut saw_unknown = false;
        for expression in expressions {
            saw_expression = true;
            // `select_common_type` passes over `unknown` literals, which the selected type then reads.
            if crate::type_resolution::is_unknown_literal(expression) {
                saw_unknown = true;
                continue;
            }
            let Some(ty) = self.semantic(self.common_context(expression))? else {
                return Ok(None);
            };
            let Some(merged) = self.semantic(crate::type_resolution::common::merge_value_types(
                common,
                ty,
                &self.control,
            ))?
            else {
                return Ok(None);
            };
            common = merged;
        }
        if saw_unknown {
            if let Some(selected) = common.as_ref() {
                common = Some(base_type(selected).clone_with_control(&self.control)?);
            }
        }
        if saw_expression && common.is_none() {
            common = Some(ColumnType::Text.clone_with_control(&self.control)?);
        }
        Ok(common)
    }

    pub(super) fn common_context(
        &self,
        expression: &ScalarExpr,
    ) -> Result<Option<Produced<ColumnType>>, SQLError> {
        crate::type_resolution::common::common_context_expression_type_with_control(
            expression,
            self.schema,
            self.params,
            self.resolver,
            &self.control,
        )
    }

    /// Only a cast written directly on ARRAY supplies its element input type.
    /// A coercion of the complete array (including a field in a ROW cast)
    /// must first bind unknown elements to the array's own common type.
    pub(super) fn array_constructor_element<'t>(
        &self,
        operand: &ScalarExpr,
        target: Option<&'t ColumnType>,
        implicit: bool,
    ) -> Result<Option<&'t ColumnType>, SQLError> {
        if implicit || !matches!(operand, ScalarExpr::Array(_)) {
            return Ok(None);
        }
        let Some(mut element) = target.and_then(crate::type_resolution::common::array_element_type)
        else {
            return Ok(None);
        };
        while let ColumnType::Array(inner) = element {
            self.control.check()?;
            element = inner;
        }
        Ok(crate::expr::enums::is_enum_bearing(base_type(element)).then_some(element))
    }

    pub(super) fn cast_inputs(
        &self,
        target: Option<&ColumnType>,
        implicit: bool,
        operand: &ScalarExpr,
    ) -> Result<CastInputs, SQLError> {
        let Some(target) = target else {
            return Ok(CastInputs::default());
        };
        let context = if implicit {
            crate::ast::CastContext::Implicit
        } else {
            crate::ast::CastContext::Explicit
        };
        let has_casts = self
            .resolver
            .and_then(|resolver| resolver.enum_labels())
            .is_some_and(|catalog| catalog.value_has_casts())
            || crate::catalog::builtin_routines::AGECast::accepts_target(target, context);
        if implicit && !has_casts {
            return Ok(CastInputs::default());
        }
        if !has_casts && !self.source_sensitive_cast_target(target)? {
            return Ok(CastInputs::default());
        }
        let source = self.semantic(self.infer(operand))?.flatten();
        if let Some(resolver) = self.resolver {
            if let Some(binding) = crate::type_resolution::select_declared_cast(
                source.as_deref(),
                target,
                resolver,
                context,
                &self.control,
            )? {
                return Ok(CastInputs {
                    function: Some(binding),
                    source: None,
                });
            }
        }
        let source = if implicit || !self.source_sensitive_cast_target(target)? {
            None
        } else {
            source
                .map(|source| self.declared_source(target, source))
                .transpose()?
                .flatten()
        };
        Ok(CastInputs {
            function: None,
            source,
        })
    }

    pub(super) fn implicit_cast(
        &self,
        source: &ColumnType,
        target: &ColumnType,
    ) -> Result<Option<crate::type_resolution::SelectedCast>, SQLError> {
        let Some(resolver) = self.resolver else {
            return Ok(None);
        };
        crate::type_resolution::select_declared_cast(
            Some(source),
            target,
            resolver,
            crate::ast::CastContext::Implicit,
            &self.control,
        )
    }

    fn source_sensitive_cast_target(&self, target: &ColumnType) -> Result<bool, SQLError> {
        let mut base = target;
        while let ColumnType::Array(element) | ColumnType::Domain { base: element, .. } = base {
            self.control.check()?;
            base = element;
        }
        let selected = base.is_character_string()
            || matches!(
                base,
                ColumnType::Bytea
                    | ColumnType::Oid
                    | ColumnType::Xid
                    | ColumnType::CommandId
                    | ColumnType::TupleIdentifier
                    | ColumnType::LogSequenceNumber
                    | ColumnType::Int2Vector
                    | ColumnType::OidVector
                    | ColumnType::InternalChar
                    | ColumnType::DeclaredMultirange(_)
            );
        Ok(selected)
    }

    fn declared_source(
        &self,
        target: &ColumnType,
        source: Produced<ColumnType>,
    ) -> Result<Option<Produced<ColumnType>>, SQLError> {
        if target.is_character_string() {
            return match base_type(&source) {
                source @ (ColumnType::Int2Vector
                | ColumnType::OidVector
                | ColumnType::Real
                | ColumnType::InternalChar) => Ok(Some(source.clone_with_control(&self.control)?)),
                _ => Ok(None),
            };
        }
        Ok(Some(source))
    }

    pub(super) fn binary_operand_types(
        &self,
        op: BinaryOp,
        left: &ScalarExpr,
        right: &ScalarExpr,
    ) -> Result<Option<Produced<[ColumnType; 3]>>, SQLError> {
        if left.row_subquery_operands(right).is_some() {
            // Each output has its own selected operator and coercions.
            return Ok(None);
        }
        let left_type = self.common_context(left)?;
        let right_type = self.common_context(right)?;
        self.operator_types(op, left, left_type, right, right_type)
    }

    /// Bind the input collation of a newly constructed scalar comparison before inserting casts or separating its operands. A previously selected operator keeps its identity.
    pub(super) fn comparison_operator(
        &self,
        op: BinaryOp,
        left: &ScalarExpr,
        right: &ScalarExpr,
        types: Option<&[ColumnType; 3]>,
    ) -> Result<BinaryOp, SQLError> {
        let Some(types) = types else { return Ok(op) };
        if op.comparison().is_none() || op.input_collation().is_some() {
            return Ok(op);
        }
        Ok(op.with_input_collation(self.comparison_collation(left, right, types)?))
    }

    pub(super) fn comparison_collation(
        &self,
        left: &ScalarExpr,
        right: &ScalarExpr,
        types: &[ColumnType; 3],
    ) -> Result<Option<crate::catalog::collations::CollationSelection>, SQLError> {
        use crate::catalog::collations::{expression::operand_derivation, CollationSelection};
        if !crate::schema::composites::type_is_collatable(&types[0]) {
            return Ok(None);
        }
        let selection = (|| {
            let lhs =
                operand_derivation(left, &types[0], self.schema, self.resolver, &self.control)?;
            let rhs =
                operand_derivation(right, &types[1], self.schema, self.resolver, &self.control)?;
            let oid = u32::try_from(lhs.merge(rhs)?.oid()).expect("comparison collation identity");
            Ok(CollationSelection::from_oid(oid))
        })();
        Ok(self.semantic(selection)?.flatten())
    }

    pub(super) fn operator_types(
        &self,
        op: BinaryOp,
        left: &ScalarExpr,
        left_type: Option<Produced<ColumnType>>,
        right: &ScalarExpr,
        right_type: Option<Produced<ColumnType>>,
    ) -> Result<Option<Produced<[ColumnType; 3]>>, SQLError> {
        // A schema-less column is a dynamic carrier, not a PostgreSQL unknown literal. Its runtime value cannot be narrowed using only the other operand.
        if (left_type.is_none() && !unknown_input(left))
            || (right_type.is_none() && !unknown_input(right))
        {
            return Ok(None);
        }
        BinaryOperatorInput::from(op)
            .types(
                left_type.as_deref(),
                right_type.as_deref(),
                self.resolver,
                &self.control,
            )
            .map(Some)
    }
}

impl BinderContext<'_> {
    /// Read operator syntax before any operand is replaced by a cast. Both scalar owners make the same selection.
    pub(super) fn selected_operator(
        &self,
        expression: &ScalarExpr,
    ) -> Result<Option<crate::type_resolution::SelectedOperator>, SQLError> {
        let Some(resolver) = self.resolver else {
            return Ok(None);
        };
        let catalog_call = matches!(expression, ScalarExpr::Func { binding: Some(binding), .. } if binding.needs_operator_selection());
        if !catalog_call
            && !resolver
                .enum_labels()
                .is_some_and(|catalog| catalog.value_has_operators())
        {
            return Ok(None);
        }
        let (operator, left, right) = match expression {
            ScalarExpr::Binary { op, lhs, rhs } if lhs.row_subquery_operands(rhs).is_none() => (
                BinaryOperatorInput::from(op.uncollated()),
                Some(lhs.as_ref()),
                rhs.as_ref(),
            ),
            ScalarExpr::UnaryMinus(argument) => {
                (BinaryOp::Subtract.into(), None, argument.as_ref())
            }
            ScalarExpr::Func {
                name,
                binding,
                args,
                ..
            } => {
                let Some(operator) = BinaryOperatorInput::call(name, binding.as_ref()) else {
                    return Ok(None);
                };
                match args.as_slice() {
                    [one] => (operator, None, one),
                    [one, two] => (operator, Some(one), two),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        let lhs = left
            .map(|input| self.common_context(input))
            .transpose()?
            .flatten();
        let rhs = self.common_context(right)?;
        let types = [lhs.as_deref(), rhs.as_deref()];
        operator.select_call(
            &types[usize::from(left.is_none())..],
            self.resolver,
            &self.control,
        )
    }
}
