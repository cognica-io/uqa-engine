//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Open the durably installed database in bounded catalog steps.

use super::{catalog_limits, AdmittedRestore, RestoredEngine};
use crate::{
    backup::RestoreBindings,
    open::{CatalogTupleLocations, PersistentEngineInput},
    Engine,
};
use std::{path::Path, sync::Arc};
use uqa_core::memory::{Budgeted, MemoryBudget, RetainedValue};
use uqa_storage::{
    backup::{BackupResult, PersistentBackupTarget},
    catalog::input::CatalogInputLimits,
    mvcc::DatabaseRestore,
    read_control::StorageReadControl,
    PersistentStorageBackend, PersistentStorageProvider,
};

pub(in crate::backup::restore) struct PublishedInput {
    input: Budgeted<Box<PersistentEngineInput>>,
    upgrade: Option<TupleUpgrade>,
    limits: CatalogInputLimits,
    control: StorageReadControl,
    // Keep the validated registrations stable until the writable session is returned.
    bindings: RestoreBindings,
    retention: MemoryBudget,
}

impl PublishedInput {
    pub(super) fn open(
        target: &dyn PersistentBackupTarget,
        directory: &Path,
        request: DatabaseRestore,
        options: &AdmittedRestore,
        retained: MemoryBudget,
        control: &StorageReadControl,
    ) -> BackupResult<Self> {
        let completion = control.for_durable_completion();
        let memory = completion
            .memory()
            .reserve(size_of::<PersistentEngineInput>())?;
        let provider = target.open(directory, request, &completion)?;
        let input = PersistentEngineInput::new(
            provider,
            retained.clone(),
            catalog_limits(options.limits),
            &options.bindings,
            &completion,
        )?;
        Ok(Self {
            input: Budgeted::new(Box::new(input), memory),
            upgrade: None,
            limits: catalog_limits(options.limits),
            control: completion,
            bindings: options.bindings.clone(),
            retention: retained,
        })
    }

    pub(in crate::backup::restore) fn advance(
        &mut self,
        maximum_steps: usize,
    ) -> BackupResult<Option<RestoredEngine>> {
        if let Some(upgrade) = &mut self.upgrade {
            if let Some(provider) = upgrade.advance(maximum_steps, &self.control)? {
                self.upgrade = None;
                *self.input.as_mut() = PersistentEngineInput::new(
                    provider,
                    self.retention.clone(),
                    self.limits,
                    &self.bindings,
                    &self.control,
                )?;
            }
            return Ok(None);
        }
        let Some(session) = self.input.as_mut().advance(maximum_steps)? else {
            return Ok(None);
        };
        if session.needs_tuple_locations {
            self.upgrade = Some(TupleUpgrade::begin(
                session.finish()?,
                self.limits,
                &self.control,
            )?);
            return Ok(None);
        }
        let engine = session.activate()?;
        Ok(Some(RestoredEngine(RetainedValue::with_budget(
            engine,
            self.input.budget(),
        )?)))
    }

    pub(super) fn finish(mut self) -> BackupResult<RestoredEngine> {
        loop {
            if let Some(engine) = self.advance(64)? {
                return Ok(engine);
            }
        }
    }
}

/// The installed predecessor stays private to this opener until its locations and format marker commit together. Dropping an unfinished owner rolls back its writes.
struct TupleUpgrade {
    engine: Option<Budgeted<Box<Engine>>>,
    backend: Arc<dyn PersistentStorageBackend>,
    locations: Option<CatalogTupleLocations>,
}

impl TupleUpgrade {
    fn begin(
        engine: Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> BackupResult<Self> {
        let backend = Arc::clone(engine.storage.backend.as_ref().expect("persistent backend"));
        let memory = control.memory().reserve(size_of::<Engine>())?;
        backend.begin_upgradeable_transaction()?;
        let mut upgrade = Self {
            engine: Some(Budgeted::new(Box::new(engine), memory)),
            backend,
            locations: None,
        };
        let catalog = upgrade
            .engine
            .as_ref()
            .expect("active upgrade")
            .storage
            .catalog
            .as_ref()
            .expect("persistent catalog");
        upgrade.locations = CatalogTupleLocations::for_restore(catalog.as_ref(), limits, control)?;
        Ok(upgrade)
    }

    fn advance(
        &mut self,
        steps: usize,
        control: &StorageReadControl,
    ) -> BackupResult<Option<Arc<dyn PersistentStorageProvider>>> {
        let engine = self.engine.as_ref().expect("active tuple upgrade");
        for _ in 0..steps {
            if let Some(locations) = &mut self.locations {
                if !locations.advance(engine, control)? {
                    continue;
                }
            }
            self.backend.commit_transaction()?;
            let engine = self.engine.take().expect("completed private upgrade");
            let provider = Arc::clone(
                engine
                    .storage
                    .provider
                    .as_ref()
                    .expect("persistent provider"),
            );
            return Ok(Some(provider));
        }
        Ok(None)
    }
}

impl Drop for TupleUpgrade {
    fn drop(&mut self) {
        if self.engine.is_some() && self.backend.in_transaction() {
            let _ = self.backend.rollback_transaction();
        }
    }
}
