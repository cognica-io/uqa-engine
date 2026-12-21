//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Rebind affected index declarations after all column types have changed and before rewriting their rows.

use super::{references::PreparedIndexMetadata, registry::IndexRegistryContext};
use uqa_sql::catalog::access_methods::{stored_index_method, BTREE, HASH};
use uqa_sql::{
    ast::{ColumnType, CreateIndex},
    catalog::index::stored,
    schema::dependencies::registration::SchemaDependencyBindingContext,
    SQLError,
};

/// Keep the bound expression trees until all child tables have been rewritten.
/// Row validation must see the same definitions that were published privately.
pub(crate) struct ReboundIndex {
    declaration: CreateIndex,
    key_types: Vec<ColumnType>,
}

impl ReboundIndex {
    pub(crate) fn validate(
        &self,
        catalog: &dyn super::IndexBuildCatalog,
        rows: super::unique_build::UniqueBuildContext<'_>,
    ) -> Result<(), SQLError> {
        let name = self
            .declaration
            .name
            .as_deref()
            .ok_or_else(|| SQLError::Internal("stored index has no name".into()))?;
        super::validate_index_rows(
            catalog,
            rows,
            &self.declaration,
            name,
            &self.key_types,
            None,
        )
    }
}

/// The ALTER scheduler holds the table's definition lock and enclosing statement transaction. Read the current private schema, so a failure rolls back every type change in the statement; included values are not key attributes.
pub(crate) fn rebind(
    context: &IndexRegistryContext<'_>,
    bindings: &SchemaDependencyBindingContext<'_>,
    table: &str,
    changed_columns: &[&str],
) -> Result<Vec<ReboundIndex>, SQLError> {
    let mut rebuilt = Vec::new();
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let definitions = &catalog.snapshot().definitions;
    let mut updates = Vec::new();
    for row in catalog
        .catalog_indexes()
        .filter(|row| row.table_name == table)
    {
        let Some(&method) = stored_index_method(&row.index_type) else {
            continue;
        };
        if method != BTREE && method != HASH {
            continue;
        }
        let mut previous = stored::index_definition(row.definition_json.as_deref())?;
        let columns = uqa_sql::ast::IndexKey::read_stored_uncontrolled(&row.columns_json)?;
        if !changed_columns
            .iter()
            .any(|column| previous.references_column(&columns, column))
        {
            continue;
        }
        // PostgreSQL reconstructs the declaration against the old types. Omit exactly
        // those classes that pg_get_indexdef would leave implicit, even when written
        // explicitly. A nondefault class keeps its identity through renames and shadowing.
        for (order, ty) in previous.column_order.iter_mut().zip(&previous.key_types) {
            if let Some(id) = order.operator_class_oid {
                if definitions.index_support.is_default_key_class(
                    method,
                    ty,
                    id,
                    &definitions.casts,
                )? {
                    order.operator_class_oid = None;
                }
            }
        }
        let mut declaration = stored::declaration_from_parts(row, &mut previous, columns)?;
        let mut rebound = uqa_sql::schema::indexes::keys::prepare_index_definition(
            bindings.schema,
            bindings.bindings,
            &mut declaration,
        )?;
        rebound.catalog = previous.catalog;
        rebound.relationships = previous.relationships;
        rebound.clustered = previous.clustered;
        rebound.file_node = previous.file_node;
        rebound.state = previous.state;
        let mut updated = row.clone();
        updated.columns_json = serde_json::to_string(&declaration.columns)
            .map_err(|error| SQLError::Internal(error.to_string()))?;
        updated.definition_json = Some(
            serde_json::to_string(&rebound)
                .map_err(|error| SQLError::Internal(error.to_string()))?,
        );
        updates.push(updated);
        if super::build_compares_keys(&declaration, &rebound.key_types)? {
            rebuilt.push(ReboundIndex {
                declaration,
                key_types: rebound.key_types,
            });
        }
    }
    if !updates.is_empty() {
        PreparedIndexMetadata::from_updates(&definitions.catalog_indexes, updates)
            .and_then(|changes| changes.publish(context.publication))
            .map_err(|error| crate::storage_errors::storage_error("ALTER COLUMN TYPE", &error))?;
    }
    Ok(rebuilt)
}
