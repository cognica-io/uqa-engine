//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live session cursor descriptions independent of the executor's current location.

use parking_lot::{Mutex, MutexGuard};
use std::sync::{Arc, Weak};
use uqa_core::memory::{OwnedMap, ProductionControl};
use uqa_sql::{catalog::session::CursorMetadata, SQLError};

#[derive(Default)]
struct RegistryState {
    entries: OwnedMap<String, RegisteredCursor>,
    next_id: u64,
}

struct RegisteredCursor {
    metadata: Weak<CursorMetadata>,
    query: Weak<super::PortalQuery>,
}

/// The session retains this registry; an operational portal retains its registration.
#[derive(Default)]
pub struct PortalRegistry {
    state: Arc<Mutex<RegistryState>>,
}

pub struct PortalRegistryRead<'a> {
    owner: &'a Mutex<RegistryState>,
    state: MutexGuard<'a, RegistryState>,
}

impl PortalRegistryRead<'_> {
    pub fn cursors(
        &self,
    ) -> impl Iterator<Item = (Arc<CursorMetadata>, &Weak<super::PortalQuery>)> + '_ {
        self.state
            .entries
            .values()
            .filter_map(|cursor| Some((cursor.metadata.upgrade()?, &cursor.query)))
    }

    pub fn memory(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<crate::catalog::backend_memory::ContextAllocations, SQLError> {
        use crate::catalog::backend_memory::ContextAllocations;
        let mut total = ContextAllocations::block(self.owner);
        total.include(ContextAllocations::map_index(&self.state.entries, control)?)?;
        Ok(total)
    }
}

/// Moving an executor out of its session map does not hide or release its cursor name.
pub struct PortalRegistration {
    metadata: Arc<CursorMetadata>,
    registry: Weak<Mutex<RegistryState>>,
}

impl PortalRegistration {
    /// Enter the declared portal while its executor is checked out of the session.
    #[must_use]
    pub fn enter(&self) -> super::ActivePortalScope {
        super::ActivePortal::registered(&self.metadata).enter()
    }
}

impl PortalRegistry {
    pub fn read(&self) -> PortalRegistryRead<'_> {
        PortalRegistryRead {
            owner: &self.state,
            state: self.state.lock(),
        }
    }

    pub fn ensure_available(&self, name: &str) -> Result<(), SQLError> {
        ensure_available(&self.state.lock(), name)
    }

    pub fn register(&self, metadata: CursorMetadata) -> Result<PortalRegistration, SQLError> {
        self.register_cursor(metadata, Weak::new())
    }

    pub fn register_query(
        &self,
        metadata: CursorMetadata,
        query: &Arc<super::PortalQuery>,
    ) -> Result<PortalRegistration, SQLError> {
        self.register_cursor(metadata, Arc::downgrade(query))
    }

    fn register_cursor(
        &self,
        metadata: CursorMetadata,
        query: Weak<super::PortalQuery>,
    ) -> Result<PortalRegistration, SQLError> {
        let mut state = self.state.lock();
        ensure_available(&state, &metadata.name)?;
        let metadata = Arc::new(metadata);
        state.entries.insert(
            metadata.name.clone(),
            RegisteredCursor {
                metadata: Arc::downgrade(&metadata),
                query,
            },
        );
        Ok(PortalRegistration {
            metadata,
            registry: Arc::downgrade(&self.state),
        })
    }

    pub fn snapshot(&self) -> Vec<CursorMetadata> {
        self.read()
            .cursors()
            .map(|(metadata, _)| (*metadata).clone())
            .collect()
    }

    pub fn allocate_name(&self) -> String {
        let mut state = self.state.lock();
        loop {
            state.next_id = state.next_id.wrapping_add(1);
            let name = format!("<unnamed portal {}>", state.next_id);
            if ensure_available(&state, &name).is_ok() {
                return name;
            }
        }
    }
}

fn ensure_available(state: &RegistryState, name: &str) -> Result<(), SQLError> {
    if state
        .entries
        .get(name)
        .is_some_and(|entry| entry.metadata.strong_count() != 0)
    {
        return Err(SQLError::Routine {
            sqlstate: "42P03".into(),
            message: format!("cursor \"{name}\" already exists"),
        });
    }
    Ok(())
}

impl Drop for PortalRegistration {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            let mut state = registry.lock();
            if state
                .entries
                .get(&self.metadata.name)
                .is_some_and(|entry| entry.metadata.ptr_eq(&Arc::downgrade(&self.metadata)))
            {
                state.entries.remove(&self.metadata.name);
            }
        }
    }
}

#[cfg(test)]
mod tests;
