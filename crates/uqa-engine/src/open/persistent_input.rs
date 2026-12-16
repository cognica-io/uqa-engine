//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A private restore session retains its transaction until complete catalog validation.

use super::{
    authority_input::{AuthorityProgress, PersistentAuthorityInput, RestoredAuthorities},
    table_input::PersistentTableInput,
    type_input::{PersistentTypeInput, TypeProgress},
    CatalogRestoreMode, Engine,
};
use std::sync::{atomic::Ordering, Arc};
use uqa_core::memory::{Budgeted, MemoryBudget};
use uqa_execution::{
    catalog::{
        analyzers::{
            fields::{installation::FieldAnalyzerInstallation, FieldAnalyzerCatalogInput},
            gin::{GinAnalyzerCatalogInput, RetainedGinAnalyzerOwners},
            named::NamedAnalyzerCatalogInput,
        },
        extensions::{
            instances::ModelInstanceInput, persistence::ExtensionCatalogInput,
            privileges::InitialPrivilegeInput, statistics::ModelStatisticsInput,
        },
        security::roles::persistence::input::RoleCatalogInput,
    },
    schema::{
        constraints::restoration::input::ConstraintCatalogInput,
        namespaces::restoration::input::SchemaCatalogInput,
    },
};
use uqa_storage::{
    catalog::{input::CatalogInputLimits, scoring_params::ScoringParameterCatalogInput},
    key_value::KeyValueReadRevision,
    read_control::StorageReadControl,
    CatalogCacheRevisions, PersistentStorageProvider, StorageBackendError, StorageBackendResult,
};

pub(crate) struct PersistentEngineInput {
    candidate: Option<Candidate>,
    control: StorageReadControl,
}

struct Candidate {
    session: PersistentEngineState,
    stage: Stage,
    limits: CatalogInputLimits,
}

enum Stage {
    Extensions(ExtensionCatalogInput),
    ModelInstances(ModelInstanceInput),
    ModelStatistics(ModelStatisticsInput),
    InitialPrivileges(InitialPrivilegeInput),
    Constraints(ConstraintCatalogInput),
    Roles(RoleCatalogInput),
    Schemas(SchemaCatalogInput),
    Tables(PersistentTableInput),
    Watermarks(crate::hierarchy::watermarks::Input),
    WatermarkPublication(crate::hierarchy::watermarks::Plan),
    Graphs(uqa_graph::GraphCatalogInput),
    Sequences(uqa_execution::catalog::sequence::registry::PersistentSequenceCatalogInput),
    GraphOids(uqa_execution::catalog::graph_oids::input::GraphOidCatalogInput),
    Types(PersistentTypeInput),
    Authority(PersistentAuthorityInput),
    NamedAnalyzers(NamedAnalyzers),
    GinAnalyzers(GinAnalyzers),
    FieldAnalyzers(FieldAnalyzers),
    Registries(RegistryInput),
    Caches(CacheInput),
}

enum CacheInput {
    Models,
    LoadingModels(uqa_ml::model_catalog::ModelCatalogInput),
    Scoring(ScoringParameterCatalogInput),
}

struct AfterNamedAnalyzers {
    resources: Arc<uqa_analysis::AnalyzerResources>,
    retained: RestoredAuthorities,
}

struct NamedAnalyzers {
    input: NamedAnalyzerCatalogInput,
    next: AfterNamedAnalyzers,
}

impl NamedAnalyzers {
    fn advance(
        mut self,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Stage> {
        match self.input.advance(1)? {
            Some(names) => {
                *engine.durable.named_analyzers.write() = names;
                Ok(Stage::GinAnalyzers(GinAnalyzers {
                    input: engine.stored_gin_analyzers_input(limits, control)?,
                    next: self.next,
                }))
            }
            None => Ok(Stage::NamedAnalyzers(self)),
        }
    }
}

struct GinAnalyzers {
    input: GinAnalyzerCatalogInput,
    next: AfterNamedAnalyzers,
}

impl GinAnalyzers {
    fn advance(
        mut self,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Stage> {
        match self.input.advance(1)? {
            Some(gin) => self.next.begin_fields(engine, gin, limits, control),
            None => Ok(Stage::GinAnalyzers(self)),
        }
    }
}

impl AfterNamedAnalyzers {
    fn begin_fields(
        self,
        engine: &Engine,
        gin: RetainedGinAnalyzerOwners,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Stage> {
        Ok(Stage::FieldAnalyzers(FieldAnalyzers::Bindings {
            input: engine.stored_field_analyzers_input(self.resources, gin, limits, control)?,
            retained: self.retained,
        }))
    }
}

enum FieldAnalyzers {
    Bindings {
        input: FieldAnalyzerCatalogInput,
        retained: RestoredAuthorities,
    },
    Installation {
        input: FieldAnalyzerInstallation,
        retained: RestoredAuthorities,
    },
}

impl FieldAnalyzers {
    fn advance(self, engine: &Engine, control: &StorageReadControl) -> StorageBackendResult<Stage> {
        match self {
            Self::Bindings {
                mut input,
                retained,
            } => match input.advance(1)? {
                Some(saved) => Ok(Stage::FieldAnalyzers(Self::Installation {
                    input: engine.restored_field_analyzers_installation(saved, control)?,
                    retained,
                })),
                None => Ok(Stage::FieldAnalyzers(Self::Bindings { input, retained })),
            },
            Self::Installation {
                mut input,
                retained,
            } => match input.advance(1)? {
                Some(fields) => {
                    *engine.durable.table_field_analyzers.write() = fields;
                    Ok(Stage::Registries(RegistryInput::Relations(retained)))
                }
                None => Ok(Stage::FieldAnalyzers(Self::Installation {
                    input,
                    retained,
                })),
            },
        }
    }
}

enum RegistryInput {
    Relations(RestoredAuthorities),
    Bodies(RestoredAuthorities),
    RetiringPlaceholders(RestoredAuthorities),
    Dependents(uqa_execution::catalog::domain::DomainRestoreState),
    PathIndexes(uqa_graph::PathIndexCatalogInput),
}

impl RegistryInput {
    fn advance(
        self,
        owner: &PrivateEngine,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Stage> {
        let engine: &Engine = owner;
        let next = match self {
            Self::Relations(retained) => {
                engine.restore_relations_before_routine_bodies(
                    catalog.as_ref(),
                    CatalogRestoreMode::LoadOnly,
                )?;
                Self::Bodies(retained)
            }
            Self::Bodies(RestoredAuthorities { domains, routines })
            | Self::RetiringPlaceholders(RestoredAuthorities { domains, routines }) => {
                match routines.advance_with_routines(
                    &engine.routine_restore_context(),
                    owner,
                    |private| -> &Engine { private },
                )? {
                    Some(routines) if routines.retiring_placeholders() => {
                        Self::RetiringPlaceholders(RestoredAuthorities { domains, routines })
                    }
                    Some(routines) => Self::Bodies(RestoredAuthorities { domains, routines }),
                    None => Self::Dependents(domains),
                }
            }
            Self::Dependents(domains) => {
                engine.restore_registries_after_routine_bodies(
                    catalog.as_ref(),
                    CatalogRestoreMode::LoadOnly,
                    domains,
                )?;
                Self::PathIndexes(uqa_graph::PathIndexCatalogInput::new(
                    engine.durable.graphs.read().clone(),
                    catalog,
                    Arc::clone(engine.storage.backend.as_ref().expect("persistent backend")),
                    engine.durable.path_indexes.read().budget().clone(),
                    limits,
                    control,
                )?)
            }
            Self::PathIndexes(mut input) => match input.advance(1)? {
                Some(paths) => {
                    *engine.durable.path_indexes.write() = paths;
                    uqa_execution::schema::types::relation_arrays::restoration::validate(
                        &engine.restored_catalog_read_view(),
                    )?;
                    return Ok(Stage::Caches(CacheInput::Models));
                }
                None => Self::PathIndexes(input),
            },
        };
        Ok(Stage::Registries(next))
    }
}

pub(crate) type PrivateEngine = Arc<Budgeted<Box<Engine>>>;

/// The complete private catalog still owns its read transaction. Closing or dropping this owner releases that transaction before the provider can publish its files.
pub(crate) struct PersistentEngineState {
    engine: PrivateEngine,
    version: Option<u64>,
    read_view: Option<KeyValueReadRevision>,
    revisions: Option<CatalogCacheRevisions>,
}

impl PersistentEngineInput {
    pub(crate) fn new(
        provider: Arc<dyn PersistentStorageProvider>,
        retention: MemoryBudget,
        limits: CatalogInputLimits,
        bindings: &crate::backup::RestoreBindings,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        limits.validate()?;
        let memory = control.memory().reserve(size_of::<Engine>())?;
        let storage = provider.open_session()?;
        storage.validate_transaction_affinity()?;
        let mut engine = Budgeted::new(
            Box::new(Engine::empty_persistent_session_with_retention(
                storage,
                Some(provider),
                retention,
            )),
            memory,
        );
        bindings.attach(engine.as_mut());
        let engine = engine.into_shared()?;
        let backend = engine.storage.backend.as_ref().expect("persistent backend");
        let version = backend.catalog_change_version()?;
        backend.begin_read_transaction()?;
        backend.pin_transaction_snapshot()?;
        let read_view = backend.read_view_revision()?;
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        let revisions = catalog.cache_revisions()?;
        super::CatalogTupleLocations::validate_backup_format(catalog.as_ref(), limits, control)?;
        let stage = Stage::Extensions(ExtensionCatalogInput::new(
            Arc::clone(catalog),
            limits,
            engine.durable.installed_extensions.read().budget(),
            control,
        )?);
        Ok(Self {
            candidate: Some(Candidate {
                stage,
                session: PersistentEngineState {
                    engine,
                    version,
                    read_view,
                    revisions,
                },

                limits,
            }),
            control: control.clone(),
        })
    }

    /// Read stored routines and graph path indexes across work windows and publish each complete registry in dependency order. A failure or unwind retires the private session and its read transaction.
    pub(crate) fn advance(
        &mut self,
        maximum_steps: usize,
    ) -> StorageBackendResult<Option<PersistentEngineState>> {
        let mut candidate = self.candidate.take().ok_or_else(|| {
            StorageBackendError::Other("persistent Engine input is finished".into())
        })?;
        if maximum_steps == 0 {
            return Err(StorageBackendError::Other(
                "zero persistent Engine input window".into(),
            ));
        }
        for _ in 0..maximum_steps {
            candidate = match candidate.advance(&self.control)? {
                Progress::Pending(candidate) => candidate,
                Progress::Complete(session) => return Ok(Some(session)),
            };
        }
        self.candidate = Some(candidate);
        Ok(None)
    }
}

enum Progress {
    Pending(Candidate),
    Complete(PersistentEngineState),
}

impl Candidate {
    fn advance(mut self, control: &StorageReadControl) -> StorageBackendResult<Progress> {
        control.check()?;
        let engine = self.session.engine();
        let catalog = Arc::clone(engine.storage.catalog.as_ref().expect("persistent catalog"));
        self.stage = match self.stage {
            Stage::InitialPrivileges(input) => {
                Stage::advance_initial_privileges(input, engine, catalog, self.limits, control)?
            }
            Stage::Extensions(input) => {
                Stage::advance_extensions(input, engine, catalog, self.limits, control)?
            }
            Stage::ModelInstances(input) => {
                Stage::advance_model_instances(input, engine, catalog, self.limits, control)?
            }
            Stage::ModelStatistics(input) => {
                Stage::advance_model_statistics(input, engine, catalog, self.limits, control)?
            }
            Stage::Constraints(input) => {
                Stage::advance_constraints(input, engine, catalog, self.limits, control)?
            }
            Stage::Roles(input) => {
                Stage::advance_roles(input, engine, catalog, self.limits, control)?
            }
            Stage::Schemas(mut input) => match input.advance(1)? {
                Some(schemas) => {
                    *engine.durable.schemas.write() = schemas;
                    Stage::Tables(engine.table_input(self.limits, control)?)
                }
                None => Stage::Schemas(input),
            },
            Stage::Tables(mut input) => match input.advance(1)? {
                Some(tables) => {
                    let engine = Arc::get_mut(&mut self.session.engine)
                        .expect("table storage is installed before sharing the private Engine")
                        .as_mut();
                    engine.storage.tables = Arc::new(tables);
                    Stage::Watermarks(engine.partition_watermark_input(control)?)
                }
                None => Stage::Tables(input),
            },
            Stage::Watermarks(mut input) => match input.advance(1)? {
                Some(plan) => Stage::WatermarkPublication(plan),
                None => Stage::Watermarks(input),
            },
            Stage::WatermarkPublication(mut plan) => match plan.next() {
                Some(update) => {
                    update.publish();
                    Stage::WatermarkPublication(plan)
                }
                None => Stage::Graphs(engine.graph_input(self.limits, control)?),
            },
            Stage::Graphs(mut input) => match input.advance(1)? {
                Some(graphs) => {
                    engine
                        .durable
                        .graphs
                        .restore(&crate::state::CatalogGeneration::new(graphs));
                    Stage::Sequences(engine.sequence_input(self.limits, control)?)
                }
                None => Stage::Graphs(input),
            },
            Stage::Sequences(mut input) => match input.advance(1)? {
                Some(sequences) => {
                    *engine.durable.sequences.write() = sequences;
                    Stage::GraphOids(engine.graph_oid_input(self.limits, control)?)
                }
                None => Stage::Sequences(input),
            },
            Stage::GraphOids(mut input) => match input.advance(1)? {
                Some(oids) => {
                    *engine.durable.graph_catalog_oids.write() = oids;
                    Stage::Types(PersistentTypeInput::new(engine, self.limits, control)?)
                }
                None => Stage::GraphOids(input),
            },
            Stage::Types(input) => match input.advance(engine, self.limits, control)? {
                TypeProgress::Pending(input) => Stage::Types(input),
                TypeProgress::Complete(domains) => {
                    Stage::Authority(PersistentAuthorityInput::new(domains))
                }
            },
            Stage::Authority(input) => {
                Stage::advance_authority(input, engine, self.limits, control)?
            }
            Stage::NamedAnalyzers(input) => input.advance(engine, self.limits, control)?,
            Stage::GinAnalyzers(input) => input.advance(engine, self.limits, control)?,
            Stage::FieldAnalyzers(input) => input.advance(engine, control)?,
            Stage::Registries(input) => {
                input.advance(self.session.engine_owner(), catalog, self.limits, control)?
            }
            Stage::Caches(input) => return input.advance(self.session, self.limits, control),
        };
        Ok(Progress::Pending(self))
    }
}

impl Stage {
    fn advance_roles(
        mut input: RoleCatalogInput,
        engine: &Engine,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Ok(match input.advance(1)? {
            Some(values) => {
                *engine.durable.roles.write() = values.roles;
                *engine.durable.role_memberships.write() = values.memberships;
                Stage::Schemas(SchemaCatalogInput::new(
                    catalog,
                    engine.durable.roles.read().clone(),
                    limits,
                    engine.durable.schemas.read().budget(),
                    control,
                )?)
            }
            None => Stage::Roles(input),
        })
    }

    fn advance_constraints(
        mut input: ConstraintCatalogInput,
        engine: &Engine,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Ok(match input.advance(1)? {
            Some(()) => Stage::Roles(RoleCatalogInput::new(
                catalog,
                limits,
                engine.durable.roles.read().budget(),
                control,
            )?),
            None => Stage::Constraints(input),
        })
    }

    fn advance_extensions(
        mut input: ExtensionCatalogInput,
        engine: &Engine,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Ok(match input.advance(1)? {
            None => Self::Extensions(input),
            Some(extensions) => {
                engine.bind_installed_extensions(extensions)?;
                Self::ModelInstances(ModelInstanceInput::new(
                    catalog,
                    limits,
                    engine.durable.model_instances.read().budget(),
                    control,
                )?)
            }
        })
    }

    fn advance_model_instances(
        mut input: ModelInstanceInput,
        engine: &Engine,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Ok(match input.advance(1)? {
            None => Self::ModelInstances(input),
            Some(instances) => {
                engine
                    .durable
                    .model_instances
                    .write()
                    .replace_durable(instances);
                Self::ModelStatistics(ModelStatisticsInput::new(
                    catalog,
                    limits,
                    engine.durable.model_statistics.read().budget(),
                    control,
                )?)
            }
        })
    }

    fn advance_model_statistics(
        mut input: ModelStatisticsInput,
        engine: &Engine,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Ok(match input.advance(1)? {
            None => Self::ModelStatistics(input),
            Some(statistics) => {
                engine
                    .durable
                    .model_statistics
                    .write()
                    .replace_durable(statistics);
                Self::InitialPrivileges(InitialPrivilegeInput::new(
                    catalog,
                    limits,
                    engine.durable.initial_privileges.read().budget(),
                    control,
                )?)
            }
        })
    }

    fn advance_initial_privileges(
        mut input: InitialPrivilegeInput,
        engine: &Engine,
        catalog: Arc<dyn uqa_storage::CatalogFacade>,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        Ok(match input.advance(1)? {
            None => Self::InitialPrivileges(input),
            Some(privileges) => {
                engine
                    .durable
                    .initial_privileges
                    .write()
                    .replace_durable(privileges);
                Self::Constraints(ConstraintCatalogInput::new(catalog, limits, control)?)
            }
        })
    }

    fn advance_authority(
        input: PersistentAuthorityInput,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        match input.advance(engine, limits, control)? {
            AuthorityProgress::Pending(input) => Ok(Self::Authority(input)),
            AuthorityProgress::Complete(retained) => {
                engine.restore_schema_routine_identities(CatalogRestoreMode::LoadOnly)?;
                let resources = Arc::new(engine.analyzer_resources());
                let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
                let input = NamedAnalyzerCatalogInput::new(
                    Arc::clone(catalog),
                    Arc::clone(&resources),
                    limits,
                    engine.durable.named_analyzers.read().budget(),
                    control,
                )?;
                Ok(Self::NamedAnalyzers(NamedAnalyzers {
                    input,
                    next: AfterNamedAnalyzers {
                        resources,
                        retained,
                    },
                }))
            }
        }
    }
}

impl CacheInput {
    fn advance(
        self,
        session: PersistentEngineState,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Progress> {
        let input = match self {
            CacheInput::Models => {
                let catalog = session
                    .engine
                    .storage
                    .catalog
                    .as_ref()
                    .expect("persistent catalog");
                CacheInput::LoadingModels(uqa_ml::model_catalog::ModelCatalogInput::new(
                    Arc::clone(catalog),
                    limits,
                    session.engine.durable.models.read().budget(),
                    control,
                )?)
            }
            CacheInput::LoadingModels(mut input) => match input.advance(1)? {
                Some(models) => {
                    *session.engine.durable.models.write() = models;
                    CacheInput::Scoring(ScoringParameterCatalogInput::new(
                        Arc::clone(
                            session
                                .engine
                                .storage
                                .catalog
                                .as_ref()
                                .expect("persistent catalog"),
                        ),
                        limits,
                        session.engine.durable.scoring_params.read().budget(),
                        control,
                    )?)
                }
                None => CacheInput::LoadingModels(input),
            },
            CacheInput::Scoring(mut input) => match input.advance(1)? {
                Some(parameters) => {
                    *session.engine.durable.scoring_params.write() = parameters;
                    return session.complete_catalog(control);
                }
                None => CacheInput::Scoring(input),
            },
        };
        Ok(Progress::Pending(Candidate {
            session,
            stage: Stage::Caches(input),
            limits,
        }))
    }
}

impl PersistentEngineState {
    fn complete_catalog(self, control: &StorageReadControl) -> StorageBackendResult<Progress> {
        control.check()?;
        Ok(Progress::Complete(self))
    }

    pub(crate) fn engine(&self) -> &Engine {
        &self.engine
    }

    pub(crate) fn engine_owner(&self) -> &PrivateEngine {
        &self.engine
    }

    pub(crate) fn activate(self, startup: &crate::DatabaseStartup) -> StorageBackendResult<Engine> {
        let mut engine = self.finish()?;
        engine.activate_persistent_provider(
            super::lifecycle::ClientStartup::Restore,
            startup.prepared_capacity,
        )?;
        Ok(engine)
    }

    pub(crate) fn finish(self) -> StorageBackendResult<Engine> {
        let owner = Arc::try_unwrap(self.engine).unwrap_or_else(|_| {
            unreachable!("completed catalog readers released the private Engine")
        });
        let engine = &owner;
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        let backend = engine.storage.backend.as_ref().expect("persistent backend");
        let revisions = catalog.cache_revisions()?;
        if self.revisions == revisions {
            *engine.epochs.storage_cache_revisions.lock() = revisions;
            let read_view = backend.read_view_revision()?;
            if self.read_view == read_view {
                *engine.epochs.seen_storage_read_view.lock() = read_view;
            }
            if let Some(version) = backend.catalog_change_version()? {
                engine
                    .epochs
                    .seen_storage_change_version
                    .store(version, Ordering::Release);
            }
        }
        backend.rollback_transaction()?;
        if backend.catalog_change_version()? != self.version {
            engine
                .epochs
                .seen_storage_change_version
                .store(self.version.unwrap_or_default(), Ordering::Release);
            *engine.epochs.seen_storage_read_view.lock() = None;
        }
        let (engine, _memory) = owner.into_parts();
        Ok(*engine)
    }
}

#[cfg(test)]
mod tests;
