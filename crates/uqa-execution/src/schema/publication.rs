//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Schedule schema analysis, durable candidate persistence, and in-memory publication.
use uqa_core::RelationIdentity;
use uqa_sql::ast::{ColumnDef, TableConstraintSet};
use uqa_sql::schema::constraint_metadata::materialize_constraint_metadata_with_names;
use uqa_sql::schema::dependencies::{
    regclass,
    registration::{self, SchemaDependencyBindingContext},
};
use uqa_sql::type_resolution::FunctionTypeResolver;
use uqa_storage::{StorageBackendError, StorageBackendResult};

/// Re-encode the stored fields in place under a schema change. Preserve the complete heap header. The enclosing change publishes dependent index definitions and postings together.
pub trait SchemaRowPublication {
    fn rewrite(
        &self,
        table: &str,
        id: uqa_core::DocId,
        document: uqa_storage::document_store::Document,
    ) -> Result<(), uqa_sql::SQLError>;
}

/// A retained table generation with only the metadata and writes needed for schema publication.
pub trait TableSchemaState {
    fn object_id(&self) -> [u8; 16];
    fn columns(&self) -> Vec<ColumnDef>;
    fn write_columns(&self) -> Box<dyn columns::ColumnSchemaWrite + '_>;
    fn persist_columns(&self, columns: &[ColumnDef]) -> StorageBackendResult<()>;
    fn constraint_header(&self) -> TableConstraintSet;
    fn publish_constraints(
        &self,
        columns: Vec<ColumnDef>,
        constraints: TableConstraintSet,
    ) -> StorageBackendResult<()>;

    fn key_constraints(&self) -> Vec<uqa_sql::ast::TableKeyConstraint>;
    fn hierarchy(&self) -> uqa_sql::ast::TableHierarchy;
    fn publish_storage_options(
        &self,
        options: uqa_sql::schema::relation_options::TableOptions,
    ) -> StorageBackendResult<()>;
    fn publish_row_security(
        &self,
        security: uqa_sql::catalog::row_security::TableRowSecurity,
    ) -> StorageBackendResult<()>;
    fn publish_hierarchy(
        &self,
        hierarchy: uqa_sql::ast::TableHierarchy,
    ) -> StorageBackendResult<()>;
    fn constraints(&self) -> TableConstraintSet;
    fn dependency_constraints(&self) -> TableConstraintSet;
    fn publish_expressions(
        &self,
        columns: &[ColumnDef],
        checks: &[uqa_sql::ast::TableCheck],
    ) -> StorageBackendResult<()>;

    fn columns_declared(&self) -> bool;
    fn mark_statistics_dirty(&self) -> StorageBackendResult<()>;
    /// Refresh derived constraint rows after a parent changes without replacing this relation definition.
    fn queue_constraint_publication(&self) -> StorageBackendResult<()>;
    fn persist_candidate(
        &self,
        columns: &[ColumnDef],
        constraints: &TableConstraintSet,
    ) -> StorageBackendResult<()>;
    fn persist_declaration(
        &self,
        columns: &[ColumnDef],
        constraints: &TableConstraintSet,
    ) -> StorageBackendResult<()>;
    /// Persist renamed, already-bound expression fields without declaring a new table definition.
    fn persist_expression_names(
        &self,
        columns: &[ColumnDef],
        constraints: &TableConstraintSet,
    ) -> StorageBackendResult<()>;
    /// Publish declared columns and CHECK, foreign-key, and key constraints; hierarchy and lifecycle state are published separately.
    fn publish_columns(
        &self,
        columns_declared: bool,
        columns: Vec<ColumnDef>,
        constraints: TableConstraintSet,
    ) -> StorageBackendResult<()>;
    fn persist_next_id(&self) -> StorageBackendResult<()>;
    fn refresh_value_indexes(&self) -> StorageBackendResult<()>;
}

pub trait TableSchemaCatalog {
    fn resolve_table_name(&self, name: &str) -> StorageBackendResult<Option<String>>;
    fn table_state(
        &self,
        canonical: &str,
    ) -> StorageBackendResult<Option<Box<dyn TableSchemaState + '_>>>;
}

pub struct SchemaPublicationContext<'a> {
    pub catalog: &'a dyn TableSchemaCatalog,
    pub changes: &'a dyn dependencies::CatalogPublicationChanges,
    pub types: &'a dyn FunctionTypeResolver,
    pub bindings: SchemaDependencyBindingContext<'a>,
    pub identities: crate::catalog::identity::CatalogIdentityReservationContext<'a>,
    pub indexes: super::indexes::registry::IndexRegistryContext<'a>,
    /// The partition trees that the constraints a foreign key derives on referenced partitions follow.
    pub partitions: uqa_sql::semantics::partition::PartitionContext<'a>,
    pub referencing: &'a dyn referenced_partitions::ReferencingTableAccess,
}

/// Make a new relation's row type visible inside its creation transaction before its own defaults and constraints are analyzed.
pub fn declare_row_columns(
    context: &SchemaPublicationContext<'_>,
    name: &str,
    columns: Vec<ColumnDef>,
) -> StorageBackendResult<()> {
    let table = context
        .catalog
        .table_state(name)?
        .ok_or_else(|| table_not_found(name))?;
    let mut constraints = table.constraint_header();
    constraints.columns_declared = Some(true);
    table.persist_declaration(&columns, &constraints)?;
    table.publish_columns(true, columns, constraints)?;
    context.changes.table_catalog_changed();
    Ok(())
}

impl<'a> SchemaPublicationContext<'a> {
    pub fn constraint_names(&self) -> super::constraints::names::ConstraintNameContext<'a> {
        super::constraints::names::ConstraintNameContext {
            catalog: self.indexes.constraint_catalog,
            locks: self.identities.locks,
        }
    }
    pub fn identity_allocator(
        &self,
    ) -> crate::catalog::identity::ReservedCatalogIdentityAllocator<'a> {
        self.identities
            .allocator(crate::catalog::identity::allocate_catalog_object_id)
    }
}

/// The relation's inherited catalog fields changed while its declared schema stayed the same.
pub fn queue_constraint_publication(
    context: &SchemaPublicationContext<'_>,
    table: &str,
) -> StorageBackendResult<()> {
    let table = resolve_table_name(context.catalog, table)?;
    context
        .catalog
        .table_state(&table)?
        .ok_or_else(|| table_not_found(&table))?
        .queue_constraint_publication()
}

fn resolve_table_name(
    catalog: &dyn TableSchemaCatalog,
    name: &str,
) -> StorageBackendResult<String> {
    catalog
        .resolve_table_name(name)?
        .ok_or_else(|| table_not_found(name))
}
fn table_not_found(name: &str) -> StorageBackendError {
    StorageBackendError::Other(format!("table `{name}` does not exist"))
}

/// Persist the complete definition and publish just the altered metadata under the relation lock. Metadata changes leave row data, indexes and modification counts intact.
pub(super) fn publish_table_metadata(
    context: &SchemaPublicationContext<'_>,
    relation: &RelationIdentity,
    state: &dyn TableSchemaState,
    declaration: TableConstraintSet,
    install: impl FnOnce(TableConstraintSet) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    state.persist_candidate(&state.columns(), &declaration)?;
    install(declaration)?;
    context.changes.prepared_relation_changed(relation);
    context.changes.table_catalog_changed();
    Ok(())
}

/// Catalog address reservation may replace the cached table generation while refreshing after a wait. Publish into the current generation only if it still represents the retained relation.
pub(super) fn current_table_state<'a>(
    catalog: &'a dyn TableSchemaCatalog,
    name: &str,
    retained: &dyn TableSchemaState,
) -> StorageBackendResult<Box<dyn TableSchemaState + 'a>> {
    let current = catalog
        .table_state(name)?
        .ok_or_else(|| table_not_found(name))?;
    if current.object_id() != retained.object_id() {
        return Err(StorageBackendError::backend(
            "schema publication",
            uqa_sql::SQLError::Routine {
                sqlstate: "40001".into(),
                message: format!(
                    "relation `{name}` was replaced during catalog identity reservation"
                ),
            },
        ));
    }
    Ok(current)
}
fn materialize_metadata(
    context: &SchemaPublicationContext<'_>,
    name: &str,
    columns: &mut [ColumnDef],
    constraints: &mut TableConstraintSet,
) -> StorageBackendResult<bool> {
    let previous = context
        .catalog
        .table_state(name)?
        .ok_or_else(|| table_not_found(name))?
        .columns();
    uqa_sql::catalog::relation_attributes::retain_numbers(&previous, columns);
    let relation = RelationIdentity::from_legacy_name(name).map_err(StorageBackendError::Other)?;
    let mut allocate = context.identity_allocator();
    let names = context.constraint_names().name_scope(&relation);
    let changed = materialize_constraint_metadata_with_names(
        &relation,
        columns,
        constraints,
        &mut allocate,
        &names,
    )
    .map_err(|error| StorageBackendError::backend("constraint identity", error))?;
    Ok(referenced_partitions::reconcile_derived_constraints(
        context,
        columns,
        constraints,
        &names.schema,
        &mut allocate,
    )? || changed)
}

pub fn register_column(
    context: &SchemaPublicationContext<'_>,
    table: &str,
    mut column: ColumnDef,
    check_columns: Option<&[ColumnDef]>,
    key_constraints: &[uqa_sql::ast::TableKeyConstraint],
) -> StorageBackendResult<()> {
    column.ty = uqa_sql::type_resolution::resolve_declared_column_type(context.types, &column.ty)
        .map_err(|error| StorageBackendError::Other(error.to_string()))?;
    let legacy_auto_increment = column
        .auto_increment
        .as_ref()
        .is_some_and(uqa_sql::ast::AutoIncrement::is_legacy);
    let table_name = resolve_table_name(context.catalog, table)?;
    let state = context
        .catalog
        .table_state(&table_name)?
        .ok_or_else(|| table_not_found(&table_name))?;
    if let Some(default) = &mut column.default {
        regclass::bind_sequence_references_in_expr(context.bindings.references, default)
            .map_err(StorageBackendError::Other)?;
    }
    if let Some(generated) = &mut column.generated {
        regclass::bind_sequence_references_in_expr(
            context.bindings.references,
            &mut generated.expression,
        )
        .map_err(StorageBackendError::Other)?;
    }
    if let Some(reference) = &mut column.references {
        reference.table = resolve_table_name(context.catalog, &reference.table)?;
    }
    let new_name = column.name.clone();
    let mut columns = state.columns();
    uqa_sql::schema::columns::append_registered_column(&table_name, &mut columns, column)
        .map_err(StorageBackendError::Other)?;
    if let Some(check_columns) = check_columns {
        registration::bind_table_schema_routine_identities_with_check_columns(
            &context.bindings,
            &table_name,
            &mut columns,
            &mut [],
            check_columns,
        )
        .map_err(StorageBackendError::Other)?;
    } else {
        registration::bind_table_schema_routine_identities(
            &context.bindings,
            &table_name,
            &mut columns,
            &mut [],
        )
        .map_err(StorageBackendError::Other)?;
    }
    let mut constraints = state.constraints();
    let inherited = constraints
        .hierarchy
        .parents
        .iter()
        .try_fold(false, |found, parent| {
            Ok::<_, StorageBackendError>(
                found
                    || context.catalog.table_state(parent)?.is_some_and(|state| {
                        state.columns().iter().any(|column| column.name == new_name)
                    }),
            )
        })?;
    uqa_sql::schema::columns::publication::register_local_column(
        &mut constraints.hierarchy,
        &new_name,
        inherited,
    );
    constraints
        .key_constraints
        .extend_from_slice(key_constraints);
    uqa_sql::schema::constraint_metadata::materialize_column_key_constraints(
        &columns,
        &mut constraints,
    );
    context
        .indexes
        .name_constraint_indexes(&table_name, &mut constraints.key_constraints)?;
    constraints.columns_declared = Some(true);
    materialize_metadata(context, &table_name, &mut columns, &mut constraints)?;
    let indexes = super::indexes::registry::prepare_constraint_indexes(
        &context.indexes,
        &table_name,
        state.object_id(),
        &mut columns,
        &mut constraints,
    )?;
    let state = current_table_state(context.catalog, &table_name, state.as_ref())?;
    state.mark_statistics_dirty()?;
    state.persist_candidate(&columns, &constraints)?;
    let hierarchy = std::mem::take(&mut constraints.hierarchy);
    state.publish_columns(true, columns, constraints)?;
    state.publish_hierarchy(hierarchy)?;
    indexes.publish(&context.indexes)?;
    if legacy_auto_increment {
        state.persist_next_id()?;
    }
    state.refresh_value_indexes()?;
    Ok(())
}

pub fn replace_constraint_state(
    context: &SchemaPublicationContext<'_>,
    table: &str,
    mut columns: Vec<ColumnDef>,
    mut constraints: TableConstraintSet,
) -> StorageBackendResult<()> {
    let table_name = resolve_table_name(context.catalog, table)?;
    let state = context
        .catalog
        .table_state(&table_name)?
        .ok_or_else(|| table_not_found(&table_name))?;
    constraints.dropped_attributes = state.constraint_header().dropped_attributes;
    if constraints.row_type_array_name.is_none() {
        constraints.row_type_array_name = state.constraint_header().row_type_array_name;
    }
    constraints.columns_declared = Some(
        constraints
            .columns_declared
            .unwrap_or(state.columns_declared())
            || !columns.is_empty(),
    );
    for column in &mut columns {
        if let Some(default) = &mut column.default {
            regclass::bind_sequence_references_in_expr(context.bindings.references, default)
                .map_err(StorageBackendError::Other)?;
        }
        if let Some(generated) = &mut column.generated {
            regclass::bind_sequence_references_in_expr(
                context.bindings.references,
                &mut generated.expression,
            )
            .map_err(StorageBackendError::Other)?;
        }
        if let Some(reference) = &mut column.references {
            reference.table = resolve_table_name(context.catalog, &reference.table)?;
        }
    }
    for foreign_key in &mut constraints.foreign_keys {
        foreign_key.ref_table = resolve_table_name(context.catalog, &foreign_key.ref_table)?;
    }
    registration::bind_table_schema_routine_identities(
        &context.bindings,
        &table_name,
        &mut columns,
        &mut constraints.checks,
    )
    .map_err(StorageBackendError::Other)?;
    materialize_metadata(context, &table_name, &mut columns, &mut constraints)?;
    let indexes = super::indexes::registry::prepare_constraint_indexes(
        &context.indexes,
        &table_name,
        state.object_id(),
        &mut columns,
        &mut constraints,
    )?;
    let state = current_table_state(context.catalog, &table_name, state.as_ref())?;
    state.persist_candidate(&columns, &constraints)?;
    let hierarchy = std::mem::take(&mut constraints.hierarchy);
    state.publish_columns(
        constraints.columns_declared.unwrap_or(false) || !columns.is_empty(),
        columns,
        constraints,
    )?;
    state.publish_hierarchy(hierarchy)?;
    indexes.publish(&context.indexes)?;
    state.mark_statistics_dirty()?;
    state.refresh_value_indexes()?;
    Ok(())
}

/// Bind a schema write to the caller's storage transaction and its freshly constructed publication context.
pub type SchemaWrite<'a> =
    Box<dyn FnOnce(&SchemaPublicationContext<'_>) -> StorageBackendResult<()> + 'a>;
pub trait SchemaWriteTransaction {
    fn with_schema_write(&self, write: SchemaWrite<'_>) -> StorageBackendResult<()>;
}

pub mod hierarchy;

pub mod keys;

pub mod columns;

pub mod dependencies;

pub mod referenced_partitions;

pub mod removal;
