//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publication membership and transaction-visible catalog records.

pub mod persistence;

mod changes;
mod members;
pub(crate) use changes::Change;
pub(super) use members::schema_oid;
pub(crate) mod membership;
use super::{
    context::CatalogContext, identity::reserve_new_catalog_oid, named_tuples,
    notices::CatalogNotices, projection, security::roles::locking::RoleLockContext,
};
use crate::{
    row_locks::{binding::RelationLockSession, RelationLockMode},
    schema::{
        deletion::{delete_locked_objects, CatalogRemovalInputs},
        namespaces::SchemaStatementWriter,
    },
};
use std::num::NonZeroU32;
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_sql::{
    ast::{PublicationChange, PublicationStmt},
    catalog::{
        dependencies::{ObjectAddress, PUBLICATION_CLASS},
        named_definitions::StoredDefinition,
        publications::{Publications, StoredPublication},
        roles::{
            identity::RoleBinding, memberships::role_is_superuser, require_set_role,
            resolve_role_specification,
        },
        security::{
            database::DatabaseACLPrivilege, database_inquiry::DatabasePrivilegeInquiry,
            ownership::require_relation_ownership,
        },
    },
    routines::security::RoutineExecutionAuthority,
    schema::{constraint_metadata::CatalogOidClass, SchemaExpressionCatalog},
    semantics::conflict::InferenceBindingScope,
    SQLError, SQLNotice,
};
use uqa_storage::PersistentStorageSession;

pub trait PublicationTransactions {
    fn execute_publication(&self, statement: &PublicationStmt) -> Result<(), SQLError>;
}

pub trait PublicationRegistry {
    fn publications(&self) -> Publications;
    fn publication_storage(&self) -> Option<PersistentStorageSession>;
    fn publish_publications(&self, registry: Publications);
}

impl dyn PublicationRegistry + '_ {
    fn change(
        &self,
        previous: Option<&str>,
        replacement: Option<(&str, StoredPublication)>,
    ) -> Result<(), SQLError> {
        let next = named_tuples::changed(
            self.publications(),
            self.publication_storage(),
            previous,
            replacement,
        )?;
        self.publish_publications(next);
        Ok(())
    }
}

pub struct PublicationContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub database: DatabasePrivilegeInquiry<'a>,
    pub roles: RoleLockContext<'a>,
    pub authority: &'a dyn RoutineExecutionAuthority,
    pub writer: &'a dyn SchemaStatementWriter,
    pub registry: &'a dyn PublicationRegistry,
    pub deletion: &'a dyn CatalogRemovalInputs,
    pub notices: &'a dyn CatalogNotices,
    pub schema: &'a dyn SchemaExpressionCatalog,
    pub bindings: &'a dyn InferenceBindingScope,
    pub locks: &'a dyn RelationLockSession,
    pub relations: &'a dyn crate::statement::table_locks::TableLockCatalog,
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

fn diagnostic(code: &str, message: impl Into<String>, detail: impl Into<String>) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: code.into(),
        message: message.into(),
        detail: Some(detail.into()),
        hint: None,
    }
}

pub(super) fn missing(name: &str) -> SQLError {
    error("42704", format!("publication \"{name}\" does not exist"))
}

impl PublicationContext<'_> {
    fn allocate(&self, class: CatalogOidClass) -> Result<NonZeroU32, SQLError> {
        let resolution = self.catalog.session.relation_name_resolution();
        let oid =
            reserve_new_catalog_oid(self.roles.session, class.class_id(), class.label(), |oid| {
                projection::catalog_oid_in_use(
                    &self.catalog.catalog_read_view(),
                    &resolution,
                    class,
                    oid,
                )
            })?;
        u32::try_from(oid)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal(format!("invalid {} OID allocation", class.label())))
    }

    fn reserve_name(&self, name: &str) -> Result<(), SQLError> {
        named_tuples::lock_name::<StoredPublication>(self.roles.session, name)?;
        if self.registry.publications().contains_key(name) {
            return Err(error(
                "42710",
                format!("publication \"{name}\" already exists"),
            ));
        }
        Ok(())
    }

    fn locked<T>(
        &self,
        name: &str,
        read: impl FnOnce(&StoredPublication) -> Result<T, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        named_tuples::with_locked(
            self.roles.session,
            name,
            || self.registry.publications(),
            missing,
            read,
        )
    }

    fn require_owner(&self, name: &str, row: &StoredPublication) -> Result<(), SQLError> {
        require_relation_ownership(
            name,
            "publication",
            self.authority
                .current_user_has_role_identity_privileges(row.owner),
        )
    }

    fn change_owner(
        &self,
        name: &str,
        row: &StoredPublication,
        owner: &RoleBinding,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if row.owner == owner.identity() {
            return Ok(());
        }
        self.require_owner(name, row)?;
        self.roles.lock(owner, RelationLockMode::AccessShare)?;
        if !self.authority.current_user_is_superuser() {
            require_set_role(
                &self.roles.roles.role_definitions(),
                &self.roles.roles.role_memberships(),
                &self.database.names.current_role(),
                &owner.name,
            )?;
            self.database
                .ensure_database_privilege(owner, DatabaseACLPrivilege::Create)?;
            if (row.all_tables || !row.schemas.is_empty())
                && !role_is_superuser(&self.roles.roles.role_definitions(), owner)
            {
                let scope = if row.all_tables {
                    "FOR ALL TABLES"
                } else {
                    "FOR TABLES IN SCHEMA"
                };
                return Err(SQLError::Diagnostic {
                    sqlstate: "42501".into(),
                    message: format!("permission denied to change owner of publication \"{name}\""),
                    detail: None,
                    hint: Some(format!(
                        "The owner of a {scope} publication must be a superuser."
                    )),
                });
            }
        }
        let (mut row, _lease) = row.copy_definition(control)?.into_parts();
        row.owner = owner.identity();
        self.registry.change(Some(name), Some((name, row)))
    }

    pub(crate) fn reassign_owner(&self, oid: u32, owner: &RoleBinding) -> Result<(), SQLError> {
        let registry = self.registry.publications();
        let Some((name, _)) = registry.by_oid(oid) else {
            return Ok(());
        };
        let resources = self.catalog.session.catalog_row_resources()?;
        self.locked(name, |row| {
            if row.oid.get() == oid {
                self.change_owner(name, row, owner, &resources.control())
            } else {
                Err(missing(name))
            }
        })?
        .ok_or_else(|| missing(name))
    }

    fn drop_objects(
        &self,
        names: &[String],
        if_exists: bool,
        cascade: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut addresses = ProductionVec::new(*control);
        for name in names {
            let Some(oid) = self.locked(name, |row| {
                self.require_owner(name, row)?;
                Ok(row.oid)
            })?
            else {
                if !if_exists {
                    return Err(missing(name));
                }
                self.notices
                    .notice(SQLNotice::notice(format!("{}, skipping", missing(name))));
                continue;
            };
            addresses.push_produced(control.finish(
                ObjectAddress::whole(PUBLICATION_CLASS, oid.get()),
                control.empty_reservation(),
            )?)?;
        }
        delete_locked_objects(
            &self.deletion.catalog_removal_context(),
            &addresses,
            cascade,
        )
    }

    pub fn execute(&self, statement: &PublicationStmt) -> Result<(), SQLError> {
        self.writer.prepare_writer()?;
        let resources = self.catalog.session.catalog_row_resources()?;
        let control = resources.control();
        let (command, _lease) = statement.clone_with_control(&control)?.into_parts();
        match command {
            PublicationStmt::Create {
                name,
                all_tables,
                members,
                options,
            } => {
                let role = self.database.names.current_role();
                let owner = self.roles.bind(&role)?;
                self.roles.lock(&owner, RelationLockMode::AccessShare)?;
                self.database
                    .ensure_database_privilege(&role, DatabaseACLPrivilege::Create)?;
                if all_tables && !self.authority.current_user_is_superuser() {
                    return Err(error(
                        "42501",
                        "must be superuser to create FOR ALL TABLES publication",
                    ));
                }
                self.reserve_name(&name)?;
                let options = options.resolve()?;
                let oid = self.allocate(CatalogOidClass::Publication)?;
                let mut row = StoredPublication::new(oid, owner.identity(), all_tables);
                row.apply_options(options);
                self.edit_members(
                    &name,
                    &mut row,
                    PublicationChange::Add,
                    members,
                    true,
                    &control,
                )?;
                self.registry.change(None, Some((&name, row)))
            }
            PublicationStmt::Owner { name, owner } => {
                let owner = self
                    .roles
                    .bind(&resolve_role_specification(self.database.names, &owner))?;
                self.locked(&name, |row| self.change_owner(&name, row, &owner, &control))?
                    .ok_or_else(|| missing(&name))
            }
            PublicationStmt::Drop {
                names,
                if_exists,
                cascade,
            } => self.drop_objects(&names, if_exists, cascade, &control),
            PublicationStmt::Rename { name, new_name } => {
                let (row, _lease) = self.for_alter(&name, &control)?.into_parts();
                self.reserve_name(&new_name)?;
                self.registry.change(Some(&name), Some((&new_name, row)))
            }
            PublicationStmt::Options { name, options } => {
                let (mut row, _lease) = self.for_alter(&name, &control)?.into_parts();
                let options = options.resolve()?;
                if row.via_root && options.via_root == Some(false) {
                    let catalog = self.catalog.catalog_read_view();
                    for (identity, table) in catalog.snapshot().tables.iter() {
                        control.check()?;
                        if table.hierarchy.partition_spec.is_none() {
                            continue;
                        }
                        let Some(i) = row.table_index(table.catalog_oids.relation) else {
                            continue;
                        };
                        let member = &row.tables[i];
                        let reason = if member.filter.is_some() {
                            "WHERE clause"
                        } else if !member.columns.is_empty() {
                            "column list"
                        } else {
                            continue;
                        };
                        return Err(diagnostic(
                            "22023",
                            format!("cannot set parameter \"publish_via_partition_root\" to false for publication \"{name}\""),
                            format!("The publication contains a {reason} for partitioned table \"{}\", which is not allowed when \"publish_via_partition_root\" is false.", identity.name),
                        ));
                    }
                }
                row.apply_options(options);
                self.registry.change(Some(&name), Some((&name, row)))
            }
            PublicationStmt::Members {
                name,
                action,
                members,
            } => {
                let (mut row, _lease) = self.for_alter(&name, &control)?.into_parts();
                self.edit_members(&name, &mut row, action, members, false, &control)?;
                self.registry.change(Some(&name), Some((&name, row)))
            }
        }
    }

    pub(crate) fn rewrite_filters(
        &self,
        oid: u32,
        rewrite: impl Fn(&mut uqa_sql::ast::Expr) -> Result<(), String>,
    ) -> Result<(), SQLError> {
        let resources = self.catalog.session.catalog_row_resources()?;
        let control = resources.control();
        let original = self.registry.publications();
        for (name, row) in original.iter() {
            control.check()?;
            if row
                .table_index(oid)
                .is_none_or(|i| row.tables[i].filter.is_none())
            {
                continue;
            }
            self.locked(name, |current| {
                if current.oid != row.oid {
                    return Ok(());
                }
                let Some(i) = current.table_index(oid) else {
                    return Ok(());
                };
                let (mut updated, _lease) = current.copy_definition(&control)?.into_parts();
                if let Some(expr) = &mut updated.tables[i].filter {
                    rewrite(expr).map_err(SQLError::Internal)?;
                    if updated.tables[i].filter != current.tables[i].filter {
                        self.registry.change(Some(name), Some((name, updated)))?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn for_alter(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<StoredPublication>, SQLError> {
        self.locked(name, |row| {
            self.require_owner(name, row)?;
            row.copy_definition(control)
        })?
        .ok_or_else(|| missing(name))
    }
}

pub(crate) fn remove(
    registry: &dyn PublicationRegistry,
    publication: u32,
    member: Option<ObjectAddress>,
    catalog: &CatalogContext<'_>,
) -> Result<(), SQLError> {
    use uqa_sql::catalog::dependencies::{PUBLICATION_NAMESPACE_CLASS, PUBLICATION_RELATION_CLASS};
    let current = registry.publications();
    let Some((name, row)) = current.by_oid(publication) else {
        return Ok(());
    };
    let Some(member) = member else {
        return registry.change(Some(name), None);
    };
    let resources = catalog.session.catalog_row_resources()?;
    let (mut updated, _lease) = row.copy_definition(&resources.control())?.into_parts();
    match member.class_id {
        PUBLICATION_NAMESPACE_CLASS => updated.schemas.retain(|s| s.oid.get() != member.object_id),
        PUBLICATION_RELATION_CLASS => updated.tables.retain(|t| t.oid.get() != member.object_id),
        _ => {
            return Err(SQLError::Internal(
                "invalid publication membership address".into(),
            ))
        }
    }
    registry.change(Some(name), Some((name, updated)))
}
