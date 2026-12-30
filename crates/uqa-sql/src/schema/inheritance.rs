//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! CREATE TABLE inheritance and partition row-type preparation.

pub mod native;

use crate::catalog::resolution::RelationKind;
use crate::schema::table_creation::not_nulls::InheritedNotNull;
use crate::semantics::partition::{
    transform_partition_bound, validate_new_partition_bound, PartitionContext,
};
use crate::{
    ast::{ColumnDef, CreateTable, TableCheck, TableConstraintSet},
    catalog::{work::ReferenceWork, CatalogWork},
    SQLError,
};
/// Parent lookup and constraint declarations used while assembling a new row type.
pub trait InheritanceCatalog {
    fn resolve_parent(&self, name: &str) -> Result<String, SQLError>;
    fn declared_constraints(&self, table: &str) -> Result<TableConstraintSet, String>;
    fn check_definitions(&self, table: &str) -> Result<Vec<TableCheck>, String>;
    /// The key attributes of each unique index of `table` that no key constraint owns; a partition builds an index for each.
    fn unique_index_keys(
        &self,
        table: &str,
    ) -> Result<Vec<crate::schema::indexes::unique::InheritedUniqueIndex>, String>;
}
pub struct InheritanceContext<'a> {
    pub catalog: &'a dyn InheritanceCatalog,
    pub partitions: PartitionContext<'a>,
    pub roles: &'a dyn crate::expr::EngineHook,
}

/// The parent relation that `INHERITS` names: `table_openrv` refuses indexes and composite types, and `MergeAttributes` accepts only tables. Foreign tables are not inheritance parents here.
pub fn inheritance_parent_target(
    catalog: &dyn crate::catalog::resolution::RelationKindCatalog,
    resolution: crate::catalog::resolution::RelationResolution,
    requested: &str,
) -> Result<String, SQLError> {
    use crate::catalog::resolution::RelationResolution;
    match resolution {
        RelationResolution::Found(canonical, RelationKind::Table) => Ok(canonical),
        RelationResolution::Found(
            canonical,
            kind @ (RelationKind::Index | RelationKind::CompositeType),
        ) => Err(crate::catalog::analysis::UnopenableRelation::from_bound(
            catalog, &canonical, kind,
        )?
        .error()),
        RelationResolution::Found(
            canonical,
            RelationKind::View | RelationKind::MaterializedView | RelationKind::Sequence,
        ) => Err(SQLError::Routine {
            sqlstate: "42809".into(),
            message: format!(
                "inherited relation \"{}\" is not a table or foreign table",
                local_relation_name(&canonical)
            ),
        }),
        RelationResolution::MissingSchema(schema) => Err(SQLError::Routine {
            sqlstate: "3F000".into(),
            message: format!("schema \"{schema}\" does not exist"),
        }),
        RelationResolution::Found(_, _) | RelationResolution::MissingRelation => {
            Err(SQLError::UnknownTable(requested.to_string()))
        }
    }
}

fn local_relation_name(canonical: &str) -> String {
    uqa_core::RelationIdentity::from_legacy_name(canonical)
        .map_or_else(|_| canonical.to_string(), |relation| relation.name)
}

async fn find_column<'a, W: CatalogWork + Send>(
    columns: &'a [ColumnDef],
    name: &str,
    input: &mut ReferenceWork<'_, '_, W>,
) -> Result<Option<&'a ColumnDef>, SQLError> {
    use crate::ast::ColumnTypeInputWork;
    for column in columns {
        input.checkpoint().await?;
        if input.same_text(name, &column.name, input.control).await? {
            return Ok(Some(column));
        }
    }
    Ok(None)
}

/// Resolve the parent identities in declaration order. `DefineRelation` does this before it selects the tablespace and merges inherited columns.
pub fn resolve_create_table_parents(
    context: &InheritanceContext<'_>,
    table: &CreateTable,
) -> Result<Vec<String>, SQLError> {
    if table.hierarchy.is_partition() && table.hierarchy.parents.len() != 1 {
        return Err(SQLError::Internal(if table.hierarchy.parents.is_empty() {
            "partition bound has no parent relation".into()
        } else {
            "a partition must have exactly one parent".into()
        }));
    }
    let mut parents = Vec::with_capacity(table.hierarchy.parents.len());
    for requested in &table.hierarchy.parents {
        let parent = context.catalog.resolve_parent(requested)?;
        if parents.contains(&parent) {
            return Err(SQLError::Routine {
                sqlstate: "42P07".into(),
                message: format!(
                    "relation \"{}\" would be inherited from more than once",
                    local_relation_name(&parent)
                ),
            });
        }
        parents.push(parent);
    }
    Ok(parents)
}

/// Merge the columns and constraints a relation inherits from the parents in its declaration.
pub fn merge_create_table_hierarchy(
    context: &InheritanceContext<'_>,
    table: &mut CreateTable,
    notices: &mut Vec<crate::SQLNotice>,
) -> Result<MergedParents, SQLError> {
    let parents = resolve_create_table_parents(context, table)?;
    merge_bound_table_hierarchy(context, table, parents, notices)
}

#[expect(
    clippy::too_many_lines,
    reason = "preserves DDL dependency and action order"
)]
pub(super) fn merge_bound_table_hierarchy(
    context: &InheritanceContext<'_>,
    table: &mut CreateTable,
    canonical_parents: Vec<String>,
    notices: &mut Vec<crate::SQLNotice>,
) -> Result<MergedParents, SQLError> {
    table.hierarchy.local_columns = table
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect();
    if canonical_parents.is_empty() {
        if let Some(column) = table.untyped_columns.first() {
            return Err(SQLError::Internal(format!("column `{column}` has no type")));
        }
        column_merge::check_column_count(table.columns.len())?;
        column_merge::reject_repeated_columns(&table.columns)?;
        return Ok(MergedParents::default());
    }
    let is_partition = table.hierarchy.partition_bound.is_some();
    column_merge::check_column_count(table.columns.len())?;
    column_merge::reject_repeated_columns(&table.columns)?;
    let mut inherited = column_merge::InheritedColumns::default();
    let mut inherited_not_nulls = Vec::new();
    let mut inherited_checks = Vec::new();
    let mut inherited_foreign_keys = Vec::new();
    let mut inherited_keys = Vec::new();
    let mut parent_access_method = None;
    for parent in &canonical_parents {
        let parent_name = local_relation_name(parent);
        let parent_hierarchy = context
            .partitions
            .catalog
            .try_table_hierarchy(parent)
            .map_err(|error| SQLError::Internal(format!("read parent hierarchy: {error}")))?;
        if is_partition {
            parent_access_method = parent_hierarchy.partition_access_method;
        }
        // A partition's parent that is not partitioned is reported with its bound.
        if !is_partition {
            if parent_hierarchy.partition_spec.is_some() {
                return Err(SQLError::Routine {
                    sqlstate: "42809".into(),
                    message: format!("cannot inherit from partitioned table \"{parent_name}\""),
                });
            }
            if parent_hierarchy.is_partition() {
                return Err(SQLError::Routine {
                    sqlstate: "42809".into(),
                    message: format!("cannot inherit from partition \"{parent_name}\""),
                });
            }
        }
        let constraints = context
            .catalog
            .declared_constraints(parent)
            .map_err(|error| SQLError::Internal(format!("read inherited constraints: {error}")))?;
        check_parent_persistence(
            &parent_name,
            constraints.persistence,
            table.persistence,
            is_partition,
        )?;
        let mut columns = context
            .partitions
            .catalog
            .try_describe_table(parent)
            .map_err(|error| SQLError::Internal(format!("read inherited row type: {error}")))?
            .ok_or_else(|| SQLError::UnknownTable(parent.clone()))?;
        for column in &mut columns {
            column.attribute_number = None;
            // A new child starts from the parent type OID without its declaration bounds.
            column.array_dimensions = 0;
            column.not_null_identity = None;
            // The child stores its own copy of an inherited default.
            column.default_catalog_oid = None;
            if let Some(reference) = column.references.take() {
                if is_partition {
                    let key = super::foreign_keys::column_foreign_key(column, &reference);
                    inherited_foreign_keys.push(key.into_partition_copy());
                }
            }
            if column.not_null_no_inherit {
                column.not_null = false;
                column.not_null_explicit = false;
                column.not_null_name = None;
                column.not_null_no_inherit = false;
                column.not_null_validated = true;
            }
            column.not_null_is_local = !column.not_null;
            // CHECKs inherit as named constraints independently of the merged column's origin.
            column.check = None;
            column.check_name = None;
            column.check_object_id = None;
            column.check_catalog_oid = None;
            column.check_is_local = true;
            column.check_enforced = true;
            column.check_validated = true;
            column.check_no_inherit = false;
        }
        if !is_partition {
            // PostgreSQL inherits the NOT NULL property of an identity column, but not its identity generation attribute or owned sequence. SERIAL is different: its nextval default is ordinary inherited metadata and therefore keeps pointing at the parent's sequence. Key constraints, like foreign keys, are not inherited: only their columns' NOT NULL constraints are.
            for column in &mut columns {
                column.primary_key = false;
                column.unique = false;
                if column
                    .auto_increment
                    .as_ref()
                    .is_some_and(crate::ast::AutoIncrement::is_identity)
                {
                    column.auto_increment = None;
                }
            }
        }
        for column in &columns {
            if column.not_null {
                InheritedNotNull::record(
                    &mut inherited_not_nulls,
                    &column.name,
                    column.not_null_name.as_deref(),
                );
            }
        }
        for column in columns {
            inherited.merge_parent_column(column, notices)?;
        }
        // The relation cache holds a parent's CHECK constraints in name order, and `MergeAttributes` takes them in that order.
        let mut parent_checks = context
            .catalog
            .check_definitions(parent)
            .map_err(|error| SQLError::Internal(format!("read inherited CHECKs: {error}")))?
            .into_iter()
            .filter(|check| !check.no_inherit)
            .collect::<Vec<_>>();
        parent_checks.sort_by(|left, right| left.name.cmp(&right.name));
        for mut check in parent_checks {
            super::check_inheritance::bind_parent_check_columns(parent, &mut check)?;
            check.is_local = false;
            check.object_id = None;
            check.catalog_oid = None;
            check.validated = check.enforced;
            super::check_inheritance::merge_inherited_check(
                &mut inherited_checks,
                check,
                &inherited.columns,
            )?;
        }
        if is_partition {
            inherited_foreign_keys.extend(
                constraints
                    .foreign_keys
                    .into_iter()
                    .map(|key| key.into_partition_copy()),
            );
            inherited_keys.extend(
                constraints
                    .key_constraints
                    .iter()
                    .map(|key| key.for_partition()),
            );
        }
    }
    for (position, column) in std::mem::take(&mut table.columns).into_iter().enumerate() {
        if is_partition {
            inherited.merge_partition_option(column)?;
        } else {
            inherited.merge_declared_column(position, column, notices)?;
        }
    }
    table.untyped_columns.clear();
    column_merge::check_column_count(inherited.columns.len())?;
    inherited.reject_conflicting_defaults()?;
    let expressions = inherited.inherited_expressions();
    table.columns = inherited.columns;
    inherited_checks.append(&mut table.checks);
    table.checks = inherited_checks;
    if is_partition {
        inherited_foreign_keys.append(&mut table.foreign_keys);
        inherited_keys.append(&mut table.key_constraints);
        table.foreign_keys = inherited_foreign_keys;
        table.key_constraints = inherited_keys;
    }
    table.hierarchy.parents = canonical_parents;
    Ok(MergedParents {
        expressions,
        not_nulls: inherited_not_nulls,
        parent_access_method,
    })
}

/// What `MergeAttributes` hands the steps that follow it: the columns whose default or generation expression a parent gives, and the NOT NULL constraints the parents give.
#[derive(Debug, Default)]
pub struct MergedParents {
    pub expressions: Vec<String>,
    pub not_nulls: Vec<InheritedNotNull>,
    pub parent_access_method: Option<u32>,
}

/// `MergeAttributes` keeps a temporary relation out of a permanent hierarchy: a temporary partition of a permanent table, and a permanent child or partition of a temporary one.
fn check_parent_persistence(
    parent: &str,
    parent_persistence: crate::ast::RelationPersistence,
    persistence: crate::ast::RelationPersistence,
    is_partition: bool,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(check_parent_persistence_with_work(
        parent,
        parent_persistence,
        persistence,
        is_partition,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
}

async fn check_parent_persistence_with_work(
    parent: &str,
    parent_persistence: crate::ast::RelationPersistence,
    persistence: crate::ast::RelationPersistence,
    is_partition: bool,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut (impl crate::catalog::CatalogWork + Send),
) -> Result<(), SQLError> {
    use crate::ast::RelationPersistence::Temporary;
    let prefix = if is_partition && parent_persistence != Temporary && persistence == Temporary {
        "cannot create a temporary relation as partition of permanent relation "
    } else if persistence != Temporary && parent_persistence == Temporary {
        if is_partition {
            "cannot create a permanent relation as partition of temporary relation "
        } else {
            "cannot inherit from temporary relation "
        }
    } else {
        return Ok(());
    };
    let message =
        crate::catalog::work::text_parts(work, &[prefix, "\"", parent, "\""], control).await?;
    Err(SQLError::admit_routine_message("42809", message, control)?)
}

/// The bound of a new partition and the partition key of a new partitioned table, in `DefineRelation` order: `transformPartitionBound` and `check_new_partition_bound` before `ComputePartitionAttrs`.
pub fn bind_create_table_partitioning(
    context: &InheritanceContext<'_>,
    bindings: &dyn crate::semantics::conflict::InferenceBindingScope,
    table: &mut CreateTable,
) -> Result<(), SQLError> {
    if let (Some(parent), Some(bound)) = (
        table.hierarchy.parents.first(),
        table.hierarchy.partition_bound.as_ref(),
    ) {
        // `DefineRelation` requires a partitioned parent once it stores the defaults.
        let partitioned = context
            .partitions
            .catalog
            .try_table_hierarchy(parent)
            .map_err(|error| SQLError::Internal(format!("read parent hierarchy: {error}")))?
            .partition_spec
            .is_some();
        if !partitioned {
            return Err(SQLError::Routine {
                sqlstate: "42P17".into(),
                message: format!("\"{}\" is not partitioned", local_relation_name(parent)),
            });
        }
        // The stored bound holds the values coerced to the parent's key types, as PostgreSQL stores Const nodes.
        let bound = transform_partition_bound(&context.partitions, bindings, parent, bound)?;
        validate_new_partition_bound(&context.partitions, parent, &table.name, &bound)?;
        table.hierarchy.partition_bound = Some(bound);
    }
    validate_partition_keys(context, bindings, table)
}

pub fn merge_same_column(
    inherited: &mut crate::ast::ColumnDef,
    declared: crate::ast::ColumnDef,
) -> Result<(), SQLError> {
    if inherited.ty != declared.ty {
        return Err(SQLError::Routine {
            sqlstate: "42804".into(),
            message: format!(
                "inherited column \"{}\" has a type conflict",
                inherited.name
            ),
        });
    }
    if inherited.generated.is_some() != declared.generated.is_some() {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: format!(
                "inherited column \"{}\" has a generation conflict",
                inherited.name
            ),
        });
    }
    // Recursive ADD merges into the child's existing column. It cannot adopt the parent's identity or attribute number.
    inherited.object_id = declared.object_id;
    inherited.attribute_number = declared.attribute_number;
    let not_null_is_local = (inherited.not_null && inherited.not_null_is_local)
        || (declared.not_null && declared.not_null_is_local);
    if declared.not_null && (!inherited.not_null || declared.not_null_is_local) {
        inherited.not_null_name.clone_from(&declared.not_null_name);
        inherited.not_null_identity = declared.not_null_identity;
        inherited.not_null_validated = declared.not_null_validated;
        inherited.not_null_no_inherit = declared.not_null_no_inherit;
    }
    inherited.not_null |= declared.not_null;
    inherited.not_null_is_local = !inherited.not_null || not_null_is_local;
    inherited.not_null_explicit |= declared.not_null_explicit;
    inherited.primary_key |= declared.primary_key;
    inherited.unique |= declared.unique;
    if declared.auto_increment.is_some() {
        inherited.auto_increment = declared.auto_increment;
    }
    if declared.default.is_some() {
        inherited.default = declared.default;
    }
    if declared.generated.is_some() {
        inherited.generated = declared.generated;
    }
    if declared.check.is_some() {
        inherited.check = declared.check;
        inherited.check_name = declared.check_name;
        inherited.check_enforced = declared.check_enforced;
        inherited.check_validated = declared.check_validated;
        inherited.check_no_inherit = declared.check_no_inherit;
        inherited.check_is_local = declared.check_is_local;
        inherited.check_object_id = declared.check_object_id;
    }
    if declared.references.is_some() {
        inherited.references = declared.references;
    }
    Ok(())
}

mod column_merge;
mod partition_keys;
use partition_keys::validate_partition_keys;
pub(crate) use partition_keys::{validate_stored_key_references, PARTITION_MAX_KEYS};

pub mod alter;

pub mod detachment;
pub mod foreign_keys;
pub mod origins;
pub mod restoration;
