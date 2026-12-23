//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Allocate constraint incarnations and preserve legacy NOT NULL OIDs during initial migration.

use super::{CatalogIdentityAllocator, ConstraintMetadataError, ConstraintMetadataResult};
use crate::ast::{ColumnDef, ConstraintCatalogIdentity};

pub mod claims;
pub mod foreign_keys;
pub mod keys;
pub mod legacy;
mod validation;

use uqa_core::memory::{OwnedSet, ProductionControl};

/// `DefineIndex` and `index_constraint_create`: a key's enforcing index takes its OID, then the constraint takes its own.
pub fn materialize_key_identity(
    key: &mut crate::ast::TableKeyConstraint,
    allocate: &mut CatalogIdentityAllocator<'_>,
) -> ConstraintMetadataResult<bool> {
    if let Some(identity) = key.catalog_identity {
        if identity.is_valid() {
            return Ok(false);
        }
        return Err(ConstraintMetadataError::Invalid(
            "invalid key constraint catalog identity".into(),
        ));
    }
    // USING INDEX already bound the enforcing relation. A declaration without one reserves its index first.
    if let Some(index) = key.index_identity {
        if !index.is_valid() {
            return Err(ConstraintMetadataError::Invalid(
                "invalid enforcing index identity".into(),
            ));
        }
    } else {
        let index_object_id = allocate.allocate_object_id("index")?;
        key.index_identity = Some(ConstraintCatalogIdentity {
            object_id: index_object_id,
            oid: allocate
                .allocate_catalog_oid(super::CatalogOidClass::Relation, &index_object_id)?,
        });
    }
    let object_id = allocate.allocate_object_id("key constraint")?;
    key.catalog_identity = Some(ConstraintCatalogIdentity {
        object_id,
        oid: allocate.allocate_catalog_oid(super::CatalogOidClass::Constraint, &object_id)?,
    });
    if !key
        .catalog_identity
        .is_some_and(ConstraintCatalogIdentity::is_valid)
    {
        return Err(ConstraintMetadataError::Invalid(
            "invalid key constraint catalog identity".into(),
        ));
    }
    Ok(true)
}

pub(super) fn materialize_check_oid(
    object_id: Option<[u8; 16]>,
    oid: &mut Option<i64>,
    allocate: &mut CatalogIdentityAllocator<'_>,
) -> ConstraintMetadataResult<bool> {
    let object_id = object_id.ok_or_else(|| {
        ConstraintMetadataError::Invalid("CHECK has no catalog incarnation".into())
    })?;
    let changed = oid.is_none();
    let value = match *oid {
        Some(value) => value,
        None => allocate.allocate_catalog_oid(super::CatalogOidClass::Constraint, &object_id)?,
    };
    if !(ConstraintCatalogIdentity {
        object_id,
        oid: value,
    })
    .is_valid()
    {
        return Err(ConstraintMetadataError::Invalid(
            "invalid CHECK catalog identity".into(),
        ));
    }
    *oid = Some(value);
    Ok(changed)
}

/// `StoreAttrDefault`: a column's default or generation expression has its own `pg_attrdef` row, whose OID it keeps until the expression is replaced. A column without one has no row.
pub fn materialize_default_oid(
    column: &mut ColumnDef,
    allocate: &mut CatalogIdentityAllocator<'_>,
) -> ConstraintMetadataResult<bool> {
    let has_expression = column.default.is_some()
        || column.generated.is_some()
        || column
            .auto_increment
            .as_ref()
            .is_some_and(crate::ast::AutoIncrement::is_legacy);
    if !has_expression {
        return Ok(column.default_catalog_oid.take().is_some());
    }
    if column.default_catalog_oid.is_some() {
        return Ok(false);
    }
    let object_id = column.object_id.ok_or_else(|| {
        ConstraintMetadataError::Invalid("column default has no column incarnation".into())
    })?;
    column.default_catalog_oid =
        Some(allocate.allocate_catalog_oid(super::CatalogOidClass::AttributeDefault, &object_id)?);
    Ok(true)
}

/// `StoreRelNotNull`: a NOT NULL constraint takes its incarnation and `pg_constraint` OID when it is stored.
pub fn materialize_not_null_identity(
    column: &mut ColumnDef,
    allocate: &mut CatalogIdentityAllocator<'_>,
) -> ConstraintMetadataResult<bool> {
    if let Some(identity) = column.not_null_identity {
        validate(identity)?;
        return Ok(false);
    }
    let object_id = allocate.allocate_object_id("NOT NULL constraint")?;
    let identity = ConstraintCatalogIdentity {
        object_id,
        oid: allocate.allocate_catalog_oid(super::CatalogOidClass::Constraint, &object_id)?,
    };
    validate(identity)?;
    column.not_null_identity = Some(identity);
    Ok(true)
}

fn validate(identity: ConstraintCatalogIdentity) -> ConstraintMetadataResult<()> {
    if identity.is_valid() {
        Ok(())
    } else {
        Err(ConstraintMetadataError::Invalid(
            "invalid NOT NULL constraint catalog identity".into(),
        ))
    }
}

pub fn validate_not_null_identities(columns: &[ColumnDef]) -> ConstraintMetadataResult<()> {
    validate_not_null_identities_with_control(columns, &ProductionControl::uncontrolled())
}

/// Validate the same original identities while temporary claims retain the supplied allowance and both cancellation owners.
pub fn validate_not_null_identities_with_control(
    columns: &[ColumnDef],
    control: &ProductionControl<'_>,
) -> ConstraintMetadataResult<()> {
    crate::catalog::work::inline(validate_not_null_from(columns, control, &mut ()))
}

pub async fn validate_not_null_identities_from_input(
    columns: &[ColumnDef],
    control: &ProductionControl<'_>,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
) -> ConstraintMetadataResult<()> {
    validate_not_null_from(columns, control, input).await
}

pub(super) async fn validate_not_null_from(
    columns: &[ColumnDef],
    control: &ProductionControl<'_>,
    work: &mut impl crate::catalog::work::Work,
) -> ConstraintMetadataResult<()> {
    validation::check(control)?;
    let mut identities = OwnedSet::new();
    let mut oids = OwnedSet::new();
    for column in columns {
        validation::checkpoint(control, work).await?;
        match (column.not_null, column.not_null_identity) {
            (true, Some(identity)) => {
                validate(identity)?;
                if !validation::insert(&mut identities, identity.object_id, control)?
                    || !validation::insert(&mut oids, identity.oid, control)?
                {
                    return Err(ConstraintMetadataError::Invalid(
                        "duplicate NOT NULL constraint catalog identity".into(),
                    ));
                }
            }
            (true, None) => {
                return Err(ConstraintMetadataError::Invalid(
                    "NOT NULL constraint requires an initial catalog identity migration".into(),
                ))
            }
            (false, Some(_)) => {
                return Err(ConstraintMetadataError::Invalid(
                    "nullable column retains a NOT NULL constraint identity".into(),
                ))
            }
            (false, None) => {}
        }
    }
    validation::check(control)
}

/// Called only during the initial catalog transaction, before a legacy database becomes visible.
pub fn migrate_constraint_metadata(
    relation: &uqa_core::RelationIdentity,
    columns: &mut [ColumnDef],
    constraints: &mut crate::ast::TableConstraintSet,
    allocate: &mut CatalogIdentityAllocator<'_>,
) -> ConstraintMetadataResult<bool> {
    let missing: Vec<_> = columns
        .iter()
        .map(|column| column.not_null && column.not_null_identity.is_none())
        .collect();
    let changed = super::materialize_constraint_metadata(relation, columns, constraints, allocate)?;
    for (column, missing) in columns.iter_mut().zip(missing) {
        if missing {
            let name = column.not_null_name.as_deref().ok_or_else(|| {
                ConstraintMetadataError::Invalid("migrated NOT NULL constraint has no name".into())
            })?;
            let identity = column.not_null_identity.as_mut().ok_or_else(|| {
                ConstraintMetadataError::Invalid(
                    "migrated NOT NULL constraint has no identity".into(),
                )
            })?;
            identity.oid = crate::catalog::oids::stable_oid(
                "constraint",
                &format!("{}.{}.{name}", relation.schema, relation.name),
            );
        }
    }
    validate_not_null_identities(columns)?;
    Ok(changed)
}

#[cfg(test)]
mod tests;
