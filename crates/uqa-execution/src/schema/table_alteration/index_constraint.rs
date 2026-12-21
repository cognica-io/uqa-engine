//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lock the index in the target relation's namespace before planning key and NOT NULL changes.

use super::{ddl_storage_error, TableAlterContext};
use crate::{
    catalog::index::index_definition, row_locks::RelationLockMode,
    schema::indexes::binding::bind_index_for_build,
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ColumnDef, IndexKey, TableKeyConstraint},
    catalog::access_methods::{stored_index_method, BTREE},
    schema::{constraint_changes::constraint_error, keys::adoption::ExistingIndex},
    SQLError,
};

pub(super) fn bind<S: Clone + 'static>(
    context: &TableAlterContext<'_, S>,
    table: &str,
    columns: &[ColumnDef],
    constraint: &mut TableKeyConstraint,
    name: &str,
) -> Result<(), SQLError> {
    let target = RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
    let selected = RelationIdentity::new(&target.schema, name);
    let registry = &context.constraints.publication.indexes;
    let storage = |error| ddl_storage_error("ALTER TABLE ADD CONSTRAINT USING INDEX", error);
    let row = bind_index_for_build(
        registry.locks,
        RelationLockMode::AccessExclusive,
        RelationLockMode::AccessExclusive,
        || Ok(registry.publication.index_catalog().get(&selected).cloned()),
        |row| {
            let definition = index_definition(row).map_err(storage)?;
            if definition.relationships.owning_constraint.is_some() {
                return Err(constraint_error(
                    "55000",
                    format!(r#"index "{name}" is already associated with a constraint"#),
                ));
            }
            if row.table_name != table {
                return Err(constraint_error(
                    "55000",
                    format!(
                        r#"index "{name}" does not belong to table "{}""#,
                        target.name
                    ),
                ));
            }
            Ok(())
        },
    )?;
    let Some(row) = row else {
        if context
            .binding
            .names
            .relation_kind_at(&selected.qualified_name())
            .map_err(SQLError::Internal)?
            .is_some()
        {
            return Err(constraint_error(
                "42809",
                format!(r#""{name}" is not an index"#),
            ));
        }
        return Err(constraint_error(
            "42704",
            format!(r#"index "{name}" does not exist"#),
        ));
    };
    let definition = index_definition(&row).map_err(storage)?;
    let keys = IndexKey::read_stored_uncontrolled(&row.columns_json)
        .map_err(|error| SQLError::Internal(error.to_string()))?;
    let index = ExistingIndex {
        name,
        method: stored_index_method(&row.index_type)
            .copied()
            .ok_or_else(|| SQLError::Internal("invalid index method".into()))?,
        definition: &definition,
        keys: &keys,
    };
    let catalog = registry.identities.catalog.current_catalog_snapshot();
    let definitions = &catalog.snapshot().definitions;
    index.bind(constraint, columns, |ty| {
        definitions
            .index_support
            .default_key_class(BTREE, ty, &definitions.casts)
    })?;
    if registry
        .hierarchy
        .table_hierarchy(table)?
        .partition_spec
        .is_some()
    {
        return Err(constraint_error(
            "0A000",
            "ALTER TABLE / ADD CONSTRAINT USING INDEX is not supported on partitioned tables",
        ));
    }
    Ok(())
}
