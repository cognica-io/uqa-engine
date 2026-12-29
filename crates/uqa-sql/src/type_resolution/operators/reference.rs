//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A binary operator at the catalog lookup boundary, with its original qualification.

use super::{
    binary_operator_types_with_control, named_binary_operator_types_with_control,
    BinaryOperatorCatalogEntry,
};
use crate::{ast::BinaryOp, type_resolution::FunctionTypeResolver, ColumnType, SQLError};
use uqa_core::memory::{Produced, ProductionControl};

pub(crate) struct OperatorSignature {
    pub types: Produced<[ColumnType; 3]>,
    pub declared: Option<(std::num::NonZeroU32, std::num::NonZeroU32)>,
}

impl OperatorSignature {
    pub(crate) fn array_target(
        &self,
        element: Option<&ColumnType>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<ColumnType>>, SQLError> {
        if element == Some(&self.types[1]) {
            return Ok(None);
        }
        Ok(Some(ColumnType::array_with_control(
            self.types[1].clone_with_control(control)?,
            control,
        )?))
    }

    pub(crate) fn array_binding(
        &self,
        token: &str,
        dispatch: crate::ast::FunctionDispatch,
        collation: Option<crate::catalog::collations::CollationSelection>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ast::FunctionBinding>, SQLError> {
        use crate::ast::FunctionValueBinding;
        let operation = if let Some((oid, _)) = self.declared {
            FunctionValueBinding::Operator(oid)
        } else {
            FunctionValueBinding::ArrayOperator(crate::ast::ArrayOperator::select(
                BinaryOperatorInput::from_token(token),
                [&self.types[0], &self.types[1]],
                control,
            )?)
        };
        crate::ast::FunctionBinding::comparison_with_control(
            dispatch, collation, operation, control,
        )
    }
}

impl crate::ast::FunctionBinding {
    pub(crate) fn comparison_with_control(
        dispatch: crate::ast::FunctionDispatch,
        collation: Option<crate::catalog::collations::CollationSelection>,
        operation: crate::ast::FunctionValueBinding,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, SQLError> {
        let (mut selected, memory) = Self::dispatched_with_control(dispatch, control)?.into_parts();
        selected.input_collation = collation;
        let charge = control.reserve(size_of_val(&operation))?;
        selected.value_binding = Some(Box::new(operation));
        Ok(control.finish(selected, control.combine(memory, charge))?)
    }
}

#[derive(Clone, Copy)]
pub enum BinaryOperatorInput<'a> {
    Intrinsic(BinaryOp),
    Named {
        schema: Option<&'a str>,
        name: &'a str,
    },
}

impl BinaryOperatorCatalogEntry {
    fn scalar_test(
        self,
        operands: [&ColumnType; 2],
        collation: Option<crate::catalog::collations::CollationSelection>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ir::BoundSubqueryTest>, SQLError> {
        use crate::ast::{FunctionBinding, FunctionDispatch};
        use crate::compiler::OperatorLowering;
        use crate::ir::BoundSubqueryTest;
        let entry = self;
        let oid = u32::try_from(entry.oid)
            .map_err(|_| SQLError::Internal("invalid selected operator OID".into()))?;
        let implementation = match entry.predicate_dispatch(operands, control)? {
            Some(dispatch) => OperatorLowering::Dispatched(dispatch),
            None => super::catalog::lowering(oid)
                .ok_or_else(|| SQLError::Unsupported(format!("operator `{}`", self.name)))?,
        };
        let binding = match implementation {
            OperatorLowering::Binary(op) => {
                let strategy = op.comparison().ok_or_else(|| {
                    SQLError::Internal("nonboolean comparison implementation".into())
                })?;
                let mut operators = uqa_core::memory::ProductionVec::new(*control);
                operators.push_produced(control.finish(oid, control.empty_reservation())?)?;
                let (operators, memory) = operators.finish()?.into_parts();
                return Ok(control.finish(
                    BoundSubqueryTest::Comparison {
                        strategy,
                        operators,
                    },
                    memory,
                )?);
            }
            OperatorLowering::Dispatched(dispatch) => {
                let dispatch = match dispatch {
                    FunctionDispatch::Pattern { operator, .. } => FunctionDispatch::Pattern {
                        operator,
                        oid: std::num::NonZeroU32::new(oid),
                    },
                    other => other,
                };
                FunctionBinding::dispatched_with_control(dispatch, control)?
            }
            OperatorLowering::Call(operator) => {
                FunctionBinding::builtin_by_name_with_control(operator.label(), collation, control)?
            }
            OperatorLowering::Catalog(name) => {
                return Err(SQLError::Unsupported(format!("operator `{name}`")))
            }
        };
        let (mut binding, memory) = binding.into_parts();
        binding.input_collation = collation;
        let mut types = uqa_core::memory::ProductionVec::new(*control);
        for ty in operands {
            types.push_produced(ty.catalog_name_with_control(control)?)?;
        }
        let (types, type_memory) = types.finish()?.into_parts();
        binding.argument_types = types;
        Ok(control.finish(
            BoundSubqueryTest::Function {
                operator: oid,
                binding,
            },
            control.combine(memory, type_memory),
        )?)
    }
}

impl crate::ast::ArrayOperator {
    pub(crate) fn select(
        input: BinaryOperatorInput<'_>,
        operands: [&ColumnType; 2],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let entry = input.catalog_entry(operands, control)?;
        let oid = u32::try_from(entry.oid)
            .ok()
            .and_then(std::num::NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal("invalid array operator OID".into()))?;
        let ty = |operand| {
            u32::try_from(crate::catalog::type_metadata::pg_type_oid(operand))
                .map_err(|_| SQLError::Internal("invalid operator input type OID".into()))
        };
        Ok(Self {
            oid,
            left: ty(operands[0])?,
            right: ty(operands[1])?,
        })
    }

    pub fn comparison(self) -> Option<crate::ast::ComparisonOperator> {
        match super::catalog::lowering(self.oid.get())? {
            crate::compiler::OperatorLowering::Binary(op) => op.comparison(),
            _ => None,
        }
    }

    pub(crate) fn scalar_test(
        self,
        catalog: Option<&dyn crate::expr::SQLValueCatalog>,
        collation: Option<crate::catalog::collations::CollationSelection>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ir::BoundSubqueryTest>, SQLError> {
        let entry = super::binary_operator_by_oid(i64::from(self.oid.get())).ok_or_else(|| {
            SQLError::Internal(format!("cache lookup failed for operator {}", self.oid))
        })?;
        let left = crate::expr::type_by_oid_with_control(self.left, catalog, control)?;
        let right = crate::expr::type_by_oid_with_control(self.right, catalog, control)?;
        entry.scalar_test([&left, &right], collation, control)
    }
}

impl<'a> BinaryOperatorInput<'a> {
    /// Bind the scalar implementation at the same operator lookup that selects its operand types.
    pub(crate) fn bind_scalar_test(
        self,
        operands: [&ColumnType; 2],
        collation: Option<crate::catalog::collations::CollationSelection>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ir::BoundSubqueryTest>, SQLError> {
        self.catalog_entry(operands, control)?
            .scalar_test(operands, collation, control)
    }

    pub fn from_parts(parts: &'a [String]) -> Result<Self, SQLError> {
        match parts {
            [name] => Ok(Self::Named { schema: None, name }),
            [schema, name] => Ok(Self::Named {
                schema: Some(schema),
                name,
            }),
            _ => Err(SQLError::Internal("invalid binary operator name".into())),
        }
    }

    pub fn name(self) -> &'a str {
        match self {
            Self::Intrinsic(op) => op.sql(),
            Self::Named { name, .. } => name,
        }
    }

    pub fn schema(self) -> Option<&'a str> {
        match self {
            Self::Intrinsic(_) => None,
            Self::Named { schema, .. } => schema,
        }
    }

    pub fn types(
        self,
        left: Option<&ColumnType>,
        right: Option<&ColumnType>,
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<[ColumnType; 3]>, SQLError> {
        Ok(self.signature(left, right, resolver, control)?.types)
    }

    /// Select the operator of a written array comparison before the array
    /// literal or its elements acquire their declared operand types.
    pub(crate) fn array_signature<'s>(
        binding: Option<&crate::ast::FunctionBinding>,
        args: &'s [crate::ScalarExpr],
        left: Option<&ColumnType>,
        array: Option<&ColumnType>,
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<(&'s str, OperatorSignature)>, SQLError> {
        let element = array
            .map(|ty| {
                crate::type_resolution::array_element_type(ty).ok_or_else(|| SQLError::Routine {
                    sqlstate: "42809".into(),
                    message: "op ANY/ALL (array) requires array on right side".into(),
                })
            })
            .transpose()?;
        if binding.is_some_and(crate::ast::FunctionBinding::has_selected_operator) {
            return Ok(None);
        }
        let Some(crate::ScalarExpr::Literal(uqa_core::Value::Str(token))) = args.get(2) else {
            return Ok(None);
        };
        Ok(Some((
            token,
            Self::quantified(token, left, element, resolver, control)?,
        )))
    }

    /// Select the scalar signature for an array comparison before inserting either operand cast.
    pub(crate) fn quantified(
        token: &str,
        left: Option<&ColumnType>,
        right: Option<&ColumnType>,
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<OperatorSignature, SQLError> {
        let op = crate::ast::ComparisonOperator::from_symbol(token).map_or_else(
            || BinaryOperatorInput::from_token(token),
            |op| BinaryOperatorInput::from(op.binary()),
        );
        let selection = op.signature(left, right, resolver, control)?;
        crate::type_resolution::boolean::require_array_comparison(&selection.types[2])?;
        Ok(selection)
    }

    pub(crate) fn signature(
        self,
        left: Option<&ColumnType>,
        right: Option<&ColumnType>,
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<OperatorSignature, SQLError> {
        if let Some(row) = self.declared(&[left, right], resolver, control)? {
            return Self::declared_signature(row, resolver, control);
        }
        Ok(OperatorSignature {
            types: self.native_types(left, right, resolver, control)?,
            declared: None,
        })
    }

    pub(crate) fn declared_signature(
        row: crate::catalog::operators::declared::StoredOperator,
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<OperatorSignature, SQLError> {
        let catalog = resolver.and_then(|r| r.enum_labels());
        let ty = |oid: std::num::NonZeroU32| {
            crate::expr::type_by_oid_with_control(oid.get(), catalog, control)
        };
        let left = ty(row.arguments.left.expect("binary operator"))?;
        let right = ty(row.arguments.right)?;
        let implementation = row
            .implementation
            .ok_or_else(|| SQLError::Internal("operator is only a shell".into()))?;
        let result = ty(implementation.result)?;
        Ok(OperatorSignature {
            types: super::resolution::finish_types(left, right, result, control)?,
            declared: Some((row.oid, implementation.function)),
        })
    }

    pub(crate) fn native_types(
        self,
        left: Option<&ColumnType>,
        right: Option<&ColumnType>,
        resolver: Option<&dyn FunctionTypeResolver>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<[ColumnType; 3]>, SQLError> {
        let catalog = resolver.and_then(|r| r.enum_labels()).filter(|c| {
            c.value_has_casts() || super::resolution::declared_range_input(left, right)
        });
        if let Self::Intrinsic(op) = self {
            if catalog.is_none() || super::embedding_operand(left, right).is_some() {
                return binary_operator_types_with_control(op, left, right, control);
            }
        }
        if catalog.is_some() {
            // Database-local casts cannot share the immutable bootstrap operator cache.
            return super::resolution::select_catalog_operator_types(
                self.name(),
                left,
                right,
                catalog,
                control,
            );
        }
        named_binary_operator_types_with_control(self.name(), left, right, control)
    }

    pub fn catalog_entry(
        self,
        inputs: [&ColumnType; 2],
        control: &ProductionControl<'_>,
    ) -> Result<BinaryOperatorCatalogEntry, SQLError> {
        super::volatility::named_binary_operator_catalog_entry_with_control(
            self.name(),
            inputs,
            control,
        )
    }
}

impl From<BinaryOp> for BinaryOperatorInput<'_> {
    fn from(op: BinaryOp) -> Self {
        Self::Intrinsic(op)
    }
}
