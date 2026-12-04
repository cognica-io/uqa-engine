//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `ALTER ... SET SCHEMA` destinations after the owning relation and namespace are locked.

use super::RelationAlterNames;
use crate::{ast::RelationPersistence, SQLError};
use uqa_core::RelationIdentity;

pub fn declared_target(
    source: &RelationIdentity,
    schema: &str,
) -> Result<RelationIdentity, SQLError> {
    let (qualifier, schema) =
        RelationIdentity::parse_reference(schema).map_err(SQLError::Internal)?;
    if qualifier.is_some() {
        return Err(SQLError::Internal(
            "SET SCHEMA produced a qualified schema".into(),
        ));
    }
    Ok(RelationIdentity::new(schema, &source.name))
}

/// `CheckSetNamespace` precedes the unchanged-namespace shortcut and relation-name collision checks.
pub fn validate_target(
    catalog: &dyn RelationAlterNames,
    source: &RelationIdentity,
    target: &RelationIdentity,
    persistence: RelationPersistence,
    temporary_schema: &str,
) -> Result<bool, SQLError> {
    crate::schema::namespaces::check_set_namespace(
        &source.schema,
        &target.schema,
        persistence == RelationPersistence::Temporary,
        temporary_schema,
    )?;
    if source == target {
        return Ok(false);
    }
    ensure_name_available(catalog, target)?;
    Ok(true)
}

pub fn ensure_name_available(
    catalog: &dyn RelationAlterNames,
    target: &RelationIdentity,
) -> Result<(), SQLError> {
    if catalog
        .relation_kind_at(&target.qualified_name())
        .map_err(SQLError::Internal)?
        .is_some()
    {
        return Err(SQLError::Routine {
            sqlstate: "42P07".into(),
            message: format!(
                "relation \"{}\" already exists in schema \"{}\"",
                target.name, target.schema
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
