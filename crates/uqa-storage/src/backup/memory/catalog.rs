//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable catalog component addresses in the native memory backup format.

macro_rules! catalog_slots {
    ($($name:ident = $number:literal),+ $(,)?) => {
        /// Catalog component stored at a numbered memory image address.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u16)]
        pub enum MemoryCatalogSlot {
            $($name = $number),+
        }

        impl MemoryCatalogSlot {
            /// Components in their archive order.
            pub const ALL: &'static [Self] = &[$(Self::$name),+];

            #[must_use]
            pub const fn from_number(number: u16) -> Option<Self> {
                match number {
                    $($number => Some(Self::$name),)+
                    _ => None,
                }
            }

            #[must_use]
            pub const fn number(self) -> u16 {
                self as u16
            }
        }
    };
}

catalog_slots! {
    Domains = 1,
    Enums = 2,
    Composites = 3,
    Ranges = 4,
    Shells = 5,
    Schemas = 6,
    Views = 7,
    Routines = 8,
    Roles = 9,
    RoleMemberships = 10,
    DatabaseSecurity = 11,
    BuiltinRoutineSecurity = 12,
    SystemRelationSecurity = 13,
    ForeignWrappers = 14,
    ForeignServers = 15,
    Triggers = 16,
    Rules = 17,
    GraphIdentifiers = 18,
    SequenceMetadata = 19,
    SequenceAuthority = 20,
    ForeignTables = 21,
    Indexes = 22,
    Comments = 23,
    ScoringParameters = 24,
    DefaultPrivileges = 25,
    Transforms = 26,
    RoleSettings = 27,
    UserMappings = 28,
    SecurityLabels = 29,
    TextSearchDefinitions = 30,
    LargeObjects = 31,
    CollationDefinitions = 32,
    ParameterGrants = 33,
    EventTriggers = 34,
    StatisticsObjects = 35,
    Publications = 36,
    ReplicationOrigins = 37,
    ReplicationOriginProgress = 38,
    Subscriptions = 39,
    PreparedTransactions = 40,
    Extensions = 41,
    InitialPrivileges = 42,
    Casts = 43,
    Operators = 44,
    IndexSupport = 45,
    ModelRecords = 46,
    ModelInstances = 47,
    ModelStatistics = 48,
}

/// Number of catalog components emitted by the current memory image writer.
pub const MEMORY_IMAGE_CATALOG_COUNT: u16 = {
    let mut count = 0u16;
    while (count as usize) < MemoryCatalogSlot::ALL.len() {
        let slot = MemoryCatalogSlot::ALL[count as usize];
        count += 1;
        assert!(
            slot.number() == count,
            "memory catalog slots must be consecutive"
        );
    }
    count
};
