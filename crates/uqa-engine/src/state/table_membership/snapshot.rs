//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Original transaction sources and live publication share the same immutable cut interface.

use super::{CapturedTableMembership, Membership, TableSources};
use crate::TableDataSnapshot;
use std::collections::BTreeMap;
use uqa_core::{memory::MemoryBudget, RelationIdentity};
use uqa_storage::{
    memory_capture::{
        MemoryCaptureCell, MemoryCaptureKey, MemoryCaptureRegistry, MemoryCaptureSources,
    },
    StorageBackendResult,
};

pub(crate) struct SnapshotTableSources {
    registry: MemoryCaptureRegistry,
    selection: [MemoryCaptureSources; 2],
    membership: MembershipSource,
}

enum MembershipSource {
    Original {
        rows: MemoryCaptureCell<Membership>,
        #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
        physical: Option<(MemoryCaptureRegistry, MemoryCaptureSources)>,
    },
    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    Live(MemoryCaptureKey<CapturedTableMembership>),
}

impl MembershipSource {
    fn key(&self) -> StorageBackendResult<MemoryCaptureKey<CapturedTableMembership>> {
        match self {
            Self::Original { rows, .. } => rows.key(),
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            Self::Live(key) => Ok(key.clone()),
        }
    }
}

impl SnapshotTableSources {
    pub(crate) fn registry(&self) -> &MemoryCaptureRegistry {
        &self.registry
    }

    pub(crate) fn select<F: Send + Sync + 'static>(
        &mut self,
        source: &MemoryCaptureKey<F>,
    ) -> StorageBackendResult<()> {
        self.selection[1] = self.selection[1].with_source(source)?;
        Ok(())
    }

    pub(crate) fn new(
        registry: MemoryCaptureRegistry,
        physical_registry: &MemoryCaptureRegistry,
        tables: &BTreeMap<RelationIdentity, TableDataSnapshot>,
    ) -> StorageBackendResult<Self> {
        let owner = MemoryBudget::new(usize::MAX);
        let membership = registry.cell(Membership::new(&owner))?;
        let mut selection = registry.sources(&owner);
        let mut physical = None;
        for (name, table) in tables {
            if table.persistence == uqa_sql::ast::RelationPersistence::Temporary {
                continue;
            }
            let name = name.clone();
            let entry = TableSources::from_snapshot(table, &name)?;
            selection = entry.select_rows(&selection)?;
            if cfg!(any(windows, all(unix, not(target_os = "emscripten")))) {
                let (_, sources) = physical.get_or_insert_with(|| {
                    (physical_registry.clone(), physical_registry.sources(&owner))
                });
                *sources = sources.with_source(&entry.tuple_versions)?;
            }
            selection = table.vector_indexes.read().capture_sources(&selection)?;
            selection = table.value_indexes.read().capture_sources(&selection)?;
            let mut root = membership.write();
            *root = root.with_source(name, entry)?;
        }
        let mut sources = Self {
            selection: [selection, registry.sources(&owner)],
            registry,
            membership: MembershipSource::Original {
                rows: membership,
                #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
                physical,
            },
        };
        sources.select(&sources.membership.key()?)?;
        Ok(sources)
    }

    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    pub(super) fn live(
        registry: MemoryCaptureRegistry,
        selection: MemoryCaptureSources,
        membership: MemoryCaptureKey<CapturedTableMembership>,
    ) -> StorageBackendResult<Self> {
        let additional = registry
            .sources(&MemoryBudget::new(usize::MAX))
            .with_source(&membership)?;
        Ok(Self {
            registry,
            selection: [selection, additional],
            membership: MembershipSource::Live(membership),
        })
    }

    #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
    pub(crate) fn capture(
        &self,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<SnapshotTableCut> {
        let cut = self.registry.capture_selected_union(
            &self.selection[0],
            &self.selection[1],
            control,
        )?;
        // A writer retains its original rows, while locks and retiring commands remain physical writes. Select the marks belonging to those original tables at backup admission.
        let physical = match &self.membership {
            MembershipSource::Original {
                physical: Some((registry, sources)),
                ..
            } => Some(registry.capture_selected(sources, control)?),
            MembershipSource::Original { .. } | MembershipSource::Live(_) => None,
        };
        let key = self.membership.key()?;
        let image_generation = key.image_generation(&cut)?;
        let membership = key.captured(&cut)?;
        Ok(SnapshotTableCut {
            cut,
            physical,
            image_generation,
            membership,
        })
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
#[derive(Clone)]
pub(crate) struct SnapshotTableCut {
    pub(crate) cut: uqa_storage::memory_capture::MemoryCapture,
    physical: Option<uqa_storage::memory_capture::MemoryCapture>,
    pub(crate) image_generation: Option<uqa_storage::memory_capture::MemoryImageGeneration>,
    membership: std::sync::Arc<uqa_core::memory::Budgeted<CapturedTableMembership>>,
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
impl SnapshotTableCut {
    #[cfg(test)]
    pub(super) fn physical(&self) -> &uqa_storage::memory_capture::MemoryCapture {
        self.physical.as_ref().unwrap_or(&self.cut)
    }

    pub(crate) fn check(&self) -> StorageBackendResult<()> {
        self.cut.check()?;
        if let Some(physical) = &self.physical {
            physical.check()?;
        }
        Ok(())
    }

    pub(crate) fn expressions(&self) -> SnapshotTableExpressions {
        SnapshotTableExpressions {
            cut: self.cut.clone(),
            membership: std::sync::Arc::clone(&self.membership),
        }
    }

    #[cfg(test)]
    pub(crate) fn assert_unread(&self) {
        for (_, source) in &self.membership.get().unwrap().0.sources {
            source.assert_unread(self);
        }
    }

    #[cfg(test)]
    pub(crate) fn names(&self) -> StorageBackendResult<Vec<RelationIdentity>> {
        self.cut.check()?;
        Ok(self
            .membership
            .get()?
            .0
            .sources
            .iter()
            .map(|(name, _)| name.clone())
            .collect())
    }

    pub(crate) fn next_table(
        &self,
        after: Option<&RelationIdentity>,
    ) -> StorageBackendResult<Option<(&RelationIdentity, super::sources::CapturedTable)>> {
        self.cut.check()?;
        let (membership, identity) = self.membership.get()?;
        assert!(identity.matches(&self.cut));
        membership
            .sources
            .first_from(after.map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded))
            .map(|(name, source)| Ok((name, source.capture(&self.cut, self.physical.as_ref())?)))
            .transpose()
    }

    #[cfg(test)]
    pub(crate) fn table(
        &self,
        name: &RelationIdentity,
    ) -> StorageBackendResult<super::sources::CapturedTable> {
        let (membership, identity) = self.membership.get()?;
        assert!(identity.matches(&self.cut));
        membership
            .sources
            .get(name)
            .ok_or_else(|| {
                uqa_storage::StorageBackendError::Other("table is absent from snapshot".into())
            })?
            .capture(&self.cut, self.physical.as_ref())
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
pub(crate) struct SnapshotTableExpressions {
    cut: uqa_storage::memory_capture::MemoryCapture,
    membership: std::sync::Arc<uqa_core::memory::Budgeted<CapturedTableMembership>>,
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
impl SnapshotTableExpressions {
    pub(crate) fn stored_expressions(
        &self,
    ) -> StorageBackendResult<impl Iterator<Item = StorageBackendResult<StoredTableExpressions>> + '_>
    {
        self.cut.check()?;
        let (membership, identity) = self.membership.get()?;
        assert!(identity.matches(&self.cut));
        Ok(membership.sources.iter().map(|(_, table)| {
            let columns = table.columns.captured(&self.cut)?;
            let checks = table.table_checks.captured(&self.cut)?;
            let security = table.row_security.captured(&self.cut)?;
            Ok((
                columns.get()?.clone(),
                checks.get()?.clone(),
                security.get()?.clone(),
            ))
        }))
    }
}

#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
type StoredTableExpressions = (
    uqa_sql::catalog::table_definition::TableDefinition<Vec<uqa_sql::ast::ColumnDef>>,
    uqa_sql::catalog::table_definition::TableDefinition<Vec<uqa_sql::ast::TableCheck>>,
    uqa_sql::catalog::table_definition::TableDefinition<
        uqa_sql::catalog::row_security::TableRowSecurity,
    >,
);
