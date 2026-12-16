//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A selected class retains the declaration's type while checking the class's binary input contract.

use super::BuiltinBTreeOperatorClass;
use crate::{
    catalog::type_metadata,
    type_resolution::{cast_catalog_entry_with_control, CastMethod},
    ColumnType, SQLError,
};
use uqa_core::memory::ProductionControl;

/// Checked class input compatibility, independent of comparator availability and the subtype's default class. Binding neither copies the declaration nor invokes type input or domain checks.
#[derive(Debug, Clone, Copy)]
pub struct BoundBTreeOperatorClass<'a> {
    class: &'static BuiltinBTreeOperatorClass,
    declared_type: &'a ColumnType,
}

impl BuiltinBTreeOperatorClass {
    /// Bind an explicitly selected class as `PostgreSQL`'s `IsBinaryCoercible` check does. The caller supplies the selected name's diagnostic spelling, including any schema qualifier. Function and assignment-only casts do not make an input acceptable.
    pub fn bind_input<'a>(
        &'static self,
        declared_type: &'a ColumnType,
        selected_name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<BoundBTreeOperatorClass<'a>, SQLError> {
        if !accepts_input(self.input_type_oid, declared_type, control)? {
            return Err(input_error(declared_type, selected_name, control)?);
        }
        Ok(BoundBTreeOperatorClass {
            class: self,
            declared_type,
        })
    }
}

impl<'a> BoundBTreeOperatorClass<'a> {
    /// Pattern ordering uses the C collation for both comparisons and exact equality keys.
    #[must_use]
    pub fn comparison_collation(self, invoking: u32) -> u32 {
        if self.class.comparison_kind() == super::BuiltinBTreeComparison::Pattern {
            crate::catalog::collations::C_COLLATION_OID
        } else {
            invoking
        }
    }

    #[must_use]
    pub const fn class(self) -> &'static BuiltinBTreeOperatorClass {
        self.class
    }

    #[must_use]
    pub const fn declared_type(self) -> &'a ColumnType {
        self.declared_type
    }
}

pub(in crate::catalog::index::operator_classes) fn input_error(
    declared_type: &ColumnType,
    selected_name: &str,
    control: &ProductionControl<'_>,
) -> Result<SQLError, SQLError> {
    let diagnostic_type = declared_type.without_type_modifiers_with_control(control)?;
    Ok(SQLError::Routine {
        sqlstate: "42804".into(),
        message: format!(
            "operator class \"{}\" does not accept data type {}",
            selected_name,
            diagnostic_type.display_name()
        ),
    })
}

pub(in crate::catalog::index::operator_classes) fn accepts_input(
    input_oid: u32,
    mut source: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    while let ColumnType::Domain { base, .. } = source {
        control.check()?;
        source = base;
    }
    if matches!(source, ColumnType::Named(_)) {
        return Err(SQLError::Internal(
            "unresolved type reached operator class input binding".into(),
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
    Ok(cast_catalog_entry_with_control(source, target, control)?
        .is_some_and(|cast| cast.context == b'i' && cast.method == CastMethod::Binary))
}

#[cfg(test)]
mod tests;
