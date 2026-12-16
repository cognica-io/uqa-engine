//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete a shell and publish its support functions and generated array in one transaction.

use super::{
    shell_types::bind_base_owner,
    types::{arrays, TypeDeclarationContext},
};
use crate::catalog::identity::allocate_catalog_object_id;
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::CreateBaseType,
    catalog::base_type::{BaseTypeDefinition, BaseTypeMetadata},
    schema::constraint_metadata::{CatalogObjectAllocator, CatalogOidClass},
    SQLError,
};

mod options;
mod procedures;

fn error(state: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message: message.into(),
    }
}

pub fn create_base_type(
    context: &TypeDeclarationContext<'_>,
    statement: &CreateBaseType,
) -> Result<(), SQLError> {
    let types = &context.types;
    let creation = &types.creation;
    let owner = bind_base_owner(creation)?;
    types.writer.prepare_writer()?;
    let name = creation.object_name(&statement.name)?;
    let Some(shell) = context.shells.retain(&name, owner.identity())? else {
        let requested = RelationIdentity::from_legacy_name(&name).map_err(SQLError::Internal)?;
        arrays::displace_array_type(creation, types.registries, &requested)?;
        if creation.type_name_in_use(&requested) {
            return Err(error(
                "42710",
                format!("type \"{}\" already exists", requested.name),
            ));
        }
        return Err(SQLError::Diagnostic{
            sqlstate:"42710".into(),
            message:format!("type \"{}\" does not exist",requested.name),
            detail:None,
            hint:Some("Create the type as a shell type, then create its I/O functions, then do a full CREATE TYPE.".into())
        });
    };
    let declaration = options::Options::collect(context, statement)?.resolve(context, shell.oid)?;
    let identity = &shell.identity;
    let array_name = arrays::reserve_array_name(creation, &identity.schema, &identity.name)?;
    let array_oid = types
        .identities
        .allocator(allocate_catalog_object_id)
        .allocate_catalog_oid(CatalogOidClass::Type, &shell.object_id)
        .map_err(|failure| {
            uqa_sql::catalog::errors::storage_error("base type array identity", &failure)
        })?;
    let array_oid = u32::try_from(array_oid)
        .map_err(|_| SQLError::Internal(format!("invalid base type array OID {array_oid}")))?;
    creation.retain_owner(&owner)?;
    let definition = BaseTypeDefinition {
        array_name,
        default: declaration.default,
        metadata: BaseTypeMetadata {
            array_oid,
            io: declaration.io,
            hooks: declaration.hooks,
            layout: declaration.layout,
            category: declaration.category,
            preferred: declaration.preferred,
            delimiter: declaration.delimiter,
            collation_oid: declaration.collation_oid,
        },
    };
    let usage_acl = creation
        .defaults
        .type_acl(owner.identity(), &identity.schema);
    context.shells.define_base(&shell, definition, usage_acl)?;
    types.changes.catalog_registry_changed();
    Ok(())
}
