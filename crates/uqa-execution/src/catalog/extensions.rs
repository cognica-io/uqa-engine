//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database-owned extension publication. Admission on reopen and restore verifies the deployment contract without executing package scripts.

pub mod instances;
pub mod persistence;
pub mod privileges;
pub mod runtime;
pub mod statistics;
use uqa_sql::catalog::extensions::{ExtensionRegistry, InstalledExtensions};
use uqa_storage::{StorageBackendError, StorageBackendResult};

pub fn admit(packages: &ExtensionRegistry, rows: &InstalledExtensions) -> StorageBackendResult<()> {
    for (name, row) in rows.iter() {
        packages
            .resolve_installation(name, row)
            .map_err(|error| StorageBackendError::backend("installed extension", error))?;
    }
    Ok(())
}

mod ddl;
pub(crate) use ddl::unavailable;
mod members;
pub use members::MemberRelocation;
mod scope;
mod scripts;
pub use scope::{configuration_dump, ScriptObjects, ScriptState};

use super::{
    named_tuples::{self, NamedTupleStorage},
    notices::CatalogNotices,
    object_annotation::ObjectAnnotationContext,
    security::roles::locking::RoleLockContext,
};
use crate::{
    routines::{context::RoutineStatements, invocation::context::RoutineInvocationSession},
    schema::{
        deletion::{delete_locked_objects, CatalogRemovalInputs},
        namespaces::SchemaStatementWriter,
    },
};
use uqa_core::memory::ProductionVec;
use uqa_sql::{
    ast::ExtensionStmt,
    catalog::{
        dependencies::{ObjectAddress, EXTENSION_CLASS},
        extensions::StoredExtension,
        security::{
            database_inquiry::DatabasePrivilegeInquiry, ownership::require_relation_ownership,
        },
    },
    routines::security::RoutineExecutionAuthority,
    SQLError, SQLNotice,
};

pub trait ExtensionTransactions: ExtensionPublication {
    fn record_grants(&self, targets: &privileges::GrantTargets) -> Result<(), SQLError>;
    fn execute_extension(&self, command: &ExtensionStmt) -> Result<(), SQLError>;
    fn execute_model_procedure(&self, command: &instances::ModelCommand) -> Result<(), SQLError>;
}

impl dyn ExtensionTransactions + '_ {
    pub(crate) fn grant(
        &self,
        apply: impl FnOnce(&mut privileges::GrantTargets) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let mut targets = privileges::GrantTargets::new(self.script_state().current().is_some());
        apply(&mut targets)?;
        if !targets.is_empty() {
            self.record_grants(&targets)?;
        }
        Ok(())
    }
}

pub trait ExtensionPublication: NamedTupleStorage {
    fn script_state(&self) -> &ScriptState;
    fn installed_extensions(&self) -> InstalledExtensions;
    fn publish_extensions(&self, rows: InstalledExtensions);
    fn model_instances(&self) -> uqa_sql::catalog::extensions::ModelInstances;
    fn model_statistics(&self) -> uqa_sql::catalog::extensions::ModelStatistics;
    fn publish_model_instances(&self, rows: uqa_sql::catalog::extensions::ModelInstances);
    fn publish_model_statistics(&self, rows: uqa_sql::catalog::extensions::ModelStatistics);
    fn memory_model_records(&self) -> uqa_storage::model_records::MemoryModelRecords;
    fn publish_model_records(&self, rows: uqa_storage::model_records::MemoryModelRecords);
    fn model_resources(&self) -> Result<uqa_storage::read_control::StorageReadControl, SQLError>;
    fn initial_privileges(&self) -> uqa_sql::catalog::extensions::InitialPrivileges;
    fn publish_initial_privileges(&self, rows: uqa_sql::catalog::extensions::InitialPrivileges);
}

impl dyn ExtensionPublication + '_ {
    fn change(&self, name: &str, row: Option<StoredExtension>) -> Result<(), SQLError> {
        let current = self.installed_extensions();
        let previous = current.contains_key(name).then_some(name);
        let next = named_tuples::changed(
            current,
            self.named_tuple_storage(),
            previous,
            row.map(|row| (name, row)),
        )?;
        self.publish_extensions(next);
        Ok(())
    }
}

pub(crate) fn remove_initial_grants(
    context: &crate::schema::deletion::CatalogRemovalContext<'_>,
    locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
    targets: &std::collections::BTreeSet<ObjectAddress>,
    roles: &std::collections::BTreeSet<uqa_core::catalog_role::RoleIdentity>,
) -> Result<(), SQLError> {
    if targets.is_empty() {
        return Ok(());
    }
    let snapshot = super::projection::ExtensionSnapshot::capture(&context.catalog)?;
    privileges::change(context.extensions, locks, targets, |object, existing| {
        let Some(existing) = existing else {
            return Ok(None);
        };
        let mut next = existing.clone();
        snapshot.remove_role_grants(object, &mut next, roles)?;
        Ok((!next.is_empty()).then_some(next))
    })
}

pub(crate) fn reassign(
    registry: &dyn ExtensionPublication,
    oid: u32,
    recipient: uqa_sql::catalog::roles::RoleIdentity,
) -> Result<(), SQLError> {
    let rows = registry.installed_extensions();
    let (name, row) = rows.by_oid(oid).ok_or_else(|| {
        SQLError::Internal(format!("missing installation for extension OID {oid}"))
    })?;
    let mut next = row.clone();
    next.owner = recipient;
    registry.change(name, Some(next))
}

pub(crate) fn remove(registry: &dyn ExtensionPublication, oid: u32) -> Result<(), SQLError> {
    let rows = registry.installed_extensions();
    let Some((name, _)) = rows.by_oid(oid) else {
        return Err(SQLError::Internal(format!(
            "missing installation for extension OID {oid}"
        )));
    };
    registry.change(name, None)
}

pub struct ExtensionContext<'a> {
    pub relocation: &'a dyn Fn() -> MemberRelocation<'a>,
    pub objects: ObjectAnnotationContext<'a>,
    pub database: DatabasePrivilegeInquiry<'a>,
    pub roles: RoleLockContext<'a>,
    pub authority: &'a dyn RoutineExecutionAuthority,
    pub writer: &'a dyn SchemaStatementWriter,
    pub registry: &'a dyn ExtensionPublication,
    pub deletion: &'a dyn CatalogRemovalInputs,
    pub notices: &'a dyn CatalogNotices,
    pub statements: &'a dyn RoutineStatements,
    pub session: &'a dyn RoutineInvocationSession,
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

fn missing(name: &str) -> SQLError {
    error("42704", format!("extension \"{name}\" does not exist"))
}

impl ExtensionContext<'_> {
    fn locked(&self, name: &str) -> Result<Option<StoredExtension>, SQLError> {
        named_tuples::with_locked(
            self.roles.session,
            name,
            || self.registry.installed_extensions(),
            missing,
            |row| {
                require_relation_ownership(
                    name,
                    "extension",
                    self.authority
                        .current_user_has_role_identity_privileges(row.owner),
                )?;
                Ok(row.clone())
            },
        )
    }

    fn selected(&self, name: &str) -> Result<StoredExtension, SQLError> {
        self.locked(name)?.ok_or_else(|| missing(name))
    }

    pub fn execute(&self, command: &ExtensionStmt) -> Result<(), SQLError> {
        if self.registry.script_state().current().is_some() {
            return Err(error("0A000", "nested extension commands are not allowed"));
        }
        self.writer.prepare_writer()?;
        match command {
            ExtensionStmt::Create {
                name,
                if_not_exists,
                schema,
                version,
                cascade,
            } => self.install(
                name,
                *if_not_exists,
                schema.as_deref(),
                version.as_deref(),
                *cascade,
            ),
            ExtensionStmt::Update { name, version } => self.update(name, version.as_deref()),
            ExtensionStmt::Member { name, add, target } => self.member(name, *add, target),
            ExtensionStmt::SetSchema { name, schema } => self.move_schema(name, schema),
            ExtensionStmt::Drop {
                names,
                if_exists,
                cascade,
            } => {
                let resources = self.objects.catalog.session.catalog_row_resources()?;
                let control = resources.control();
                let mut addresses = ProductionVec::new(control);
                for name in names {
                    let Some(row) = self.locked(name)? else {
                        if !if_exists {
                            return Err(missing(name));
                        }
                        self.notices.notice(
                            SQLNotice::notice(format!(
                                "extension \"{name}\" does not exist, skipping"
                            ))
                            .with_sqlstate("00000"),
                        );
                        continue;
                    };
                    addresses.push_produced(control.finish(
                        ObjectAddress::whole(EXTENSION_CLASS, row.oid.get()),
                        control.empty_reservation(),
                    )?)?;
                }
                delete_locked_objects(
                    &self.deletion.catalog_removal_context(),
                    &addresses,
                    *cascade,
                )
            }
        }
    }
}
