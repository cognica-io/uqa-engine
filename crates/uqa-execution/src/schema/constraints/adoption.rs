//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply index adoption in execution order. An earlier action can rename the same index.

use super::{constraint_error, ddl_storage_error, ConstraintAlterContext};
use crate::{
    catalog::index::index_definition, row_locks::RelationLockMode, schema::indexes::registry,
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ConstraintCatalogIdentity, TableKeyConstraint},
    schema::{
        constraint_changes::names::duplicate_relation_name, keys::adoption::validate_primary_key,
    },
    SQLError, SQLNotice,
};

pub(super) fn prepare(
    context: &ConstraintAlterContext<'_>,
    table: &str,
    index: ConstraintCatalogIdentity,
    constraint: &TableKeyConstraint,
) -> Result<(), SQLError> {
    let names = context.publication.constraint_names();
    let storage = |error| ddl_storage_error("ALTER TABLE ADD CONSTRAINT USING INDEX", error);
    let row = registry::binding::index_identity(
        &context.publication.indexes,
        index.object_id,
        RelationLockMode::AccessExclusive,
    )
    .map_err(storage)?
    .ok_or_else(|| {
        constraint_error(
            "42704",
            format!("index with OID {} does not exist", index.oid),
        )
    })?;
    let name = constraint
        .name
        .as_deref()
        .ok_or_else(|| SQLError::Internal("bound constraint has no name".into()))?;
    if row.relation.name != name {
        context.notices.push(SQLNotice::notice(format!(
            r#"ALTER TABLE / ADD CONSTRAINT USING INDEX will rename index "{}" to "{name}""#,
            row.relation.name
        )));
        let destination = RelationIdentity::new(&row.relation.schema, name);
        if !context
            .names
            .relation_name_available(&destination.qualified_name())?
        {
            return Err(constraint_error(
                "42P07",
                format!(r#"relation "{name}" already exists"#),
            ));
        }
    }
    validate_primary_key(constraint)?;
    let target = RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    let owner = names
        .catalog
        .constraint_table(&target)
        .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
    if index_definition(&row)
        .map_err(storage)?
        .relationships
        .owning_constraint
        .is_some()
        || names.in_use(owner.object_id, name)?
    {
        return Err(duplicate_relation_name(owner.relation_oid, name));
    }
    Ok(())
}
