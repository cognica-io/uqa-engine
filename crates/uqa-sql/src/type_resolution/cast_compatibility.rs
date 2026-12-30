//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Static cast compatibility that depends on declared SQL type identity.

mod catalog;
pub use catalog::{builtin_casts, CastCatalogRow};
mod volatility;
pub use volatility::{
    cast_volatility, cast_volatility_with_control, immutable_cast_type, pg_catalog_builtin_type,
    pg_catalog_builtin_type_with_control,
};

use crate::ast::ColumnType;
use crate::catalog::type_metadata;
use crate::SQLError;
use uqa_core::memory::ProductionControl;

use super::common::base_type;
use super::overload_resolution::canonical_column_type_name_with_control;

/// Match a declared input by type identity, polymorphic family or an implicit binary cast.
/// Only the source can be reduced to its domain base.
pub(crate) fn binary_coercible_to_oid(
    input_oid: u32,
    source: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    if matches!(source, ColumnType::Domain {oid, ..} if *oid == input_oid) {
        return Ok(true);
    }
    let source =
        crate::catalog::work::inline(super::base_type_with_work(source, control, &mut ()))?;
    if matches!(source, ColumnType::Named(_)) {
        return Err(SQLError::Internal(
            "unresolved type reached binary coercion".into(),
        ));
    }
    if type_metadata::pg_type_oid(source) == i64::from(input_oid) {
        return Ok(true);
    }
    if type_metadata::routine_pseudo_type_name(i64::from(input_oid)).is_some() {
        if i64::from(input_oid) == type_metadata::pg_type_oid(&ColumnType::Record) {
            return Ok(matches!(source, ColumnType::Composite(_)));
        }
        return Ok(type_metadata::polymorphic_operator_input(source)
            .is_some_and(|family| type_metadata::pg_type_oid(&family) == i64::from(input_oid)));
    }
    let Some(target) = type_metadata::builtin_scalar_type(input_oid) else {
        return Ok(false);
    };
    Ok(
        cast_catalog_entry_with_control(source, target, control)?.is_some_and(|cast| {
            cast.context == crate::ast::CastContext::Implicit.code()
                && cast.method == CastMethod::Binary
        }),
    )
}

pub(super) fn implicit_catalog_cast(actual: &str, declared: &str) -> bool {
    catalog::context(actual, declared) == Some(b'i')
}

/// A `PostgreSQL` cast's implementation, separate from its value conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastMethod {
    Binary,
    Function { oid: i64, arguments: usize },
    InputOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CastCatalogEntry {
    /// `i`, `a`, and `e` identify implicit, assignment, and explicit casts.
    pub context: u8,
    pub method: CastMethod,
}

/// Return the same cast identity used by static coercion compatibility.
#[must_use]
pub fn cast_catalog_entry(source: &ColumnType, target: &ColumnType) -> Option<CastCatalogEntry> {
    cast_catalog_entry_with_control(source, target, &ProductionControl::uncontrolled())
        .expect("ordinary cast catalog lookup")
}

pub(crate) fn cast_catalog_entry_with_control(
    source: &ColumnType,
    target: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Option<CastCatalogEntry>, SQLError> {
    use crate::catalog::builtin_routines::{AGECast, AGEFunction};
    if let Some(cast) = AGECast::lookup(source, target) {
        return Ok(Some(CastCatalogEntry {
            context: cast.context.code(),
            method: CastMethod::Function {
                oid: AGEFunction::Cast(cast).oid(),
                arguments: 1,
            },
        }));
    }
    let Some((context, method, oid, arguments)) = catalog::entry(
        &canonical_column_type_name_with_control(source, control)?,
        &canonical_column_type_name_with_control(target, control)?,
    ) else {
        return Ok(None);
    };
    let method = match method {
        b'b' => CastMethod::Binary,
        b'f' => CastMethod::Function { oid, arguments },
        b'i' => CastMethod::InputOutput,
        _ => unreachable!("invalid static cast method"),
    };
    Ok(Some(CastCatalogEntry { context, method }))
}

mod arguments;
pub(crate) use arguments::{CastArguments, SelectedCast};

pub(crate) fn declared_cast(
    source: &ColumnType,
    target: &ColumnType,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    context: crate::ast::CastContext,
) -> Option<crate::catalog::casts::StoredCast> {
    if let Some(cast) = crate::catalog::builtin_routines::AGECast::selected(source, target, context)
    {
        return Some(cast);
    }
    let catalog = catalog?;
    if !catalog.value_has_casts() {
        return None;
    }
    let key = crate::catalog::casts::CastKey::for_types(source, target)?;
    catalog
        .value_cast(key)
        .filter(|row| row.context.admits(context))
}

/// Resolve the conversion once, before either constant folding or positional evaluation.
pub(crate) fn select_declared_cast(
    source: Option<&ColumnType>,
    target: &ColumnType,
    resolver: &dyn super::FunctionTypeResolver,
    context: crate::ast::CastContext,
    control: &ProductionControl<'_>,
) -> Result<Option<SelectedCast>, SQLError> {
    use crate::catalog::casts::CastConversion;
    let Some(source) = source else {
        return Ok(None);
    };
    if let Some(cast) = crate::catalog::builtin_routines::AGECast::lookup(source, target)
        .filter(|cast| cast.context.admits(context))
    {
        return select_cast_procedure(
            source,
            target,
            resolver,
            context,
            control,
            &cast.binding(),
            1,
        )
        .map(Some);
    }
    let Some(catalog) = resolver.enum_labels() else {
        return Ok(None);
    };
    let range_constructor = context == crate::ast::CastContext::Explicit
        && matches!(
            (base_type(source), target),
            (
                ColumnType::DeclaredRange(_),
                ColumnType::DeclaredMultirange(_)
            )
        );
    if !catalog.value_has_casts() && !range_constructor {
        return Ok(None);
    }
    let Some(key) = crate::catalog::casts::CastKey::for_types(source, target) else {
        return Ok(None);
    };
    let arity = match catalog
        .value_cast(key)
        .filter(|row| row.context.admits(context))
        .map(|entry| entry.conversion)
    {
        Some(CastConversion::Function { arguments, .. }) => usize::from(arguments),
        Some(conversion) => {
            let operation = conversion.operation(key).expect("nonprocedural conversion");
            let dispatch = crate::ast::FunctionDispatch::from(operation);
            return Ok(Some(SelectedCast {
                binding: crate::ast::FunctionBinding::dispatched_with_control(dispatch, control)?,
                arguments: CastArguments::new(1, target, context),
            }));
        }
        None if range_constructor => 1,
        None => return Ok(None),
    };
    let Some(identity) = catalog.value_cast_binding(key.source.get(), key.target.get(), control)?
    else {
        return Ok(None);
    };
    select_cast_procedure(source, target, resolver, context, control, &identity, arity).map(Some)
}

fn select_cast_procedure(
    source: &ColumnType,
    target: &ColumnType,
    resolver: &dyn super::FunctionTypeResolver,
    context: crate::ast::CastContext,
    control: &ProductionControl<'_>,
    identity: &crate::ast::FunctionBinding,
    arity: usize,
) -> Result<SelectedCast, SQLError> {
    let (argument, _memory) = source.clone_with_control(control)?.into_parts();
    let arguments = CastArguments::new(arity, target, context);
    let types = CastArguments::types(argument);
    let call = crate::type_resolution::RoutineCallDescriptor {
        argument_names: &[None, None, None][..arity],
        argument_types: &types[..arity],
        explicit_variadic: false,
    };
    Ok(SelectedCast {
        binding: call.bind_procedure(identity, resolver, control)?,
        arguments,
    })
}

/// Fields inherit the enclosing conversion context. An implicit row argument
/// can use the same declared and built-in conversions as a scalar argument.
pub(super) fn field_compatible(
    source: &ColumnType,
    target: &ColumnType,
    context: crate::ast::CastContext,
    resolver: &dyn super::FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    use crate::ast::CastContext;
    control.check()?;
    if declared_cast(source, target, resolver.enum_labels(), context).is_some() {
        return Ok(true);
    }
    if let (ColumnType::Array(source), ColumnType::Array(target)) =
        (base_type(source), base_type(target))
    {
        return field_compatible(
            array_element(source),
            array_element(target),
            context,
            resolver,
            control,
        );
    }
    match context {
        CastContext::Explicit => {
            explicit_type_compatible_in_catalog(source, target, resolver.enum_labels(), control)
        }
        CastContext::Assignment => assignment_type_compatible_with_control(source, target, control),
        CastContext::Implicit => {
            let source = canonical_column_type_name_with_control(base_type(source), control)?;
            let target = canonical_column_type_name_with_control(base_type(target), control)?;
            Ok(super::routine_type_accepts_implicit_cast(&source, &target))
        }
    }
}

/// Whether an explicit SQL cast has a `PostgreSQL` coercion path, independently of its value. NULL input does not make an otherwise missing cast valid.
#[must_use]
pub fn explicit_type_compatible(source: &ColumnType, target: &ColumnType) -> bool {
    explicit_type_compatible_with_control(source, target, &ProductionControl::uncontrolled())
        .expect("ordinary explicit cast compatibility has no resource failure")
}

pub(super) fn explicit_type_compatible_with_control(
    source: &ColumnType,
    target: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    explicit_type_compatible_in_catalog(source, target, None, control)
}

fn explicit_type_compatible_in_catalog(
    source: &ColumnType,
    target: &ColumnType,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    if crate::catalog::builtin_routines::AGECast::lookup(source, target).is_some() {
        return Ok(true);
    }
    let source = base_type(source).without_type_modifiers_with_control(control)?;
    let target = base_type(target).without_type_modifiers_with_control(control)?;
    if declared_cast(&source, &target, catalog, crate::ast::CastContext::Explicit).is_some()
        || *source == *target
        || embedding_input_compatible(&source, &target)
        || record_coercion(&source, &target)
    {
        return Ok(true);
    }
    if let (ColumnType::DeclaredRange(range), ColumnType::DeclaredMultirange(multi)) =
        (&*source, &*target)
    {
        return Ok(catalog
            .map(|catalog| catalog.value_range_type(range.oid))
            .transpose()?
            .flatten()
            .is_some_and(|descriptor| {
                descriptor.cast_oid.is_some()
                    && descriptor.range_oid == range.oid
                    && descriptor.multirange_oid == multi.oid
            }));
    }
    if catalog::context(
        &canonical_column_type_name_with_control(&source, control)?,
        &canonical_column_type_name_with_control(&target, control)?,
    )
    .is_some()
    {
        return Ok(true);
    }
    if let ColumnType::Array(target) = &*target {
        let source = match &*source {
            ColumnType::Array(source) => Some(source.as_ref()),
            ColumnType::Int2Vector => Some(&ColumnType::SmallInteger),
            ColumnType::OidVector => Some(&ColumnType::Oid),
            _ => None,
        };
        if let Some(source) = source {
            return explicit_type_compatible_in_catalog(
                array_element(source),
                array_element(target),
                catalog,
                control,
            );
        }
    }
    Ok(is_string_io_type(&source) || is_string_io_type(&target))
}

pub(crate) fn validate_explicit_cast_with_control(
    source: Option<&ColumnType>,
    target: &ColumnType,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    control.check()?;
    if let Some(source) = source {
        if !explicit_type_compatible_in_catalog(source, target, catalog, control)? {
            return Err(undefined_cast(source, target));
        }
    }
    Ok(())
}

/// Whether ``PostgreSQL`` assignment coercion accepts the declared source and target.
/// Domains use their base type for cast selection and retain constraint checking
/// at the value conversion boundary; array coercion applies element by element.
#[must_use]
pub fn assignment_type_compatible(source: &ColumnType, target: &ColumnType) -> bool {
    assignment_type_compatible_with_control(source, target, &ProductionControl::uncontrolled())
        .expect("ordinary assignment coercion compatibility")
}

/// Select assignment coercion while temporary type normalization and canonical identities retain the invoking allowance.
pub fn assignment_type_compatible_with_control(
    source: &ColumnType,
    target: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    if let Some(cast) = crate::catalog::builtin_routines::AGECast::lookup(source, target) {
        return Ok(cast.context.admits(crate::ast::CastContext::Assignment));
    }
    let source = base_type(source).without_type_modifiers_with_control(control)?;
    let target = base_type(target).without_type_modifiers_with_control(control)?;
    if *source == *target
        || is_string_io_type(&target)
        || embedding_input_compatible(&source, &target)
        || record_coercion(&source, &target)
    {
        return Ok(true);
    }
    if let (ColumnType::Array(source), ColumnType::Array(target)) = (&*source, &*target) {
        return assignment_type_compatible_with_control(
            array_element(source),
            array_element(target),
            control,
        );
    }
    let source =
        super::overload_resolution::canonical_column_type_name_with_control(&source, control)?;
    let target =
        super::overload_resolution::canonical_column_type_name_with_control(&target, control)?;
    Ok(
        matches!(catalog::context(&source, &target), Some(b'i' | b'a'))
            || super::routine_type_accepts_implicit_cast(&source, &target),
    )
}

/// `can_coerce_type` coerces an anonymous record to any composite type attribute by attribute, and any composite value is a record.
fn record_coercion(source: &ColumnType, target: &ColumnType) -> bool {
    matches!(
        (source, target),
        (ColumnType::Record, ColumnType::Composite(_))
            | (ColumnType::Composite(_), ColumnType::Record)
    )
}

/// `coerce_type` leaves a named composite, including a domain over it, unchanged when the requested target is the record pseudotype.
pub(crate) fn preserves_record_identity(source: &ColumnType, target: &ColumnType) -> bool {
    matches!(target, ColumnType::Record) && matches!(base_type(source), ColumnType::Composite(_))
}

fn array_element(mut ty: &ColumnType) -> &ColumnType {
    while let ColumnType::Array(element) = ty {
        ty = element;
    }
    ty
}

fn embedding_input_compatible(source: &ColumnType, target: &ColumnType) -> bool {
    let element = match (source, target) {
        (ColumnType::Array(element), ColumnType::Vector(_)) => element.as_ref(),
        (ColumnType::Array(rows), ColumnType::Tensor(_)) => match rows.as_ref() {
            ColumnType::Array(element) => element.as_ref(),
            _ => return false,
        },
        _ => return false,
    };
    matches!(
        base_type(element),
        ColumnType::SmallInteger
            | ColumnType::Integer
            | ColumnType::BigInteger
            | ColumnType::Real
            | ColumnType::DoublePrecision
            | ColumnType::Numeric { .. }
    )
}

pub(crate) fn is_string_io_type(ty: &ColumnType) -> bool {
    matches!(
        ty,
        ColumnType::Text
            | ColumnType::Name
            | ColumnType::Varchar(_)
            | ColumnType::Bpchar
            | ColumnType::Character(_)
    )
}

fn undefined_cast(source: &ColumnType, target: &ColumnType) -> SQLError {
    SQLError::Routine {
        sqlstate: "42846".into(),
        message: format!(
            "cannot cast type {} to {}",
            source.display_name(),
            target.display_name()
        ),
    }
}

#[cfg(test)]
mod production_tests;
