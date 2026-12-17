//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Private authority generations retain their original position around routine placeholders.

use super::Engine;
use std::sync::Arc;
use uqa_execution::catalog::large_objects::LargeObjectCatalogInput;
use uqa_execution::{
    catalog::{
        casts::persistence::CastCatalogInput, collations::CollationCatalogInput,
        domain::DomainRestoreState, event_triggers::persistence::EventTriggerCatalogInput,
        index_support::persistence::IndexSupportCatalogInput,
        operators::persistence::OperatorCatalogInput,
        publications::persistence::PublicationCatalogInput,
        replication_origins::persistence::ReplicationOriginCatalogInput,
        security::builtin_routines::input::BuiltinRoutineCatalogInput,
        security::database_lifecycle::input::DatabaseCatalogInput,
        security::default_acl::persistence::DefaultACLInput,
        security::parameters::ParameterGrantInput,
        security::role_settings::persistence::RoleSettingsInput,
        security::system_relations::input::SystemRelationCatalogInput,
        security_labels::SecurityLabelInput, statistics::persistence::StatisticsCatalogInput,
        subscriptions::persistence::SubscriptionCatalogInput,
        text_search::persistence::TextSearchCatalogInput,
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
    DefaultACLs {
        input: DefaultACLInput,
        domains: DomainRestoreState,
    },
    RoleSettings {
        input: RoleSettingsInput,
        domains: DomainRestoreState,
    },
    ParameterGrants {
        input: ParameterGrantInput,
        domains: DomainRestoreState,
    },
    SecurityLabels {
        input: SecurityLabelInput,
        domains: DomainRestoreState,
    },
    IndexSupport {
        input: IndexSupportCatalogInput,
        domains: DomainRestoreState,
    },
    Operators {
        input: OperatorCatalogInput,
        domains: DomainRestoreState,
    },
    Casts {
        input: CastCatalogInput,
        domains: DomainRestoreState,
    },
    Transforms {
        input: TransformCatalogInput,
        domains: DomainRestoreState,
    },
    EventTriggers {
        input: EventTriggerCatalogInput,
        domains: DomainRestoreState,
    },
    StatisticsObjects {
        input: StatisticsCatalogInput,
        domains: DomainRestoreState,
    },
    Publications {
        input: PublicationCatalogInput,
        domains: DomainRestoreState,
    },
    Subscriptions {
        input: SubscriptionCatalogInput,
        domains: DomainRestoreState,
    },
    ReplicationOrigins {
        input: ReplicationOriginCatalogInput,
        domains: DomainRestoreState,
    },
    TextSearchDefinitions {
        input: TextSearchCatalogInput,
        domains: DomainRestoreState,
    },
    CollationDefinitions {
        input: CollationCatalogInput,
        domains: DomainRestoreState,
    },
    LargeObjects {
        input: LargeObjectCatalogInput,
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

// One input window per advance. Only a complete registry can
// replace the durable generation and start the following catalog.
macro_rules! advance_definitions {
    (install $durable:ident, $field:ident, $rows:ident, roles) => {
        *$durable.$field.write() = $rows
    };
    (install $durable:ident, $field:ident, $rows:ident) => {
        $durable.$field.write().replace_durable($rows)
    };
    ($catalog:ident, $durable:ident, $limits:ident, $control:ident; $input:ident,$domains:ident,$stage:ident,$field:ident => $next:ident,$next_field:ident,$reader:ident $(, $roles:ident)?) => {
        match $input.advance(1)? {
            None => Self::$stage {
                input: $input,
                domains: $domains,
            },
            Some(rows) => {
                advance_definitions!(install $durable, $field, rows $(, $roles)?);
                Self::$next {
                    input: $reader::new(
                        Arc::clone($catalog),
                        $($durable.$roles.read().clone(),)?
                        $limits,
                        $durable.$next_field.read().budget(),
                        $control,
                    )?,
                    domains: $domains,
                }
            }
        }
    };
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

    fn read_default_acls(
        mut input: DefaultACLInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(defaults) = input.advance(1)? else {
            return Ok(Self::DefaultACLs { input, domains });
        };
        let durable = &engine.durable;
        durable.default_acls.write().replace_durable(defaults);
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        Ok(Self::RoleSettings {
            input: RoleSettingsInput::new(
                Arc::clone(catalog),
                durable.roles.read().clone(),
                limits,
                durable.role_settings.read().budget(),
                control,
            )?,
            domains,
        })
    }

    fn read_role_settings(
        mut input: RoleSettingsInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(settings) = input.advance(1)? else {
            return Ok(Self::RoleSettings { input, domains });
        };
        engine
            .durable
            .role_settings
            .write()
            .replace_durable(settings);
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        Ok(Self::ParameterGrants {
            input: ParameterGrantInput::new(
                Arc::clone(catalog),
                limits,
                engine.durable.parameter_grants.read().budget(),
                control,
            )?,
            domains,
        })
    }

    fn read_parameter_grants(
        mut input: ParameterGrantInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(grants) = input.advance(1)? else {
            return Ok(Self::ParameterGrants { input, domains });
        };
        engine
            .durable
            .parameter_grants
            .write()
            .replace_durable(grants);
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        Ok(Self::SecurityLabels {
            input: SecurityLabelInput::new(
                Arc::clone(catalog),
                limits,
                engine.durable.security_labels.read().budget(),
                control,
            )?,
            domains,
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

    fn read_text_search_definitions(
        mut input: TextSearchCatalogInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(configurations) = input.advance(1)? else {
            return Ok(Self::TextSearchDefinitions { input, domains });
        };
        engine.install_restored_text_search_definitions(configurations)?;
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        Ok(Self::CollationDefinitions {
            input: CollationCatalogInput::new(
                Arc::clone(catalog),
                limits,
                engine.durable.collation_definitions.read().budget(),
                control,
            )?,
            domains,
        })
    }

    fn read_collation_definitions(
        mut input: CollationCatalogInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(definitions) = input.advance(1)? else {
            return Ok(Self::CollationDefinitions { input, domains });
        };
        // The private candidate checks the restored namespace and owner in its resumable relationship pass.
        engine
            .durable
            .collation_definitions
            .write()
            .replace_durable(definitions);
        let catalog = engine.storage.catalog.as_ref().expect("persistent catalog");
        Ok(Self::LargeObjects {
            input: LargeObjectCatalogInput::new(
                Arc::clone(catalog),
                limits,
                engine.durable.large_objects.read().budget(),
                control,
            )?,
            domains,
        })
    }

    fn read_large_objects(
        mut input: LargeObjectCatalogInput,
        domains: DomainRestoreState,
        engine: &Engine,
        limits: CatalogInputLimits,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let Some(objects) = input.advance(1)? else {
            return Ok(Self::LargeObjects { input, domains });
        };
        // The private restore candidate checks these ACLs in its bounded relationship pass.
        engine
            .durable
            .large_objects
            .write()
            .replace_durable(objects);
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
        Ok(AuthorityProgress::Pending(match self {
            Self::Begin(domains) => Self::begin_system_authority(engine, domains, limits, control)?,
            Self::System { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input, domains, System, system_relation_security => Database, database_security, DatabaseCatalogInput, roles)
            }
            Self::Database { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input, domains, Database, database_security => DefaultACLs, default_acls, DefaultACLInput, roles)
            }
            Self::DefaultACLs { input, domains } => {
                Self::read_default_acls(input, domains, engine, limits, control)?
            }
            Self::RoleSettings { input, domains } => {
                Self::read_role_settings(input, domains, engine, limits, control)?
            }
            Self::ParameterGrants { input, domains } => {
                Self::read_parameter_grants(input, domains, engine, limits, control)?
            }
            Self::SecurityLabels { input, domains } => {
                Self::read_security_labels(input, domains, engine, limits, control)?
            }
            Self::Transforms { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,Transforms,transforms => Casts,casts,CastCatalogInput)
            }
            Self::Casts { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,Casts,casts => Operators,operators,OperatorCatalogInput)
            }
            Self::Operators { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,Operators,operators => IndexSupport,index_support,IndexSupportCatalogInput)
            }
            Self::IndexSupport { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,IndexSupport,index_support => EventTriggers,event_triggers,EventTriggerCatalogInput)
            }
            Self::EventTriggers { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,EventTriggers,event_triggers => StatisticsObjects,statistics_objects,StatisticsCatalogInput)
            }
            Self::StatisticsObjects { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,StatisticsObjects,statistics_objects => Publications,publications,PublicationCatalogInput)
            }
            Self::Publications { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,Publications,publications => Subscriptions,subscriptions,SubscriptionCatalogInput)
            }
            Self::Subscriptions { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,Subscriptions,subscriptions => ReplicationOrigins,replication_origins,ReplicationOriginCatalogInput)
            }
            Self::ReplicationOrigins { mut input, domains } => {
                advance_definitions!(catalog, durable, limits, control; input,domains,ReplicationOrigins,replication_origins => TextSearchDefinitions,text_search_definitions,TextSearchCatalogInput)
            }
            Self::TextSearchDefinitions { input, domains } => {
                Self::read_text_search_definitions(input, domains, engine, limits, control)?
            }
            Self::CollationDefinitions { input, domains } => {
                Self::read_collation_definitions(input, domains, engine, limits, control)?
            }
            Self::LargeObjects { input, domains } => {
                Self::read_large_objects(input, domains, engine, limits, control)?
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
        }))
    }
}
