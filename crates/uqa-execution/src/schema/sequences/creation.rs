//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sequence creation order, collision handling, and catalog publication.
use crate::catalog::sequence::SequenceState;
use uqa_core::RelationIdentity;
use uqa_sql::ast::{RelationPersistence, SequenceOwnership};
use uqa_sql::schema::sequences::{
    definition::validate_sequence_definition, ownership::SequenceOwnerCatalog,
};
use uqa_sql::SQLError;
use uqa_storage::{SequenceOwner, SequenceOwnerDependency, StorageBackendResult};

pub trait SequenceCreationNamespace {
    fn refresh_sequences(&self) -> StorageBackendResult<()>;
    fn relation_exists(&self, name: &str) -> StorageBackendResult<bool>;
}

pub trait SequenceCreationPublication {
    /// Publish a new sequence with the `pg_class` OID reserved for it.
    fn insert_sequence(
        &self,
        name: &str,
        relation: &RelationIdentity,
        state: SequenceState,
        persistence: RelationPersistence,
        role_owner: uqa_core::catalog_role::RoleIdentity,
        catalog_oid: u32,
    ) -> Result<bool, SQLError>;
}

#[derive(Clone, Copy)]
pub struct SequenceCreationContext<'a> {
    pub types: &'a dyn uqa_sql::type_resolution::FunctionTypeResolver,
    pub identities: crate::catalog::identity::CatalogIdentityReservationContext<'a>,
    pub creation: crate::schema::namespaces::relations::RelationCreationContext<'a>,
    pub namespace: &'a dyn SequenceCreationNamespace,
    pub owners: &'a dyn SequenceOwnerCatalog,
    pub publication: &'a dyn SequenceCreationPublication,
}

pub fn bind_sequence_owner(
    catalog: &dyn SequenceOwnerCatalog,
    name: &str,
    ownership: &SequenceOwnership,
) -> Result<Option<SequenceOwner>, SQLError> {
    uqa_sql::schema::sequences::ownership::bind_sequence_owner(catalog, name, ownership).map(
        |owner| {
            owner.map(|owner| SequenceOwner {
                table_object_id: owner.table_object_id,
                column_object_id: owner.column_object_id,
                dependency: SequenceOwnerDependency::Automatic,
            })
        },
    )
}

pub fn create_sequence(
    context: &SequenceCreationContext<'_>,
    name: &str,
    state: SequenceState,
    if_not_exists: bool,
    persistence: RelationPersistence,
    ownership: &SequenceOwnership,
) -> Result<bool, SQLError> {
    create_sequence_with(
        context,
        name,
        || {
            validate_sequence_definition(&state.definition(), Some(state.current))?;
            Ok(state)
        },
        if_not_exists,
        persistence,
        ownership,
    )
}

/// Ordinary creation binds the options first. Only `IF NOT EXISTS` checks the creation namespace and name before reading the declaration.
pub(super) fn create_sequence_with(
    context: &SequenceCreationContext<'_>,
    name: &str,
    initial: impl FnOnce() -> Result<SequenceState, SQLError>,
    if_not_exists: bool,
    persistence: RelationPersistence,
    ownership: &SequenceOwnership,
) -> Result<bool, SQLError> {
    let resolve = || -> Result<_, SQLError> {
        let (name, persistence) = context.creation.relation_target(name, persistence)?;
        context.namespace.refresh_sequences().map_err(|error| {
            crate::storage_errors::storage_error(
                &format!("load sequence catalog for `{name}`"),
                &error,
            )
        })?;
        Ok((name, persistence))
    };
    let occupied = |name: &str| {
        context
            .namespace
            .relation_exists(name)
            .map_err(|error| SQLError::Internal(format!("resolve relation `{name}`: {error}")))
    };
    let (mut state, name, persistence) = if if_not_exists {
        let (name, persistence) = resolve()?;
        if occupied(&name)? {
            context.creation.skip_existing_relation(&name)?;
            return Ok(false);
        }
        (initial()?, name, persistence)
    } else {
        let state = initial()?;
        let (name, persistence) = resolve()?;
        if occupied(&name)? {
            return sequence_create_collision(&name, if_not_exists);
        }
        (state, name, persistence)
    };
    let relation = RelationIdentity::from_legacy_name(&name)
        .map_err(|error| SQLError::Internal(format!("resolve sequence `{name}`: {error}")))?;
    let role_owner = context.creation.bind_owner()?;
    state.owner = bind_sequence_owner(context.owners, &name, ownership)?;
    context.creation.retain_owner(&role_owner)?;
    if persistence == RelationPersistence::Temporary {
        context.creation.ensure_temporary_privilege()?;
    } else {
        context.creation.ensure_create(&name)?;
    }
    if occupied(&name)? {
        return sequence_create_collision(&name, if_not_exists);
    }
    context.creation.reserve_name(&name)?;
    let catalog_oid = context
        .identities
        .allocator(crate::catalog::identity::allocate_catalog_object_id)
        .allocate_relation_oids(
            uqa_sql::catalog::relation_oids::RelationOidKind::Sequence,
            &relation,
        )?
        .relation;
    if !context.publication.insert_sequence(
        &name,
        &relation,
        state,
        persistence,
        role_owner.identity(),
        catalog_oid,
    )? {
        return sequence_create_collision(&name, if_not_exists);
    }
    Ok(true)
}

fn sequence_create_collision(name: &str, if_not_exists: bool) -> Result<bool, SQLError> {
    if if_not_exists {
        return Ok(false);
    }
    let local = uqa_core::RelationIdentity::from_legacy_name(name)
        .map_or_else(|_| name.to_string(), |relation| relation.name);
    Err(SQLError::Routine {
        sqlstate: "42P07".into(),
        message: format!("relation \"{local}\" already exists"),
    })
}
