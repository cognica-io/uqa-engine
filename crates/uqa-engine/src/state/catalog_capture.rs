//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Memory catalog generations register owning producers before Engine publication.

use super::{CatalogCell, DatabaseAuthority, DurableCatalogState};
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};
use uqa_storage::{memory_capture::MemoryCaptureRegistry, StorageBackendResult};

impl DurableCatalogState {
    pub(super) fn register_catalog_sources(
        &mut self,
        registry: &MemoryCaptureRegistry,
    ) -> StorageBackendResult<()> {
        self.register_type_sources(registry)?;
        self.register_metadata_sources(registry)?;
        self.register_foreign_sources(registry)?;
        self.views = CatalogCell::capture_source(
            self.views.snapshot(),
            Some(registry),
            uqa_sql::catalog::stored_view::ViewDefinitions::capture,
        )?;
        self.triggers = CatalogCell::capture_source(
            self.triggers.snapshot(),
            Some(registry),
            uqa_sql::catalog::events::TriggerCatalog::capture,
        )?;
        self.event_triggers = CatalogCell::capture_source(
            self.event_triggers.snapshot(),
            Some(registry),
            uqa_sql::catalog::events::EventTriggers::capture,
        )?;
        self.statistics_objects = CatalogCell::capture_source(
            self.statistics_objects.snapshot(),
            Some(registry),
            uqa_sql::catalog::statistics::StatisticsObjects::capture,
        )?;
        self.installed_extensions = CatalogCell::capture_source(
            self.installed_extensions.snapshot(),
            Some(registry),
            uqa_sql::catalog::extensions::InstalledExtensions::capture,
        )?;
        self.model_instances = CatalogCell::capture_source(
            self.model_instances.snapshot(),
            Some(registry),
            uqa_sql::catalog::extensions::ModelInstances::capture,
        )?;
        self.model_statistics = CatalogCell::capture_source(
            self.model_statistics.snapshot(),
            Some(registry),
            uqa_sql::catalog::extensions::ModelStatistics::capture,
        )?;
        self.initial_privileges = CatalogCell::capture_source(
            self.initial_privileges.snapshot(),
            Some(registry),
            uqa_sql::catalog::extensions::InitialPrivileges::capture,
        )?;
        self.publications = CatalogCell::capture_source(
            self.publications.snapshot(),
            Some(registry),
            uqa_sql::catalog::publications::Publications::capture,
        )?;
        self.subscriptions = CatalogCell::capture_source(
            self.subscriptions.snapshot(),
            Some(registry),
            uqa_sql::catalog::subscriptions::Subscriptions::capture,
        )?;
        self.replication_origins = CatalogCell::capture_source(
            self.replication_origins.snapshot(),
            Some(registry),
            uqa_sql::catalog::replication_origins::ReplicationOrigins::capture,
        )?;
        self.sql_user_functions = CatalogCell::capture_source(
            self.sql_user_functions.snapshot(),
            Some(registry),
            uqa_sql::routines::registry::RoutineRegistry::capture,
        )?;
        self.rules = CatalogCell::capture_source(
            self.rules.snapshot(),
            Some(registry),
            uqa_sql::catalog::events::RuleCatalog::capture,
        )?;
        self.register_authority_sources(registry)
    }

    fn register_type_sources(
        &mut self,
        registry: &MemoryCaptureRegistry,
    ) -> StorageBackendResult<()> {
        self.domains = CatalogCell::capture_source(
            self.domains.snapshot(),
            Some(registry),
            uqa_sql::catalog::type_definitions::TypeDefinitions::capture,
        )?;
        self.enums = CatalogCell::capture_source(
            self.enums.snapshot(),
            Some(registry),
            uqa_sql::catalog::type_definitions::TypeDefinitions::capture,
        )?;
        self.composites = CatalogCell::capture_source(
            self.composites.snapshot(),
            Some(registry),
            uqa_sql::catalog::type_definitions::TypeDefinitions::capture,
        )?;
        self.ranges = CatalogCell::capture_source(
            self.ranges.snapshot(),
            Some(registry),
            uqa_sql::catalog::type_definitions::TypeDefinitions::capture,
        )?;
        self.role_settings = CatalogCell::capture_source(
            self.role_settings.snapshot(),
            Some(registry),
            uqa_sql::catalog::roles::settings::RoleSettings::capture,
        )?;
        self.parameter_grants = CatalogCell::capture_source(
            self.parameter_grants.snapshot(),
            Some(registry),
            uqa_sql::catalog::security::parameters::ParameterGrants::capture,
        )?;
        self.index_support = CatalogCell::capture_source(
            self.index_support.snapshot(),
            Some(registry),
            uqa_sql::catalog::index::operator_families::declared::IndexSupport::capture,
        )?;
        self.operators = CatalogCell::capture_source(
            self.operators.snapshot(),
            Some(registry),
            uqa_sql::catalog::operators::declared::Operators::capture,
        )?;
        self.casts = CatalogCell::capture_source(
            self.casts.snapshot(),
            Some(registry),
            uqa_sql::catalog::casts::Casts::capture,
        )?;
        self.transforms = CatalogCell::capture_source(
            self.transforms.snapshot(),
            Some(registry),
            uqa_sql::catalog::transforms::Transforms::capture,
        )?;
        self.text_search_definitions = CatalogCell::capture_source(
            self.text_search_definitions.snapshot(),
            Some(registry),
            uqa_sql::catalog::text_search::definitions::TextSearchDefinitions::capture,
        )?;
        self.collation_definitions = CatalogCell::capture_source(
            self.collation_definitions.snapshot(),
            Some(registry),
            uqa_sql::catalog::collations::registry::CollationDefinitions::capture,
        )?;
        self.large_objects = CatalogCell::capture_source(
            self.large_objects.snapshot(),
            Some(registry),
            uqa_sql::catalog::security::large_objects::LargeObjects::capture,
        )?;
        self.shells = CatalogCell::capture_source(
            self.shells.snapshot(),
            Some(registry),
            uqa_sql::catalog::type_definitions::TypeDefinitions::capture,
        )?;
        Ok(())
    }

    fn register_foreign_sources(
        &mut self,
        registry: &MemoryCaptureRegistry,
    ) -> StorageBackendResult<()> {
        self.foreign_wrappers = CatalogCell::capture_source(
            self.foreign_wrappers.snapshot(),
            Some(registry),
            uqa_sql::catalog::foreign_wrapper::ForeignWrappers::capture,
        )?;
        self.user_mappings = CatalogCell::capture_source(
            self.user_mappings.snapshot(),
            Some(registry),
            uqa_sql::catalog::foreign_user_mapping::UserMappings::capture,
        )?;
        self.foreign_servers = CatalogCell::capture_source(
            self.foreign_servers.snapshot(),
            Some(registry),
            uqa_sql::catalog::foreign_server::ForeignServers::capture,
        )?;
        self.foreign_catalog = CatalogCell::capture_source(
            self.foreign_catalog.snapshot(),
            Some(registry),
            uqa_execution::catalog::foreign::ForeignCatalog::capture,
        )?;
        Ok(())
    }

    fn register_authority_sources(
        &mut self,
        registry: &MemoryCaptureRegistry,
    ) -> StorageBackendResult<()> {
        self.security_labels = CatalogCell::capture_source(
            self.security_labels.snapshot(),
            Some(registry),
            uqa_sql::catalog::security_labels::SecurityLabels::capture,
        )?;
        self.default_acls = CatalogCell::capture_source(
            self.default_acls.snapshot(),
            Some(registry),
            uqa_sql::catalog::security::default_acl::DefaultACLs::capture,
        )?;
        self.database_security = CatalogCell::capture_source(
            self.database_security.snapshot(),
            Some(registry),
            DatabaseAuthority::capture,
        )?;
        self.schemas = CatalogCell::capture_source(
            self.schemas.snapshot(),
            Some(registry),
            uqa_sql::catalog::security::schema_registry::SchemaRegistry::capture,
        )?;
        self.roles = CatalogCell::capture_source(
            self.roles.snapshot(),
            Some(registry),
            RoleDefinitions::capture,
        )?;
        self.role_memberships = CatalogCell::capture_source(
            self.role_memberships.snapshot(),
            Some(registry),
            RoleMemberships::capture,
        )?;
        self.builtin_routine_security = CatalogCell::capture_source(
            self.builtin_routine_security.snapshot(),
            Some(registry),
            uqa_sql::catalog::security::builtin_routines::BuiltinRoutineSecurities::capture,
        )?;
        self.system_relation_security = CatalogCell::capture_source(
            self.system_relation_security.snapshot(),
            Some(registry),
            uqa_sql::catalog::security::system_relations::SystemRelationSecurities::capture,
        )?;
        Ok(())
    }

    fn register_metadata_sources(
        &mut self,
        registry: &MemoryCaptureRegistry,
    ) -> StorageBackendResult<()> {
        self.comments = CatalogCell::capture_source(
            self.comments.snapshot(),
            Some(registry),
            uqa_execution::catalog::comments::capture::comments,
        )?;
        self.sequences = CatalogCell::capture_source(
            self.sequences.snapshot(),
            Some(registry),
            uqa_execution::catalog::sequence::registry::SequenceCatalog::capture,
        )?;
        self.graph_catalog_oids = CatalogCell::capture_source(
            self.graph_catalog_oids.snapshot(),
            Some(registry),
            uqa_sql::catalog::graph_oids::GraphOidRegistry::capture,
        )?;
        self.catalog_indexes = CatalogCell::capture_resource(
            self.catalog_indexes.snapshot(),
            registry,
            uqa_execution::catalog::index::registry::CatalogIndexes::capture,
        )?;
        self.scoring_params = CatalogCell::capture_resource(
            self.scoring_params.snapshot(),
            registry,
            uqa_storage::catalog::scoring_params::ScoringParameters::capture,
        )?;
        Ok(())
    }
}
