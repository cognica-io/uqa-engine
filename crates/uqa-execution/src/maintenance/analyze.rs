//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve analysis targets, retain their logical locks and recheck identities after waits.

pub mod extended;
pub mod indexes;
pub mod reservoir;
pub mod sample;
pub mod values;

use uqa_sql::{
    catalog::resolution::RelationLookupMode,
    maintenance::{MaintenanceCommand, MaintenanceRequest, VacuumPrivileges},
    SQLError,
};
use uqa_storage::StorageBackendResult;

use crate::row_locks::{
    binding::{
        acquire_table_identity, bind_relation_scoped, RelationBinding, RelationLockOutcome,
        RelationLockSession,
    },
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

    /// Catalogs with inheritance supply the direct parents for ordering implicit relation locks. Flat catalogs have no dependencies.
    fn inheritance_parents(&self, _relation: &uqa_core::RelationIdentity) -> Vec<String> {
        Vec::new()
    }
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
    request: MaintenanceRequest,
    select: impl FnOnce(AnalyzeTarget) -> Result<R, SQLError>,
) -> Result<Option<R>, SQLError> {
    let outcome = bind_relation_scoped(
        context.locks,
        |_| RelationLockMode::AccessShare,
        request.skip_locked,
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
    )?;
    match outcome {
        RelationLockOutcome::Acquired((current, _lock)) => select(current.value).map(Some),
        RelationLockOutcome::Missing => Err(SQLError::UnknownTable(name.into())),
        RelationLockOutcome::WouldBlock(name) => {
            warn_skipped(
                context,
                request.command,
                &name,
                "55P03",
                "lock not available",
            )?;
            Ok(None)
        }
    }
}

fn warn_skipped(
    context: &AnalyzeContext<'_>,
    command: MaintenanceCommand,
    name: &str,
    sqlstate: &'static str,
    reason: &str,
) -> Result<(), SQLError> {
    let (_, local) =
        uqa_core::RelationIdentity::parse_reference(name).map_err(SQLError::Internal)?;
    context.notices.notice(
        uqa_sql::SQLNotice::warning(format!(
            "skipping {} of \"{local}\" --- {reason}",
            command.name()
        ))
        .with_sqlstate(sqlstate),
    );
    Ok(())
}

/// Freeze every requested object's identity before analysis starts. Each relation takes its
/// own maintenance lock when it is processed. ONLY limits the list of statistics targets.
pub fn select_named_targets(
    context: &AnalyzeContext<'_>,
    name: &str,
    descendants: bool,
    request: impl Into<MaintenanceRequest>,
) -> Result<Vec<SelectedAnalyzeTarget>, SQLError> {
    let request = request.into();
    let command = request.command;
    with_requested(context, name, request, |root| {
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
    .map(Option::unwrap_or_default)
}

/// Lock the selected object, following a rename but never adopting a replacement with the same name. Transaction and savepoint adapters retain the acquisitions.
pub(super) fn lock_identity(
    context: &AnalyzeContext<'_>,
    target: &AnalyzeTarget,
    mode: RelationLockMode,
    request: MaintenanceRequest,
    named: bool,
) -> Result<Option<AnalyzeTarget>, SQLError> {
    let outcome = acquire_table_identity(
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
        request.skip_locked,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    match outcome {
        RelationLockOutcome::Acquired(current) => return Ok(Some(current.into_owned())),
        RelationLockOutcome::Missing if named => warn_skipped(
            context,
            request.command,
            &target.name,
            "42P01",
            "relation no longer exists",
        )?,
        RelationLockOutcome::WouldBlock(_) if named => warn_skipped(
            context,
            request.command,
            &target.name,
            "55P03",
            "lock not available",
        )?,
        _ => {}
    }
    Ok(None)
}

/// Keep the sampling order independent of the lock order. Multiple inheritance paths may visit one member more than once.
fn descendant_lock_order<'a>(
    context: &AnalyzeContext<'_>,
    parent_name: &str,
    members: &'a [AnalyzeTarget],
) -> Result<Vec<&'a AnalyzeTarget>, SQLError> {
    let mut selected = std::collections::BTreeMap::new();
    for member in members.iter().filter(|member| member.name != parent_name) {
        let relation = uqa_core::RelationIdentity::from_legacy_name(&member.name)
            .map_err(SQLError::Internal)?;
        selected.insert(relation, member);
    }
    let targets = selected.keys().cloned().collect();
    let ordered = crate::catalog::hierarchy::relation_lock_order(&targets, |identity| {
        context.catalog.inheritance_parents(identity)
    })?;
    Ok(ordered.iter().map(|identity| selected[identity]).collect())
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
        for member in descendant_lock_order(context, parent_name, &members)? {
            let key = (member.name.clone(), member.object_id);
            if locked.contains(&key) {
                continue;
            }
            match lock_identity(
                context,
                member,
                RelationLockMode::AccessShare,
                MaintenanceCommand::Analyze.into(),
                false,
            )? {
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
    request: impl Into<MaintenanceRequest>,
    mode: RelationLockMode,
) -> Result<Option<AnalyzeTarget>, SQLError> {
    let request = request.into();
    let (target, named) = match selection {
        SelectedAnalyzeTarget::Named(target) => (target, true),
        SelectedAnalyzeTarget::Discovered(target) => (target, false),
    };
    let target = lock_identity(context, &target, mode, request, named)?;
    if let (Some(target), Some(privileges)) = (&target, context.privileges) {
        if !privileges.permits_maintenance(&target.name, request.command)? {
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
    let Some(selected) = with_requested(context, name, MaintenanceCommand::Analyze.into(), Ok)?
    else {
        return Ok(None);
    };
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
    let selected: Vec<_> = match requested {
        Some(name) => with_requested(context, name, MaintenanceCommand::Analyze.into(), Ok)?
            .into_iter()
            .map(SelectedAnalyzeTarget::Named)
            .collect(),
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
        MaintenanceCommand::Analyze.into(),
        false,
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
