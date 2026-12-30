//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog signatures and OUT parameters of record-valued catalog routines.

pub mod fields;
use super::replication_slots::reports as slots;

use super::{
    backend_activity, backend_progress,
    builtin_routines::{BuiltinRoutineCatalogEntry, BuiltinRoutineIdentity},
    lock_status,
    operators::OperandType,
    server_configuration::ConfigurationView,
    wait_events,
};
use crate::{
    ast::{FunctionBinding, FunctionDispatch},
    ColumnType,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogRecord {
    Locks,
    WaitEvents,
    MultiXactMembers,
    MCVListItems,
    Activity,
    SharedMemoryAllocations,
    SharedMemoryAllocationsNUMA,
    BackendMemoryContexts,
    ActiveIO,
    Progress,
    Config,
    FileSettings,
    HBAFileRules,
    IdentFileMappings,
    SLRU,
    RecoveryPrefetch,
    Archiver,
    IO,
    WAL,
    BackendIO,
    BackendWAL,
    AvailableExtensions,
    AvailableExtensionVersions,
    ExtensionUpdatePaths,
    PublicationTables,
    ReplicationOriginStatus,
    SubscriptionWorkers,
    SubscriptionStats,
    ReplicationSlots,
    ReplicationSlotStats,
    CreatePhysicalSlot,
    CreateLogicalSlot,
    AdvanceSlot,
    CopyPhysicalSlot,
    CopyPhysicalSlotTemporary,
    CopyLogicalSlot,
    CopyLogicalSlotTemporary,
    CopyLogicalSlotPlugin,
    WALSenders,
    WALReceiver,
    PreparedTransactions,
    ParserTokensByName,
    ParserTokensByOID,
    IdentifyObject,
    IdentifyObjectAsAddress,
    GetObjectAddress,
}

const TOKEN_TYPE_NAME: &str = "ts_token_type";
const fn token_types(parser: OperandType) -> [i64; 4] {
    [
        parser as i64,
        OperandType::Int4 as i64,
        OperandType::Text as i64,
        OperandType::Text as i64,
    ]
}

const fn token_names(parser: &'static str) -> [&'static str; 4] {
    use super::text_search::TOKEN_COLUMNS;
    [parser, TOKEN_COLUMNS[0], TOKEN_COLUMNS[1], TOKEN_COLUMNS[2]]
}

const PUBLICATION_OUTPUT: [i64; 4] = [
    OperandType::Oid as i64,
    OperandType::Oid as i64,
    super::type_metadata::INT2_VECTOR_OID,
    super::type_metadata::NODE_TREE_OID,
];
const PUBLICATION_OIDS: &[i64] = &[
    OperandType::TextArray as i64,
    PUBLICATION_OUTPUT[0],
    PUBLICATION_OUTPUT[1],
    PUBLICATION_OUTPUT[2],
    PUBLICATION_OUTPUT[3],
];
static PUBLICATION_TYPES: std::sync::LazyLock<[ColumnType; PUBLICATION_OUTPUT.len()]> =
    std::sync::LazyLock::new(|| fields::column_types(PUBLICATION_OUTPUT));

const MCV_OUTPUT: [i64; 5] = [
    OperandType::Int4 as i64,
    OperandType::TextArray as i64,
    OperandType::BoolArray as i64,
    OperandType::Float8 as i64,
    OperandType::Float8 as i64,
];
const MCV_TYPES: &[i64] = &[
    crate::ast::StatisticsKind::MCV.type_oid(),
    MCV_OUTPUT[0],
    MCV_OUTPUT[1],
    MCV_OUTPUT[2],
    MCV_OUTPUT[3],
    MCV_OUTPUT[4],
];
static MCV_OUTPUT_TYPES: std::sync::LazyLock<[ColumnType; MCV_OUTPUT.len()]> =
    std::sync::LazyLock::new(|| fields::column_types(MCV_OUTPUT));

const MEMBERS_OIDS: &[i64] = &[
    OperandType::Xid as i64,
    OperandType::Xid as i64,
    OperandType::Text as i64,
];
const MEMBERS_NAMES: &[&str] = &["multixid", "xid", "mode"];
const MEMBER_PARAMETERS: usize = 1;
const MEMBER_OUTPUT_TYPES: &[ColumnType] = &[ColumnType::Xid, ColumnType::Text];
const WAIT_EVENT_OUTPUT_TYPES: &[ColumnType] = &wait_events::TYPES;

impl CatalogRecord {
    pub const fn bootstrap_execute_acl(self) -> Option<&'static [crate::ast::RoutineACLEntry]> {
        use crate::ast::RoutineACLEntry;
        use uqa_core::catalog_role::RoleIdentity;
        const OWNER: RoleIdentity = RoleIdentity::BOOTSTRAP;
        use crate::catalog::security::builtin_routines::OWNER_EXECUTE;
        const STATISTICS: &[RoutineACLEntry] = &[
            OWNER_EXECUTE,
            RoutineACLEntry {
                role: Some(uqa_core::catalog_role::PredefinedRole::READ_ALL_STATS.identity),
                grantor: OWNER,
                grant_option: false,
            },
        ];
        match self {
            Self::SharedMemoryAllocations
            | Self::SharedMemoryAllocationsNUMA
            | Self::BackendMemoryContexts
            | Self::ActiveIO => Some(STATISTICS),
            Self::ReplicationOriginStatus
            | Self::Config
            | Self::FileSettings
            | Self::HBAFileRules
            | Self::IdentFileMappings => Some(&[OWNER_EXECUTE]),
            _ => None,
        }
    }

    pub const ALL: [Self; Self::GetObjectAddress as usize + 1] = [
        Self::Locks,
        Self::WaitEvents,
        Self::MultiXactMembers,
        Self::MCVListItems,
        Self::AvailableExtensions,
        Self::AvailableExtensionVersions,
        Self::ExtensionUpdatePaths,
        Self::PublicationTables,
        Self::ReplicationOriginStatus,
        Self::Activity,
        Self::SharedMemoryAllocations,
        Self::SharedMemoryAllocationsNUMA,
        Self::BackendMemoryContexts,
        Self::ActiveIO,
        Self::Progress,
        Self::Config,
        Self::FileSettings,
        Self::HBAFileRules,
        Self::IdentFileMappings,
        Self::SLRU,
        Self::RecoveryPrefetch,
        Self::Archiver,
        Self::IO,
        Self::WAL,
        Self::BackendIO,
        Self::BackendWAL,
        Self::SubscriptionWorkers,
        Self::SubscriptionStats,
        Self::ReplicationSlots,
        Self::ReplicationSlotStats,
        Self::CreatePhysicalSlot,
        Self::CreateLogicalSlot,
        Self::AdvanceSlot,
        Self::CopyPhysicalSlot,
        Self::CopyPhysicalSlotTemporary,
        Self::CopyLogicalSlot,
        Self::CopyLogicalSlotTemporary,
        Self::CopyLogicalSlotPlugin,
        Self::WALSenders,
        Self::WALReceiver,
        Self::PreparedTransactions,
        Self::ParserTokensByName,
        Self::ParserTokensByOID,
        Self::IdentifyObject,
        Self::IdentifyObjectAsAddress,
        Self::GetObjectAddress,
    ];

    pub const fn identity(self) -> BuiltinRoutineIdentity {
        match self {
            Self::SLRU => super::server_statistics::SLRU.routine,
            Self::RecoveryPrefetch => super::server_statistics::RECOVERY_PREFETCH.routine,
            Self::Archiver => super::server_statistics::ARCHIVER.routine,
            Self::IO => super::server_statistics::IO.routine,
            Self::WAL => super::server_statistics::WAL.routine,
            Self::BackendIO => super::server_statistics::BACKEND_IO.routine,
            Self::BackendWAL => super::server_statistics::BACKEND_WAL.routine,
            Self::SubscriptionWorkers => super::subscriptions::reports::WORKERS.routine,
            Self::SubscriptionStats => super::subscriptions::reports::COUNTERS.routine,
            Self::WALSenders => super::wal_activity::SENDERS.routine,
            Self::WALReceiver => super::wal_activity::RECEIVER.routine,
            Self::PreparedTransactions => super::prepared_transactions::TRANSACTIONS.routine,
            Self::IdentifyObject => fields::IDENTIFY_OBJECT.routine,
            Self::IdentifyObjectAsAddress => fields::IDENTIFY_ADDRESS.routine,
            Self::GetObjectAddress => fields::GET_ADDRESS.routine,
            Self::ReplicationSlots => slots::SLOTS.routine,
            Self::ReplicationSlotStats => slots::COUNTERS.routine,
            Self::CreatePhysicalSlot => slots::CREATE_PHYSICAL.routine,
            Self::CreateLogicalSlot => slots::CREATE_LOGICAL.routine,
            Self::AdvanceSlot => slots::ADVANCE.routine,
            Self::CopyPhysicalSlot => slots::COPY_PHYSICAL.routine,
            Self::CopyPhysicalSlotTemporary => slots::COPY_PHYSICAL_TEMPORARY.routine,
            Self::CopyLogicalSlot => slots::COPY_LOGICAL.routine,
            Self::CopyLogicalSlotTemporary => slots::COPY_LOGICAL_TEMPORARY.routine,
            Self::CopyLogicalSlotPlugin => slots::COPY_LOGICAL_PLUGIN.routine,
            Self::Activity => backend_activity::ROUTINE,
            Self::AvailableExtensions => fields::AVAILABLE_EXTENSIONS.routine,
            Self::AvailableExtensionVersions => fields::AVAILABLE_VERSIONS.routine,
            Self::ExtensionUpdatePaths => fields::UPDATE_PATHS.routine,
            Self::PublicationTables => BuiltinRoutineIdentity {
                oid: 6119,
                name: "pg_get_publication_tables",
                kind: 'f',
                argument_types: PUBLICATION_OIDS.split_at(1).0,
            },
            Self::Progress => backend_progress::ROUTINE,
            Self::ActiveIO => fields::ACTIVE_IO.routine,
            Self::ReplicationOriginStatus => fields::REPLICATION_ORIGIN_STATUS.routine,
            Self::Config => ConfigurationView::Build.fields().routine,
            Self::FileSettings => ConfigurationView::FileSettings.fields().routine,
            Self::HBAFileRules => ConfigurationView::HBAFileRules.fields().routine,
            Self::IdentFileMappings => ConfigurationView::IdentFileMappings.fields().routine,
            Self::Locks => lock_status::ROUTINE,
            Self::SharedMemoryAllocations => super::shared_memory::ALLOCATIONS.routine,
            Self::SharedMemoryAllocationsNUMA => super::shared_memory::NUMA.routine,
            Self::BackendMemoryContexts => super::backend_memory_contexts::ROUTINE,
            Self::WaitEvents => wait_events::ROUTINE,
            Self::MCVListItems => BuiltinRoutineIdentity {
                oid: 3427,
                name: "pg_mcv_list_items",
                kind: 'f',
                argument_types: MCV_TYPES.split_at(1).0,
            },
            Self::ParserTokensByName | Self::ParserTokensByOID => BuiltinRoutineIdentity {
                oid: if matches!(self, Self::ParserTokensByName) {
                    3714
                } else {
                    3713
                },
                name: TOKEN_TYPE_NAME,
                kind: 'f',
                argument_types: self.all_types().split_at(1).0,
            },
            Self::MultiXactMembers => BuiltinRoutineIdentity {
                oid: 3819,
                name: "pg_get_multixact_members",
                kind: 'f',
                argument_types: MEMBERS_OIDS.split_at(MEMBER_PARAMETERS).0,
            },
        }
    }

    pub const fn all_names(self) -> &'static [&'static str] {
        match self {
            Self::SLRU => super::server_statistics::SLRU.names,
            Self::RecoveryPrefetch => super::server_statistics::RECOVERY_PREFETCH.names,
            Self::Archiver => super::server_statistics::ARCHIVER.names,
            Self::IO => super::server_statistics::IO.names,
            Self::WAL => super::server_statistics::WAL.names,
            Self::BackendIO => super::server_statistics::BACKEND_IO.names,
            Self::BackendWAL => super::server_statistics::BACKEND_WAL.names,
            Self::SubscriptionWorkers => super::subscriptions::reports::WORKERS.names,
            Self::SubscriptionStats => super::subscriptions::reports::COUNTERS.names,
            Self::WALSenders => super::wal_activity::SENDERS.names,
            Self::WALReceiver => super::wal_activity::RECEIVER.names,
            Self::PreparedTransactions => super::prepared_transactions::TRANSACTIONS.names,
            Self::IdentifyObject => fields::IDENTIFY_OBJECT.names,
            Self::IdentifyObjectAsAddress => fields::IDENTIFY_ADDRESS.names,
            Self::GetObjectAddress => fields::GET_ADDRESS.names,
            Self::ReplicationSlots => slots::SLOTS.names,
            Self::ReplicationSlotStats => slots::COUNTERS.names,
            Self::CreatePhysicalSlot => slots::CREATE_PHYSICAL.names,
            Self::CreateLogicalSlot => slots::CREATE_LOGICAL.names,
            Self::AdvanceSlot => slots::ADVANCE.names,
            Self::CopyPhysicalSlot => slots::COPY_PHYSICAL.names,
            Self::CopyPhysicalSlotTemporary => slots::COPY_PHYSICAL_TEMPORARY.names,
            Self::CopyLogicalSlot => slots::COPY_LOGICAL.names,
            Self::CopyLogicalSlotTemporary => slots::COPY_LOGICAL_TEMPORARY.names,
            Self::CopyLogicalSlotPlugin => slots::COPY_LOGICAL_PLUGIN.names,
            Self::Activity => backend_activity::ALL_NAMES,
            Self::AvailableExtensions => fields::AVAILABLE_EXTENSIONS.names,
            Self::AvailableExtensionVersions => fields::AVAILABLE_VERSIONS.names,
            Self::ExtensionUpdatePaths => fields::UPDATE_PATHS.names,
            Self::PublicationTables => &["pubname", "pubid", "relid", "attrs", "qual"],
            Self::Progress => backend_progress::NAMES,
            Self::ActiveIO => fields::ACTIVE_IO.names,
            Self::ReplicationOriginStatus => fields::REPLICATION_ORIGIN_STATUS.names,
            Self::Config => ConfigurationView::Build.fields().names,
            Self::FileSettings => ConfigurationView::FileSettings.fields().names,
            Self::HBAFileRules => ConfigurationView::HBAFileRules.fields().names,
            Self::IdentFileMappings => ConfigurationView::IdentFileMappings.fields().names,
            Self::Locks => lock_status::NAMES,
            Self::SharedMemoryAllocations => super::shared_memory::ALLOCATIONS.names,
            Self::SharedMemoryAllocationsNUMA => super::shared_memory::NUMA.names,
            Self::BackendMemoryContexts => super::backend_memory_contexts::NAMES,
            Self::WaitEvents => &wait_events::NAMES,
            Self::ParserTokensByName => const { &token_names("parser_name") },
            Self::ParserTokensByOID => const { &token_names("parser_oid") },
            Self::MultiXactMembers => MEMBERS_NAMES,
            Self::MCVListItems => &[
                "mcv_list",
                "index",
                "values",
                "nulls",
                "frequency",
                "base_frequency",
            ],
        }
    }

    pub const fn all_types(self) -> &'static [i64] {
        match self {
            Self::SLRU => super::server_statistics::SLRU.oids,
            Self::RecoveryPrefetch => super::server_statistics::RECOVERY_PREFETCH.oids,
            Self::Archiver => super::server_statistics::ARCHIVER.oids,
            Self::IO => super::server_statistics::IO.oids,
            Self::WAL => super::server_statistics::WAL.oids,
            Self::BackendIO => super::server_statistics::BACKEND_IO.oids,
            Self::BackendWAL => super::server_statistics::BACKEND_WAL.oids,
            Self::SubscriptionWorkers => super::subscriptions::reports::WORKERS.oids,
            Self::SubscriptionStats => super::subscriptions::reports::COUNTERS.oids,
            Self::WALSenders => super::wal_activity::SENDERS.oids,
            Self::WALReceiver => super::wal_activity::RECEIVER.oids,
            Self::PreparedTransactions => super::prepared_transactions::TRANSACTIONS.oids,
            Self::IdentifyObject => fields::IDENTIFY_OBJECT.oids,
            Self::IdentifyObjectAsAddress => fields::IDENTIFY_ADDRESS.oids,
            Self::GetObjectAddress => fields::GET_ADDRESS.oids,
            Self::ReplicationSlots => slots::SLOTS.oids,
            Self::ReplicationSlotStats => slots::COUNTERS.oids,
            Self::CreatePhysicalSlot => slots::CREATE_PHYSICAL.oids,
            Self::CreateLogicalSlot => slots::CREATE_LOGICAL.oids,
            Self::AdvanceSlot => slots::ADVANCE.oids,
            Self::CopyPhysicalSlot => slots::COPY_PHYSICAL.oids,
            Self::CopyPhysicalSlotTemporary => slots::COPY_PHYSICAL_TEMPORARY.oids,
            Self::CopyLogicalSlot => slots::COPY_LOGICAL.oids,
            Self::CopyLogicalSlotTemporary => slots::COPY_LOGICAL_TEMPORARY.oids,
            Self::CopyLogicalSlotPlugin => slots::COPY_LOGICAL_PLUGIN.oids,
            Self::Activity => backend_activity::ALL_OIDS,
            Self::AvailableExtensions => fields::AVAILABLE_EXTENSIONS.oids,
            Self::AvailableExtensionVersions => fields::AVAILABLE_VERSIONS.oids,
            Self::ExtensionUpdatePaths => fields::UPDATE_PATHS.oids,
            Self::PublicationTables => PUBLICATION_OIDS,
            Self::Progress => backend_progress::OIDS,
            Self::ActiveIO => fields::ACTIVE_IO.oids,
            Self::ReplicationOriginStatus => fields::REPLICATION_ORIGIN_STATUS.oids,
            Self::Config => ConfigurationView::Build.fields().oids,
            Self::FileSettings => ConfigurationView::FileSettings.fields().oids,
            Self::HBAFileRules => ConfigurationView::HBAFileRules.fields().oids,
            Self::IdentFileMappings => ConfigurationView::IdentFileMappings.fields().oids,
            Self::Locks => lock_status::OIDS,
            Self::SharedMemoryAllocations => super::shared_memory::ALLOCATIONS.oids,
            Self::SharedMemoryAllocationsNUMA => super::shared_memory::NUMA.oids,
            Self::BackendMemoryContexts => super::backend_memory_contexts::OIDS,
            Self::WaitEvents => &[OperandType::Text as i64; wait_events::NAMES.len()],
            Self::ParserTokensByName => const { &token_types(OperandType::Text) },
            Self::ParserTokensByOID => const { &token_types(OperandType::Oid) },
            Self::MultiXactMembers => MEMBERS_OIDS,
            Self::MCVListItems => MCV_TYPES,
        }
    }

    pub const fn modes(self) -> &'static [&'static str] {
        match self {
            Self::SLRU => super::server_statistics::SLRU.modes,
            Self::RecoveryPrefetch => super::server_statistics::RECOVERY_PREFETCH.modes,
            Self::Archiver => super::server_statistics::ARCHIVER.modes,
            Self::IO => super::server_statistics::IO.modes,
            Self::WAL => super::server_statistics::WAL.modes,
            Self::BackendIO => super::server_statistics::BACKEND_IO.modes,
            Self::BackendWAL => super::server_statistics::BACKEND_WAL.modes,
            Self::SubscriptionWorkers => super::subscriptions::reports::WORKERS.modes,
            Self::SubscriptionStats => super::subscriptions::reports::COUNTERS.modes,
            Self::WALSenders => super::wal_activity::SENDERS.modes,
            Self::WALReceiver => super::wal_activity::RECEIVER.modes,
            Self::PreparedTransactions => super::prepared_transactions::TRANSACTIONS.modes,
            Self::IdentifyObject => fields::IDENTIFY_OBJECT.modes,
            Self::IdentifyObjectAsAddress => fields::IDENTIFY_ADDRESS.modes,
            Self::GetObjectAddress => fields::GET_ADDRESS.modes,
            Self::ReplicationSlots => slots::SLOTS.modes,
            Self::ReplicationSlotStats => slots::COUNTERS.modes,
            Self::CreatePhysicalSlot => slots::CREATE_PHYSICAL.modes,
            Self::CreateLogicalSlot => slots::CREATE_LOGICAL.modes,
            Self::AdvanceSlot => slots::ADVANCE.modes,
            Self::CopyPhysicalSlot => slots::COPY_PHYSICAL.modes,
            Self::CopyPhysicalSlotTemporary => slots::COPY_PHYSICAL_TEMPORARY.modes,
            Self::CopyLogicalSlot => slots::COPY_LOGICAL.modes,
            Self::CopyLogicalSlotTemporary => slots::COPY_LOGICAL_TEMPORARY.modes,
            Self::CopyLogicalSlotPlugin => slots::COPY_LOGICAL_PLUGIN.modes,
            Self::Activity => backend_activity::MODES,
            Self::AvailableExtensions => fields::AVAILABLE_EXTENSIONS.modes,
            Self::AvailableExtensionVersions => fields::AVAILABLE_VERSIONS.modes,
            Self::ExtensionUpdatePaths => fields::UPDATE_PATHS.modes,
            Self::PublicationTables => &["v", "o", "o", "o", "o"],
            Self::Progress => backend_progress::MODES,
            Self::ActiveIO => fields::ACTIVE_IO.modes,
            Self::ReplicationOriginStatus => fields::REPLICATION_ORIGIN_STATUS.modes,
            Self::Config => ConfigurationView::Build.fields().modes,
            Self::FileSettings => ConfigurationView::FileSettings.fields().modes,
            Self::HBAFileRules => ConfigurationView::HBAFileRules.fields().modes,
            Self::IdentFileMappings => ConfigurationView::IdentFileMappings.fields().modes,
            Self::Locks => &["o"; lock_status::NAMES.len()],
            Self::SharedMemoryAllocations => super::shared_memory::ALLOCATIONS.modes,
            Self::SharedMemoryAllocationsNUMA => super::shared_memory::NUMA.modes,
            Self::BackendMemoryContexts => super::backend_memory_contexts::MODES,
            Self::WaitEvents => &["o"; wait_events::NAMES.len()],
            Self::ParserTokensByName | Self::ParserTokensByOID => &["i", "o", "o", "o"],
            Self::MultiXactMembers => &["i", "o", "o"],
            Self::MCVListItems => &["i", "o", "o", "o", "o", "o"],
        }
    }

    pub const fn output_names(self) -> &'static [&'static str] {
        self.all_names()
            .split_at(self.identity().argument_types.len())
            .1
    }

    pub fn output_types(self) -> &'static [ColumnType] {
        match self {
            Self::SLRU => (super::server_statistics::SLRU.types)(),
            Self::RecoveryPrefetch => (super::server_statistics::RECOVERY_PREFETCH.types)(),
            Self::Archiver => (super::server_statistics::ARCHIVER.types)(),
            Self::IO => (super::server_statistics::IO.types)(),
            Self::WAL => (super::server_statistics::WAL.types)(),
            Self::BackendIO => (super::server_statistics::BACKEND_IO.types)(),
            Self::BackendWAL => (super::server_statistics::BACKEND_WAL.types)(),
            Self::SubscriptionWorkers => super::subscriptions::reports::WORKERS.types,
            Self::SubscriptionStats => super::subscriptions::reports::COUNTERS.types,
            Self::WALSenders => super::wal_activity::SENDERS.types,
            Self::WALReceiver => super::wal_activity::RECEIVER.types,
            Self::PreparedTransactions => super::prepared_transactions::TRANSACTIONS.types,
            Self::IdentifyObject => (fields::IDENTIFY_OBJECT.types)(),
            Self::IdentifyObjectAsAddress => (fields::IDENTIFY_ADDRESS.types)(),
            Self::GetObjectAddress => (fields::GET_ADDRESS.types)(),
            Self::ReplicationSlots => slots::SLOTS.types,
            Self::ReplicationSlotStats => slots::COUNTERS.types,
            Self::CreatePhysicalSlot => slots::CREATE_PHYSICAL.types,
            Self::CreateLogicalSlot => slots::CREATE_LOGICAL.types,
            Self::AdvanceSlot => slots::ADVANCE.types,
            Self::CopyPhysicalSlot => slots::COPY_PHYSICAL.types,
            Self::CopyPhysicalSlotTemporary => slots::COPY_PHYSICAL_TEMPORARY.types,
            Self::CopyLogicalSlot => slots::COPY_LOGICAL.types,
            Self::CopyLogicalSlotTemporary => slots::COPY_LOGICAL_TEMPORARY.types,
            Self::CopyLogicalSlotPlugin => slots::COPY_LOGICAL_PLUGIN.types,
            Self::Activity => backend_activity::OUTPUT_TYPES,
            Self::AvailableExtensions => fields::AVAILABLE_EXTENSIONS.types,
            Self::AvailableExtensionVersions => (fields::AVAILABLE_VERSIONS.types)(),
            Self::ExtensionUpdatePaths => fields::UPDATE_PATHS.types,
            Self::PublicationTables => &*PUBLICATION_TYPES,
            Self::Progress => &*backend_progress::OUTPUT_TYPES,
            Self::ActiveIO => fields::ACTIVE_IO.types,
            Self::ReplicationOriginStatus => fields::REPLICATION_ORIGIN_STATUS.types,
            Self::Config => (ConfigurationView::Build.fields().types)(),
            Self::FileSettings => (ConfigurationView::FileSettings.fields().types)(),
            Self::HBAFileRules => (ConfigurationView::HBAFileRules.fields().types)(),
            Self::IdentFileMappings => (ConfigurationView::IdentFileMappings.fields().types)(),
            Self::Locks => lock_status::TYPES,
            Self::SharedMemoryAllocations => super::shared_memory::ALLOCATIONS.types,
            Self::SharedMemoryAllocationsNUMA => super::shared_memory::NUMA.types,
            Self::BackendMemoryContexts => &*super::backend_memory_contexts::TYPES,
            Self::WaitEvents => WAIT_EVENT_OUTPUT_TYPES,
            Self::ParserTokensByName | Self::ParserTokensByOID => {
                const { &[ColumnType::Integer, ColumnType::Text, ColumnType::Text] }
            }
            Self::MultiXactMembers => MEMBER_OUTPUT_TYPES,
            Self::MCVListItems => &*MCV_OUTPUT_TYPES,
        }
    }

    pub const fn variadic_type(self) -> i64 {
        match self {
            Self::PublicationTables => OperandType::Text as i64,
            _ => 0,
        }
    }

    /// Trailing input defaults shared by scalar binding and FROM calls.
    pub fn default_arguments(self) -> &'static [crate::ScalarExpr] {
        macro_rules! boolean_defaults {
            ($defaults:expr) => {{
                static DEFAULTS: [crate::ScalarExpr; $defaults.0] =
                    [const { crate::ScalarExpr::Literal(uqa_core::Value::Bool(false)) };
                        $defaults.0];
                &DEFAULTS
            }};
        }
        match self {
            Self::CreatePhysicalSlot => boolean_defaults!(super::builtin_routines::FALSE_PAIR),
            Self::CreateLogicalSlot => boolean_defaults!(super::builtin_routines::FALSE_TRIPLE),
            _ => &[],
        }
    }

    pub const fn entry(self) -> BuiltinRoutineCatalogEntry {
        let identity = self.identity();
        let (default_arguments, argument_defaults) = match self {
            Self::CreatePhysicalSlot => super::builtin_routines::FALSE_PAIR,
            Self::CreateLogicalSlot => super::builtin_routines::FALSE_TRIPLE,
            _ => (0, None),
        };
        BuiltinRoutineCatalogEntry {
            oid: identity.oid as i64,
            name: identity.name,
            kind: "f",
            strict: !matches!(
                self,
                Self::WALSenders
                    | Self::WALReceiver
                    | Self::ReplicationSlots
                    | Self::SubscriptionWorkers
                    | Self::Activity
                    | Self::Archiver
                    | Self::WAL
                    | Self::SLRU
                    | Self::ReplicationOriginStatus
            ),
            volatility: if matches!(self, Self::ParserTokensByOID) {
                "i"
            } else if matches!(
                self,
                Self::ParserTokensByName
                    | Self::WALSenders
                    | Self::WALReceiver
                    | Self::ReplicationSlotStats
                    | Self::ReplicationSlots
                    | Self::SubscriptionStats
                    | Self::SubscriptionWorkers
                    | Self::Activity
                    | Self::Progress
                    | Self::Config
                    | Self::MCVListItems
                    | Self::AvailableExtensions
                    | Self::AvailableExtensionVersions
                    | Self::ExtensionUpdatePaths
                    | Self::IdentifyObject
                    | Self::IdentifyObjectAsAddress
                    | Self::GetObjectAddress
                    | Self::PublicationTables
                    | Self::Archiver
                    | Self::WAL
                    | Self::SLRU
            ) {
                "s"
            } else {
                "v"
            },
            parallel: if self.slot_administration() {
                "u"
            } else if matches!(
                self,
                Self::WALSenders
                    | Self::WALReceiver
                    | Self::ReplicationOriginStatus
                    | Self::Activity
                    | Self::Progress
                    | Self::BackendMemoryContexts
                    | Self::ActiveIO
                    | Self::Archiver
                    | Self::WAL
                    | Self::SLRU
                    | Self::BackendIO
                    | Self::IO
                    | Self::BackendWAL
                    | Self::SubscriptionWorkers
                    | Self::SubscriptionStats
                    | Self::ReplicationSlotStats
                    | Self::Config
            ) {
                "r"
            } else {
                "s"
            },
            leakproof: false,
            return_type: OperandType::Record as i64,
            argument_types: identity.argument_types,
            argument_names: self.all_names(),
            default_arguments,
            argument_defaults,
            source: match self {
                Self::ParserTokensByName => "ts_token_type_byname",
                Self::ParserTokensByOID => "ts_token_type_byid",
                Self::CopyPhysicalSlot => "pg_copy_physical_replication_slot_b",
                Self::CopyPhysicalSlotTemporary => "pg_copy_physical_replication_slot_a",
                Self::CopyLogicalSlot => "pg_copy_logical_replication_slot_c",
                Self::CopyLogicalSlotTemporary => "pg_copy_logical_replication_slot_b",
                Self::CopyLogicalSlotPlugin => "pg_copy_logical_replication_slot_a",
                Self::MCVListItems => "pg_stats_ext_mcvlist_items",
                Self::FileSettings => "show_all_file_settings",
                _ => identity.name,
            },
        }
    }

    pub const fn server_statistics(self) -> bool {
        matches!(
            self,
            Self::SLRU
                | Self::RecoveryPrefetch
                | Self::Archiver
                | Self::IO
                | Self::WAL
                | Self::BackendIO
                | Self::BackendWAL
                | Self::SubscriptionWorkers
                | Self::SubscriptionStats
        )
    }

    pub const fn object_address(self) -> bool {
        matches!(
            self,
            Self::IdentifyObject | Self::IdentifyObjectAsAddress | Self::GetObjectAddress
        )
    }

    pub const fn returns_set(self) -> bool {
        !matches!(
            self,
            Self::Archiver
                | Self::WAL
                | Self::BackendWAL
                | Self::SubscriptionStats
                | Self::ReplicationSlotStats
                | Self::IdentifyObject
                | Self::IdentifyObjectAsAddress
                | Self::GetObjectAddress
                | Self::WALReceiver
        ) && !self.slot_administration()
    }

    pub const fn rows(self) -> f64 {
        match self {
            Self::Activity
            | Self::Progress
            | Self::BackendMemoryContexts
            | Self::ActiveIO
            | Self::ReplicationOriginStatus => 100.0,
            Self::AvailableExtensions
            | Self::AvailableExtensionVersions
            | Self::ExtensionUpdatePaths
            | Self::SLRU => 100.0,
            Self::ParserTokensByName | Self::ParserTokensByOID => 16.0,
            Self::RecoveryPrefetch => 1.0,
            Self::Archiver => 0.0,
            Self::IO => 30.0,
            Self::WAL => 0.0,
            Self::BackendIO => 5.0,
            Self::BackendWAL
            | Self::SubscriptionStats
            | Self::ReplicationSlotStats
            | Self::CreatePhysicalSlot
            | Self::CreateLogicalSlot
            | Self::AdvanceSlot
            | Self::CopyPhysicalSlot
            | Self::CopyPhysicalSlotTemporary
            | Self::CopyLogicalSlot
            | Self::CopyLogicalSlotTemporary
            | Self::CopyLogicalSlotPlugin
            | Self::IdentifyObject
            | Self::IdentifyObjectAsAddress
            | Self::GetObjectAddress
            | Self::WALReceiver => 0.0,
            Self::SubscriptionWorkers | Self::ReplicationSlots | Self::WALSenders => 10.0,
            Self::Config => super::server_configuration::BUILD_ROWS,
            Self::FileSettings
            | Self::HBAFileRules
            | Self::IdentFileMappings
            | Self::PreparedTransactions
            | Self::Locks
            | Self::MCVListItems
            | Self::PublicationTables
            | Self::MultiXactMembers => 1000.0,
            Self::WaitEvents => 250.0,
            Self::SharedMemoryAllocations | Self::SharedMemoryAllocationsNUMA => 50.0,
        }
    }

    pub const fn cost(self) -> f64 {
        match self {
            Self::AvailableExtensions
            | Self::AvailableExtensionVersions
            | Self::ExtensionUpdatePaths
            | Self::WaitEvents => 10.0,
            Self::SLRU
            | Self::RecoveryPrefetch
            | Self::Archiver
            | Self::IO
            | Self::WAL
            | Self::BackendIO
            | Self::BackendWAL
            | Self::SubscriptionWorkers
            | Self::SubscriptionStats
            | Self::WALSenders
            | Self::WALReceiver
            | Self::ReplicationSlots
            | Self::ReplicationSlotStats
            | Self::CreatePhysicalSlot
            | Self::CreateLogicalSlot
            | Self::AdvanceSlot
            | Self::CopyPhysicalSlot
            | Self::CopyPhysicalSlotTemporary
            | Self::CopyLogicalSlot
            | Self::CopyLogicalSlotTemporary
            | Self::IdentifyObject
            | Self::IdentifyObjectAsAddress
            | Self::GetObjectAddress
            | Self::CopyLogicalSlotPlugin => 1.0,
            Self::Activity
            | Self::Progress
            | Self::BackendMemoryContexts
            | Self::ActiveIO
            | Self::ReplicationOriginStatus
            | Self::PreparedTransactions
            | Self::Locks
            | Self::MCVListItems
            | Self::PublicationTables
            | Self::ParserTokensByName
            | Self::ParserTokensByOID
            | Self::MultiXactMembers
            | Self::SharedMemoryAllocations
            | Self::Config
            | Self::FileSettings
            | Self::HBAFileRules
            | Self::IdentFileMappings
            | Self::SharedMemoryAllocationsNUMA => 1.0,
        }
    }

    pub const fn by_oid(oid: i64) -> Option<Self> {
        let mut i = 0;
        while i < Self::ALL.len() {
            let observation = Self::ALL[i];
            if observation.identity().oid as i64 == oid {
                return Some(observation);
            }
            i += 1;
        }
        None
    }

    /// Look up an unbound SQL name at the catalog boundary.
    pub fn lookup(name: &str) -> Option<Self> {
        super::builtin_routines::lookup_catalog_name(name, |local| {
            Self::ALL
                .into_iter()
                .find(|item| item.identity().name == local)
        })
    }

    pub fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        match binding {
            Some(binding) => match binding.dispatch {
                Some(FunctionDispatch::CatalogRecord(operation)) => Some(operation),
                _ => None,
            },
            None => Self::lookup(name),
        }
    }
}
