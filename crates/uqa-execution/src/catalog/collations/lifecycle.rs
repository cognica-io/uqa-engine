//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Collation definitions, names and ownership share the transaction that publishes their catalog rows.

mod creation;
use super::{publish, CollationPublication};
use crate::{
    catalog::{
        context::CatalogContext, namespaces, notices::CatalogNotices, projection::NamespacedObject,
        security::roles::locking::RoleLockContext,
    },
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
    schema::{
        deletion::{perform_deletion, CatalogRemovalInputs},
        namespaces::{relations::RelationCreationContext, SchemaStatementWriter},
    },
};
use uqa_core::{memory::ProductionControl, CancellationToken, RelationIdentity};
use uqa_sql::{
    ast::{AlterCollationAction, CollationStmt},
    catalog::{
        collations::{
            registry::{CollationChange, CollationRef},
            DEFAULT_COLLATION_OID,
        },
        dependencies::{ObjectAddress, COLLATION_CLASS},
        roles::{
            memberships::role_inherits_with_control, require_set_role, resolve_role_specification,
            RoleIdentity,
        },
        security::{ownership::require_relation_ownership, schema::SchemaACLPrivilege},
        temporary_namespace::is_temporary_schema_name,
    },
    SQLError, SQLNotice,
};

pub trait CollationTransactions {
    fn execute_collation(&self, stmt: &CollationStmt) -> Result<(), SQLError>;
}

pub struct CollationContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub creation: RelationCreationContext<'a>,
    pub publication: &'a dyn CollationPublication,
    pub writer: &'a dyn SchemaStatementWriter,
    pub deletion: &'a dyn CatalogRemovalInputs,
    pub notices: &'a dyn CatalogNotices,
    pub cancellation: &'a CancellationToken,
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

impl CollationContext<'_> {
    pub fn execute(&self, stmt: &CollationStmt) -> Result<(), SQLError> {
        let definitions = self.publication.collation_definitions();
        let control =
            ProductionControl::new(definitions.budget(), self.cancellation, self.cancellation);
        self.writer.prepare_writer()?;
        match stmt {
            CollationStmt::Create {
                name,
                options,
                if_not_exists,
            } => self.create(name, options, *if_not_exists, &control),
            CollationStmt::Alter { name, action } => self.alter(name, action, &control),
            CollationStmt::Drop {
                names,
                if_exists,
                cascade,
            } => self.drop_objects(names, *if_exists, *cascade, &control),
        }
    }

    fn publish_row(&self, row: CollationRef<'_>) -> Result<(), SQLError> {
        let mut definitions = self.publication.collation_definitions();
        definitions.define(row, self.cancellation)?;
        publish(
            self.publication,
            definitions,
            row.oid,
            is_temporary_schema_name(row.schema),
        )
    }

    fn lock_name(&self, qualified: &str) -> Result<(), SQLError> {
        let guard = self.creation.locks.acquire_shared_catalog(
            SharedCatalogLock::Name {
                class_id: COLLATION_CLASS,
                name: qualified,
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.creation.locks.refresh_shared_catalog()?;
        guard.retain();
        Ok(())
    }

    fn lock_object(
        &self,
        name: &[String],
        mode: RelationLockMode,
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        NamespacedObject::Collation.lock(&self.catalog, self.creation.locks, name, mode, control)
    }

    fn require_owner(
        &self,
        entry: CollationRef<'_>,
        display: &str,
        schema_owner_may_drop: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let view = self.catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let current = self.catalog.current_role();
        let owns = |owner: &RoleIdentity| {
            role_inherits_with_control(
                &definitions.roles,
                &definitions.role_memberships,
                &current,
                owner,
                control,
            )
        };
        if owns(&entry.owner)? {
            return Ok(());
        }
        if schema_owner_may_drop {
            if let Some(schema) = self.catalog.schema_security_for_privilege(entry.schema) {
                if owns(&schema.role_owner)? {
                    return Ok(());
                }
            }
        }
        require_relation_ownership(display, "collation", false)
    }

    fn alter(
        &self,
        name: &[String],
        action: &AlterCollationAction,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let role_locks = RoleLockContext {
            roles: self.creation.roles,
            session: self.creation.locks,
        };
        let new_owner = match action {
            AlterCollationAction::OwnerTo(spec) => {
                let bound =
                    role_locks.bind(&resolve_role_specification(self.creation.names, spec))?;
                role_locks.lock(&bound, RelationLockMode::AccessShare)?;
                Some(bound)
            }
            _ => None,
        };
        let oid = self.lock_object(name, RelationLockMode::AccessExclusive, control)?;
        let definitions = self.publication.collation_definitions();
        let row = definitions
            .collation(oid)
            .ok_or_else(|| NamespacedObject::Collation.missing(name, control))?;
        match action {
            AlterCollationAction::RefreshVersion => {
                if i64::from(oid) == DEFAULT_COLLATION_OID {
                    return Err(SQLError::Diagnostic {
                        sqlstate: "XX000".into(),
                        message: "cannot refresh version of default collation".into(),
                        detail: None,
                        hint: Some(
                            "Use ALTER DATABASE ... REFRESH COLLATION VERSION instead.".into(),
                        ),
                    });
                }
                self.require_owner(row, &name.join("."), false, control)?;
                self.refresh_version(row, control)
            }
            AlterCollationAction::RenameTo(new_name) => {
                self.require_owner(row, row.name, false, control)?;
                self.creation.ensure_namespace_create(row.schema)?;
                self.rename(row, row.schema, new_name, control)
            }
            AlterCollationAction::SetSchema(new_schema) => {
                let destination = self
                    .creation
                    .relocation_target(&RelationIdentity::new(new_schema, row.name))?;
                if destination.schema == row.schema {
                    return Ok(());
                }
                uqa_sql::schema::namespaces::check_set_namespace(
                    row.schema,
                    &destination.schema,
                    false,
                    &self.creation.state.temporary_schema_name(),
                )?;
                self.require_owner(row, row.name, false, control)?;
                self.rename(row, &destination.schema, row.name, control)
            }
            AlterCollationAction::OwnerTo(_) => {
                let new_owner = new_owner
                    .as_ref()
                    .expect("OWNER TO binds its role before the object");
                self.change_owner(row, new_owner, control)
            }
        }
    }

    pub(crate) fn reassign_owner(
        &self,
        oid: u32,
        owner: &uqa_sql::catalog::roles::identity::RoleBinding,
    ) -> Result<(), SQLError> {
        let definitions = self.publication.collation_definitions();
        let row = definitions
            .collation(oid)
            .ok_or_else(|| error("42704", "collation disappeared during owner transfer"))?;
        let control =
            ProductionControl::new(definitions.budget(), self.cancellation, self.cancellation);
        self.change_owner(row, owner, &control)
    }

    fn change_owner(
        &self,
        row: CollationRef<'_>,
        new_owner: &uqa_sql::catalog::roles::identity::RoleBinding,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let owner = new_owner.identity();
        if owner == row.owner {
            return Ok(());
        }
        let view = self.catalog.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        let current = self.catalog.current_role();
        if !uqa_sql::catalog::roles::memberships::role_is_superuser(&definitions.roles, &current) {
            self.require_owner(row, row.name, false, control)?;
            require_set_role(
                &definitions.roles,
                &definitions.role_memberships,
                &current,
                new_owner.require_name(&definitions.roles)?,
            )?;
            namespaces::require_schema_privilege_with_control(
                &view,
                &self.creation.state.temporary_schema_name(),
                row.schema,
                &owner,
                SchemaACLPrivilege::Create,
                control,
            )?;
        }
        self.publish_row(CollationRef { owner, ..row })
    }

    fn rename(
        &self,
        row: CollationRef<'_>,
        schema: &str,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.lock_name(&RelationIdentity::new(schema, name).qualified_name())?;
        let definitions = self.publication.collation_definitions();
        if let Some(existing) = definitions.collation_named(schema, name, control)? {
            let encoding = if existing.definition.encoding == -1 {
                ""
            } else {
                " for encoding \"UTF8\""
            };
            return Err(error(
                "42710",
                format!("collation \"{name}\"{encoding} already exists in schema \"{schema}\""),
            ));
        }
        self.publish_row(CollationRef {
            schema,
            name,
            ..row
        })
    }

    pub fn relocate_schema(&self, old: &str, new: &str) -> Result<(), SQLError> {
        let original = self.publication.collation_definitions();
        for (&oid, change) in &original {
            self.cancellation.check()?;
            if !matches!(change, CollationChange::Defined(stored) if stored.identity.schema == old)
            {
                continue;
            }
            let lock = self.creation.locks.acquire_shared_catalog(
                SharedCatalogLock::Object {
                    class_id: COLLATION_CLASS,
                    oid,
                },
                RelationLockMode::AccessExclusive,
            )?;
            self.creation.locks.refresh_shared_catalog()?;
            let definitions = self.publication.collation_definitions();
            if let Some(row) = definitions.collation(oid).filter(|row| row.schema == old) {
                lock.retain();
                self.publish_row(CollationRef { schema: new, ..row })?;
            }
        }
        Ok(())
    }

    fn drop_objects(
        &self,
        names: &[Vec<String>],
        if_exists: bool,
        cascade: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let mut originals = Vec::with_capacity(names.len());
        for name in names {
            let oid = match self.lock_object(name, RelationLockMode::AccessExclusive, control) {
                Ok(oid) => oid,
                Err(err) if if_exists && matches!(err.sqlstate(), Some("42704" | "3F000")) => {
                    let message = if err.sqlstate() == Some("3F000") {
                        format!("{err}, skipping")
                    } else {
                        format!("collation \"{}\" does not exist, skipping", name.join("."))
                    };
                    self.notices.notice(SQLNotice::notice(message));
                    continue;
                }
                Err(err) => return Err(err),
            };
            let registry = self.publication.collation_definitions();
            let row = registry
                .collation(oid)
                .ok_or_else(|| NamespacedObject::Collation.missing(name, control))?;
            self.require_owner(row, &name.join("."), true, control)?;
            originals.push(ObjectAddress::whole(COLLATION_CLASS, oid));
        }
        perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| Ok(originals.clone()),
            cascade,
        )
    }
}
