//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain relation locks only after refreshing and revalidating the selected identity.

use super::{RelationLockMode, ScopedRelationLock};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::SQLError;

pub trait RelationLockSession {
    fn acquire(
        &self,
        name: &str,
        mode: RelationLockMode,
        nowait: bool,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError>;
    fn refresh_after_wait(&self) -> Result<(), SQLError>;
}

/// Definition writers acquire and revalidate logical locks before physical write admission.
pub trait RelationDefinitionSession: RelationLockSession {
    fn prepare_definition_write(&self) -> Result<(), SQLError>;
}

pub trait RelationLockCatalog {
    fn relation_object_id(&self, name: &str) -> Result<Option<[u8; 16]>, SQLError>;
    fn relation_object_id_with_control(
        &self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<[u8; 16]>, SQLError>;
    fn table_name_with_control(
        &self,
        object_id: [u8; 16],
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<String>>, SQLError>;
    /// The `pg_class` OID of a table, view, materialized view or foreign table, which addresses its catalog tuple.
    fn relation_catalog_oid(&self, name: &str) -> Result<Option<u32>, SQLError>;
    fn table_name(&self, object_id: [u8; 16]) -> Option<String>;
    /// The current name of the table, view, materialized view, sequence or foreign table with the object identity.
    fn relation_name(&self, object_id: [u8; 16]) -> Option<String>;
}

pub struct RelationBinding<T> {
    pub name: String,
    pub object_id: Option<[u8; 16]>,
    pub value: T,
}

pub(crate) enum RelationLockOutcome<T> {
    Acquired(T),
    Missing,
    WouldBlock(String),
}

impl<T> RelationLockOutcome<T> {
    pub(crate) fn into_optional(self) -> Result<Option<T>, SQLError> {
        match self {
            Self::Acquired(value) => Ok(Some(value)),
            Self::Missing => Ok(None),
            Self::WouldBlock(name) => Err(lock_unavailable(&name)),
        }
    }
}

fn lock_unavailable(name: &str) -> SQLError {
    let local = uqa_core::RelationIdentity::parse_reference(name)
        .map_or_else(|_| name.to_string(), |(_, local)| local);
    SQLError::Routine {
        sqlstate: "55P03".into(),
        message: format!("could not obtain lock on relation \"{local}\""),
    }
}

pub fn acquire_relation<'a>(
    session: &'a dyn RelationLockSession,
    name: &str,
    mode: RelationLockMode,
    nowait: bool,
) -> Result<ScopedRelationLock<'a>, SQLError> {
    session
        .acquire(name, mode, nowait)?
        .ok_or_else(|| lock_unavailable(name))
}

/// Lock a relation by its object identity, as `PostgreSQL` locks relations by OID: a relation renamed while the lock waited is followed to its new name, and the lock on the old name, which another relation may use now, is released. Returns the locked name, or `None` if the relation was removed while the lock waited.
pub fn lock_any_relation_identity(
    catalog: &dyn RelationLockCatalog,
    session: &dyn RelationLockSession,
    name: String,
    object_id: [u8; 16],
    mode: RelationLockMode,
) -> Result<Option<String>, SQLError> {
    lock_table_identity(
        session,
        name,
        String::as_str,
        || Ok(catalog.relation_name(object_id)),
        mode,
        false,
        &ProductionControl::uncontrolled(),
    )
}

/// A wait can change both the name's identity and the same object's definition or privileges. Resolve and validate again before retaining the provisional lock; a changed identity releases that acquisition before retrying.
pub fn bind_relation<T>(
    session: &dyn RelationLockSession,
    mode: RelationLockMode,
    nowait: bool,
    resolve: impl FnMut() -> Result<Option<RelationBinding<T>>, SQLError>,
    validate: impl FnMut(&RelationBinding<T>) -> Result<(), SQLError>,
) -> Result<Option<RelationBinding<T>>, SQLError> {
    bind_relation_with_mode(session, |_| mode, nowait, resolve, validate)
}

/// Select the lock from the resolved relation kind and repeat that choice if a wait replaces the target.
pub fn bind_relation_with_mode<T>(
    session: &dyn RelationLockSession,
    mode: impl Fn(&RelationBinding<T>) -> RelationLockMode,
    nowait: bool,
    resolve: impl FnMut() -> Result<Option<RelationBinding<T>>, SQLError>,
    validate: impl FnMut(&RelationBinding<T>) -> Result<(), SQLError>,
) -> Result<Option<RelationBinding<T>>, SQLError> {
    let selected =
        bind_relation_scoped(session, mode, nowait, resolve, validate)?.into_optional()?;
    Ok(selected.map(|(binding, lock)| {
        lock.retain();
        binding
    }))
}

/// Keep the checked binding protected while its caller enumerates related objects or retains the lock for its transaction.
pub(crate) fn bind_relation_scoped<T>(
    session: &dyn RelationLockSession,
    mode: impl Fn(&RelationBinding<T>) -> RelationLockMode,
    nowait: bool,
    mut resolve: impl FnMut() -> Result<Option<RelationBinding<T>>, SQLError>,
    mut validate: impl FnMut(&RelationBinding<T>) -> Result<(), SQLError>,
) -> Result<RelationLockOutcome<(RelationBinding<T>, ScopedRelationLock<'_>)>, SQLError> {
    loop {
        let Some(initial) = resolve()? else {
            return Ok(RelationLockOutcome::Missing);
        };
        validate(&initial)?;
        let lock_mode = mode(&initial);
        let guard = session.acquire(&initial.name, lock_mode, nowait)?;
        session.refresh_after_wait()?;
        let Some(current) = resolve()? else {
            return Ok(RelationLockOutcome::Missing);
        };
        if initial.name == current.name
            && initial.object_id == current.object_id
            && lock_mode == mode(&current)
        {
            let Some(guard) = guard else {
                return Ok(RelationLockOutcome::WouldBlock(current.name));
            };
            validate(&current)?;
            return Ok(RelationLockOutcome::Acquired((current, guard)));
        }
    }
}

/// Inherited members retain their original identity through a concurrent rename. A dropped member is skipped; a reused old name never substitutes for that member.
pub fn lock_descendants(
    catalog: &dyn RelationLockCatalog,
    session: &dyn RelationLockSession,
    names: impl Iterator<Item = String>,
    mode: RelationLockMode,
    nowait: bool,
) -> Result<(), SQLError> {
    let targets = names
        .map(|name| {
            catalog
                .relation_object_id(&name)
                .map(|id| id.map(|id| (name, id)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (name, object_id) in targets.into_iter().flatten() {
        lock_relation_identity(catalog, session, name, object_id, mode, nowait)?;
    }
    Ok(())
}

/// Return the current locked name of the original table, or None if it was removed.
pub fn lock_relation_identity(
    catalog: &dyn RelationLockCatalog,
    session: &dyn RelationLockSession,
    name: String,
    object_id: [u8; 16],
    mode: RelationLockMode,
    nowait: bool,
) -> Result<Option<String>, SQLError> {
    lock_table_identity(
        session,
        name,
        String::as_str,
        || Ok(catalog.table_name(object_id)),
        mode,
        nowait,
        &ProductionControl::uncontrolled(),
    )
}

pub(crate) fn lock_table_identity<T>(
    session: &dyn RelationLockSession,
    name: T,
    as_name: impl Fn(&T) -> &str,
    current_name: impl FnMut() -> Result<Option<T>, SQLError>,
    mode: RelationLockMode,
    nowait: bool,
    control: &ProductionControl<'_>,
) -> Result<Option<T>, SQLError> {
    acquire_table_identity(session, name, as_name, current_name, mode, nowait, control)?
        .into_optional()
}

/// Distinguish a genuinely busy, still-selected table from one removed or renamed during admission.
pub(crate) fn acquire_table_identity<T>(
    session: &dyn RelationLockSession,
    mut name: T,
    as_name: impl Fn(&T) -> &str,
    mut current_name: impl FnMut() -> Result<Option<T>, SQLError>,
    mode: RelationLockMode,
    nowait: bool,
    control: &ProductionControl<'_>,
) -> Result<RelationLockOutcome<T>, SQLError> {
    loop {
        control.check()?;
        let acquired = session.acquire(as_name(&name), mode, nowait)?;
        session.refresh_after_wait()?;
        let Some(current) = current_name()? else {
            return Ok(RelationLockOutcome::Missing);
        };
        if as_name(&current) == as_name(&name) {
            let Some(acquired) = acquired else {
                return Ok(RelationLockOutcome::WouldBlock(
                    as_name(&current).to_owned(),
                ));
            };
            acquired.retain();
            return Ok(RelationLockOutcome::Acquired(current));
        }
        name = current;
    }
}

/// Resolve every selected descendant before the first wait, then retain each original identity through rename or removal. Scratch and renamed spellings keep the invoking allowance.
pub fn lock_descendants_with_control<'a>(
    catalog: &dyn RelationLockCatalog,
    session: &dyn RelationLockSession,
    names: impl Iterator<Item = &'a str>,
    mode: RelationLockMode,
    nowait: bool,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    control.check()?;
    let mut targets = ProductionVec::new(*control);
    for name in names {
        if let Some(object_id) = catalog.relation_object_id_with_control(name, control)? {
            targets.push_copy((name, object_id))?;
        }
    }
    for (name, object_id) in targets.iter() {
        lock_table_identity(
            session,
            control.copy_text(name)?,
            |name| name.as_str(),
            || catalog.table_name_with_control(*object_id, control),
            mode,
            nowait,
            control,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
