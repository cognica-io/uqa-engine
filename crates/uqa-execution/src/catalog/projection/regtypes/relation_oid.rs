//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation OID resolution for SQL names and already-bound dependency identities.

use super::{parse_dash_or_oid, CatalogContext, SQLError};

/// `regclassin`: `-` and a string of digits are OIDs, and any other string is a relation name, possibly schema-qualified, that the search path resolves. A name `SplitIdentifierString` rejects is `42602`, and a relation the lookup does not find, whether its schema or the relation is missing, is `42P01` naming the parsed components as `NameListToString` joins them.
pub fn regclass_input_oid(context: &CatalogContext<'_>, name: &str) -> Result<i64, SQLError> {
    if let Some(oid) = parse_dash_or_oid(name)? {
        return Ok(oid);
    }
    super::input::relations::resolve(
        context,
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

/// `to_regclass`: `regclass_input_oid` with the errors `regclassin` reports through its error context, a malformed number or name and a relation it does not find, as no relation.
pub fn lookup_regclass_oid(
    context: &CatalogContext<'_>,
    name: &str,
) -> Result<Option<i64>, SQLError> {
    match regclass_input_oid(context, name) {
        Ok(oid) => Ok(Some(oid)),
        Err(SQLError::Routine { sqlstate, .. })
            if matches!(sqlstate.as_str(), "22P02" | "22003" | "42602" | "42P01") =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub fn resolve_bound_regclass_oid(
    context: &CatalogContext<'_>,
    name: &str,
) -> Result<Option<i64>, SQLError> {
    let mut resolution = context.session_execution_view().relation_name_resolution();
    resolution.set_lookup_mode(crate::catalog::RelationLookupMode::Bound);
    let catalog = context
        .catalog
        .bind_query_reads(context.catalog_read_view())?;
    super::resolved_relation_dependency_with_control(
        &catalog,
        &resolution,
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .map(|oid| oid.map(i64::from))
}
