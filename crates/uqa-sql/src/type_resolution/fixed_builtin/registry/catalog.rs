//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{overloads, Declaration, Signature};
use crate::{
    ast::FunctionDispatch,
    catalog::{
        builtin_routines::{
            BackendFunction, BuiltinRoutineCatalogEntry, SeriesFunction, UnaryFunction,
        },
        record_function::CatalogRecord,
        type_metadata::builtin_routine_type_with_control,
    },
    ColumnType,
};
use std::sync::LazyLock;

fn routine_type(oid: i64) -> ColumnType {
    let oid = u32::try_from(oid).expect("bootstrap type OID");
    builtin_routine_type_with_control(oid, &uqa_core::memory::ProductionControl::uncontrolled())
        .expect("bootstrap routine type")
        .expect("known bootstrap type")
        .into_uncontrolled()
        .expect("static bootstrap signature")
}

macro_rules! declaration {
    (@signature $entry:expr, $defaults:expr $(, $dispatch:expr)?) => {{
        const ENTRY: BuiltinRoutineCatalogEntry = $entry;
        const INPUTS: &[i64] = ENTRY.argument_types;
        static TYPES: LazyLock<[ColumnType; INPUTS.len()]> =
            LazyLock::new(|| std::array::from_fn(|i| routine_type(INPUTS[i])));
        Signature::defaulted(
            &*TYPES,
            &ENTRY.argument_names[..ENTRY.argument_names.len().min(INPUTS.len())],
            $defaults,
            routine_type(ENTRY.return_type),
        )
        $(.with_dispatch($dispatch))?
        .with_catalog_oid(ENTRY.identity().nonzero_oid())
    }};
    (@entry $entry:expr $(, $dispatch:expr)?) => {
        declaration!(@single $entry, &[] $(, $dispatch)?)
    };
    (@single $entry:expr, $defaults:expr $(, $dispatch:expr)?) => {
        Declaration {
            names: &[$entry.name],
            overloads: || {
                static SIGNATURES: LazyLock<[Signature; 1]> = LazyLock::new(|| {
                    [declaration!(@signature $entry, $defaults $(, $dispatch)?)]
                });
                overloads!(&*SIGNATURES, 1)
            },
        }
    };
    (Signatures, $first:expr $(, $other:expr $(=> $dispatch:expr)?)*) => {
        Declaration {
            names: &[$first.entry.name],
            overloads: || {
                const COUNT:usize = [$first $(, $other)*].len();
                static SIGNATURES: LazyLock<[Signature; COUNT]> = LazyLock::new(|| {
                    [declaration!(@signature $first.entry, &[]) $(, declaration!(@signature $other.entry, &[] $(, $dispatch)?))*]
                });
                overloads!(&*SIGNATURES, COUNT)
            },
        }
    };
    (Backend, $operation:expr) => {
        declaration!(@single $operation.entry(), $operation.default_arguments(), FunctionDispatch::Backend($operation))
    };
    (CatalogRecord, $first:expr $(, $other:expr)*) => {
        Declaration {
            names: &[$first.entry().name],
            overloads: || {
                const COUNT:usize = [$first $(, $other)*].len();
                static SIGNATURES: LazyLock<[Signature; COUNT]> = LazyLock::new(|| {
                    [declaration!(@record $first) $(,declaration!(@record $other))*]
                });
                overloads!(&*SIGNATURES, COUNT)
            },
        }
    };
    (@record $operation:expr) => {
        declaration!(@signature $operation.entry(), $operation.default_arguments(), FunctionDispatch::CatalogRecord($operation))
    };
}
use crate::catalog::builtin_routines::{datetime, definitions, exact, json, namespaces, standard};

pub(super) const DECLARATIONS: &[Declaration] = &[
    declaration!(
        Signatures,
        SeriesFunction::INTEGER_STEP,
        SeriesFunction::INTEGER,
        SeriesFunction::BIGINT_STEP,
        SeriesFunction::BIGINT,
        SeriesFunction::NUMERIC_STEP,
        SeriesFunction::NUMERIC,
        SeriesFunction::TIMESTAMP,
        SeriesFunction::TIMESTAMPTZ,
        SeriesFunction::TIMESTAMPTZ_ZONE
    ),
    declaration!(
        Signatures,
        standard::TRIM_TEXT_TEXT,
        standard::TRIM_TEXT,
        standard::TRIM_BYTEA_BYTEA
    ),
    declaration!(
        Signatures,
        standard::TRIM_LEADING_TEXT_TEXT,
        standard::TRIM_LEADING_TEXT,
        standard::TRIM_LEADING_BYTEA_BYTEA
    ),
    declaration!(
        Signatures,
        standard::OVERLAPS_TIMETZ_TIMETZ_TIMETZ_TIMETZ,
        standard::OVERLAPS_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ,
        standard::OVERLAPS_TIMESTAMPTZ_INTERVAL_TIMESTAMPTZ_INTERVAL,
        standard::OVERLAPS_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL,
        standard::OVERLAPS_TIMESTAMPTZ_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ,
        standard::OVERLAPS_TIME_TIME_TIME_TIME,
        standard::OVERLAPS_TIME_INTERVAL_TIME_INTERVAL,
        standard::OVERLAPS_TIME_TIME_TIME_INTERVAL,
        standard::OVERLAPS_TIME_INTERVAL_TIME_TIME,
        standard::OVERLAPS_TIMESTAMP_TIMESTAMP_TIMESTAMP_TIMESTAMP,
        standard::OVERLAPS_TIMESTAMP_INTERVAL_TIMESTAMP_INTERVAL,
        standard::OVERLAPS_TIMESTAMP_TIMESTAMP_TIMESTAMP_INTERVAL,
        standard::OVERLAPS_TIMESTAMP_INTERVAL_TIMESTAMP_TIMESTAMP
    ),
    declaration!(
        Signatures,
        standard::OVERLAY_BYTEA_BYTEA_INT_INT,
        standard::OVERLAY_BYTEA_BYTEA_INT,
        standard::OVERLAY_TEXT_TEXT_INT_INT,
        standard::OVERLAY_TEXT_TEXT_INT,
        standard::OVERLAY_BIT_BIT_INT_INT,
        standard::OVERLAY_BIT_BIT_INT
    ),
    declaration!(
        Signatures,
        standard::POSITION_TEXT_TEXT,
        standard::POSITION_BIT_BIT,
        standard::POSITION_BYTEA_BYTEA
    ),
    declaration!(
        Signatures,
        standard::TRIM_TRAILING_TEXT_TEXT,
        standard::TRIM_TRAILING_TEXT,
        standard::TRIM_TRAILING_BYTEA_BYTEA
    ),
    declaration!(Signatures, standard::SUBSTRING_TEXT_INT_INT, standard::SUBSTRING_TEXT_INT, standard::SUBSTRING_BIT_INT_INT, standard::SUBSTRING_BIT_INT, standard::SUBSTRING_BYTEA_INT_INT, standard::SUBSTRING_BYTEA_INT, standard::SUBSTRING_PATTERN => FunctionDispatch::RegexSubstring, standard::SUBSTRING_SIMILAR => FunctionDispatch::SimilarSubstring),
    declaration!(Signatures, standard::SYSTEM_USER),
    declaration!(Signatures, standard::XML_EXISTS),
    declaration!(
        Signatures,
        standard::TIME_ZONE_INTERVAL_TIMESTAMPTZ,
        standard::TIME_ZONE_TEXT_TIMESTAMPTZ,
        standard::TIME_ZONE_TEXT_TIMETZ,
        standard::TIME_ZONE_INTERVAL_TIMETZ,
        standard::TIME_ZONE_TEXT_TIMESTAMP,
        standard::TIME_ZONE_INTERVAL_TIMESTAMP,
        standard::TIME_ZONE_TIMESTAMPTZ,
        standard::TIME_ZONE_TIMESTAMP,
        standard::TIME_ZONE_TIMETZ
    ),
    declaration!(
        Signatures,
        datetime::AGE,
        datetime::AGE_ZONED,
        datetime::AGE_TODAY,
        datetime::AGE_TODAY_ZONED,
        datetime::AGE_XID
    ),
    declaration!(Signatures, datetime::BIN, datetime::BIN_ZONED),
    declaration!(Signatures, datetime::EPOCH, datetime::PARSE_TIMESTAMP),
    declaration!(@entry datetime::PARSE_DATE.entry),
    declaration!(@entry crate::catalog::builtin_routines::TO_TSVECTOR),
    declaration!(@entry crate::catalog::builtin_routines::TO_TSQUERY),
    declaration!(@entry json::TYPE.entry),
    declaration!(@entry json::BINARY_TYPE.entry),
    declaration!(@entry json::LENGTH.entry),
    declaration!(@entry json::BINARY_LENGTH.entry),
    declaration!(@entry json::KEYS.entry),
    declaration!(@entry json::BINARY_KEYS.entry),
    declaration!(@entry json::ELEMENTS.entry),
    declaration!(@entry json::BINARY_ELEMENTS.entry),
    declaration!(@entry json::ELEMENTS_TEXT.entry),
    declaration!(@entry json::BINARY_ELEMENTS_TEXT.entry),
    declaration!(@entry json::EACH.entry),
    declaration!(@entry json::BINARY_EACH.entry),
    declaration!(@entry json::EACH_TEXT.entry),
    declaration!(@entry json::BINARY_EACH_TEXT.entry),
    declaration!(@entry exact::DIV.entry),
    declaration!(
        Signatures,
        exact::GCD_INT4,
        exact::GCD_INT8,
        exact::GCD_NUMERIC
    ),
    declaration!(
        Signatures,
        exact::LCM_INT4,
        exact::LCM_INT8,
        exact::LCM_NUMERIC
    ),
    declaration!(@entry UnaryFunction::CRC32.entry()),
    declaration!(@entry UnaryFunction::CRC32C.entry()),
    declaration!(@entry UnaryFunction::SHA224.entry()),
    declaration!(@entry UnaryFunction::SHA256.entry()),
    declaration!(@entry UnaryFunction::SHA384.entry()),
    declaration!(@entry UnaryFunction::SHA512.entry()),
    declaration!(@entry UnaryFunction::Scale.entry()),
    declaration!(@entry UnaryFunction::MinScale.entry()),
    declaration!(@entry UnaryFunction::TrimScale.entry()),
    declaration!(@entry namespaces::CURRENT_SCHEMA),
    declaration!(@entry namespaces::CURRENT_SCHEMAS),
    declaration!(@entry definitions::STATISTICS_DEFINITION),
    declaration!(@entry definitions::STATISTICS_COLUMNS),
    declaration!(@entry definitions::STATISTICS_EXPRESSIONS),
    declaration!(@entry definitions::STATISTICS_VISIBLE),
    declaration!(@entry definitions::RELATION_PUBLISHABLE),
    declaration!(CatalogRecord, CatalogRecord::SLRU),
    declaration!(CatalogRecord, CatalogRecord::RecoveryPrefetch),
    declaration!(CatalogRecord, CatalogRecord::Archiver),
    declaration!(CatalogRecord, CatalogRecord::IO),
    declaration!(CatalogRecord, CatalogRecord::WAL),
    declaration!(CatalogRecord, CatalogRecord::BackendIO),
    declaration!(CatalogRecord, CatalogRecord::BackendWAL),
    declaration!(CatalogRecord, CatalogRecord::SubscriptionWorkers),
    declaration!(CatalogRecord, CatalogRecord::SubscriptionStats),
    declaration!(CatalogRecord, CatalogRecord::WALSenders),
    declaration!(CatalogRecord, CatalogRecord::WALReceiver),
    declaration!(CatalogRecord, CatalogRecord::ReplicationSlots),
    declaration!(CatalogRecord, CatalogRecord::ReplicationSlotStats),
    declaration!(CatalogRecord, CatalogRecord::CreatePhysicalSlot),
    declaration!(CatalogRecord, CatalogRecord::CreateLogicalSlot),
    declaration!(CatalogRecord, CatalogRecord::AdvanceSlot),
    declaration!(
        CatalogRecord,
        CatalogRecord::CopyPhysicalSlot,
        CatalogRecord::CopyPhysicalSlotTemporary
    ),
    declaration!(
        CatalogRecord,
        CatalogRecord::CopyLogicalSlot,
        CatalogRecord::CopyLogicalSlotTemporary,
        CatalogRecord::CopyLogicalSlotPlugin
    ),
    declaration!(CatalogRecord, CatalogRecord::Locks),
    declaration!(CatalogRecord, CatalogRecord::PreparedTransactions),
    declaration!(CatalogRecord, CatalogRecord::IdentifyObject),
    declaration!(CatalogRecord, CatalogRecord::IdentifyObjectAsAddress),
    declaration!(CatalogRecord, CatalogRecord::GetObjectAddress),
    declaration!(CatalogRecord, CatalogRecord::WaitEvents),
    declaration!(CatalogRecord, CatalogRecord::MultiXactMembers),
    declaration!(
        CatalogRecord,
        CatalogRecord::ParserTokensByOID,
        CatalogRecord::ParserTokensByName
    ),
    declaration!(CatalogRecord, CatalogRecord::MCVListItems),
    declaration!(CatalogRecord, CatalogRecord::Activity),
    declaration!(CatalogRecord, CatalogRecord::Progress),
    declaration!(CatalogRecord, CatalogRecord::ActiveIO),
    declaration!(CatalogRecord, CatalogRecord::Config),
    declaration!(CatalogRecord, CatalogRecord::FileSettings),
    declaration!(CatalogRecord, CatalogRecord::HBAFileRules),
    declaration!(CatalogRecord, CatalogRecord::IdentFileMappings),
    declaration!(CatalogRecord, CatalogRecord::SharedMemoryAllocations),
    declaration!(CatalogRecord, CatalogRecord::BackendMemoryContexts),
    declaration!(CatalogRecord, CatalogRecord::SharedMemoryAllocationsNUMA),
    declaration!(@entry crate::catalog::access_methods::INDEX_BUILD_PHASE_NAME, FunctionDispatch::IndexBuildPhaseName),
];

macro_rules! backend_declarations {
    ($($operation:ident => $signature:expr,)*) => {
        pub(super) const BACKEND: &[Declaration] = &[
            $(declaration!(Backend, BackendFunction::$operation),)*
        ];
    };
}
crate::catalog::builtin_routines::backend_routines!(backend_declarations);
