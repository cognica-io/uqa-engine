//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in relation identity, bootstrap security and ordered view references.

use super::{
    resolution::RelationKind,
    security::{table_binding::BoundTableACLEntry, BoundTableSecurity, TablePrivileges},
    VirtualRelation,
};
pub mod bootstrap;
mod columns;

/// The `pg_class` OID of a built-in relation or its catalog index.
pub fn system_relation_oid(schema: &str, name: &str) -> Option<u32> {
    SystemRelation::at(schema, name)
        .map(SystemRelation::oid)
        .or_else(|| {
            super::index::system::SystemKey::named(schema, name).map(|index| index.index_oid)
        })
        .map(|oid| u32::try_from(oid).expect("bootstrap pg_class OID"))
}

macro_rules! system_relations {
    ($($variant:ident => ($schema:literal, $name:literal, $oid:expr, $kind:ident, $row:literal, $attributes:literal)),* $(,)?) => {
        /// Catalog identity is independent of whether a virtual row projector is available.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum SystemRelation {
            Projected(VirtualRelation),
            $($variant),*
        }

        impl SystemRelation {
            pub fn all() -> impl Iterator<Item = Self> {
                VirtualRelation::ALL.iter().copied().map(Self::Projected)
                    .chain([$(Self::$variant),*])
            }

            pub(crate) const fn bootstrap_heap_offsets(self) -> (u16, u16) {
                match self { Self::Projected(relation) => relation.bootstrap_heap_offsets(), $(Self::$variant => ($row, $attributes)),* }
            }

            pub const fn namespace(self) -> &'static str {
                match self {
                    Self::Projected(relation) => relation.namespace(),
                    $(Self::$variant => $schema),*
                }
            }

            pub const fn name(self) -> &'static str {
                match self {
                    Self::Projected(relation) => relation.name(),
                    $(Self::$variant => $name),*
                }
            }

            pub fn oid(self) -> i64 {
                match self {
                    Self::Projected(relation) => relation.oid(),
                    $(Self::$variant => $oid),*
                }
            }

            pub const fn relation_kind(self) -> RelationKind {
                match self {
                    Self::Projected(relation) => relation.relation_kind(),
                    $(Self::$variant => RelationKind::$kind),*
                }
            }

            pub const fn kind(self) -> &'static str {
                self.relation_kind().description()
            }

            pub fn at(schema: &str, name: &str) -> Option<Self> {
                VirtualRelation::at(schema, name).map(Self::Projected).or_else(|| {
                    match (schema, name) {
                        $(($schema, $name) => Some(Self::$variant),)*
                        _ => None,
                    }
                })
            }
        }
    };
}

system_relations! {
    InformationEnabledRoles => ("information_schema", "enabled_roles", 13410, View, 90, 1969),
}

impl SystemRelation {
    /// Subscription scans and column ACLs refer to one shared relation.
    #[allow(non_upper_case_globals)]
    pub const PgSubscription: Self = Self::Projected(VirtualRelation::PgSubscription);

    /// Publication scans, privileges and dependencies share one relation.
    #[allow(non_upper_case_globals)]
    pub const PgPublication: Self = Self::Projected(VirtualRelation::PgPublication);

    /// The large object directory identity shared by catalog scans and security labels.
    #[allow(non_upper_case_globals)]
    pub const PgLargeObjectMetadata: Self = Self::Projected(VirtualRelation::PgLargeObjectMetadata);

    /// The tablespace identity shared by catalog scans, ACLs and dependent views.
    #[allow(non_upper_case_globals)] // Preserve the public spelling of the former enum variant.
    pub const PgTablespace: Self = Self::Projected(VirtualRelation::PgTablespace);

    /// The collation catalog identity shared by scans, stored ACLs and dependent views.
    #[allow(non_upper_case_globals)] // Preserve the public spelling of the former enum variant.
    pub const PgCollation: Self = Self::Projected(VirtualRelation::PgCollation);

    /// The system relation identity used by sequence catalog and view authorization.
    #[allow(non_upper_case_globals)] // Preserve the public spelling of the former enum variant.
    pub const PgSequence: Self = Self::Projected(VirtualRelation::PgSequence);

    /// `PostgreSQL`'s pinned system catalogs and their metadata views are outside SSI. AGE catalogs are ordinary extension tables and retain data predicates.
    pub const fn tracks_serializable_reads(self) -> bool {
        matches!(
            self,
            Self::Projected(VirtualRelation::AgGraph | VirtualRelation::AgLabel)
        )
    }

    pub fn qualified_name(self) -> String {
        format!("{}.{}", self.namespace(), self.name())
    }

    pub fn from_qualified_name(name: &str) -> Option<Self> {
        let reference = uqa_core::RelationIdentity::borrowed_reference(name)?;
        let schema = reference.schema?;
        Self::all().find(|relation| {
            schema == uqa_core::RelationName::decoded(relation.namespace())
                && reference.name == uqa_core::RelationName::decoded(relation.name())
        })
    }

    /// Immutable built-ins retain the same identity in every session; lock managers retain database affinity.
    pub fn object_id(self) -> [u8; 16] {
        let mut identity = [0; 16];
        identity[..8].copy_from_slice(b"UQA:cat:");
        identity[8..].copy_from_slice(&self.oid().to_be_bytes());
        identity
    }

    pub fn bootstrap_security(self) -> BoundTableSecurity {
        self.security_with_overrides(None)
    }

    /// Borrowing authorization consumers retain the at-most-two bootstrap entries inline.
    pub fn bootstrap_acl(self) -> ([BoundTableACLEntry; 2], usize) {
        let owner = super::roles::RoleIdentity::BOOTSTRAP;
        let owner_entry = BoundTableACLEntry {
            role: Some(owner),
            grantor: owner,
            privileges: TablePrivileges::ALL,
            grant_options: TablePrivileges::default(),
        };
        let read_entry = BoundTableACLEntry {
            role: match self {
                Self::Projected(
                    VirtualRelation::PgBackendMemoryContexts
                    | VirtualRelation::PgShmemAllocations
                    | VirtualRelation::PgShmemAllocationsNUMA
                    | VirtualRelation::PgAIOs,
                ) => Some(uqa_core::catalog_role::PredefinedRole::READ_ALL_STATS.identity),
                _ => None,
            },
            grantor: owner,
            privileges: TablePrivileges {
                select: true,
                update: self == Self::Projected(VirtualRelation::PgSettings),
                ..TablePrivileges::default()
            },
            grant_options: TablePrivileges::default(),
        };
        let count = if matches!(
            self,
            Self::PgSubscription
                | Self::Projected(VirtualRelation::PgShadow)
                | Self::Projected(VirtualRelation::PgUserMapping)
                | Self::Projected(
                    VirtualRelation::PgConfig
                        | VirtualRelation::PgFileSettings
                        | VirtualRelation::PgReplicationOriginStatus
                        | VirtualRelation::PgHBAFileRules
                        | VirtualRelation::PgIdentFileMappings
                )
                | Self::Projected(
                    VirtualRelation::PgStatistic | VirtualRelation::PgStatisticExtData
                )
                | Self::Projected(VirtualRelation::PgLargeObject)
                | Self::Projected(
                    VirtualRelation::PgAuthid | VirtualRelation::AgGraph | VirtualRelation::AgLabel
                )
        ) {
            1
        } else {
            2
        };
        ([owner_entry, read_entry], count)
    }

    /// `PostgreSQL` 18 view range-table order, followed by expression and range-table subqueries. Repeated references preserve that order; consumers own recursion and lock retention.
    pub const fn view_sources(self) -> &'static [Self] {
        use SystemRelation::Projected as P;
        use VirtualRelation::{
            InformationColumnPrivileges, PgAttrdef, PgAttribute, PgClass, PgIndex, PgLanguage,
            PgNamespace, PgProc, PgRewrite, PgTrigger, PgType,
        };
        if let Some(sources) = self.constraint_view_sources() {
            return sources;
        }
        match self {
            P(VirtualRelation::InformationSchemata) => {
                &[P(PgNamespace), Self::Projected(VirtualRelation::PgAuthid)]
            }
            P(VirtualRelation::InformationTables) => {
                &[P(PgNamespace), P(PgClass), P(PgType), P(PgNamespace)]
            }
            P(VirtualRelation::InformationColumns) => &[
                P(PgAttribute),
                P(PgAttrdef),
                P(PgClass),
                P(PgNamespace),
                P(PgType),
                P(PgNamespace),
                P(PgType),
                P(PgNamespace),
                Self::PgCollation,
                P(PgNamespace),
                P(VirtualRelation::PgDepend),
                Self::PgSequence,
            ],
            P(InformationColumnPrivileges) => &[
                P(PgNamespace),
                Self::Projected(VirtualRelation::PgAuthid),
                P(PgAttribute),
                P(PgClass),
                P(PgClass),
                P(PgAttribute),
                P(PgClass),
                Self::Projected(VirtualRelation::PgAuthid),
            ],
            P(VirtualRelation::InformationRoleColumnGrants) => &[
                P(InformationColumnPrivileges),
                Self::InformationEnabledRoles,
                Self::InformationEnabledRoles,
            ],
            P(VirtualRelation::InformationViews) => &[
                P(PgNamespace),
                P(PgClass),
                P(PgTrigger),
                P(PgTrigger),
                P(PgTrigger),
            ],
            P(VirtualRelation::InformationRoutines) => &[
                P(PgNamespace),
                P(PgProc),
                P(PgLanguage),
                P(PgType),
                P(PgNamespace),
            ],
            P(VirtualRelation::InformationSequences) => &[
                P(PgNamespace),
                P(PgClass),
                Self::PgSequence,
                P(VirtualRelation::PgDepend),
            ],
            P(VirtualRelation::PgPolicies) => &[
                P(VirtualRelation::PgPolicy),
                P(PgClass),
                P(PgNamespace),
                P(VirtualRelation::PgAuthid),
            ],
            P(VirtualRelation::PgRules) => &[P(PgRewrite), P(PgClass), P(PgNamespace)],
            P(VirtualRelation::PgTables | VirtualRelation::PgMatviews) => {
                &[P(PgClass), P(PgNamespace), Self::PgTablespace]
            }
            P(VirtualRelation::PgViews) => &[P(PgClass), P(PgNamespace)],
            P(VirtualRelation::PgIndexes) => &[
                P(PgIndex),
                P(PgClass),
                P(PgClass),
                P(PgNamespace),
                Self::PgTablespace,
            ],
            P(
                VirtualRelation::PgAvailableExtensions
                | VirtualRelation::PgAvailableExtensionVersions,
            ) => &[Self::Projected(VirtualRelation::PgExtension)],
            P(VirtualRelation::PgSecLabels) => Self::security_label_view_sources(),
            P(VirtualRelation::PgSequences) => &[Self::PgSequence, P(PgClass), P(PgNamespace)],
            Self::InformationEnabledRoles => &[Self::Projected(VirtualRelation::PgAuthid)],
            _ => self.statistics_view_sources(),
        }
    }

    const fn statistics_view_sources(self) -> &'static [Self] {
        use SystemRelation::Projected as P;
        use VirtualRelation::{PgAttribute, PgClass, PgIndex, PgNamespace, PgProc};
        match self {
            P(VirtualRelation::PgStatIOAllTables) => &[
                P(PgClass),
                P(PgClass),
                P(PgNamespace),
                P(PgIndex),
                P(PgIndex),
            ],
            P(VirtualRelation::PgStatIOSysTables | VirtualRelation::PgStatIOUserTables) => {
                &[P(VirtualRelation::PgStatIOAllTables)]
            }
            P(VirtualRelation::PgStatIOAllIndexes) => {
                &[P(PgClass), P(PgIndex), P(PgClass), P(PgNamespace)]
            }
            P(VirtualRelation::PgStatIOSysIndexes | VirtualRelation::PgStatIOUserIndexes) => {
                &[P(VirtualRelation::PgStatIOAllIndexes)]
            }
            P(VirtualRelation::PgStatIOAllSequences) => &[P(PgClass), P(PgNamespace)],
            P(VirtualRelation::PgStatIOSysSequences | VirtualRelation::PgStatIOUserSequences) => {
                &[P(VirtualRelation::PgStatIOAllSequences)]
            }
            P(VirtualRelation::PgStatReplication) => &[P(VirtualRelation::PgAuthid)],
            P(VirtualRelation::PgReplicationSlots) => &[P(VirtualRelation::PgDatabase)],
            P(VirtualRelation::PgStatReplicationSlots) => &[P(VirtualRelation::PgReplicationSlots)],
            P(VirtualRelation::PgStatSubscription | VirtualRelation::PgStatSubscriptionStats) => {
                &[Self::PgSubscription]
            }
            P(VirtualRelation::PgStatDatabase | VirtualRelation::PgStatDatabaseConflicts) => {
                &[P(VirtualRelation::PgDatabase)]
            }
            P(VirtualRelation::PgStatAllTables) => &[P(PgClass), P(PgIndex), P(PgNamespace)],
            P(VirtualRelation::PgStatSysTables | VirtualRelation::PgStatUserTables) => {
                &[P(VirtualRelation::PgStatAllTables)]
            }
            P(VirtualRelation::PgStatXactAllTables) => &[P(PgClass), P(PgIndex), P(PgNamespace)],
            P(VirtualRelation::PgStatXactSysTables | VirtualRelation::PgStatXactUserTables) => {
                &[P(VirtualRelation::PgStatXactAllTables)]
            }
            P(VirtualRelation::PgStatAllIndexes) => {
                &[P(PgClass), P(PgIndex), P(PgClass), P(PgNamespace)]
            }
            P(VirtualRelation::PgStatSysIndexes | VirtualRelation::PgStatUserIndexes) => {
                &[P(VirtualRelation::PgStatAllIndexes)]
            }
            P(VirtualRelation::PgStatUserFunctions | VirtualRelation::PgStatXactUserFunctions) => {
                &[P(PgProc), P(PgNamespace)]
            }
            P(VirtualRelation::PgStatsExt) => &[
                P(VirtualRelation::PgStatisticExt),
                P(PgClass),
                P(VirtualRelation::PgStatisticExtData),
                P(PgNamespace),
                P(PgNamespace),
                P(PgAttribute),
            ],
            P(VirtualRelation::PgStatsExtExprs) => &[
                P(VirtualRelation::PgStatisticExt),
                P(PgClass),
                P(VirtualRelation::PgStatisticExtData),
                P(PgNamespace),
                P(PgNamespace),
            ],
            P(VirtualRelation::PgStats) => &[
                Self::Projected(VirtualRelation::PgStatistic),
                P(PgClass),
                P(PgAttribute),
                P(PgNamespace),
            ],
            _ => self.role_view_sources(),
        }
    }

    const fn security_label_view_sources() -> &'static [Self] {
        use SystemRelation::Projected as P;
        use VirtualRelation::{
            PgAttribute, PgAuthid, PgClass, PgDatabase, PgEventTrigger, PgLanguage, PgNamespace,
            PgProc, PgSecLabel, PgShSecLabel, PgTablespace, PgType,
        };
        &[
            P(PgSecLabel),
            P(PgClass),
            P(PgNamespace),
            P(PgSecLabel),
            P(PgClass),
            P(PgAttribute),
            P(PgNamespace),
            P(PgSecLabel),
            P(PgProc),
            P(PgNamespace),
            P(PgSecLabel),
            P(PgType),
            P(PgNamespace),
            P(PgSecLabel),
            Self::PgLargeObjectMetadata,
            P(PgSecLabel),
            P(PgLanguage),
            P(PgSecLabel),
            P(PgNamespace),
            P(PgSecLabel),
            P(PgEventTrigger),
            P(PgSecLabel),
            Self::PgPublication,
            P(PgShSecLabel),
            Self::PgSubscription,
            P(PgShSecLabel),
            P(PgDatabase),
            P(PgShSecLabel),
            P(PgTablespace),
            P(PgShSecLabel),
            P(PgAuthid),
        ]
    }

    const fn role_view_sources(self) -> &'static [Self] {
        use SystemRelation::Projected as P;
        use VirtualRelation::{
            PgAuthMembers, PgAuthid, PgDatabaseRoleSetting, PgForeignServer, PgGroup, PgRoles,
            PgShadow, PgUser, PgUserMapping, PgUserMappings,
        };
        match self {
            P(PgRoles | PgShadow) => &[P(PgAuthid), P(PgDatabaseRoleSetting)],
            P(PgUser) => &[P(PgShadow)],
            P(PgGroup) => &[P(PgAuthid), P(PgAuthMembers)],
            P(PgUserMappings) => &[
                P(PgUserMapping),
                P(PgForeignServer),
                P(PgAuthid),
                P(PgAuthid),
            ],
            _ => &[],
        }
    }
    const fn constraint_view_sources(self) -> Option<&'static [Self]> {
        use SystemRelation::Projected as P;
        use VirtualRelation::{
            PgAttribute, PgClass, PgConstraint, PgDepend, PgIndex, PgNamespace, PgType,
        };
        match self {
            P(VirtualRelation::InformationTableConstraints) => Some(&[
                P(PgNamespace),
                P(PgNamespace),
                P(PgConstraint),
                P(PgClass),
                P(PgIndex),
            ]),
            P(VirtualRelation::InformationCheckConstraints) => Some(&[
                P(PgConstraint),
                P(PgNamespace),
                P(PgClass),
                P(PgType),
                P(PgConstraint),
                P(PgNamespace),
                P(PgClass),
                P(PgType),
                P(PgAttribute),
            ]),
            P(VirtualRelation::InformationDomainConstraints) => {
                Some(&[P(PgNamespace), P(PgNamespace), P(PgConstraint), P(PgType)])
            }
            P(VirtualRelation::InformationKeyColumnUsage) => Some(&[
                P(PgAttribute),
                P(PgNamespace),
                P(PgClass),
                P(PgNamespace),
                P(PgConstraint),
            ]),
            P(VirtualRelation::InformationConstraintColumnUsage) => Some(&[
                P(PgNamespace),
                P(PgClass),
                P(PgAttribute),
                P(PgDepend),
                P(PgNamespace),
                P(PgConstraint),
                P(PgNamespace),
                P(PgClass),
                P(PgAttribute),
                P(PgNamespace),
                P(PgConstraint),
                P(PgNamespace),
                P(PgClass),
                P(PgAttribute),
                P(PgNamespace),
                P(PgConstraint),
            ]),
            P(VirtualRelation::InformationConstraintTableUsage) => {
                Some(&[P(PgConstraint), P(PgNamespace), P(PgClass), P(PgNamespace)])
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
