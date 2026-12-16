//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared field operators are selected before record NULL handling or array iteration.

pub(in crate::expr) use crate::type_resolution::ComparisonSupport;
use crate::{expr::SQLValueCatalog, SQLError};
use uqa_core::{memory::ProductionControl, ArrayValue};

pub(super) use crate::expr::value_catalog::ValueCompositeCatalog;

fn non_comparable_type(oid: u32) -> Option<&'static str> {
    use crate::{ast::ExpressionPseudoType, catalog::type_metadata};

    if oid == ExpressionPseudoType::Unknown as u32 {
        Some(ExpressionPseudoType::Unknown.name())
    } else if i64::from(oid) == type_metadata::VOID_OID {
        Some(type_metadata::RoutinePseudoType::Void.name())
    } else {
        None
    }
}

impl ComparisonSupport {
    pub(super) fn error(self, sqlstate: &str, type_name: String) -> SQLError {
        let capability = match self {
            Self::Equality => "an equality operator",
            Self::Ordering | Self::Descending => "a comparison function",
            Self::Hashing => "a hash function",
        };
        SQLError::Routine {
            sqlstate: sqlstate.into(),
            message: format!("could not identify {capability} for type {type_name}"),
        }
    }

    pub(super) fn available_for_oid(
        self,
        oid: u32,
        catalog: Option<&dyn SQLValueCatalog>,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        if non_comparable_type(oid).is_some() {
            return Ok(false);
        }
        let composites = ValueCompositeCatalog(catalog);
        if let Some(ty) = crate::catalog::type_metadata::builtin_scalar_type(oid) {
            return self.available_for_type(ty, Some(&composites), control);
        }
        if let Some(element) = crate::catalog::type_metadata::builtin_array_element(oid) {
            return self.available_for_type(element, Some(&composites), control);
        }
        let ty = catalog
            .map(|catalog| catalog.value_type_by_oid_with_control(oid, control))
            .transpose()?
            .flatten();
        if let Some(ty) = ty {
            return self.available_for_type(&ty, Some(&composites), control);
        }
        Err(SQLError::Internal(format!(
            "comparison type with OID {oid} has no catalog metadata"
        )))
    }
}

pub(in crate::expr) fn require_array_element_support(
    array: &ArrayValue,
    catalog: Option<&dyn SQLValueCatalog>,
    control: &ProductionControl<'_>,
    support: ComparisonSupport,
    sqlstate: &str,
) -> Result<(), SQLError> {
    let Some(oid) = array.element_type_oid() else {
        return Ok(());
    };
    if support.available_for_oid(oid, catalog, control)? {
        return Ok(());
    }
    Err(support.error(sqlstate, comparison_type_name(oid, catalog)?))
}

pub(super) fn comparison_type_name(
    oid: u32,
    catalog: Option<&dyn SQLValueCatalog>,
) -> Result<String, SQLError> {
    if let Some(name) = non_comparable_type(oid) {
        return Ok(name.into());
    }
    let ty = catalog
        .map(|catalog| catalog.value_type_by_oid(oid))
        .transpose()?
        .flatten();
    let name = if let Some(ty) = ty
        .as_ref()
        .or_else(|| crate::catalog::type_metadata::builtin_scalar_type(oid))
    {
        ty.display_name()
    } else if let Some(element) = crate::catalog::type_metadata::builtin_array_element(oid) {
        format!("{}[]", element.display_name())
    } else {
        format!("type with OID {oid}")
    };
    Ok(name)
}

/// A declared type has no bytewise SQL fallback. Its default class
/// supplies the same comparator as an index on the field.
pub(super) fn compare_extension(
    left: &uqa_core::extensions::ExtensionValue,
    right: &uqa_core::extensions::ExtensionValue,
    catalog: Option<&dyn SQLValueCatalog>,
    control: &ProductionControl<'_>,
    purpose: ComparisonSupport,
) -> Result<std::cmp::Ordering, SQLError> {
    use crate::catalog::index::operator_classes::BTreeComparator;
    use crate::expr::datums::store_extension;
    let catalog = catalog.ok_or_else(crate::expr::missing_type_output)?;
    let ty = catalog.value_extension_type(left, control)?;
    let missing = || purpose.error("42883", ty.display_name());
    if left.identity().ty != right.identity().ty {
        return Err(missing());
    }
    let crate::ColumnType::Base(reference) = &*ty else {
        return Err(crate::expr::missing_type_output());
    };
    let operators = catalog
        .value_btree_operators(&ty, control)?
        .ok_or_else(missing)?;
    let BTreeComparator::Procedure(binding) =
        catalog.value_btree_comparator(operators.class, control)?
    else {
        return Err(missing());
    };
    let left = store_extension(reference, left, control)?;
    let right = store_extension(reference, right, control)?;
    catalog.invoke_btree_comparator(&binding, (&left, &right), control)
}
