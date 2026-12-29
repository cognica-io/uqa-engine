//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Static `PostgreSQL` type metadata and routine OID policy.

use crate::ast::ColumnType;
use crate::canonical_routine_type_name;
use crate::SQLError;

use super::{oids::stable_oid, operators::OperandType};
pub use uqa_sql_types::catalog::type_metadata::*;
mod production;
use crate::ast::ExpressionPseudoType as P;
pub use production::routine_type_oid_with_control;
pub(crate) fn routine_family(
    ty: RoutinePseudoType,
) -> Option<crate::type_resolution::RoutinePolymorphicFamily> {
    let ty = match ty {
        RoutinePseudoType::AnyArray => ColumnType::AnyArray,
        RoutinePseudoType::Expression(p) => ColumnType::Pseudo(p),
        _ => return None,
    };
    crate::type_resolution::RoutinePolymorphicType::from_column_type(&ty)
        .map(crate::type_resolution::RoutinePolymorphicType::family)
}
/// Name and native representation of a routine's declared type. Bootstrap declarations may reference a catalog type even when it has no native scalar implementation.
pub(crate) fn routine_declared_type(
    oid: i64,
    user_type: impl FnOnce(u32) -> Option<ColumnType>,
) -> Result<(String, Option<ColumnType>), SQLError> {
    if let Some(name) = routine_pseudo_type_name(oid) {
        return Ok((name.into(), None));
    }
    let oid =
        u32::try_from(oid).map_err(|_| SQLError::Internal("invalid routine type OID".into()))?;
    let mut ty = builtin_routine_type_with_control(
        oid,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .map(|ty| ty.into_uncontrolled().expect("uncontrolled catalog type"))
    .or_else(|| user_type(oid))
    .ok_or_else(|| SQLError::Internal(format!("unknown routine type OID {oid}")))?;
    if let ColumnType::Named(name) = &mut ty {
        return Ok((std::mem::take(name), None));
    }
    Ok((ty.catalog_name(), Some(ty)))
}

/// Read a bootstrap signature type by identity, admitting any array or catalog-name storage to the caller's budget.
pub(crate) fn builtin_routine_type_with_control(
    oid: u32,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
    let ty = if let Some(ty) = builtin_scalar_type(oid) {
        ty.clone_with_control(control)?
    } else if let Some(pseudo) = crate::ast::ExpressionPseudoType::from_oid(oid) {
        control.finish(ColumnType::Pseudo(pseudo), control.empty_reservation())?
    } else if let Some(element) = builtin_array_element(oid) {
        ColumnType::array_with_control(element.clone_with_control(control)?, control)?
    } else if let Some(domain) =
        super::type_production::system_routine_type_with_control(oid, control)?
    {
        domain
    } else {
        let Some(name) = routine_pseudo_type_name(i64::from(oid)).or_else(|| {
            super::operators::OperandType::from_oid(oid)
                .filter(|ty| *ty != super::operators::OperandType::Absent)
                .map(super::operators::OperandType::catalog_name)
        }) else {
            return Ok(None);
        };
        let (name, memory) = control.copy_text(name)?.into_parts();
        control.finish(ColumnType::Named(name), memory)?
    };
    Ok(Some(ty))
}

/// Resolve an already canonical pseudo-type catalog name without constructing a declaration.
pub fn routine_type_oid(type_name: &str) -> i64 {
    routine_type_oid_with_control(
        type_name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary routine type identity observation")
}

/// Resolve one level of a canonical variadic parameter declaration. The catalog
/// signature, call mapper and restored declaration all use this selection.
pub(crate) fn variadic_element_name(canonical: &str) -> Option<&str> {
    if let Some(element) = canonical.strip_suffix("[]") {
        return Some(element);
    }
    match RoutinePseudoType::resolve(canonical) {
        Some(RoutinePseudoType::AnyArray) => Some(P::AnyElement.name()),
        Some(RoutinePseudoType::Expression(P::AnyCompatibleArray)) => Some(P::AnyCompatible.name()),
        Some(RoutinePseudoType::Expression(P::Any)) => Some(P::Any.name()),
        _ => match builtin_scalar_type_by_name(canonical) {
            Some(ColumnType::Int2Vector) => Some(OperandType::Int2.catalog_name()),
            Some(ColumnType::OidVector) => Some(OperandType::Oid.catalog_name()),
            _ => None,
        },
    }
}

pub fn routine_variadic_element_oid(type_name: &str) -> Result<i64, SQLError> {
    let canonical = canonical_routine_type_name(type_name);
    let element = variadic_element_name(&canonical).ok_or_else(|| {
        SQLError::Internal(format!(
            "VARIADIC routine parameter `{type_name}` is not an array"
        ))
    })?;
    Ok(routine_type_oid(element.trim_end_matches("[]")))
}

#[cfg(test)]
mod routine_type_oid_tests {
    use super::{routine_pseudo_type_name, routine_type_oid, routine_variadic_element_oid};

    #[test]
    fn scalar_element_metadata_selects_the_subscript_handler() {
        use super::{
            pg_type_subscript_handler, ColumnType, ARRAY_SUBSCRIPT_HANDLER,
            JSONB_SUBSCRIPT_HANDLER, RAW_ARRAY_SUBSCRIPT_HANDLER,
        };
        for (ty, handler) in [
            (ColumnType::Point, RAW_ARRAY_SUBSCRIPT_HANDLER),
            (ColumnType::Name, RAW_ARRAY_SUBSCRIPT_HANDLER),
            (ColumnType::JSONB, JSONB_SUBSCRIPT_HANDLER),
            (ColumnType::Int2Vector, ARRAY_SUBSCRIPT_HANDLER),
            (ColumnType::DoublePrecision, 0),
        ] {
            assert_eq!(pg_type_subscript_handler(&ty), handler);
        }
    }

    #[test]
    fn postgresql_18_routine_pseudo_type_oids_are_exact() {
        for (type_name, oid) in [
            ("record", 2249),
            ("cstring", 2275),
            ("any", 2276),
            ("anyarray", 2277),
            ("void", 2278),
            ("trigger", 2279),
            ("internal", 2281),
            ("anyelement", 2283),
            ("anynonarray", 2776),
            ("anyenum", 3500),
            ("anyrange", 3831),
            ("event_trigger", 3838),
            ("anymultirange", 4537),
            ("anycompatiblemultirange", 4538),
            ("anycompatible", 5077),
            ("anycompatiblearray", 5078),
            ("anycompatiblenonarray", 5079),
            ("anycompatiblerange", 5080),
        ] {
            assert_eq!(routine_type_oid(type_name), oid, "{type_name}");
            assert_eq!(routine_pseudo_type_name(oid), Some(type_name));
        }
    }

    #[test]
    fn postgresql_18_variadic_element_oids_are_exact() {
        for (type_name, oid) in [
            ("integer[]", 23),
            ("integer[][]", 23),
            ("anyarray", 2283),
            ("anycompatiblearray", 5077),
            ("int2vector", 21),
            ("oidvector", 26),
        ] {
            assert_eq!(
                routine_variadic_element_oid(type_name).unwrap(),
                oid,
                "{type_name}"
            );
        }
        assert!(routine_variadic_element_oid("integer").is_err());
    }
}
