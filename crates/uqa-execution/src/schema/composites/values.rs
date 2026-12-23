//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored values follow a composite type's attribute changes: every table column and materialized view column whose declared type holds values of the type is rewritten.

use crate::mutation::constraints::context::MutationRead;
use crate::schema::publication::SchemaRowPublication;
use crate::schema::view_dependencies::ViewDependencyContext;
use uqa_sql::ast::ColumnDef;
use uqa_sql::expr::composites::{
    apply_attribute_change, type_contains_composite, AttributeChange, CompositeTypeCatalog,
};
use uqa_sql::SQLError;

/// The tables of the catalog with their declared columns.
pub trait CompositeValueTables {
    fn composite_value_tables(&self) -> Result<Vec<(String, Vec<ColumnDef>)>, SQLError>;
}

pub struct CompositeValueContext<'a> {
    pub memory: &'a dyn crate::query::runtime::QueryMemorySettings,
    pub cancellation: &'a uqa_core::CancellationToken,
    pub tables: &'a dyn CompositeValueTables,
    pub reads: &'a dyn MutationRead,
    pub writes: &'a dyn SchemaRowPublication,
    pub views: ViewDependencyContext<'a>,
    /// The attributes of every composite type before the change.
    pub types: &'a dyn CompositeTypeCatalog,
    pub catalogs: super::catalog_values::CompositeCatalogValueContext<'a>,
}

/// Rewrite the stored values of composite type `target` for `change`, in tables and materialized views.
pub fn rewrite_composite_values(
    context: &CompositeValueContext<'_>,
    target: u32,
    change: &AttributeChange,
) -> Result<std::collections::BTreeSet<String>, SQLError> {
    let memory = uqa_core::memory::MemoryBudget::new(context.memory.work_mem_bytes()?);
    let control = uqa_storage::read_control::StorageReadControl::new(&memory, context.cancellation);
    let mut rebuild = std::collections::BTreeSet::new();
    for (table, columns) in context.tables.composite_value_tables()? {
        let mut affected = Vec::new();
        for column in columns {
            if type_contains_composite(&column.ty, target, context.types)? {
                affected.push(column);
            }
        }
        if affected.is_empty() {
            continue;
        }
        rebuild.insert(table.clone());
        crate::schema::columns::rows::visit_document_ids(
            context.reads,
            &table,
            &control,
            &mut |doc_id| {
                let Some(mut document) = context.reads.raw_document(&table, doc_id)? else {
                    return Ok(());
                };
                let mut changed = false;
                for column in &affected {
                    let Some(value) = document.get_mut(&column.name) else {
                        continue;
                    };
                    if matches!(value, uqa_core::Value::Null) {
                        continue;
                    }
                    let original = std::mem::replace(value, uqa_core::Value::Null);
                    *value = apply_attribute_change(
                        original,
                        &column.ty,
                        target,
                        change,
                        context.types,
                    )?;
                    changed = true;
                }
                if changed {
                    context.writes.rewrite(&table, doc_id, document)?;
                }
                Ok(())
            },
        )?;
    }
    let snapshot = matches!(change, AttributeChange::Rename { .. })
        .then(|| context.catalogs.bindings.binding_snapshot())
        .transpose()?;
    let rename = match (change, snapshot.as_ref()) {
        (AttributeChange::Rename { from, to }, Some(snapshot)) => {
            let descriptor = uqa_sql::expr::composites::descriptor(Some(context.types), target)?;
            let (_, attribute) = descriptor
                .attribute(from)
                .ok_or_else(|| SQLError::Internal("renamed field descriptor disappeared".into()))?;
            Some(uqa_sql::binding::composite_rename::CompositeFieldRename {
                target,
                number: attribute.number,
                to,
                routines: context.catalogs.resolution,
                binding: snapshot.context(),
            })
        }
        _ => None,
    };
    let constants = uqa_sql::expr::composites::constants::CompositeConstantChange {
        target,
        change,
        catalog: context.types,
        types: context.catalogs.types,
        rename: rename.as_ref(),
    };
    rebuild.extend(super::catalog_values::rewrite(
        &context.catalogs,
        &constants,
    )?);
    crate::schema::view_dependencies::rewrite_materialized_composite_values(
        &context.views,
        target,
        change,
        context.types,
        &constants,
    )?;
    Ok(rebuild)
}

pub(crate) fn rebuild_indexes(
    context: &CompositeValueContext<'_>,
    tables: std::collections::BTreeSet<String>,
) -> Result<(), SQLError> {
    for table in tables {
        context
            .catalogs
            .index_publication
            .refresh_index_table(&table)
            .map_err(|error| {
                uqa_sql::catalog::errors::storage_error("rebuild composite index values", &error)
            })?;
    }
    Ok(())
}
