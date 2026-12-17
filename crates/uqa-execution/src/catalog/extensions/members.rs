//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{error, ExtensionContext};
use crate::{
    catalog::{
        namespaces::lock_schema,
        projection::{CatalogObject, RelationKind},
    },
    schema::deletion::catalog_dependencies,
};
use uqa_sql::{
    ast::{CatalogObjectTarget, Statement},
    catalog::{
        dependencies::{ObjectAddress, NAMESPACE_CLASS},
        security::schema::SchemaACLPrivilege,
    },
    SQLError,
};

impl ExtensionContext<'_> {
    pub(super) fn member(
        &self,
        name: &str,
        add: bool,
        target: &CatalogObjectTarget,
    ) -> Result<(), SQLError> {
        let mut row = self.selected(name)?;
        let catalog = self.objects.catalog;
        let object = self.objects.lock_target(target)?;
        object.require_owner(&catalog.catalog_read_view(), &catalog.current_role())?;
        let dependencies = catalog_dependencies(catalog)?;
        let description = dependencies
            .describe(catalog, object.address)?
            .unwrap_or(object.name);
        let installed = self.registry.installed_extensions();
        let owner = installed
            .iter()
            .find(|(_, entry)| entry.members.binary_search(&object.address).is_ok());
        let family = dependencies.extension_family(object.address);
        if add {
            if let Some((previous, _)) = owner {
                return Err(error(
                    "55000",
                    format!("{description} is already a member of extension \"{previous}\""),
                ));
            }
            if object.address == ObjectAddress::whole(NAMESPACE_CLASS, row.namespace.get()) {
                return Err(error("55000",
                    format!("cannot add {description} to extension \"{name}\" because the schema contains the extension"),
                ));
            }
            if !dependencies.extension_objects().contains(&object.address) {
                return Err(error(
                    "0A000",
                    format!("cannot add {description} to an extension"),
                ));
            }
            crate::catalog::projection::ExtensionSnapshot::capture(catalog)?.attach(
                &mut row,
                &family,
                self.registry,
                self.roles.session,
            )?;
        } else {
            if owner.is_none_or(|(_, entry)| entry.oid != row.oid) {
                return Err(error(
                    "55000",
                    format!("{description} is not a member of extension \"{name}\""),
                ));
            }
            super::privileges::remove(self.registry, self.roles.session, family.iter().copied())?;
            row.detach(&family);
        }
        self.registry.change(name, Some(row))
    }

    pub(super) fn move_schema(&self, name: &str, schema: &str) -> Result<(), SQLError> {
        let mut row = self.selected(name)?;
        let catalog = self.objects.catalog;
        let target = lock_schema(catalog, self.roles.session, schema)?;
        catalog.require_schema_privilege(
            schema,
            &catalog.current_role(),
            SchemaACLPrivilege::Create,
        )?;
        if row
            .members
            .contains(&ObjectAddress::whole(NAMESPACE_CLASS, target.get()))
        {
            return Err(error("55000",
                format!("cannot move extension \"{name}\" into schema \"{schema}\" because the extension contains the schema"),
            ));
        }
        if target == row.namespace {
            return Ok(());
        }
        if !row.relocatable {
            return Err(error(
                "0A000",
                format!("extension \"{name}\" does not support SET SCHEMA"),
            ));
        }
        let source = self.namespace(row.namespace)?;
        let view = catalog.catalog_read_view();
        for (other, entry) in self.registry.installed_extensions().iter() {
            if !entry.prerequisites.contains(&row.oid) {
                continue;
            }
            let descriptor = view
                .snapshot()
                .definitions
                .packages
                .resolve_installation(other, entry)
                .map_err(|e| SQLError::Internal(e.to_string()))?;
            if descriptor.available_versions().any(|version| {
                version.version == entry.version
                    && version
                        .control
                        .no_relocate
                        .iter()
                        .any(|required| required == name)
            }) {
                return Err(error("0A000",
                    format!("cannot SET SCHEMA of extension \"{name}\" because other extensions prevent it"),
                ));
            }
        }
        let dependencies = catalog_dependencies(catalog)?;
        let relocation = (self.relocation)();
        for &address in &row.members {
            let object = dependencies.catalog_object(address).ok_or_else(|| {
                SQLError::Internal(format!("missing extension member {address:?}"))
            })?;
            if !relocation.move_object(self.statements, object, &source, schema)? {
                return Err(error(
                    "0A000",
                    format!("extension \"{name}\" does not support SET SCHEMA"),
                ));
            }
        }
        row.namespace = target;
        self.registry.change(name, Some(row))
    }
}

/// Constructed only for namespace changes. The owning lifecycles retain their locks
/// and collision checks even when the member owner differs from the extension owner.
pub struct MemberRelocation<'a> {
    pub catalog: &'a crate::catalog::context::CatalogContext<'a>,
    pub support: &'a dyn crate::catalog::type_support::TypeSupportPublication,
    pub routines: crate::routines::rename::RoutineRenameContext<'a>,
    pub types: crate::schema::types::TypeLifecycleContext<'a>,
    pub text_search: crate::catalog::text_search::TextSearchContext<'a>,
    pub collations: crate::catalog::collations::CollationContext<'a>,
}

impl MemberRelocation<'_> {
    fn move_object(
        &self,
        statements: &dyn crate::routines::context::RoutineStatements,
        object: CatalogObject,
        source: &str,
        schema: &str,
    ) -> Result<bool, SQLError> {
        match object {
            CatalogObject::Relation {
                kind: RelationKind::CompositeType | RelationKind::Index,
                ..
            }
            | CatalogObject::RangeCast
            | CatalogObject::ArrayType { .. }
            | CatalogObject::RowType { .. }
            | CatalogObject::Schema(_)
            | CatalogObject::EventTrigger { .. }
            | CatalogObject::ForeignServer { .. }
            | CatalogObject::ForeignWrapper { .. }
            | CatalogObject::Cast(_)
            | CatalogObject::Transform(_) => Ok(true),
            CatalogObject::Relation { identity, kind, .. } => {
                if identity.schema != source {
                    return Ok(false);
                }
                statements.execute_bound(
                    Statement::move_relation_to_schema(
                        kind,
                        identity.qualified_name(),
                        identity.name,
                        schema,
                        false,
                    )?,
                    &[],
                )?;
                Ok(true)
            }
            CatalogObject::Type(oid) => {
                crate::schema::types::relocate_extension_type(&self.types, oid, source, schema)
            }
            CatalogObject::Routine { object_id } => {
                crate::routines::rename::relocate_extension_routine(
                    &self.routines,
                    object_id,
                    source,
                    schema,
                )
            }
            CatalogObject::IndexSupport(address) => crate::catalog::index_support::relocate_member(
                self.catalog,
                self.support,
                address,
                source,
                schema,
            ),
            CatalogObject::Operator(oid) => crate::catalog::operators::relocate_member(
                self.catalog,
                self.support,
                oid,
                source,
                schema,
            ),
            CatalogObject::Collation(oid) => self.collations.relocate_member(oid, source, schema),
            CatalogObject::TextSearch(address) => {
                self.text_search.relocate_member(address, source, schema)
            }
            _ => Err(SQLError::Internal(
                "unexpected object in extension membership".into(),
            )),
        }
    }
}
