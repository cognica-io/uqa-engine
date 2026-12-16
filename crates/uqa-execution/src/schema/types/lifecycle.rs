//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `ALTER TYPE | DOMAIN ... RENAME TO | SET SCHEMA | OWNER TO` with `PostgreSQL`'s check order for each command (`RenameType`, `AlterTypeNamespace`, `AlterTypeOwner`). The generated array type follows its element.

use super::{arrays, TypeLifecycleContext};
use crate::catalog::security::roles::locking::RoleLockContext;
use crate::catalog::{domain, enum_type, security::roles::dependencies::prepare_role_owner};
use crate::row_locks::{shared_objects::SharedCatalogLock, RelationLockMode};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{AlterTypeObject, AlterTypeObjectAction, RoleSpecification, TypeObjectKind},
    catalog::roles::{require_set_role, resolve_role_specification, role_inherits},
    catalog::security::{object_acl, ownership::OwnerChangeAuthority},
    schema::{
        constraint_metadata::CatalogOidClass,
        type_objects::{resolve_type_object, ResolvedTypeObject, TypeObject},
    },
    SQLError,
};

pub fn alter_type_object(
    context: &TypeLifecycleContext<'_>,
    statement: AlterTypeObject,
) -> Result<(), SQLError> {
    let changes = match &statement.action {
        AlterTypeObjectAction::AddAttributes(additions) => {
            Some((&[][..], &[][..], additions.as_slice()))
        }
        AlterTypeObjectAction::AlterAttributes {
            removals,
            type_changes,
            additions,
        } => Some((
            removals.as_slice(),
            type_changes.as_slice(),
            additions.as_slice(),
        )),
        _ => None,
    };
    if let Some((removals, type_changes, additions)) = changes {
        return crate::schema::composites::alteration::alter_attributes(
            &context.composite_attributes,
            &statement.name,
            removals,
            type_changes,
            additions,
        );
    }
    context.writer.prepare_writer()?;
    match statement.action {
        AlterTypeObjectAction::RenameTo(new_name) => {
            rename(context, statement.kind, &statement.name, &new_name)
        }
        AlterTypeObjectAction::SetSchema(schema) => {
            set_schema(context, statement.kind, &statement.name, &schema)
        }
        AlterTypeObjectAction::OwnerTo(owner) => {
            set_owner(context, statement.kind, &statement.name, &owner)
        }
        AlterTypeObjectAction::AddAttributes(_)
        | AlterTypeObjectAction::AlterAttributes { .. }
        | AlterTypeObjectAction::RenameAttribute { .. } => {
            unreachable!("attribute changes bind before writer admission")
        }
    }
}

/// Serialize changes to one type until the owning transaction ends, then resolve the name again against the refreshed catalog.
pub(crate) fn lock_and_resolve(
    context: &TypeLifecycleContext<'_>,
    name: &str,
) -> Result<ResolvedTypeObject, SQLError> {
    lock_with_resolver(context, name, resolve_type_object)
}

pub(crate) fn lock_named_type(
    context: &TypeLifecycleContext<'_>,
    name: &str,
) -> Result<ResolvedTypeObject, SQLError> {
    lock_with_resolver(
        context,
        name,
        uqa_sql::schema::type_objects::resolve_named_type_object,
    )
}

fn lock_with_resolver(
    context: &TypeLifecycleContext<'_>,
    name: &str,
    resolve: fn(
        &uqa_sql::schema::domains::removal::TypeObjectBinding<'_>,
        &str,
    ) -> Result<ResolvedTypeObject, SQLError>,
) -> Result<ResolvedTypeObject, SQLError> {
    loop {
        let initial = resolve(&context.binding, name)?;
        let guard = lock_type_oid(context, initial.oid())?;
        let current = resolve(&context.binding, name)?;
        if current.oid() == initial.oid() {
            guard.retain();
            return Ok(current);
        }
    }
}

pub(super) fn lock_type_oid<'a>(
    context: &'a TypeLifecycleContext<'_>,
    oid: u32,
) -> Result<crate::row_locks::ScopedRelationLock<'a>, SQLError> {
    let guard = context.identities.locks.acquire_shared_catalog(
        SharedCatalogLock::Object {
            class_id: CatalogOidClass::Type.class_id(),
            oid,
        },
        RelationLockMode::AccessExclusive,
    )?;
    context.identities.locks.refresh_shared_catalog()?;
    Ok(guard)
}

fn rename(
    context: &TypeLifecycleContext<'_>,
    kind: TypeObjectKind,
    name: &str,
    new_name: &str,
) -> Result<(), SQLError> {
    let resolved = lock_and_resolve(context, name)?;
    resolved.require_defined(name)?;
    resolved.require_owner(&context.binding)?;
    resolved.require_domain_keyword(&context.binding, kind)?;
    resolved.reject_row_type(&context.binding)?;
    resolved.reject_array(&context.binding)?;
    let object = resolved.into_type_object(&context.binding)?;
    let schema = object.identity().schema.clone();
    let target = RelationIdentity::new(&schema, new_name);
    // RenameRelationInternal: a composite type renames its relation first, whose name no other relation may hold.
    if matches!(object, TypeObject::Composite(_)) {
        if context.creation.relation_name_in_use(&target) {
            return Err(SQLError::Routine {
                sqlstate: "42P07".into(),
                message: format!("relation \"{new_name}\" already exists"),
            });
        }
        context.creation.reserve_name(&target.qualified_name())?;
    }
    // RenameTypeInternal: a generated array holding the new name moves aside; any other type, including this one, is a conflict.
    if context.creation.type_name_in_use(&target)
        && !arrays::displace_array_type(&context.creation, context.registries, &target)?
    {
        return Err(SQLError::Routine {
            sqlstate: "42710".into(),
            message: format!("type \"{new_name}\" already exists"),
        });
    }
    context
        .creation
        .reserve_type_name(&target.qualified_name())?;
    // Displacement may have renamed this type's own array; its current name stays taken while the next one is chosen, as in RenameTypeInternal.
    let object = current_definition(context, object.oid())?;
    let array_name = arrays::reserve_array_name(&context.creation, &schema, new_name)?;
    publish_identity(context, object, target, Some(array_name))
}

fn set_schema(
    context: &TypeLifecycleContext<'_>,
    kind: TypeObjectKind,
    name: &str,
    schema: &str,
) -> Result<(), SQLError> {
    move_to_schema(context, kind, name, schema, true)
}

/// Move a type into `schema` while its schema is renamed: the statement checked the schema's ownership, so the type's own owner is not consulted.
pub fn relocate_type_object(
    context: &TypeLifecycleContext<'_>,
    kind: TypeObjectKind,
    name: &str,
    schema: &str,
) -> Result<(), SQLError> {
    move_to_schema(context, kind, name, schema, false)
}

fn move_to_schema(
    context: &TypeLifecycleContext<'_>,
    kind: TypeObjectKind,
    name: &str,
    schema: &str,
    check_owner: bool,
) -> Result<(), SQLError> {
    let resolved = lock_and_resolve(context, name)?;
    if check_owner {
        resolved.require_defined(name)?;
    }
    resolved.require_domain_keyword(&context.binding, kind)?;
    let temporary = context.creation.state.temporary_schema_name();
    // LookupCreationNamespace: the destination must exist and allow CREATE before ownership is checked.
    let destination = if schema == uqa_sql::catalog::temporary_namespace::TEMPORARY_SCHEMA_ALIAS {
        temporary.clone()
    } else {
        context.creation.creation_namespace(schema)?
    };
    if check_owner {
        resolved.require_owner(&context.binding)?;
    }
    resolved.reject_array(&context.binding)?;
    // A table's row type fails after the destination's duplicate-name check, as AlterTypeNamespaceInternal orders them.
    if let Some(row_type) = resolved.row_type_identity() {
        if row_type.schema != destination
            && context
                .creation
                .type_name_in_use(&RelationIdentity::new(&destination, &row_type.name))
        {
            return Err(duplicate_in_schema(&row_type.name, &destination));
        }
        resolved.reject_row_type(&context.binding)?;
    }
    let object = resolved.into_type_object(&context.binding)?;
    move_definition(context, object, destination, &temporary)
}

pub(crate) fn relocate_extension_type(
    context: &TypeLifecycleContext<'_>,
    oid: u32,
    source: &str,
    schema: &str,
) -> Result<bool, SQLError> {
    let lock = lock_type_oid(context, oid)?;
    let object = current_definition(context, oid)?;
    if object.identity().schema != source {
        return Ok(false);
    }
    lock.retain();
    let temporary = context.creation.state.temporary_schema_name();
    move_definition(context, object, schema.to_string(), &temporary)?;
    Ok(true)
}

fn move_definition(
    context: &TypeLifecycleContext<'_>,
    object: TypeObject,
    destination: String,
    temporary: &str,
) -> Result<(), SQLError> {
    let identity = object.identity().clone();
    if identity.schema == destination {
        return Ok(());
    }
    if destination == temporary || identity.schema == temporary {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "cannot move objects into or out of temporary schemas".into(),
        });
    }
    let target = RelationIdentity::new(&destination, &identity.name);
    let array_target = object
        .array_name()
        .map(|name| RelationIdentity::new(&destination, name));
    // AlterTypeNamespaceInternal checks the type's name, then moves a composite type's relation, whose name no relation in the destination may hold, and then the array type.
    if context.creation.type_name_in_use(&target) {
        return Err(duplicate_in_schema(&target.name, &destination));
    }
    context
        .creation
        .reserve_type_name(&target.qualified_name())?;
    if matches!(object, TypeObject::Composite(_)) {
        if context.creation.relation_name_in_use(&target) {
            return Err(SQLError::Routine {
                sqlstate: "42P07".into(),
                message: format!(
                    "relation \"{}\" already exists in schema \"{destination}\"",
                    target.name
                ),
            });
        }
        context.creation.reserve_name(&target.qualified_name())?;
    }
    if let Some(array_target) = array_target {
        if context.creation.type_name_in_use(&array_target) {
            return Err(duplicate_in_schema(&array_target.name, &destination));
        }
        context
            .creation
            .reserve_type_name(&array_target.qualified_name())?;
    }
    publish_identity(context, object, target, None)
}

fn duplicate_in_schema(name: &str, schema: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42710".into(),
        message: format!("type \"{name}\" already exists in schema \"{schema}\""),
    }
}

fn set_owner(
    context: &TypeLifecycleContext<'_>,
    kind: TypeObjectKind,
    name: &str,
    requested: &RoleSpecification,
) -> Result<(), SQLError> {
    let locks = RoleLockContext {
        roles: context.creation.roles,
        session: context.identities.locks,
    };
    // The new owner is looked up before the type, as ExecAlterOwnerStmt does.
    let owner = locks.bind(&resolve_role_specification(
        context.creation.names,
        requested,
    ))?;
    let resolved = lock_and_resolve(context, name)?;
    resolved.require_domain_keyword(&context.binding, kind)?;
    resolved.reject_row_type(&context.binding)?;
    resolved.reject_array(&context.binding)?;
    let object = resolved.into_type_object(&context.binding)?;
    if let TypeObject::Range {
        definition,
        multirange: true,
    } = &object
    {
        return Err(SQLError::Diagnostic {
            sqlstate: "42809".into(),
            message: format!(
                "cannot alter multirange type {}",
                format_type(context, definition.multirange.oid)?
            ),
            detail: None,
            hint: Some(format!(
                "You can alter type {}, which will alter the multirange type as well.",
                format_type(context, definition.oid)?
            )),
        });
    }
    let current_user = context.creation.names.current_role();
    let candidate = prepare_role_owner(
        locks,
        &owner,
        || context.writer.prepare_writer(),
        |roles, memberships, new_owner| {
            let object = current_definition(context, object.oid())?;
            let previous = object.owner();
            if previous == owner.identity() {
                return Ok(None);
            }
            let superuser =
                uqa_sql::catalog::roles::memberships::role_is_superuser(roles, &current_user);
            if !superuser {
                if !role_inherits(roles, memberships, &current_user, &previous) {
                    return Err(SQLError::Routine {
                        sqlstate: "42501".into(),
                        message: format!(
                            "must be owner of type {}",
                            format_type(context, object.oid())?
                        ),
                    });
                }
                require_set_role(roles, memberships, &current_user, new_owner)?;
                OwnerChangeAuthority {
                    roles,
                    memberships,
                    current_user: &current_user,
                    new_owner,
                }
                .require_schema_create(context.owner_schemas, &object.identity().schema)?;
            }
            Ok(Some((object, previous)))
        },
    )?;
    let Some((object, previous)) = candidate.value else {
        return Ok(());
    };
    publish_type_owner(context, object, previous, owner.identity())?;
    drop(candidate.memberships);
    drop(candidate.roles);
    context.changes.catalog_registry_changed();
    Ok(())
}

pub(crate) fn reassign_type_owner(
    context: &TypeLifecycleContext<'_>,
    oid: u32,
    new_owner: uqa_sql::catalog::roles::RoleIdentity,
) -> Result<(), SQLError> {
    let object = current_definition(context, oid)?;
    let previous = object.owner();
    if previous != new_owner {
        publish_type_owner(context, object, previous, new_owner)?;
        context.changes.catalog_registry_changed();
    }
    Ok(())
}

fn publish_type_owner(
    context: &TypeLifecycleContext<'_>,
    object: TypeObject,
    previous: uqa_sql::catalog::roles::RoleIdentity,
    new_owner: uqa_sql::catalog::roles::RoleIdentity,
) -> Result<(), SQLError> {
    match object {
        TypeObject::Shell(mut definition) => {
            definition.owner = new_owner;
            object_acl::rewrite_owner(&mut definition.usage_acl, previous, new_owner);
            let before = context.registries.shells.shell_registry().clone();
            let mut registry = before.clone();
            registry.insert(definition.identity.qualified_name(), definition)?;
            crate::catalog::shell_type::publish(context.registries.shells, &before, registry)?;
        }
        TypeObject::Range { mut definition, .. } => {
            definition.owner = new_owner;
            object_acl::rewrite_owner(&mut definition.usage_acl, previous, new_owner);
            publish_range(context, &definition.identity.clone(), *definition)?;
        }
        TypeObject::Enum(mut definition) => {
            definition.owner = new_owner;
            object_acl::rewrite_owner(&mut definition.usage_acl, previous, new_owner);
            let before = context.registries.enums.enum_registry().clone();
            let mut registry = before.clone();
            registry.insert(definition.identity.qualified_name(), definition)?;
            enum_type::publish(context.registries.enums, &before, registry)?;
        }
        TypeObject::Domain(mut definition) => {
            definition.owner = new_owner;
            object_acl::rewrite_owner(&mut definition.usage_acl, previous, new_owner);
            let before = context.registries.domains.domain_registry().clone();
            let mut registry = before.clone();
            registry.insert(definition.identity.qualified_name(), *definition)?;
            domain::publish(context.registries.domains, &before, registry)?;
        }
        // `ATExecChangeOwner` changes the composite relation's owner with the type's.
        TypeObject::Composite(mut definition) => {
            definition.owner = new_owner;
            object_acl::rewrite_owner(&mut definition.usage_acl, previous, new_owner);
            let before = context.registries.composites.composite_registry().clone();
            let mut registry = before.clone();
            registry.insert(definition.identity.qualified_name(), *definition)?;
            crate::catalog::composite_type::publish(
                context.registries.composites,
                &before,
                registry,
            )?;
        }
    }
    Ok(())
}

/// The committed or privately changed definition of the type with this OID.
pub(super) fn current_definition(
    context: &TypeLifecycleContext<'_>,
    oid: u32,
) -> Result<TypeObject, SQLError> {
    if let Some(definition) = context
        .registries
        .shells
        .shell_registry()
        .values()
        .find(|definition| definition.oid == oid)
    {
        return Ok(TypeObject::Shell(definition.clone()));
    }
    if let Some(range) = context
        .registries
        .ranges
        .range_registry()
        .values()
        .find(|range| range.oid == oid || range.multirange.oid == oid)
    {
        return Ok(TypeObject::Range {
            definition: Box::new(range.clone()),
            multirange: oid == range.multirange.oid,
        });
    }
    if let Some(definition) = context
        .registries
        .enums
        .enum_registry()
        .values()
        .find(|definition| definition.oid == oid)
    {
        return Ok(TypeObject::Enum(definition.clone()));
    }
    if let Some(definition) = context
        .registries
        .composites
        .composite_registry()
        .values()
        .find(|definition| definition.oid == oid)
    {
        return Ok(TypeObject::Composite(Box::new(definition.clone())));
    }
    context
        .registries
        .domains
        .domain_registry()
        .values()
        .find(|domain| domain.oid == oid)
        .map(|domain| TypeObject::Domain(Box::new(domain.clone())))
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!("type with OID {oid} does not exist"),
        })
}

/// Publish a type under a new schema or name, with its array renamed when `array_name` is given, and give dependent definitions the new name.
fn publish_identity(
    context: &TypeLifecycleContext<'_>,
    object: TypeObject,
    identity: RelationIdentity,
    array_name: Option<String>,
) -> Result<(), SQLError> {
    let oid = object.oid();
    match object {
        TypeObject::Shell(mut definition) => {
            let before = context.registries.shells.shell_registry().clone();
            let mut registry = before.clone();
            registry.remove(&definition.identity.qualified_name())?;
            definition.identity = identity.clone();
            if let (Some(base), Some(name)) = (&mut definition.definition, array_name) {
                base.array_name = name;
            }
            registry.insert(identity.qualified_name(), definition)?;
            crate::catalog::shell_type::publish(context.registries.shells, &before, registry)?;
        }
        TypeObject::Range {
            mut definition,
            multirange,
        } => {
            let previous = definition.identity.clone();
            let (target, array) = if multirange {
                (
                    &mut definition.multirange.identity,
                    &mut definition.multirange.array_name,
                )
            } else {
                (&mut definition.identity, &mut definition.array_name)
            };
            *target = identity.clone();
            if let Some(name) = array_name {
                *array = name;
            }
            publish_range(context, &previous, *definition)?;
        }
        TypeObject::Enum(mut definition) => {
            let before = context.registries.enums.enum_registry().clone();
            let mut registry = before.clone();
            registry.remove(&definition.identity.qualified_name())?;
            definition.identity = identity.clone();
            if let Some(array_name) = array_name {
                definition.array_name = array_name;
            }
            registry.insert(identity.qualified_name(), definition)?;
            enum_type::publish(context.registries.enums, &before, registry)?;
        }
        TypeObject::Domain(mut definition) => {
            let before = context.registries.domains.domain_registry().clone();
            let mut registry = before.clone();
            registry.remove(&definition.identity.qualified_name())?;
            let array_name = array_name.unwrap_or_else(|| definition.array_type_name());
            definition.identity = identity.clone();
            definition.definition.name = identity.qualified_name();
            definition.array_name = Some(array_name);
            registry.insert(identity.qualified_name(), *definition)?;
            domain::publish(context.registries.domains, &before, registry)?;
        }
        TypeObject::Composite(mut definition) => {
            let before = context.registries.composites.composite_registry().clone();
            let mut registry = before.clone();
            registry.remove(&definition.identity.qualified_name())?;
            definition.identity = identity.clone();
            if let Some(array_name) = array_name {
                definition.array_name = array_name;
            }
            registry.insert(identity.qualified_name(), *definition)?;
            crate::catalog::composite_type::publish(
                context.registries.composites,
                &before,
                registry,
            )?;
        }
    }
    let before = context.registries.ranges.range_registry().clone();
    let mut ranges = before.clone();
    let mut changed = false;
    for (name, range) in before.iter() {
        let mut subtype = range.subtype.clone();
        if subtype.rename_user_type(oid, &identity) {
            ranges.edit(name, |range| {
                range.subtype = subtype;
                Ok(())
            })?;
            changed = true;
        }
    }
    if changed {
        crate::catalog::range_type::publish(context.registries.ranges, &before, ranges)?;
    }
    rewrite_domain_bases(context, oid, &identity)?;
    rewrite_composite_attributes(context, oid, &identity)?;
    context.dependents.rewrite_type_references(oid, &identity)?;
    context.changes.catalog_registry_changed();
    Ok(())
}

/// Domains carry their base type's catalog name.
fn rewrite_domain_bases(
    context: &TypeLifecycleContext<'_>,
    oid: u32,
    identity: &RelationIdentity,
) -> Result<(), SQLError> {
    let before = context.registries.domains.domain_registry().clone();
    let mut registry = before.clone();
    let mut changed = false;
    for (name, original) in before.iter() {
        let mut base = original.definition.base.clone();
        if base.rename_user_type(oid, identity) {
            let mut domain = original.clone();
            domain.definition.base = base;
            registry.insert(name.clone(), domain)?;
            changed = true;
        }
    }
    if changed {
        domain::publish(context.registries.domains, &before, registry)?;
    }
    Ok(())
}

/// Composite attributes carry their types' catalog names.
fn rewrite_composite_attributes(
    context: &TypeLifecycleContext<'_>,
    oid: u32,
    identity: &RelationIdentity,
) -> Result<(), SQLError> {
    let before = context.registries.composites.composite_registry().clone();
    let mut registry = before.clone();
    let mut changed = false;
    for (name, original) in before.iter() {
        let mut definition = original.clone();
        let mut rewritten = false;
        for attribute in &mut definition.attributes {
            rewritten |= attribute.ty.rename_user_type(oid, identity);
        }
        if rewritten {
            registry.insert(name.clone(), definition)?;
            changed = true;
        }
    }
    if changed {
        crate::catalog::composite_type::publish(context.registries.composites, &before, registry)?;
    }
    Ok(())
}

fn format_type(context: &TypeLifecycleContext<'_>, oid: u32) -> Result<String, SQLError> {
    context
        .binding
        .catalog
        .format_drop_type(i64::from(oid))
        .map_err(SQLError::Internal)?
        .ok_or_else(|| SQLError::Internal(format!("type {oid} disappeared")))
}

pub(super) fn publish_range(
    context: &TypeLifecycleContext<'_>,
    previous: &RelationIdentity,
    range: uqa_sql::catalog::range_type::StoredRange,
) -> Result<(), SQLError> {
    let publication = context.registries.ranges;
    let before = publication.range_registry().clone();
    let mut registry = before.clone();
    if previous != &range.identity {
        registry.remove(&previous.qualified_name())?;
    }
    registry.insert(range.identity.qualified_name(), range)?;
    crate::catalog::range_type::publish(publication, &before, registry)
}
