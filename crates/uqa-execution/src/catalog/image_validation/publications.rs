//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate publication, membership and subscription identities in the same restored snapshot.

use crate::catalog::{
    namespaces::schema_oid, publications::membership::publishable, selection_work::inline,
    CatalogReadView, CatalogTableSnapshot,
};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    ast::{Expr, GeneratedColumnKind},
    catalog::{
        dependencies::{
            PUBLICATION_CLASS, PUBLICATION_NAMESPACE_CLASS, PUBLICATION_RELATION_CLASS,
            SUBSCRIPTION_CLASS,
        },
        publications::{PublishedTable, StoredPublication},
        relation_attributes::column_by_number,
        security::authority::AuthorityCatalog,
        CatalogWork,
    },
    schema::dependencies::walk_schema_expr_with_control,
    SQLError,
};

pub fn validate(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    inline(with_work(catalog, memory, cancellation, &mut ()))
}

fn invalid(subject: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid restored publication {subject}"),
    }
}

pub(super) async fn with_work(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let snapshot = catalog.snapshot();
    let definitions = &snapshot.definitions;
    if definitions.publications.is_empty() && definitions.subscriptions.is_empty() {
        return Ok(());
    }
    let owners =
        AuthorityCatalog::new_with_work(&definitions.roles, memory, cancellation, work).await?;
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let mut claims = BudgetedMap::new(memory);
    let mut claim = |class, oid| -> Result<(), SQLError> {
        if claims.insert((class, oid), ())?.is_some() {
            return Err(invalid("duplicate catalog OID"));
        }
        Ok(())
    };
    let mut targets = BudgetedMap::new(memory);
    for (_, row) in definitions.subscriptions.durable_entries() {
        owners.checkpoint(work).await?;
        owners.role(row.owner)?;
        claim(SUBSCRIPTION_CLASS, row.oid)?;
        for target in &row.relations {
            owners.checkpoint(work).await?;
            targets.insert(target.relation.get(), false)?;
        }
    }
    let mut relations = BudgetedMap::new(memory);
    let mut namespaces = BudgetedMap::new(memory);
    for (name, row) in definitions.publications.durable_entries() {
        owners.checkpoint(work).await?;
        owners.role(row.owner)?;
        if !row.valid_definition() || !StoredPublication::valid_name(name) {
            return Err(invalid("definition"));
        }
        claim(PUBLICATION_CLASS, row.oid)?;
        for member in &row.tables {
            owners.checkpoint(work).await?;
            claim(PUBLICATION_RELATION_CLASS, member.oid)?;
            relations.insert(member.relation.get(), None)?;
        }
        for member in &row.schemas {
            owners.checkpoint(work).await?;
            claim(PUBLICATION_NAMESPACE_CLASS, member.oid)?;
            namespaces.insert(member.namespace, false)?;
        }
    }
    for table in snapshot.tables.values() {
        owners.checkpoint(work).await?;
        if let Some(found) = targets.get_mut(&table.catalog_oids.relation) {
            if *found {
                return Err(invalid("ambiguous subscription target"));
            }
            *found = true;
        }
        if let Some(slot) = relations.get_mut(&table.catalog_oids.relation) {
            if !publishable(table) || slot.replace(table).is_some() {
                return Err(invalid("relation"));
            }
        }
    }
    for (_, found) in targets.iter() {
        owners.checkpoint(work).await?;
        if !found {
            return Err(invalid("missing subscription target"));
        }
    }
    for name in definitions.schemas.keys() {
        owners.checkpoint(work).await?;
        if let Some(found) = namespaces.get_mut(&schema_oid(catalog, name)?) {
            if *found {
                return Err(invalid("schema identity"));
            }
            *found = true;
        }
    }
    for (_, row) in definitions.publications.durable_entries() {
        for member in &row.schemas {
            owners.checkpoint(work).await?;
            if namespaces.get(&member.namespace) != Some(&true) {
                return Err(invalid("schema"));
            }
        }
        for member in &row.tables {
            owners.checkpoint(work).await?;
            let table = relations
                .get(&member.relation.get())
                .copied()
                .flatten()
                .ok_or_else(|| invalid("relation"))?;
            validate_member(row.via_root, member, table, &owners, &control, work).await?;
        }
    }
    owners.retire(work).await?;
    Ok(())
}

async fn validate_member(
    via_root: bool,
    member: &PublishedTable,
    table: &CatalogTableSnapshot,
    owners: &AuthorityCatalog<'_>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    if !via_root
        && table.hierarchy.partition_spec.is_some()
        && (member.filter.is_some() || !member.columns.is_empty())
    {
        return Err(invalid("partition root"));
    }
    for &number in &member.columns {
        owners.checkpoint(work).await?;
        let column =
            column_by_number(&table.columns, i64::from(number)).ok_or_else(|| invalid("column"))?;
        if column
            .generated
            .as_ref()
            .is_some_and(|g| g.kind == GeneratedColumnKind::Virtual)
        {
            return Err(invalid("virtual column"));
        }
    }
    if let Some(expr) = &member.filter {
        validate_filter(expr, &table.columns, control)?;
    }
    Ok(())
}

fn validate_filter(
    expr: &Expr,
    columns: &[uqa_sql::ast::ColumnDef],
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    walk_schema_expr_with_control(expr, control, &mut |node| {
        if let Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } = node {
            if !columns.iter().any(|column| column.name == *name) {
                return Err(invalid("filter column"));
            }
        }
        Ok(())
    })
}
