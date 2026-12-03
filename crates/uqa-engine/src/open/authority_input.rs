//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Private authority generations retain their original position around routine placeholders.

use super::Engine;
use std::sync::Arc;
use uqa_execution::{
    catalog::{
        domain::DomainRestoreState, security::builtin_routines::input::BuiltinRoutineCatalogInput,
        security::database_lifecycle::input::DatabaseCatalogInput,
        security::default_acl::persistence::DefaultAclInput,
        security::role_settings::persistence::RoleSettingsInput,
        security::system_relations::input::SystemRelationCatalogInput,
        security_labels::SecurityLabelInput, text_search::persistence::ConfigurationCatalogInput,
        transforms::persistence::TransformCatalogInput,
    },
    routines::{
        catalog::input::RoutineCatalogPlaceholderInput, restoration::RetainedRoutineFinalization,
    },
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, StorageBackendResult,
};

pub(super) struct RestoredAuthorities {
    pub domains: DomainRestoreState,
    pub routines: RetainedRoutineFinalization,
}

pub(super) enum PersistentAuthorityInput {
    Begin(DomainRestoreState),
    System {
        input: SystemRelationCatalogInput,
        domains: DomainRestoreState,
    },
    Database {
        input: DatabaseCatalogInput,
        domains: DomainRestoreState,
    },
    DefaultAcls {
        input: DefaultAclInput,
        domains: DomainRestoreState,
    },
    RoleSettings {
        input: RoleSettingsInput,
        domains: DomainRestoreState,
    },
    SecurityLabels {
        input: SecurityLabelInput,
        domains: DomainRestoreState,
    },
    Transforms {
        input: TransformCatalogInput,
        domains: DomainRestoreState,
    },
    TextSearchConfigurations {
        input: ConfigurationCatalogInput,
        domains: DomainRestoreState,
    },
    Routines {
        input: RoutineCatalogPlaceholderInput,
        domains: DomainRestoreState,
    },
    Builtins {
        input: BuiltinRoutineCatalogInput,
        retained: RestoredAuthorities,
    },
}

pub(super) enum AuthorityProgress {
    Pending(PersistentAuthorityInput),
    Complete(RestoredAuthorities),
}

impl PersistentAuthorityInput {
    pub(super) fn new(domains: DomainRestoreState) -> Self {
        Self::Begin(domains)
    }

    fn begin_system_authority(
        engine: &Engine,
        domains: DomainRestoreState,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        let input = SystemRelationCatalogInput::new(
            Arc::clone(catalog),
            engine.durable.roles.read().clone(),
            limits,
            engine.durable.system_relation_security.read().budget(),
            control,
        )?;
        Ok(Self::System { input, domains })
    }

    fn install_routines(
        engine: &Engine,
        domains: DomainRestoreState,
        prepared: uqa_sql::routines::lifecycle::restoration::RoutineRestorePlaceholders,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let routines = RetainedRoutineFinalization::install(
            engine,
            prepared,
            control,
            engine.extensions.functions.clone(),
        )?;
        let input = BuiltinRoutineCatalogInput::new(
            Arc::clone(engine.storage.catalog.as_ref().expect("persistent catalog")),
            engine.durable.roles.read().clone(),
            limits,
            engine.durable.builtin_routine_security.read().budget(),
            control,
        )?;
        Ok(Self::Builtins {
            input,
            retained: RestoredAuthorities { domains, routines },
        })
    }

    fn read_security_labels(
        mut input: SecurityLabelInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(labels) = input.advance(1)? else {
            return Ok(Self::SecurityLabels { input, domains });
        };
        engine
            .durable
            .security_labels
            .write()
            .replace_durable(labels);
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        let input = TransformCatalogInput::new(
            Arc::clone(catalog),
            limits,
            engine.durable.transforms.read().budget(),
            control,
        )?;
        Ok(Self::Transforms { input, domains })
    }

    fn read_transforms(
        mut input: TransformCatalogInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(transforms) = input.advance(1)? else {
            return Ok(Self::Transforms { input, domains });
        };
        engine
            .durable
            .transforms
            .write()
            .replace_durable(transforms);
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        let input = ConfigurationCatalogInput::new(
            Arc::clone(catalog),
            limits,
            engine.durable.text_search_configurations.read().budget(),
            control,
        )?;
        Ok(Self::TextSearchConfigurations { input, domains })
    }

    fn read_text_search_configurations(
        mut input: ConfigurationCatalogInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(configurations) = input.advance(1)? else {
            return Ok(Self::TextSearchConfigurations { input, domains });
        };
        engine
            .durable
            .text_search_configurations
            .write()
            .replace_durable(configurations);
        Ok(Self::Routines {
            input: engine.routine_placeholder_input(limits, control)?,
            domains,
        })
    }

    /// The owning Engine candidate retires its complete private session on any failure or unwind. Later registry compilation retains domain completion and pending routine definitions.
    pub(super) fn advance(
        self,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<AuthorityProgress> {
        control.check()?;
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        let durable = &engine.durable;
        let next = match self {
            Self::Begin(domains) => Self::begin_system_authority(engine, domains, limits, control)?,
            Self::System { mut input, domains } => match input.advance(1)? {
                None => Self::System { input, domains },
                Some(value) => {
                    *durable.system_relation_security.write() = value;
                    Self::Database {
                        input: DatabaseCatalogInput::new(
                            Arc::clone(catalog),
                            durable.roles.read().clone(),
                            limits,
                            durable.database_security.read().budget(),
                            control,
                        )?,
                        domains,
                    }
                }
            },
            Self::Database { mut input, domains } => match input.advance(1)? {
                Some(value) => {
                    *durable.database_security.write() = value;
                    Self::DefaultAcls {
                        input: DefaultAclInput::new(
                            Arc::clone(catalog),
                            durable.roles.read().clone(),
                            limits,
                            durable.default_acls.read().budget(),
                            control,
                        )?,
                        domains,
                    }
                }
                None => Self::Database { input, domains },
            },
            Self::DefaultAcls { mut input, domains } => match input.advance(1)? {
                None => Self::DefaultAcls { input, domains },
                Some(defaults) => {
                    durable.default_acls.write().replace_durable(defaults);
                    Self::RoleSettings {
                        input: RoleSettingsInput::new(
                            Arc::clone(catalog),
                            durable.roles.read().clone(),
                            limits,
                            durable.role_settings.read().budget(),
                            control,
                        )?,
                        domains,
                    }
                }
            },
            Self::RoleSettings { mut input, domains } => match input.advance(1)? {
                None => Self::RoleSettings { input, domains },
                Some(settings) => {
                    durable.role_settings.write().replace_durable(settings);
                    Self::SecurityLabels {
                        input: SecurityLabelInput::new(
                            Arc::clone(catalog),
                            limits,
                            durable.security_labels.read().budget(),
                            control,
                        )?,
                        domains,
                    }
                }
            },
            Self::SecurityLabels { input, domains } => {
                Self::read_security_labels(input, domains, engine, limits, control)?
            }
            Self::Transforms { input, domains } => {
                Self::read_transforms(input, domains, engine, limits, control)?
            }
            Self::TextSearchConfigurations { input, domains } => {
                Self::read_text_search_configurations(input, domains, engine, limits, control)?
            }
            Self::Routines { mut input, domains } => match input.advance(1)? {
                None => Self::Routines { input, domains },
                Some(prepared) => {
                    Self::install_routines(engine, domains, prepared, limits, control)?
                }
            },
            Self::Builtins {
                mut input,
                retained,
            } => match input.advance(1)? {
                Some(values) => {
                    *durable.builtin_routine_security.write() = values;
                    return Ok(AuthorityProgress::Complete(retained));
                }
                None => Self::Builtins { input, retained },
            },
        };
        Ok(AuthorityProgress::Pending(next))
    }
}
