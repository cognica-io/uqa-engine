//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Include domain and composite metadata in catalog type lookups.

use crate::ColumnType;
use uqa_core::{
    memory::{Produced, ProductionControl},
    ValueRetentionError,
};

use uqa_sql_types::catalog::system::system_domains;

pub(crate) fn is_system_catalog_type_oid(oid: u32) -> bool {
    super::super::composite_type::age_composites().any(|ty| ty.oid == oid || ty.array_oid == oid)
        || system_domains().any(|domain| {
            domain.oid == oid
                || super::super::type_metadata::pg_domain_array_oid(domain.oid, domain.array)
                    == i64::from(oid)
        })
}

pub(crate) fn is_system_catalog_type_name(schema: &str, name: &str) -> bool {
    super::super::composite_type::age_composites().any(|ty| {
        ty.identity.schema == schema && (ty.identity.name == name || ty.array_name == name)
    }) || system_domains().any(|domain| {
        domain.schema == schema
            && (domain.name == name
                || super::super::array_type_names::default_array_type_name_matches(
                    domain.name,
                    name,
                ))
    })
}

/// A bootstrap signature may reference either the scalar or its array OID.
pub(crate) fn system_routine_type_with_control(
    oid: u32,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, ValueRetentionError> {
    for domain in system_domains() {
        control.check()?;
        let array = super::super::type_metadata::pg_domain_array_oid(domain.oid, domain.array)
            == i64::from(oid);
        if domain.oid == oid || array {
            let ty = domain.column_type(control)?;
            return Ok(Some(if array {
                ColumnType::array_with_control(ty, control)?
            } else {
                ty
            }));
        }
    }
    for composite in super::super::composite_type::age_composites() {
        control.check()?;
        if composite.oid == oid || composite.array_oid == oid {
            let ty = composite.column_type_with_control(control)?;
            return Ok(Some(if composite.array_oid == oid {
                ColumnType::array_with_control(ty, control)?
            } else {
                ty
            }));
        }
    }
    Ok(None)
}
