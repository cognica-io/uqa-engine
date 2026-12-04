//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Runtime operand type spelling and integer widths share SQL's existing inference rules.

use crate::{
    ast::{BinaryOp, ColumnType},
    catalog::collations::{derivation::Derivation, expression as collation_expression},
    expr::{integer_width_for_literal, integer_width_for_type, IntegerWidth},
    schema::ScalarTypeSchema,
    SQLError, SQLParam, ScalarExpr,
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString},
    Value,
};

mod catalog;
use catalog::OperandCatalog;
pub use catalog::{OperandTypeScope, ScalarTypeObservation};
mod operand;
use operand::operand_type_name;
pub use operand::{
    scalar_negation_source_with_control, scalar_operand_is_real_with_control, ScalarNegationSource,
};

/// A ROW constructor field keeps its declared type for record construction and its collation derivation for an operator comparing two constructor fields.
#[derive(Clone, Copy, Debug)]
pub struct RowExpressionField {
    pub field_type: uqa_core::RecordFieldType,
    pub(crate) derivation: Derivation,
}

/// Retain a ROW field's analyzed SQL identity before its scalar carrier erases widths and typed NULLs. Only syntax that `PostgreSQL` leaves unknown receives the unknown OID.
pub fn scalar_record_field_type_with_control(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<uqa_core::RecordFieldType>, SQLError> {
    ScalarTypeObservation::live(engine).record_field(expression, schema, params, control)
}

/// Resolve the field once while its expression still distinguishes an explicit COLLATE from a column with the same OID.
pub fn scalar_row_expression_field_with_control(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<RowExpressionField>, SQLError> {
    record_field(
        expression,
        schema,
        params,
        OperandCatalog::live(engine),
        control,
    )
}

fn record_field(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    catalog: OperandCatalog<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<RowExpressionField>, SQLError> {
    control.check()?;
    if matches!(expression, ScalarExpr::Literal(Value::Null | Value::Str(_))) {
        return Ok(Some(RowExpressionField {
            field_type: uqa_core::RecordFieldType {
                collation_oid: Some(0),
                oid: 705,
                type_modifier: -1,
            },
            derivation: Derivation::None,
        }));
    }
    let Some(ty) = operand_type(expression, schema, params, catalog, control)? else {
        return Ok(None);
    };
    let clause = collation_expression::scalar_clause(expression)?;
    let collation_oid = if let Some(oid) = schema.input_collation(expression) {
        oid
    } else if let Some(clause) = &clause {
        collation_expression::select_with_control(
            clause.name,
            clause.oid,
            Some(&ty),
            None,
            control,
        )?
    } else {
        u32::try_from(crate::catalog::type_metadata::pg_type_collation_oid(&ty))
            .expect("declared field collation identity")
    };
    control.check()?;
    Ok(Some(RowExpressionField {
        field_type: uqa_core::RecordFieldType {
            collation_oid: Some(collation_oid),
            oid: crate::catalog::type_metadata::pg_type_oid(&ty) as u32,
            type_modifier: crate::catalog::type_metadata::pg_type_modifier(&ty) as i32,
        },
        derivation: match expression {
            ScalarExpr::Collated { collation, .. } => collation.derivation(),
            _ if clause.is_some() => Derivation::Explicit(i64::from(collation_oid)),
            _ => Derivation::column(collation_oid, Some(&ty)),
        },
    }))
}

/// Resolve an evaluated operand's declared type from its retained binding and catalog without evaluating it or repeating type input. Unknown operands remain absent; resource failures retain the caller's allowance and cancellation scopes.
pub fn scalar_operand_type_with_engine_and_control(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    operand_type(
        expression,
        schema,
        params,
        OperandCatalog::live(engine),
        control,
    )
}

fn operand_type(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    catalog: OperandCatalog<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let bound = match expression {
        ScalarExpr::TypedLiteral { bound_type, .. }
        | ScalarExpr::CompositeRow { bound_type, .. } => bound_type.as_ref(),
        ScalarExpr::RetainedLiteral(literal) => literal.ty.as_ref(),
        ScalarExpr::Collated { ty, .. } => Some(ty),
        _ => None,
    };
    if let Some(ty) = bound {
        return ty.clone_with_control(control).map(Some).map_err(Into::into);
    }
    let Some(name) = operand_type_name(expression, schema, params, catalog, control, true)? else {
        return Ok(None);
    };
    resolve_operand_type(&name, catalog, control)
}

/// Retain an ARRAY constructor's analyzed scalar element identity without evaluating its items or repeating any input or domain checks. Bound item signatures take precedence over erased value carriers, including typed NULL and explicit record coercions.
pub fn scalar_array_element_oid_with_control(
    items: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<u32>, SQLError> {
    Ok(
        scalar_array_element_type_with_control(items, schema, params, engine, control)?
            .map(|ty| crate::catalog::type_metadata::pg_type_oid(&ty) as u32),
    )
}

/// Select the scalar element while preserving a domain over an array as one element. Only actual array dimensions unwrap; catalog vectors and domain identities remain scalar.
pub fn scalar_array_element_type_with_control(
    items: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let ty = scalar_array_input_type_with_control(items, schema, params, engine, control)?;
    ty.map(|ty| {
        ty.array_element_type()
            .unwrap_or(&ty)
            .clone_with_control(control)
            .map_err(Into::into)
    })
    .transpose()
}

/// The common type of ARRAY arguments distinguishes a nested dimension from a scalar domain whose base is an array.
pub fn scalar_array_input_type_with_control(
    items: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    engine: Option<&dyn crate::expr::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    array_input_type(items, schema, params, OperandCatalog::live(engine), control)
}

fn array_input_type(
    items: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    catalog: OperandCatalog<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    control.check()?;
    if items.is_empty() {
        return Ok(None);
    }
    array_element_type_from_bound_inputs(items, schema, params, catalog, control)
}

fn array_element_type_from_bound_inputs(
    items: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    catalog: OperandCatalog<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let mut selection = super::common::CommonInputType::new();
    let mut known = false;
    let mut unresolved = false;
    for item in items {
        control.check()?;
        if super::is_unknown_literal(item) {
            selection.include(super::common::CommonTypeContext::Array, None, control)?;
            continue;
        }
        let ty = if let ScalarExpr::Array(nested) = item {
            array_element_type_from_bound_inputs(nested, schema, params, catalog, control)?
                .map(|element| ColumnType::array_with_control(element, control))
                .transpose()?
        } else if matches!(item, ScalarExpr::Cast { .. }) {
            operand_type_name(item, schema, params, catalog, control, true)?
                .as_deref()
                .map(|name| resolve_operand_type(name, catalog, control))
                .transpose()?
                .flatten()
        } else if let Some(ty) = inferred_type(item, schema, params, control)? {
            Some(ty)
        } else {
            operand_type_name(item, schema, params, catalog, control, true)?
                .as_deref()
                .map(|name| resolve_operand_type(name, catalog, control))
                .transpose()?
                .flatten()
        };
        unresolved |= ty.is_none();
        if ty.is_some() || super::common::unknown_input(item) {
            known |= ty.is_some();
            selection.include_owned(super::common::CommonTypeContext::Array, ty, control)?;
        }
    }
    if !known && unresolved {
        return Ok(None);
    }
    selection.finish(control).map(Some)
}

fn resolve_operand_type(
    name: &str,
    catalog: OperandCatalog<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    control.check()?;
    catalog.observe(name, control)?;
    if let Some(engine) = catalog.hook {
        let ty = engine.resolve_type_name(name).map_err(SQLError::Internal)?;
        control.check()?;
        if let Some(ty) = ty {
            return ty
                .retain_external_with_control(control)
                .map(Some)
                .map_err(Into::into);
        }
    }
    let ty = match ColumnType::from_sql_name_with_control(name, control) {
        Ok(ty) => Some(ty),
        Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => return Err(error),
        Err(_) => None,
    };
    control.check()?;
    Ok(ty)
}

pub fn scalar_operand_type_name(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
) -> Option<String> {
    scalar_operand_type_name_with_control(
        expression,
        schema,
        params,
        &ProductionControl::uncontrolled(),
    )
    .ok()
    .flatten()
    .map(|name| {
        name.into_uncontrolled()
            .expect("ordinary operand type name")
    })
}

/// Preserve explicit binding and domain precedence while admitting inferred types and their emitted names. Optional semantic inference failures remain absent; resource failures propagate to the original caller.
pub fn scalar_operand_type_name_with_control(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<String>>, SQLError> {
    operand_type_name(
        expression,
        schema,
        params,
        OperandCatalog::live(None),
        control,
        false,
    )
}

/// Casts retain a source domain's identity so an identity cast cannot re-run its constraints. Operator consumers continue to use the underlying type.
pub fn scalar_cast_source_type_name_with_control(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<String>>, SQLError> {
    operand_type_name(
        expression,
        schema,
        params,
        OperandCatalog::live(None),
        control,
        true,
    )
}

/// Binding has already coerced a constructor's items to their common type. Their retained call signatures keep that type even when catalog-free inference cannot resolve a routine or domain. Reading this metadata performs no cast and cannot repeat a domain check.
fn array_source_name(
    items: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    catalog: OperandCatalog<'_>,
    control: &ProductionControl<'_>,
) -> Result<ArraySource, SQLError> {
    let mut selected: Option<Produced<String>> = None;
    let mut unresolved = false;
    for item in items {
        control.check()?;
        let Some(name) = operand_type_name(item, schema, params, catalog, control, true)? else {
            unresolved |= !super::is_unknown_literal(item);
            continue;
        };
        if selected
            .as_deref()
            .is_some_and(|selected| !selected.eq_ignore_ascii_case(&name))
        {
            return Ok(ArraySource::Infer);
        }
        if selected.is_none() {
            selected = Some(name);
        }
    }
    let Some(selected) = selected else {
        return Ok(if unresolved {
            ArraySource::Unknown
        } else {
            ArraySource::Infer
        });
    };
    let mut name = ProductionString::new(*control);
    name.push_str(&selected)?;
    name.push_str("[]")?;
    Ok(ArraySource::Known(name.finish()?))
}

enum ArraySource {
    Known(Produced<String>),
    Unknown,
    Infer,
}

pub fn scalar_integer_operation_width(
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
) -> Option<IntegerWidth> {
    scalar_integer_operation_width_with_control(
        lhs,
        rhs,
        schema,
        params,
        &ProductionControl::uncontrolled(),
    )
    .ok()
    .flatten()
}

/// Select the existing arithmetic width from borrowed IR and schema metadata without constructing an untracked inferred type or name.
pub fn scalar_integer_operation_width_with_control(
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<IntegerWidth>, SQLError> {
    let Some(left) = operand_width(lhs, schema, params, control)? else {
        return Ok(None);
    };
    Ok(operand_width(rhs, schema, params, control)?.map(|right| left.max(right)))
}

fn operand_width(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<IntegerWidth>, SQLError> {
    if let Some(width) = explicit_width(expression, control)? {
        return Ok(Some(width));
    }
    let Some(ty) = inferred_type(expression, schema, params, control)? else {
        return Ok(None);
    };
    bound_integer_width(&ty, control)
}

fn explicit_width(
    expression: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<Option<IntegerWidth>, SQLError> {
    control.check()?;
    Ok(match expression {
        ScalarExpr::Literal(Value::Int(value)) => Some(integer_width_for_literal(*value)),
        ScalarExpr::TypedLiteral {
            bound_type: Some(ty),
            ..
        } => bound_integer_width(ty, control)?,
        ScalarExpr::Cast { ty, .. } | ScalarExpr::TypedLiteral { ty, .. } => {
            integer_width_for_type(ty)
        }
        ScalarExpr::UnaryMinus(inner) => explicit_width(inner, control)?,
        ScalarExpr::Binary {
            op: BinaryOp::Add | BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide,
            lhs,
            rhs,
        } => match explicit_width(lhs, control)? {
            Some(left) => explicit_width(rhs, control)?.map(|right| left.max(right)),
            None => None,
        },
        _ => None,
    })
}

fn bound_integer_width(
    ty: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Option<IntegerWidth>, SQLError> {
    let ty = base_type(ty, control)?;
    Ok(match ty {
        ColumnType::SmallInteger => Some(IntegerWidth::SmallInt),
        ColumnType::Integer => Some(IntegerWidth::Integer),
        ColumnType::BigInteger => Some(IntegerWidth::BigInt),
        ColumnType::Named(name) => integer_width_for_type(name),
        ColumnType::Enum(_)
        | ColumnType::Composite(_)
        | ColumnType::DeclaredRange(_)
        | ColumnType::DeclaredMultirange(_) => {
            // The public width query also accepts an explicit user type whose SQL spelling is an unquoted integer alias.
            integer_width_for_type(&ty.sql_name_with_control(control)?)
        }
        _ => None,
    })
}

fn base_type<'a>(
    mut ty: &'a ColumnType,
    control: &ProductionControl<'_>,
) -> Result<&'a ColumnType, SQLError> {
    while let ColumnType::Domain { base, .. } = ty {
        control.check()?;
        ty = base;
    }
    Ok(ty)
}

fn inferred_type(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    match super::scalar_type_with_control(expression, schema, params, control) {
        Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => Err(error),
        Err(_) => Ok(None),
        result => result,
    }
}

#[cfg(test)]
mod tests;
