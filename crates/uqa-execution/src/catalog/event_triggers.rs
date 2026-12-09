//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database event trigger catalog changes.

mod firing;
pub mod persistence;
pub use firing::fire;

use crate::{
    catalog::{
        context::CatalogContext, identity::reserve_new_catalog_oid, projection,
        security::roles::locking::RoleLockContext,
    },
    query::NoticeQueue,
    routines::targets::{RoutineTarget, RoutineTargets},
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
    schema::namespaces::SchemaStatementWriter,
};
use std::{num::NonZeroU32, sync::Arc};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::{
        AlterRoutineKind, EventEnableMode, EventTriggerFilter, EventTriggerStmt,
        ExpressionPseudoType,
    },
    catalog::{
        dependencies::{EVENT_TRIGGER_CLASS, PROCEDURE_CLASS},
        events::{EventTriggerSelection, EventTriggers, StoredEventTrigger},
        named_definitions::StoredDefinition,
        roles::{
            identity::RoleBinding, memberships::role_is_superuser, resolve_role_specification,
            RoleReferenceNames,
        },
    },
    routines::{
        lifecycle::{names::RoutineNameCatalog, routine_name_display},
        security::RoutineExecutionAuthority,
    },
    SQLError, SQLNotice,
};
use uqa_storage::PersistentStorageSession;

pub trait EventTriggerTransactions {
    fn change_event_trigger(&self, statement: &EventTriggerStmt) -> Result<(), SQLError>;
    fn fire_event_triggers(
        &self,
        event: uqa_sql::catalog::events::DatabaseEvent,
        tag: uqa_sql::ast::CommandTag,
    ) -> Result<(), SQLError>;
}

pub trait EventTriggerPublication {
    fn event_triggers(&self) -> EventTriggers;
    fn enable_database_login_events(&self) -> Result<(), SQLError>;
    fn event_trigger_storage(&self) -> Option<PersistentStorageSession>;
    fn publish_event_triggers(&self, definitions: EventTriggers);
}

impl dyn EventTriggerPublication + '_ {
    fn change(
        &self,
        previous: Option<&str>,
        replacement: Option<(&str, StoredEventTrigger)>,
    ) -> Result<(), SQLError> {
        let mut next = self.event_triggers();
        let name = replacement.as_ref().map(|(name, _)| *name);
        if let Some(previous) = previous.filter(|previous| Some(*previous) != name) {
            next.remove(previous)?;
        }
        if let Some((name, row)) = replacement {
            next.insert(name.to_owned(), row)?;
        }
        if let Some(session) = self.event_trigger_storage() {
            let replacement =
                name.map(|name| (name, next.get(name).expect("inserted event trigger")));
            persistence::write(&session, previous, replacement)?;
        }
        self.publish_event_triggers(next);
        Ok(())
    }
}

pub struct EventTriggerContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub writer: &'a dyn SchemaStatementWriter,
    pub roles: RoleLockContext<'a>,
    pub role_names: &'a dyn RoleReferenceNames,
    pub routine_names: &'a dyn RoutineNameCatalog,
    pub authority: &'a dyn RoutineExecutionAuthority,
    pub deletion: &'a dyn crate::schema::deletion::CatalogRemovalInputs,
    pub publication: &'a dyn EventTriggerPublication,
    pub notices: &'a NoticeQueue,
}

fn error(state: &str, message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: state.into(),
        message,
    }
}

fn missing(name: &str) -> SQLError {
    error("42704", format!("event trigger \"{name}\" does not exist"))
}

fn duplicate(name: &str) -> SQLError {
    error("42710", format!("event trigger \"{name}\" already exists"))
}

fn denied(message: String, hint: &str) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42501".into(),
        message,
        detail: None,
        hint: Some(hint.into()),
    }
}

impl RoutineTarget {
    pub(crate) async fn is_event_trigger_handler(
        &self,
        catalog: &crate::catalog::CatalogReadView,
        control: &ProductionControl<'_>,
        work: &mut (impl uqa_sql::catalog::CatalogWork + Send),
    ) -> Result<bool, SQLError> {
        let expected = i64::from(ExpressionPseudoType::EventTrigger as u32);
        match self {
            Self::User(routine) => {
                if routine.def.is_procedure {
                    return Ok(false);
                }
                for parameter in &routine.def.params {
                    control.check()?;
                    work.checkpoint().await?;
                    if uqa_sql::ast::CreateFunction::is_identity_param(parameter) {
                        return Ok(false);
                    }
                }
                let result = projection::catalog_routine_type_oid_with_control(
                    catalog,
                    uqa_sql::routines::declaration::result_type_name(&routine.def),
                    control,
                )?;
                Ok(result == expected)
            }
            Self::Builtin(identity) => Ok(identity.kind == 'f'
                && identity.argument_types.is_empty()
                && projection::builtin_routine_by_oid(i64::from(identity.oid))
                    .is_some_and(|routine| routine.return_type == expected)),
        }
    }
}

impl EventTriggerContext<'_> {
    fn definitions(&self) -> EventTriggers {
        self.catalog
            .catalog_read_view()
            .snapshot()
            .definitions
            .event_triggers
            .as_ref()
            .clone()
    }

    fn lock_name(&self, name: &str) -> Result<(), SQLError> {
        let lock = self.roles.session.acquire_shared_catalog(
            SharedCatalogLock::Name {
                class_id: EVENT_TRIGGER_CLASS,
                name,
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.roles.session.refresh_shared_catalog()?;
        lock.retain();
        Ok(())
    }

    fn with_locked<T>(
        &self,
        name: &str,
        read: impl FnOnce(&StoredEventTrigger) -> Result<T, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        self.lock_name(name)?;
        let Some(oid) = self.definitions().get(name).map(|row| row.oid) else {
            return Ok(None);
        };
        let guard = self.roles.session.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: EVENT_TRIGGER_CLASS,
                oid: oid.get(),
            },
            RelationLockMode::AccessExclusive,
        )?;
        self.roles.session.refresh_shared_catalog()?;
        let current = self.definitions();
        let row = current
            .get(name)
            .filter(|row| row.oid == oid)
            .ok_or_else(|| missing(name))?;
        guard.retain();
        read(row).map(Some)
    }

    fn copy_for_alter(&self, name: &str) -> Result<Produced<StoredEventTrigger>, SQLError> {
        self.with_locked(name, |row| {
            let resources = self.catalog.session.catalog_row_resources()?;
            row.copy_definition(&resources.control())
        })?
        .ok_or_else(|| missing(name))
    }

    fn require_owner(&self, name: &str, row: &StoredEventTrigger) -> Result<(), SQLError> {
        if self
            .authority
            .current_user_has_role_identity_privileges(row.owner)
        {
            return Ok(());
        }
        Err(error(
            "42501",
            format!("must be owner of event trigger {name}"),
        ))
    }

    pub(crate) fn reassign_owner(
        &self,
        name: &str,
        oid: u32,
        owner: &RoleBinding,
    ) -> Result<(), SQLError> {
        let definitions = self.definitions();
        let row = definitions
            .get(name)
            .filter(|row| row.oid.get() == oid)
            .ok_or_else(|| missing(name))?;
        self.change_owner(name, row, owner)
    }

    fn change_owner(
        &self,
        name: &str,
        row: &StoredEventTrigger,
        owner: &RoleBinding,
    ) -> Result<(), SQLError> {
        if owner.identity() == row.owner {
            return Ok(());
        }
        self.require_owner(name, row)?;
        self.roles.lock(owner, RelationLockMode::AccessShare)?;
        if !role_is_superuser(&self.roles.roles.role_definitions(), owner) {
            return Err(denied(
                format!("permission denied to change owner of event trigger \"{name}\""),
                "The owner of an event trigger must be a superuser.",
            ));
        }
        let resources = self.catalog.session.catalog_row_resources()?;
        let (mut row, _allocation) = row.copy_definition(&resources.control())?.into_parts();
        row.owner = owner.identity();
        self.publication.change(Some(name), Some((name, row)))
    }

    fn handler(&self, name: &str) -> Result<NonZeroU32, SQLError> {
        let view = self.catalog.catalog_read_view();
        let targets =
            RoutineTargets::collect(&view.snapshot().definitions.sql_user_functions, &view)?;
        let selected = targets.named(
            &view,
            self.routine_names,
            name,
            Some(&[]),
            AlterRoutineKind::Function,
        )?;
        let oid = targets.identities[selected].oid;
        let guard = self.roles.session.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: PROCEDURE_CLASS,
                oid,
            },
            RelationLockMode::AccessShare,
        )?;
        self.roles.session.refresh_shared_catalog()?;
        let refreshed = self.catalog.catalog_read_view();
        let target = match &targets.targets[selected] {
            RoutineTarget::User(original) => {
                let current = refreshed
                    .sql_function_by_oid(oid)?
                    .filter(|current| current.def.object_id == original.def.object_id)
                    .ok_or_else(|| {
                        error(
                            "42883",
                            format!("function {}() does not exist", routine_name_display(name)),
                        )
                    })?;
                RoutineTarget::User(Arc::clone(current))
            }
            RoutineTarget::Builtin(builtin) => RoutineTarget::Builtin(*builtin),
        };
        let expected = ExpressionPseudoType::EventTrigger;
        let resources = self.catalog.session.catalog_row_resources()?;
        if !crate::catalog::selection_work::inline(target.is_event_trigger_handler(
            &refreshed,
            &resources.control(),
            &mut (),
        ))? {
            return Err(error(
                "42P17",
                format!(
                    "function {} must return type {}",
                    routine_name_display(name),
                    expected.name()
                ),
            ));
        }
        guard.retain();
        NonZeroU32::new(oid)
            .ok_or_else(|| SQLError::Internal("zero event trigger function OID".into()))
    }

    fn create(
        &self,
        name: &str,
        event: &str,
        filters: &[EventTriggerFilter],
        function: &str,
    ) -> Result<(), SQLError> {
        if !self.authority.current_user_is_superuser() {
            return Err(denied(
                format!("permission denied to create event trigger \"{name}\""),
                "Must be superuser to create an event trigger.",
            ));
        }
        let resources = self.catalog.session.catalog_row_resources()?;
        let selection = EventTriggerSelection::resolve(event, filters, &resources.control())?;
        self.lock_name(name)?;
        if self.definitions().contains_key(name) {
            return Err(duplicate(name));
        }
        let function_oid = self.handler(function)?;
        let owner = self.roles.bind(&self.role_names.current_role())?;
        self.roles.lock(&owner, RelationLockMode::AccessShare)?;
        let class = uqa_sql::schema::constraint_metadata::CatalogOidClass::EventTrigger;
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
        let oid = u32::try_from(oid)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal("invalid event trigger OID allocation".into()))?;
        let (selection, _reservation) = selection.into_parts();
        if selection.event == uqa_sql::catalog::events::DatabaseEvent::Login {
            self.publication.enable_database_login_events()?;
        }
        self.publication.change(
            None,
            Some((
                name,
                StoredEventTrigger {
                    oid,
                    owner: owner.identity(),
                    function_oid,
                    enabled: EventEnableMode::default(),
                    selection,
                },
            )),
        )
    }

    pub fn execute(&self, statement: &EventTriggerStmt) -> Result<(), SQLError> {
        self.writer.prepare_writer()?;
        match statement {
            EventTriggerStmt::Create {
                name,
                event,
                filters,
                function,
            } => self.create(name, event, filters, function),
            EventTriggerStmt::SetEnabled { name, mode } => {
                let (mut row, _allocation) = self.copy_for_alter(name)?.into_parts();
                self.require_owner(name, &row)?;
                row.enabled = *mode;
                if row.selection.event == uqa_sql::catalog::events::DatabaseEvent::Login
                    && *mode != EventEnableMode::Disabled
                {
                    self.publication.enable_database_login_events()?;
                }
                self.publication.change(Some(name), Some((name, row)))
            }
            EventTriggerStmt::Rename { name, new_name } => {
                let (row, _allocation) = self.copy_for_alter(name)?.into_parts();
                self.require_owner(name, &row)?;
                self.lock_name(new_name)?;
                if self.definitions().contains_key(new_name) {
                    return Err(duplicate(new_name));
                }
                self.publication.change(Some(name), Some((new_name, row)))
            }
            EventTriggerStmt::Owner { name, owner } => {
                let owner = self
                    .roles
                    .bind(&resolve_role_specification(self.role_names, owner))?;
                self.with_locked(name, |row| self.change_owner(name, row, &owner))?
                    .ok_or_else(|| missing(name))
            }
            EventTriggerStmt::Drop {
                names,
                if_exists,
                cascade,
            } => {
                let resources = self.catalog.session.catalog_row_resources()?;
                let control = resources.control();
                let mut addresses = ProductionVec::new(control);
                for name in names {
                    let Some(oid) = self.with_locked(name, |row| {
                        self.require_owner(name, row)?;
                        Ok(row.oid)
                    })?
                    else {
                        if !if_exists {
                            return Err(missing(name));
                        }
                        self.notices.push(SQLNotice::notice(format!(
                            "event trigger \"{name}\" does not exist, skipping"
                        )));
                        continue;
                    };
                    let address = uqa_sql::catalog::dependencies::ObjectAddress::whole(
                        EVENT_TRIGGER_CLASS,
                        oid.get(),
                    );
                    addresses
                        .push_produced(control.finish(address, control.empty_reservation())?)?;
                }
                crate::schema::deletion::delete_locked_objects(
                    &self.deletion.catalog_removal_context(),
                    &addresses,
                    *cascade,
                )
            }
        }
    }
}

pub(crate) fn remove(
    publication: &dyn EventTriggerPublication,
    name: &str,
    oid: u32,
) -> Result<(), SQLError> {
    if publication
        .event_triggers()
        .get(name)
        .is_none_or(|row| row.oid.get() != oid)
    {
        return Ok(());
    }
    publication.change(Some(name), None)
}
