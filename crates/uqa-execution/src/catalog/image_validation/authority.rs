//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The immutable catalog supplies rows to SQL's role and privilege validation in publication order. Each traversal owns its iterators so that the restore frame can reuse their space between catalogs.

use crate::catalog::{
    identity::tuple_heap::RelationTupleKind, CatalogDefinitionSnapshot, CatalogReadSnapshot,
};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl, ProductionMap},
    CancellationToken, TupleLocation,
};
use uqa_sql::{
    ast::ObjectACLEntry,
    catalog::{roles::RoleIdentity, security::authority::AuthorityCatalog, CatalogWork},
    SQLError,
};

use std::borrow::Cow;
use uqa_storage::catalog::RelationCatalogPositions;

struct CatalogPositions<'a> {
    seen: ProductionMap<'a, (RelationTupleKind, TupleLocation), ()>,
    ends: Option<RelationCatalogPositions>,
}

/// Authority closure for the supplied immutable catalog: every owner, ACL endpoint and membership grantor names the original live role incarnation, deleted membership targets retain their old identities, every ACL grant is rooted at its owner, and column authority names an existing public attribute. Structural native codecs remain responsible for their own tuple formats. Other catalog dependencies are validated separately before activation.
pub fn validate_authority(
    snapshot: &CatalogReadSnapshot,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    crate::catalog::selection_work::inline(validate(snapshot, memory, cancellation, None, &mut ()))
}

pub(super) async fn validate(
    snapshot: &CatalogReadSnapshot,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    ends: Option<RelationCatalogPositions>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &snapshot.definitions;
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let mut positions = CatalogPositions {
        seen: ProductionMap::new(control),
        ends,
    };
    let authority =
        AuthorityCatalog::new_with_work(&definitions.roles, memory, cancellation, work).await?;
    authority
        .memberships_with_work(&definitions.role_memberships, work)
        .await?;
    database(definitions, &authority, work).await?;
    stored_tables(snapshot, &authority, &mut positions, work).await?;
    default_acls(definitions, &authority, work).await?;
    relations(definitions, &authority, &mut positions, work).await?;
    types(definitions, &authority, work).await?;
    routines(definitions, &authority, work).await?;
    system_relations(definitions, &authority, &mut positions, work).await?;
    foreign_objects(definitions, &authority, work).await?;
    for _ in positions.seen {
        authority.checkpoint(work).await?;
    }
    cancellation.check()?;
    authority.retire(work).await
}

async fn database(
    definitions: &CatalogDefinitionSnapshot,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    authority
        .database_with_work(&definitions.database_security, work)
        .await?;
    authority
        .large_objects_with_work(&definitions.large_objects, work)
        .await?;
    authority
        .parameter_grants_with_work(&definitions.parameter_grants, work)
        .await?;
    for (key, _) in definitions.role_settings.iter() {
        authority.checkpoint(work).await?;
        if let Some(identity) = key.role {
            authority.role(identity)?;
        }
    }
    for schema in definitions.schemas.values() {
        authority.checkpoint(work).await?;
        authority.schema_with_work(schema, work).await?;
    }
    Ok(())
}

async fn stored_tables(
    snapshot: &CatalogReadSnapshot,
    authority: &AuthorityCatalog<'_>,
    positions: &mut CatalogPositions<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (_, table) in &snapshot.tables {
        authority.checkpoint(work).await?;
        check_positions(
            positions,
            &table.security.tuple_locations,
            stored_names(&table.columns, &table.dropped_attributes),
            authority,
            work,
        )
        .await?;
        authority
            .table_with_work(&table.security, table.columns.iter().map(column_name), work)
            .await?;
    }
    Ok(())
}

async fn default_acls(
    definitions: &CatalogDefinitionSnapshot,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (key, row) in definitions.default_acls.iter() {
        authority.checkpoint(work).await?;
        authority.role(key.owner)?;
        for entry in &row.acl {
            authority.checkpoint(work).await?;
            if let Some(role) = entry.role {
                authority.role(role)?;
            }
        }
    }
    Ok(())
}

async fn system_relations(
    definitions: &CatalogDefinitionSnapshot,
    authority: &AuthorityCatalog<'_>,
    positions: &mut CatalogPositions<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (name, security) in definitions.system_relation_security.iter() {
        authority.checkpoint(work).await?;
        let relation = uqa_sql::catalog::SystemRelation::at(&name.schema, &name.name)
            .ok_or_else(|| invalid("system relation authority"))?;
        let table = security
            .table
            .iter()
            .map(|acl| (RelationTupleKind::Relation, acl.location));
        let columns = security
            .columns
            .values()
            .map(|acl| (RelationTupleKind::Attribute, acl.location));
        check_heap_addresses(positions, table.chain(columns), authority, work).await?;
        authority
            .system_relation_with_work(relation, security, work)
            .await?;
    }
    Ok(())
}

async fn relations(
    definitions: &CatalogDefinitionSnapshot,
    authority: &AuthorityCatalog<'_>,
    positions: &mut CatalogPositions<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (_, security) in definitions.sequences.security().iter() {
        authority.checkpoint(work).await?;
        authority.sequence_with_work(security, work).await?;
    }
    for view in definitions.views.values() {
        authority.checkpoint(work).await?;
        check_positions(
            positions,
            &view.security.tuple_locations,
            view.output_columns
                .iter()
                .flatten()
                .map(|name| Cow::Borrowed(name.as_str())),
            authority,
            work,
        )
        .await?;
        authority
            .table_with_work(
                &view.security,
                view.output_columns.iter().flatten().map(String::as_str),
                work,
            )
            .await?;
    }
    if definitions.foreign_tables.len() != definitions.foreign_table_security.len() {
        return Err(invalid("foreign relation authority membership"));
    }
    for (name, table) in definitions.foreign_tables.iter() {
        authority.checkpoint(work).await?;
        let security = definitions
            .foreign_table_security
            .get(name)
            .ok_or_else(|| invalid("foreign relation authority"))?;
        check_positions(
            positions,
            &security.tuple_locations,
            stored_names(&table.columns, &table.dropped_attributes),
            authority,
            work,
        )
        .await?;
        authority
            .table_with_work(security, table.columns.iter().map(column_name), work)
            .await?;
    }
    Ok(())
}

fn stored_names<'a>(
    columns: &'a [uqa_sql::ast::ColumnDef],
    dropped: &'a [uqa_sql::catalog::relation_attributes::DroppedAttribute],
) -> impl Iterator<Item = Cow<'a, str>> {
    columns
        .iter()
        .map(|column| Cow::Borrowed(column.name.as_str()))
        .chain(dropped.iter().map(|column| Cow::Owned(column.name())))
}

async fn check_positions<'a>(
    positions: &mut CatalogPositions<'_>,
    locations: &uqa_core::catalog_acl::RelationTupleLocations,
    names: impl Iterator<Item = Cow<'a, str>> + Send,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    if positions.ends.is_some() {
        if locations.relation.is_none() {
            return Err(invalid("missing captured relation tuple location"));
        }
        let mut count = 0;
        for name in names {
            authority.checkpoint(work).await?;
            if !locations.columns.contains_key(name.as_ref()) {
                return Err(invalid("missing captured attribute tuple location"));
            }
            count += 1;
        }
        if locations.columns.len() != count {
            return Err(invalid("unknown captured attribute tuple location"));
        }
    }
    let relation = std::iter::once((RelationTupleKind::Relation, locations.relation));
    let attributes = locations
        .columns
        .values()
        .map(|address| (RelationTupleKind::Attribute, Some(*address)));
    check_heap_addresses(positions, relation.chain(attributes), authority, work).await
}

async fn check_heap_addresses(
    positions: &mut CatalogPositions<'_>,
    addresses: impl Iterator<Item = (RelationTupleKind, Option<TupleLocation>)> + Send,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (kind, address) in addresses {
        authority.checkpoint(work).await?;
        let Some(address) = address else {
            if positions.ends.is_some() {
                return Err(invalid("missing captured catalog tuple location"));
            }
            continue;
        };
        if address.block() == 0 {
            return Err(invalid("mutable catalog tuple in the bootstrap block"));
        }
        if let Some(ends) = positions.ends {
            let end = match kind {
                RelationTupleKind::Relation => ends.relation,
                RelationTupleKind::Attribute => ends.attribute,
            };
            if Some(address) > end {
                return Err(invalid("tuple location outside the captured catalog heap"));
            }
        }
        if positions.seen.insert_copy((kind, address), ())?.is_some() {
            return Err(invalid("duplicate projected catalog tuple location"));
        }
    }
    Ok(())
}

async fn routines(
    definitions: &CatalogDefinitionSnapshot,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for overloads in definitions.sql_user_functions.values() {
        authority.checkpoint(work).await?;
        for routine in overloads {
            authority.checkpoint(work).await?;
            authority
                .object_with_work(
                    routine.def.owner.ok_or_else(|| invalid("routine owner"))?,
                    routine.def.execute_acl.as_deref(),
                    work,
                )
                .await?;
        }
    }
    for security in definitions.builtin_routine_security.values() {
        authority.checkpoint(work).await?;
        authority
            .object_with_work(RoleIdentity::BOOTSTRAP, Some(&security.execute_acl), work)
            .await?;
    }
    Ok(())
}

async fn foreign_objects(
    definitions: &CatalogDefinitionSnapshot,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let wrappers = definitions
        .foreign_wrappers
        .values()
        .map(|wrapper| (wrapper.owner, wrapper.usage_acl.as_deref()));
    let servers = definitions
        .foreign_servers
        .values()
        .map(|server| (server.metadata.owner, server.metadata.usage_acl.as_deref()));
    for (owner, acl) in wrappers.chain(servers) {
        authority.checkpoint(work).await?;
        authority.object_with_work(owner, acl, work).await?;
    }
    Ok(())
}

async fn types(
    definitions: &CatalogDefinitionSnapshot,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    macro_rules! check {
        ($($field:ident),+ $(,)?) => {$(
            type_owners(definitions.$field.values(), authority, work, |definition| {
                (definition.owner, definition.usage_acl.as_deref())
            }).await?;
        )+};
    }
    check!(domains, enums, composites, ranges, shells);
    Ok(())
}

async fn type_owners<'a, T: Sync + 'a>(
    definitions: impl Iterator<Item = &'a T> + Send,
    authority: &AuthorityCatalog<'_>,
    work: &mut (impl CatalogWork + Send),
    security: fn(&T) -> (RoleIdentity, Option<&[ObjectACLEntry]>),
) -> Result<(), SQLError> {
    for definition in definitions {
        authority.checkpoint(work).await?;
        let (owner, acl) = security(definition);
        authority.object_with_work(owner, acl, work).await?;
    }
    Ok(())
}

fn column_name(column: &uqa_sql::ast::ColumnDef) -> &str {
    &column.name
}

fn invalid(kind: &str) -> SQLError {
    SQLError::Internal(format!("invalid native catalog {kind}"))
}
