//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Renaming, ownership transfer and relocation use the same object address as extension DDL.

use super::{
    creation::identifier, error, label, oid, Action, Changes, Lookup, StoredIndexSupport,
    TypeSupportContext,
};
use crate::{
    catalog::{
        context::CatalogContext,
        namespaces::{ownership::SchemaObjectOwnership, schema_name},
        projection::schema_object_oid,
        type_support::TypeSupportPublication,
    },
    schema::namespaces::relations::RelationCreationContext,
};
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    catalog::{dependencies::ObjectAddress, roles::identity::RoleBinding},
    SQLError,
};

fn writable(changes: &Changes<'_>, address: ObjectAddress) -> Result<StoredIndexSupport, SQLError> {
    changes
        .next
        .get(&address.object_id)
        .copied()
        .filter(|r| r.address() == address && r.object.declaration().is_some())
        .ok_or_else(|| error("42501", "cannot change a built-in operator class or family"))
}

pub(crate) fn reassign(
    catalog: &CatalogContext<'_>,
    creation: &RelationCreationContext<'_>,
    publication: &dyn TypeSupportPublication,
    address: ObjectAddress,
    recipient: &RoleBinding,
) -> Result<(), SQLError> {
    let mut changes = Changes::new(publication);
    let mut row = writable(&changes, address)?;
    let (kind, named) = row.object.declaration_mut().expect("named object");
    if named.owner == recipient.identity() {
        return Ok(());
    }
    let schema = schema_name(&catalog.catalog_read_view(), named.namespace)?;
    SchemaObjectOwnership {
        kind: label(kind),
        name: named.name.as_str(),
        schema: &schema,
        owner: named.owner,
    }
    .require_transfer(
        catalog,
        creation,
        recipient,
        &ProductionControl::uncontrolled(),
    )?;
    named.owner = recipient.identity();
    changes.write(row)?;
    changes.publish();
    Ok(())
}

fn change_name(
    changes: &mut Changes<'_>,
    mut row: StoredIndexSupport,
    name: &str,
    namespace: i64,
    schema: &str,
) -> Result<(), SQLError> {
    let (kind, named) = row.object.declaration_mut().expect("named object");
    let method = row
        .method
        .resolve()
        .ok_or_else(|| SQLError::Internal("unknown class method".into()))?;
    let target = Lookup {
        kind,
        method,
        schema: None,
        name: name.to_owned(),
    };
    if target.in_namespace(&changes.next, namespace).is_some() {
        return Err(target.duplicate(Some(schema)));
    }
    named.namespace = oid(namespace)?;
    named.name = identifier(name)?;
    changes.write(row)
}

impl TypeSupportContext<'_> {
    pub(super) fn alter_index_support(
        &self,
        target: &Lookup<'_>,
        address: ObjectAddress,
        action: &Action,
        changes: &mut Changes<'_>,
    ) -> Result<(), SQLError> {
        let row = writable(changes, address)?;
        let (_, named) = row.object.declaration().expect("named object");
        let creator = &self.types.creation;
        let view = self.catalog.catalog_read_view();
        let source = schema_name(&view, named.namespace)?;
        match action {
            Action::Rename(name) => {
                creator.object_creation_namespace(Some(&source))?;
                change_name(
                    changes,
                    row,
                    name,
                    i64::from(named.namespace.get()),
                    &source,
                )
            }
            Action::SetSchema(name) => {
                let destination =
                    creator.relocation_target(&RelationIdentity::new(name, &target.name))?;
                if destination.schema == source {
                    return Ok(());
                }
                uqa_sql::schema::namespaces::check_set_namespace(
                    &source,
                    &destination.schema,
                    false,
                    &creator.state.temporary_schema_name(),
                )?;
                change_name(
                    changes,
                    row,
                    &target.name,
                    schema_object_oid(&view, &destination.schema),
                    &destination.schema,
                )
            }
            _ => unreachable!("only renaming and moving"),
        }
    }
}

pub(crate) fn relocate_member(
    catalog: &CatalogContext<'_>,
    publication: &dyn TypeSupportPublication,
    address: ObjectAddress,
    source: &str,
    destination: &str,
) -> Result<bool, SQLError> {
    let mut changes = Changes::new(publication);
    let row = writable(&changes, address)?;
    let view = catalog.catalog_read_view();
    let (_, named) = row.object.declaration().expect("named object");
    if i64::from(named.namespace.get()) != schema_object_oid(&view, source) {
        return Ok(false);
    }
    change_name(
        &mut changes,
        row,
        named.name.as_str(),
        schema_object_oid(&view, destination),
        destination,
    )?;
    changes.publish();
    Ok(true)
}
