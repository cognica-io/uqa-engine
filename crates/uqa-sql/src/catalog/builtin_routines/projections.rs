//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session catalog scalar operations selected by their declared procedure identities.

use super::{
    bootstrap_routine_by_oid, bootstrap_routines_named, identities::operation_for_call,
    lookup_catalog_name, BuiltinRoutineCatalogEntry,
};
use crate::ast::FunctionBinding;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogScalar {
    ToTSVector,
    ToTSQuery,
    CurrentSchema,
    CurrentSchemas,
    TemporarySchema,
    OtherTemporarySchema,
    Notify,
    NotificationQueueUsage,
    TriggerDepth,
    Expression,
    PartitionKey,
    Rule,
    Trigger,
    View,
    ExtensionConfigDump,
    SerialSequence,
    CollationActualVersion,
    SequenceData,
    SequenceLastValue,
    SequenceParameters,
    Index,
    Constraint,
    FunctionArguments,
    FunctionIdentityArguments,
    FunctionResult,
    Function,
    FunctionSQLBody,
    FormatType,
    DescribeObject,
    ObjectDescription,
    SharedObjectDescription,
    RoleName,
    RolePrivilege,
    TablePrivilege,
    ColumnPrivilege,
    AnyColumnPrivilege,
    DatabasePrivilege,
    SchemaPrivilege,
    SequencePrivilege,
    FunctionPrivilege,
    TypePrivilege,
    StatisticsDefinition,
    StatisticsColumns,
    StatisticsExpressions,
    StatisticsVisible,
    RelationPublishable,
    OperatorVisible,
    OperatorClassVisible,
    OperatorFamilyVisible,
    ToRegproc,
    ToRegprocedure,
    ToRegoper,
    ToRegoperator,
    ToRegclass,
    ToRegcollation,
    ToRegnamespace,
    ToRegrole,
    ToRegtype,
}

const GROUPS: &[&[(i64, CatalogScalar)]] = &[
    super::definitions::OPERATIONS,
    super::scalar::OPERATIONS,
    super::namespaces::OPERATIONS,
    super::notifications::OPERATIONS,
    super::privileges::OPERATIONS,
    super::comments::OPERATIONS,
    super::sequences::OPERATIONS,
];

// Bootstrap OIDs are fixed by the imported declarations. Project the same
// operations in const metadata (including procedure cost) and at bind time.
const INDEX_LEN: usize = {
    let mut end = 0;
    let mut group = 0;
    while group < GROUPS.len() {
        let mut row = 0;
        while row < GROUPS[group].len() {
            let oid = GROUPS[group][row].0;
            assert!(oid > 0 && oid < u32::MAX as i64);
            if oid >= end {
                end = oid + 1;
            }
            row += 1;
        }
        group += 1;
    }
    end as usize
};

static OPERATIONS: [Option<CatalogScalar>; INDEX_LEN] = {
    let mut index = [None; INDEX_LEN];
    let mut group = 0;
    while group < GROUPS.len() {
        let mut row = 0;
        while row < GROUPS[group].len() {
            let (oid, operation) = GROUPS[group][row];
            assert!(index[oid as usize].is_none());
            index[oid as usize] = Some(operation);
            row += 1;
        }
        group += 1;
    }
    index
};

impl CatalogScalar {
    pub const fn regobject_type(self) -> Option<crate::ColumnType> {
        use crate::ColumnType;
        Some(match self {
            Self::ToRegproc => ColumnType::Regproc,
            Self::ToRegprocedure => ColumnType::Regprocedure,
            Self::ToRegoper => ColumnType::Regoper,
            Self::ToRegoperator => ColumnType::Regoperator,
            Self::ToRegclass => ColumnType::Regclass,
            Self::ToRegcollation => ColumnType::Regcollation,
            Self::ToRegnamespace => ColumnType::Regnamespace,
            Self::ToRegrole => ColumnType::Regrole,
            Self::ToRegtype => ColumnType::Regtype,
            _ => return None,
        })
    }

    pub const fn by_oid(oid: i64) -> Option<Self> {
        if oid < 0 || oid >= OPERATIONS.len() as i64 {
            return None;
        }
        OPERATIONS[oid as usize]
    }

    pub fn lookup(name: &str) -> Option<Self> {
        lookup_catalog_name(name, |local| {
            bootstrap_routines_named(local)
                .iter()
                .find_map(|entry| Self::by_oid(entry.oid))
        })
    }

    pub fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        operation_for_call(name, binding, Self::by_oid, Self::lookup)
    }

    pub(crate) fn signature(
        name: &str,
        binding: Option<&FunctionBinding>,
        arity: usize,
    ) -> Option<&'static BuiltinRoutineCatalogEntry> {
        operation_for_call(
            name,
            binding,
            |oid| {
                Self::by_oid(oid)?;
                bootstrap_routine_by_oid(oid)
            },
            |name| {
                lookup_catalog_name(name, |local| {
                    bootstrap_routines_named(local)
                        .iter()
                        .copied()
                        .find(|entry| {
                            entry.argument_types.len() == arity && Self::by_oid(entry.oid).is_some()
                        })
                })
            },
        )
    }
}
