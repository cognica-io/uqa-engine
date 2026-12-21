//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate captured partition declarations without transforming or evaluating their bounds.

use crate::semantics::partition::key::KeyType;
use crate::{
    ast::{ColumnDef, PartitionSpec, PartitionStrategy, TableCheck, TableHierarchy},
    catalog::{
        resolution::bound_relation_identity_with_control, scalar_bindings::NativeScalarContext,
    },
    RowSchema, SQLError,
};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, Produced, ProductionControl, ProductionVec},
    CancellationToken, RelationIdentity,
};

mod bounds;
mod values;

#[derive(Clone, Copy)]
pub struct NativePartitionTable<'a> {
    pub name: &'a RelationIdentity,
    pub columns: &'a [ColumnDef],
    pub hierarchy: &'a TableHierarchy,
    pub checks: &'a [TableCheck],
}

pub struct NativePartitionContext<'a, 'b> {
    pub scalar: NativeScalarContext<'a, 'b>,
    pub values: Option<&'a dyn crate::expr::SQLValueCatalog>,
}

/// Graph membership is checked by the inheritance owner. This predicate checks the original key scopes, captured constants, sibling disjointness and retained detached-partition conditions. It never installs a parent edge, coerces a value or invokes a stored expression.
pub fn validate<'a>(
    tables: impl Iterator<Item = NativePartitionTable<'a>>,
    context: &NativePartitionContext<'_, '_>,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    crate::catalog::work::inline(validate_with_work(
        tables,
        &context.scalar,
        || context.values,
        memory,
        cancellation,
        &mut (),
    ))
}

pub async fn validate_with_work<'a, 'v>(
    tables: impl Iterator<Item = NativePartitionTable<'a>>,
    context: &NativeScalarContext<'_, '_>,
    values: impl Fn() -> Option<&'v dyn crate::expr::SQLValueCatalog>,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    work: &mut (impl crate::catalog::CatalogWork + Send),
) -> Result<(), SQLError> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let mut relations = BudgetedMap::new(memory);
    let mut children = BudgetedMap::new(memory);
    for table in tables {
        work.checkpoint().await?;
        control.check()?;
        if relations.insert(table.name, table)?.is_some() {
            return Err(invalid("duplicate relation"));
        }
        if table.hierarchy.partition_bound.is_some() {
            let [parent] = table.hierarchy.parents.as_slice() else {
                return Err(invalid("partition must have one parent"));
            };
            let parent = bound_relation_identity_with_control(parent, &control)?;
            children.insert(table.name, parent)?;
        }
    }
    for (_, table) in &relations {
        work.checkpoint().await?;
        control.check()?;
        if let Some(spec) = &table.hierarchy.partition_spec {
            let types = key_types(table, spec, context, &values, &control, work).await?;
            let mut siblings: ProductionVec<'_, &crate::ast::PartitionBound> =
                ProductionVec::new(control);
            for (child, parent) in &children {
                work.checkpoint().await?;
                control.check()?;
                if **parent == *table.name {
                    let child = relations.get(child).expect("captured child");
                    let bound = child.hierarchy.partition_bound.as_ref().expect("partition");
                    crate::schema::inheritance::alter::validate_row_type_with_work(
                        table.columns,
                        child.columns,
                        &table.name.name,
                        &child.name.name,
                        true,
                        false,
                        &mut crate::catalog::work::ReferenceWork {
                            control: &control,
                            work,
                        },
                    )
                    .await?;
                    bounds::validate(spec, &types, bound, context, &values, &control, work).await?;
                    for previous in &*siblings {
                        work.checkpoint().await?;
                        bounds::disjoint(previous, bound, &types, &values, &control, work).await?;
                    }
                    siblings.push_copy(bound)?;
                }
            }
        }
        for check in table.checks {
            work.checkpoint().await?;
            control.check()?;
            if let Some(detached) = &check.partition_constraint {
                let types =
                    key_types(table, &detached.spec, context, &values, &control, work).await?;
                bounds::validate(
                    &detached.spec,
                    &types,
                    &detached.bound,
                    context,
                    &values,
                    &control,
                    work,
                )
                .await?;
            }
        }
    }
    for (_, parent) in &children {
        work.checkpoint().await?;
        control.check()?;
        if relations
            .get(&**parent)
            .is_none_or(|table| table.hierarchy.partition_spec.is_none())
        {
            return Err(invalid("missing partitioned parent"));
        }
    }
    crate::catalog::work::retire_entries(children.into_entries(), &control, work).await?;
    crate::catalog::work::retire_entries(relations.into_entries(), &control, work).await?;
    control.check()?;
    Ok(())
}

async fn key_types<'v>(
    table: &NativePartitionTable<'_>,
    spec: &PartitionSpec,
    context: &NativeScalarContext<'_, '_>,
    values: &impl Fn() -> Option<&'v dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
    work: &mut (impl crate::catalog::CatalogWork + Send),
) -> Result<Produced<Vec<KeyType>>, SQLError> {
    control.check()?;
    if spec.keys.is_empty()
        || (!spec.collations.is_empty() && spec.keys.len() != spec.collations.len())
        || spec.keys.len() > crate::schema::inheritance::PARTITION_MAX_KEYS
        || (spec.strategy == PartitionStrategy::List && spec.keys.len() != 1)
    {
        return Err(invalid("partition key width"));
    }
    let schema = RowSchema::with_column_metadata_with_control(
        Some(&table.name.name),
        table
            .columns
            .iter()
            .map(|column| (column.name.as_str(), Some(&column.ty), column.collation_oid)),
        control,
    )?;
    let mut types = ProductionVec::new(*control);
    for (position, key) in spec.keys.iter().enumerate() {
        work.checkpoint().await?;
        control.check()?;
        crate::schema::inheritance::validate_stored_key_references(
            key,
            table.columns,
            control,
            work,
        )
        .await?;
        let ty = crate::catalog::scalar_bindings::expression_type_with_work(
            key, &schema, context, control, work,
        )
        .await?
        .ok_or_else(|| invalid("unresolved partition key type"))?;
        context.types.column_type_with_work(&ty, work).await?;
        super::validate_partition_key_type(spec.strategy, &ty)?;
        if let Some(selection) = spec.collations.get(position) {
            let collatable = crate::schema::composites::type_is_collatable_from(
                &ty,
                control,
                &mut crate::catalog::work::ReferenceWork { control, work },
            )
            .await?;
            if collatable != (selection.oid != 0) {
                return Err(invalid("partition key collation type"));
            }
            if collatable {
                crate::catalog::collations::InputCollation::new(selection.oid, values())
                    .with_entry("partitioning", |_| Ok(()))?;
            }
            if let crate::ast::Expr::Column(name) = key {
                let natural = schema.collation_of(name).map_or_else(
                    || crate::catalog::type_metadata::pg_type_collation_oid(&ty),
                    i64::from,
                );
                if selection.overrides_collation != (i64::from(selection.oid) != natural) {
                    return Err(invalid("partition key collation override"));
                }
            }
        }
        let (ty, memory) = ty.into_parts();
        let key = KeyType::select(spec, position, ty)?;
        types.push_produced(control.finish(key, memory)?)?;
    }
    Ok(types.finish()?)
}

fn invalid(detail: &str) -> SQLError {
    SQLError::Internal(format!("invalid native partition binding: {detail}"))
}

#[cfg(test)]
mod tests;
