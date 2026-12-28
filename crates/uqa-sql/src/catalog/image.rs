//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Versioned native catalog images retain identities and evaluated authority without executing SQL.

use super::{
    casts::{CapturedCasts, Casts},
    collations::registry::{CapturedCollationDefinitions, CollationDefinitions},
    composite_type::StoredComposite,
    enum_type::StoredEnum,
    foreign_server::{CapturedForeignServers, ForeignServers},
    foreign_user_mapping::{CapturedUserMappings, UserMappings},
    foreign_wrapper::{CapturedForeignWrappers, ForeignWrappers},
    graph_oids::{CapturedGraphOidRegistry, GraphOidRegistry},
    index::operator_families::declared::{CapturedIndexSupport, IndexSupport},
    operators::declared::{CapturedOperators, Operators},
    range_type::StoredRange,
    roles::{CapturedRoleDefinitions, CapturedRoleMemberships, RoleDefinitions, RoleMemberships},
    security::{
        builtin_routines::{BuiltinRoutineSecurities, CapturedBuiltinRoutineSecurities},
        database::{CapturedDatabaseAuthority, DatabaseAuthority},
        schema_registry::{CapturedSchemaRegistry, SchemaRegistry},
        sequence_registry::{CapturedSequenceSecurities, SequenceSecurities},
        system_relations::{CapturedSystemRelationSecurities, SystemRelationSecurities},
    },
    shell_type::StoredShellType,
    text_search::definitions::{CapturedTextSearchDefinitions, TextSearchDefinitions},
    transforms::{CapturedTransforms, Transforms},
    type_definitions::{CapturedTypeDefinitions, TypeDefinitions},
};
use crate::SQLError;
use std::io::{Read, Write};
use uqa_core::{memory::MemoryBudget, CancellationToken};

mod column_types;
mod expressions;
mod fields;
mod function_dispatch;

const COLUMN_IMAGE: [u8; 8] = *b"UQACOL03";
const COMPOSITE_ELEMENT_TAG: u8 = 8;
const SQL_VALUE_TAG: u8 = 9;
const ARRAY_OPERATOR_TAG: u8 = 10;
mod input;
mod reader;
#[cfg(test)]
mod table_security_tests;
mod triggers;

const TABLE_CHECK_MAGIC: [u8; 8] = *b"UQATCK02";
const TABLE_HIERARCHY_MAGIC: [u8; 8] = *b"UQATHR05";
const TABLE_KEYS_MAGIC: [u8; 8] = *b"UQATKY03";
const FOREIGN_KEYS_MAGIC: [u8; 8] = *b"UQAFKY03";
const ROW_SECURITY: [u8; 8] = *b"UQARLS01";
pub use expressions::plans::table_row_security_image_reader;
pub use expressions::{
    columns_image_reader, dropped_attributes_image_reader, foreign_keys_image_reader,
    table_checks_image_reader, table_hierarchy_image_reader, table_keys_image_reader,
    DefinitionImageReader,
};
pub(crate) use input::StoredSyntaxRetirement;
pub use input::{
    read_columns_image, read_columns_image_from, read_columns_image_with_footprint,
    read_dropped_attributes_image, read_dropped_attributes_image_from, read_foreign_keys_image,
    read_foreign_keys_image_from, read_table_checks_image, read_table_checks_image_from,
    read_table_checks_image_with_footprint, read_table_hierarchy_image,
    read_table_hierarchy_image_from, read_table_hierarchy_image_with_footprint,
    read_table_keys_image, read_table_keys_image_from, CapturedExpressionPlan, CapturedPlan,
    CapturedQuery, CapturedScalar, CapturedStatement, CatalogImageInput,
};
pub(crate) use input::{read_table_row_security_image, read_table_row_security_image_from};
pub use reader::CatalogImageReader;
use reader::Entries;
pub use triggers::TriggerImageReader;

const FUNCTION_BINDING: [u8; 8] = *b"UQAFNB01";

const PARAMETER_GRANTS: [u8; 8] = *b"UQAPRA01";
const ROLE_SETTINGS: [u8; 8] = *b"UQARGS01";
const SECURITY_LABELS: [u8; 8] = *b"UQASLB01";
const ROLES: [u8; 8] = *b"UQAROL01";
const MEMBERSHIPS: [u8; 8] = *b"UQARMB01";
const SCHEMAS: [u8; 8] = *b"UQASCH01";
const DATABASE: [u8; 8] = *b"UQADBA01";
const DATABASE_WITH_LOGIN_FLAG: [u8; 8] = *b"UQADBA02";
const BUILTIN_ROUTINES: [u8; 8] = *b"UQABRA01";
const DEFAULT_ACLS: [u8; 8] = *b"UQADAC01";
const INDEX_SUPPORT: [u8; 8] = *b"UQAIXS01";
const OPERATORS: [u8; 8] = *b"UQAOPR01";
const CASTS: [u8; 8] = *b"UQACST01";
const TRANSFORMS: [u8; 8] = *b"UQATRF01";
const REPLICATION_ORIGINS: [u8; 8] = *b"UQAORG01";
const SUBSCRIPTIONS: [u8; 8] = *b"UQASUB01";
const INITIAL_PRIVILEGES: [u8; 8] = *b"UQAIPR01";
const EXTENSIONS: [u8; 8] = *b"UQAEXT01";
const MODEL_INSTANCES: [u8; 8] = *b"UQAMI001";
const MODEL_STATISTICS: [u8; 8] = *b"UQAMS001";
const PUBLICATIONS: [u8; 8] = *b"UQAPUB01";
const STATISTICS_OBJECTS: [u8; 8] = *b"UQASXO02";
const EVENT_TRIGGERS: [u8; 8] = *b"UQAETG01";
const TEXT_SEARCH_DEFINITIONS: [u8; 8] = *b"UQATSC01";
const COLLATION_DEFINITIONS: [u8; 8] = *b"UQACLD01";
const LARGE_OBJECTS: [u8; 8] = *b"UQALOM01";
const SYSTEM_RELATIONS: [u8; 8] = *b"UQASRA02";
const COMPOSITES: [u8; 8] = *b"UQACMP01";
const RANGES: [u8; 8] = *b"UQARNG01";
const ENUMS: [u8; 8] = *b"UQAENU01";
const SHELLS: [u8; 8] = *b"UQASHL02";
const FOREIGN_WRAPPERS: [u8; 8] = *b"UQAFWR01";
const USER_MAPPINGS: [u8; 8] = *b"UQAFUM01";
const FOREIGN_SERVERS: [u8; 8] = *b"UQAFSR01";
const GRAPH_OIDS: [u8; 8] = *b"UQAGOI01";
const SEQUENCE_AUTHORITIES: [u8; 8] = *b"UQASQA01";
const TABLE_SECURITY: [u8; 8] = *b"UQATSA02";
const VIEWS: [u8; 8] = *b"UQAVIW02";

impl crate::catalog::security::BoundTableSecurity {
    /// Borrow native table authority directly, preserving ACL paths and tuple revisions without a copied projection.
    pub fn image_reader<'a>(
        &'a self,
        cancellation: &'a CancellationToken,
    ) -> Result<CatalogImageReader<'a>, SQLError> {
        CatalogImageReader::new(
            Entries::NativeTableSecurity(Some(self)),
            TABLE_SECURITY,
            1,
            cancellation,
        )
    }

    /// Reconstruct unpublished native maps with their payload and node allowances. The enclosing catalog validates role and relation references before publication.
    pub fn read_image(
        reader: &mut dyn Read,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<uqa_core::memory::Budgeted<Self>, SQLError> {
        input::bound_table_security(reader, memory, cancellation)
    }

    /// Resume native table authority on a parent image without rebuilding grants or revisions.
    pub async fn read_image_from(
        input: uqa_core::image_io::AsyncImageInput<'_>,
    ) -> Result<uqa_core::memory::Budgeted<Self>, SQLError> {
        input::bound_table_security_from(input).await
    }
}

impl crate::catalog::security::table_binding::CapturedTableSecurity {
    /// Borrow exact table and column authority with original ACL tuple revisions. Reads are bounded and do not resolve roles or allocate payloads.
    pub fn image_reader<'a>(
        &'a self,
        cancellation: &'a CancellationToken,
    ) -> Result<CatalogImageReader<'a>, SQLError> {
        CatalogImageReader::new(
            Entries::TableSecurity(Some(self)),
            TABLE_SECURITY,
            1,
            cancellation,
        )
    }

    /// Reconstruct privately owned authority with admitted ordered ACL and revision vectors. The enclosing restore validates relation columns and the accompanying role catalog.
    pub fn read_image(
        reader: &mut dyn Read,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<uqa_core::memory::Budgeted<Self>, SQLError> {
        input::table_security(reader, memory, cancellation)
    }
}

fn invalid(message: &'static str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid catalog image: {message}"),
    }
}

impl crate::ast::FunctionBinding {
    /// Borrow the original selected function metadata. Bounded reads never resolve names or invoke a routine.
    pub fn image_reader<'a>(
        &'a self,
        cancellation: &'a CancellationToken,
    ) -> Result<CatalogImageReader<'a>, SQLError> {
        CatalogImageReader::new(
            Entries::FunctionBinding(Some(self)),
            FUNCTION_BINDING,
            1,
            cancellation,
        )
    }
    /// Reconstruct one complete native binding with admitted payloads and unchanged dispatch metadata.
    pub fn read_image(
        reader: &mut dyn Read,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<uqa_core::memory::Budgeted<Self>, SQLError> {
        input::function_binding_image(reader, memory, cancellation)
    }
}

macro_rules! catalog_image {
    ($captured:ty, $registry:ty, $entries:ident, $magic:ident, $read:ident) => {
        impl $captured {
            /// Borrow the original captured root. Preparation does not scan or copy definitions; each read emits at most 16 KiB.
            pub fn image_reader<'a>(
                &'a self,
                cancellation: &'a CancellationToken,
            ) -> Result<CatalogImageReader<'a>, SQLError> {
                CatalogImageReader::new(
                    Entries::$entries(self.iter()),
                    $magic,
                    self.len(),
                    cancellation,
                )
            }
            /// Drain the same bounded reader. The enclosing artifact owns publication and discards failed output.
            pub fn write_image(
                &self,
                writer: &mut dyn Write,
                cancellation: &CancellationToken,
            ) -> Result<u64, SQLError> {
                self.image_reader(cancellation)?.write_to(writer)
            }
        }
        impl $registry {
            /// Decode one complete image into an unpublished native registry. Payloads and tree construction retain `memory`; logical cross-catalog closure remains the enclosing restore owner's responsibility.
            pub fn read_image(
                reader: &mut dyn Read,
                memory: &MemoryBudget,
                cancellation: &CancellationToken,
            ) -> Result<Self, SQLError> {
                Self::read_image_with_mutation_budget(reader, memory, memory, cancellation)
            }

            /// Decode under the input allowance and transfer only future native edits to the destination owner's allowance. Original nodes, keys, payloads and captured predecessors retain their input reservations; completion neither copies the population nor retains input cancellation.
            pub fn read_image_with_mutation_budget(
                reader: &mut dyn Read,
                input: &MemoryBudget,
                mutations: &MemoryBudget,
                cancellation: &CancellationToken,
            ) -> Result<Self, SQLError> {
                Ok(input::$read(reader, input, cancellation)?.into_mutation_budget(mutations))
            }
        }
    };
}

catalog_image!(
    CapturedRoleDefinitions,
    RoleDefinitions,
    Roles,
    ROLES,
    roles
);
catalog_image!(
    CapturedSequenceSecurities,
    SequenceSecurities,
    SequenceAuthorities,
    SEQUENCE_AUTHORITIES,
    sequence_authorities
);
catalog_image!(
    CapturedRoleMemberships,
    RoleMemberships,
    Memberships,
    MEMBERSHIPS,
    memberships
);
catalog_image!(
    CapturedSchemaRegistry,
    SchemaRegistry,
    Schemas,
    SCHEMAS,
    schemas
);
catalog_image!(
    crate::catalog::security::default_acl::CapturedDefaultACLs,
    crate::catalog::security::default_acl::DefaultACLs,
    DefaultACLs,
    DEFAULT_ACLS,
    default_acls
);
catalog_image!(
    super::security::parameters::CapturedParameterGrants,
    super::security::parameters::ParameterGrants,
    ParameterGrants,
    PARAMETER_GRANTS,
    parameter_grants
);
catalog_image!(
    super::roles::settings::CapturedRoleSettings,
    super::roles::settings::RoleSettings,
    RoleSettings,
    ROLE_SETTINGS,
    role_settings
);
catalog_image!(
    super::security_labels::CapturedSecurityLabels,
    super::security_labels::SecurityLabels,
    SecurityLabels,
    SECURITY_LABELS,
    security_labels
);
catalog_image!(
    CapturedIndexSupport,
    IndexSupport,
    IndexSupport,
    INDEX_SUPPORT,
    index_support
);
catalog_image!(
    CapturedOperators,
    Operators,
    Operators,
    OPERATORS,
    operators
);
catalog_image!(CapturedCasts, Casts, Casts, CASTS, casts);
catalog_image!(
    CapturedTransforms,
    Transforms,
    Transforms,
    TRANSFORMS,
    transforms
);
catalog_image!(
    super::events::CapturedEventTriggers,
    super::events::EventTriggers,
    EventTriggers,
    EVENT_TRIGGERS,
    event_triggers
);
catalog_image!(
    super::security::large_objects::CapturedLargeObjects,
    super::security::large_objects::LargeObjects,
    LargeObjects,
    LARGE_OBJECTS,
    large_objects
);
catalog_image!(
    CapturedTextSearchDefinitions,
    TextSearchDefinitions,
    TextSearchDefinitions,
    TEXT_SEARCH_DEFINITIONS,
    text_search_definitions
);
catalog_image!(
    CapturedCollationDefinitions,
    CollationDefinitions,
    CollationDefinitions,
    COLLATION_DEFINITIONS,
    collation_definitions
);
catalog_image!(
    CapturedBuiltinRoutineSecurities,
    BuiltinRoutineSecurities,
    BuiltinRoutines,
    BUILTIN_ROUTINES,
    builtin_routines
);
catalog_image!(
    CapturedSystemRelationSecurities,
    SystemRelationSecurities,
    SystemRelations,
    SYSTEM_RELATIONS,
    system_relations
);
catalog_image!(
    CapturedTypeDefinitions<StoredEnum>,
    TypeDefinitions<StoredEnum>,
    Enums,
    ENUMS,
    enums
);
catalog_image!(
    CapturedTypeDefinitions<StoredShellType>,
    TypeDefinitions<StoredShellType>,
    Shells,
    SHELLS,
    shells
);
catalog_image!(
    CapturedUserMappings,
    UserMappings,
    UserMappings,
    USER_MAPPINGS,
    user_mappings
);
catalog_image!(
    CapturedForeignServers,
    ForeignServers,
    ForeignServers,
    FOREIGN_SERVERS,
    foreign_servers
);
catalog_image!(
    CapturedGraphOidRegistry,
    GraphOidRegistry,
    GraphOids,
    GRAPH_OIDS,
    graph_oids
);

catalog_image!(
    CapturedTypeDefinitions<StoredComposite>,
    TypeDefinitions<StoredComposite>,
    Composites,
    COMPOSITES,
    composites
);
catalog_image!(
    CapturedTypeDefinitions<StoredRange>,
    TypeDefinitions<StoredRange>,
    Ranges,
    RANGES,
    ranges
);

catalog_image!(
    CapturedForeignWrappers,
    ForeignWrappers,
    ForeignWrappers,
    FOREIGN_WRAPPERS,
    foreign_wrappers
);

impl CapturedDatabaseAuthority {
    pub fn image_reader<'a>(
        &'a self,
        cancellation: &'a CancellationToken,
    ) -> Result<CatalogImageReader<'a>, SQLError> {
        let format = if self.login_event_flag.is_some() {
            DATABASE_WITH_LOGIN_FLAG
        } else {
            DATABASE
        };
        CatalogImageReader::new(Entries::Database(Some(self)), format, 1, cancellation)
    }
    pub fn write_image(
        &self,
        writer: &mut dyn Write,
        cancellation: &CancellationToken,
    ) -> Result<u64, SQLError> {
        self.image_reader(cancellation)?.write_to(writer)
    }
}
impl DatabaseAuthority {
    pub fn read_image(
        reader: &mut dyn Read,
        memory: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<Self, SQLError> {
        Self::read_image_with_mutation_budget(reader, memory, memory, cancellation)
    }

    /// Preserve the original admitted authority tuple and use the destination allowance for later successors.
    pub fn read_image_with_mutation_budget(
        reader: &mut dyn Read,
        input: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<Self, SQLError> {
        Ok(input::database(reader, input, cancellation)?.into_mutation_budget(mutations))
    }
}

#[cfg(test)]
mod tests;

impl crate::ast::ConstraintDeferrability {
    const fn image_tag(self) -> u8 {
        match self {
            Self::NotDeferrable => 0,
            Self::InitiallyImmediate => 1,
            Self::InitiallyDeferred => 2,
        }
    }

    fn from_image_tag(tag: u8) -> Option<Self> {
        [
            Self::NotDeferrable,
            Self::InitiallyImmediate,
            Self::InitiallyDeferred,
        ]
        .into_iter()
        .find(|value| value.image_tag() == tag)
    }
}
