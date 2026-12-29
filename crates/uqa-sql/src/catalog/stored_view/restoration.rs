//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode and validate durable view definitions and migrated public metadata.
use super::StoredView;
use crate::{catalog::roles::guards::RoleCatalogGuards, plan::QueryPlan, RowSchema};
use std::collections::BTreeSet;
use uqa_core::RelationIdentity;

mod collations;
pub use collations::view_metadata_dependency_order;

use crate::binding::view_dependencies::read_stored_query;

pub(super) fn deserialize_query<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<QueryPlan, D::Error> {
    use serde::Deserialize;
    if !deserializer.is_human_readable() {
        return QueryPlan::deserialize(deserializer);
    }
    let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
    read_stored_query(raw.get()).map_err(serde::de::Error::custom)
}

pub enum RestoredView {
    Current(super::StoredViewDefinition),
    Legacy(QueryPlan),
}

impl<'de> serde::Deserialize<'de> for RestoredView {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
        if let Ok(current) = serde_json::from_str::<super::StoredViewDefinition>(raw.get()) {
            return Ok(Self::Current(current));
        }
        read_stored_query(raw.get())
            .map(Self::Legacy)
            .map_err(serde::de::Error::custom)
    }
}

pub fn validate_restored_view_object_ids(
    views: &impl crate::catalog::named_definitions::NamedDefinitionView<StoredView, RelationIdentity>,
) -> Result<(), String> {
    let mut object_ids = BTreeSet::new();
    let mut oids = BTreeSet::new();
    for (relation, view) in views.iter() {
        if !object_ids.insert(view.object_id) {
            return Err(format!(
                "view `{}` has a duplicate object identity",
                relation.qualified_name()
            ));
        }
        if let Some(recorded) = view.catalog_oids {
            if !recorded.is_valid_for(
                crate::catalog::relation_oids::RelationOidKind::View,
                &view.object_id,
            ) || !recorded.claimed().all(|oid| oids.insert(oid))
            {
                return Err(format!(
                    "view `{}` records invalid catalog OIDs",
                    relation.qualified_name()
                ));
            }
        }
    }
    Ok(())
}

pub fn validate_restored_view_security(
    roles: &dyn RoleCatalogGuards,
    view_name: &str,
    view: &StoredView,
) -> Result<(), String> {
    view.security
        .validate(view.output_columns.as_deref(), &roles.role_definitions())
        .map_err(|error| format!("view `{view_name}` has invalid privilege metadata: {error}"))?;
    Ok(())
}
pub fn validate_migrated_view_security(
    roles: &dyn RoleCatalogGuards,
    views: &impl crate::catalog::named_definitions::NamedDefinitionView<StoredView, RelationIdentity>,
) -> Result<(), String> {
    for (relation, view) in views.iter() {
        let output_columns = view.output_columns.as_deref().ok_or_else(|| {
            format!(
                "view `{}` has no public column metadata after catalog migration",
                relation.qualified_name()
            )
        })?;
        view.security
            .validate(Some(output_columns), &roles.role_definitions())
            .map_err(|error| {
                format!(
                    "view `{}` has invalid privilege metadata after migration: {error}",
                    relation.qualified_name()
                )
            })?;
    }
    Ok(())
}
pub fn restored_view_output_columns(schema: &RowSchema) -> Vec<String> {
    schema
        .columns()
        .iter()
        .enumerate()
        .map(|(position, column)| schema.public_name(position).unwrap_or(column).to_string())
        .collect()
}

#[cfg(test)]
mod tests;
