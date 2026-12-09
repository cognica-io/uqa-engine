//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve analysis targets, retain their logical locks and recheck identities after waits.

pub mod indexes;
pub mod reservoir;
pub mod values;

use uqa_sql::{
    catalog::resolution::RelationLookupMode,
    maintenance::{MaintenanceCommand, VacuumPrivileges},
    SQLError,
};
use uqa_storage::StorageBackendResult;

use crate::row_locks::{
    binding::{bind_relation_scoped, lock_table_identity, RelationBinding, RelationLockSession},
    RelationLockMode,
};
use std::borrow::Cow;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalyzeTarget {
    pub name: String,
    pub object_id: [u8; 16],
    pub partitioned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectedAnalyzeTarget {
    Named(AnalyzeTarget),
    Discovered(AnalyzeTarget),
}

pub trait AnalyzeCatalog {
    fn resolve(
        &self,
        name: &str,
        mode: RelationLookupMode,
    ) -> Result<Option<AnalyzeTarget>, SQLError>;
    fn all_tables(&self) -> Vec<AnalyzeTarget>;
    fn current_target(&self, object_id: [u8; 16]) -> Option<AnalyzeTarget>;
    fn descendants(&self, name: &str) -> Result<Vec<AnalyzeTarget>, SQLError>;
}

pub trait AnalyzeNotices {
    fn notice(&self, notice: uqa_sql::SQLNotice);
}

pub struct AnalyzeContext<'a> {
    pub catalog: &'a dyn AnalyzeCatalog,
    pub locks: &'a dyn RelationLockSession,
    pub notices: &'a dyn AnalyzeNotices,
    pub privileges: Option<&'a dyn VacuumPrivileges>,
}

fn with_requested<R>(
    context: &AnalyzeContext<'_>,
    name: &str,
    select: impl FnOnce(AnalyzeTarget) -> Result<R, SQLError>,
) -> Result<R, SQLError> {
    let (current, _lock) = bind_relation_scoped(
        context.locks,
        |_| RelationLockMode::AccessShare,
        false,
        || {
            Ok(context
                .catalog
                .resolve(name, RelationLookupMode::Dynamic)?
                .map(|target| RelationBinding {
                    name: target.name.clone(),
                    object_id: Some(target.object_id),
                    value: target,
                }))
        },
        |_| Ok(()),
    )?
    .ok_or_else(|| SQLError::UnknownTable(name.into()))?;
    select(current.value)
}

/// Freeze every requested object's identity before analysis starts. Each relation takes its
/// own maintenance lock when it is processed. ONLY limits the list of statistics targets.
pub fn select_named_targets(
    context: &AnalyzeContext<'_>,
    name: &str,
    descendants: bool,
    command: MaintenanceCommand,
) -> Result<Vec<SelectedAnalyzeTarget>, SQLError> {
    with_requested(context, name, |root| {
        let mut selected = Vec::new();
        let allowed = match context.privileges {
            Some(privileges) => privileges.permits_maintenance(&root.name, command)?,
            None => true,
        };
        if matches!(command, MaintenanceCommand::Vacuum) && root.partitioned && !descendants {
            let identity = uqa_core::RelationIdentity::from_legacy_name(&root.name)
                .map_err(SQLError::Internal)?;
            context.notices.notice(uqa_sql::SQLNotice::warning(format!(
                "VACUUM ONLY of partitioned table \"{}\" has no effect",
                identity.name
            )));
        }
        let children = if descendants {
            context.catalog.descendants(&root.name)?
        } else {
            Vec::new()
        };
        let root_id = root.object_id;
        if allowed {
            selected.push(SelectedAnalyzeTarget::Named(root));
        }
        selected.extend(
            children
                .into_iter()
                .filter(|child| child.object_id != root_id)
                .map(SelectedAnalyzeTarget::Discovered),
        );
        Ok(selected)
    })
}

/// Lock the selected object, following a rename but never adopting a replacement with the same name. Transaction and savepoint adapters retain the acquisitions.
fn lock_identity(
    context: &AnalyzeContext<'_>,
    target: &AnalyzeTarget,
    mode: RelationLockMode,
    warn_missing: Option<MaintenanceCommand>,
) -> Result<Option<AnalyzeTarget>, SQLError> {
    let current = lock_table_identity(
        context.locks,
        Cow::Borrowed(target),
        |relation| relation.name.as_str(),
        || {
            Ok(context
                .catalog
                .current_target(target.object_id)
                .map(Cow::Owned))
        },
        mode,
        false,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    if current.is_none() {
        if let Some(command) = warn_missing {
            let relation = uqa_core::RelationIdentity::from_legacy_name(&target.name)
                .map_err(SQLError::Internal)?;
            context.notices.notice(
                uqa_sql::SQLNotice::warning(format!(
                    "skipping {} of \"{}\" --- relation no longer exists",
                    command.name(),
                    relation.name
                ))
                .with_sqlstate("42P01"),
            );
        }
    }
    Ok(current.map(Cow::into_owned))
}

/// Lock every descendant currently in `parent_name`'s hierarchy under `ACCESS SHARE`,
/// retrying enumeration if a child is renamed or dropped between enumeration and locking.
pub fn lock_descendants(
    context: &AnalyzeContext<'_>,
    parent_name: &str,
) -> Result<Vec<String>, SQLError> {
    let mut locked = std::collections::HashSet::<(String, [u8; 16])>::new();
    loop {
        let mut settled = true;
        let members = context.catalog.descendants(parent_name)?;
        for member in &members {
            if member.name == parent_name {
                continue;
            }
            let key = (member.name.clone(), member.object_id);
            if locked.contains(&key) {
                continue;
            }
            match lock_identity(context, member, RelationLockMode::AccessShare, None)? {
                Some(current) => {
                    let renamed = current.name != member.name;
                    locked.insert((current.name, current.object_id));
                    if renamed {
                        settled = false;
                        break;
                    }
                }
                None => {
                    settled = false;
                    break;
                }
            }
        }
        if settled {
            return Ok(members.into_iter().map(|member| member.name).collect());
        }
    }
}

pub fn admit_target(
    context: &AnalyzeContext<'_>,
    selection: SelectedAnalyzeTarget,
    command: MaintenanceCommand,
    mode: RelationLockMode,
) -> Result<Option<AnalyzeTarget>, SQLError> {
    let (target, named) = match selection {
        SelectedAnalyzeTarget::Named(target) => (target, true),
        SelectedAnalyzeTarget::Discovered(target) => (target, false),
    };
    let target = lock_identity(context, &target, mode, named.then_some(command))?;
    if let (Some(target), Some(privileges)) = (&target, context.privileges) {
        if !privileges.permits_maintenance(&target.name, command)? {
            return Ok(None);
        }
    }
    Ok(target)
}

/// Select the relation under its own ANALYZE lock. The inherited sample takes the child locks after the local sample.
pub fn prepare_requested_target(
    context: &AnalyzeContext<'_>,
    name: &str,
) -> Result<Option<AnalyzeTarget>, SQLError> {
    let selected = with_requested(context, name, Ok)?;
    admit_target(
        context,
        SelectedAnalyzeTarget::Named(selected),
        MaintenanceCommand::Analyze,
        RelationLockMode::ShareUpdateExclusive,
    )
}

pub fn prepare_targets(
    context: &AnalyzeContext<'_>,
    requested: Option<&str>,
) -> Result<Vec<AnalyzeTarget>, SQLError> {
    let selected = match requested {
        Some(name) => vec![SelectedAnalyzeTarget::Named(with_requested(
            context, name, Ok,
        )?)],
        None => context
            .catalog
            .all_tables()
            .into_iter()
            .map(SelectedAnalyzeTarget::Discovered)
            .collect(),
    };
    let mut targets = Vec::with_capacity(selected.len());
    for target in selected {
        let Some(target) = admit_target(
            context,
            target,
            MaintenanceCommand::Analyze,
            RelationLockMode::ShareUpdateExclusive,
        )?
        else {
            continue;
        };
        // PostgreSQL collects inherited statistics for a parent table even under ANALYZE ONLY,
        // so every descendant source takes ACCESS SHARE under its settled identity.
        lock_descendants(context, &target.name)?;
        targets.push(target);
    }
    Ok(targets)
}

/// Automatic maintenance may discover that its previously enumerated table has disappeared before collection begins.
pub fn prepare_optional_target(
    context: &AnalyzeContext<'_>,
    requested: &str,
) -> Result<Option<AnalyzeTarget>, SQLError> {
    let Some(target) = context
        .catalog
        .resolve(requested, RelationLookupMode::Bound)?
    else {
        return Ok(None);
    };
    lock_identity(
        context,
        &target,
        RelationLockMode::ShareUpdateExclusive,
        None,
    )
}

pub fn run_locked_targets(
    targets: &[AnalyzeTarget],
    mut analyze: impl FnMut(&str) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    for target in targets {
        analyze(&target.name)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
