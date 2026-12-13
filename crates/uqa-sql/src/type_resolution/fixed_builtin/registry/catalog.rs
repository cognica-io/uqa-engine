//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{overloads, Declaration, Signature};
use crate::{
    ast::FunctionDispatch,
    catalog::{
        builtin_routines::{BackendFunction, BuiltinRoutineCatalogEntry},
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
    ($variant:ident, $operation:expr) => {
        declaration!(@entry $operation.entry(), FunctionDispatch::$variant($operation))
    };
    (@entry $entry:expr $(, $dispatch:expr)?) => {{
        const ENTRY: BuiltinRoutineCatalogEntry = $entry;
        const INPUTS: &[i64] = ENTRY.argument_types;
        Declaration {
            names: &[ENTRY.name],
            overloads: || {
                static TYPES: LazyLock<[ColumnType; INPUTS.len()]> =
                    LazyLock::new(|| std::array::from_fn(|i| routine_type(INPUTS[i])));
                static SIGNATURES: LazyLock<[Signature; 1]> = LazyLock::new(|| {
                    [Signature::named(
                        &*TYPES,
                        &ENTRY.argument_names[..ENTRY.argument_names.len().min(INPUTS.len())],
                        routine_type(ENTRY.return_type),
                    )
                    $(.with_dispatch($dispatch))?
                    .with_catalog_oid(ENTRY.identity().nonzero_oid())]
                });
                overloads!(&*SIGNATURES, 1)
            },
        }
    }};
}
use crate::catalog::builtin_routines::definitions;

pub(super) const DECLARATIONS: &[Declaration] = &[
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
    declaration!(CatalogRecord, CatalogRecord::Locks),
    declaration!(CatalogRecord, CatalogRecord::WaitEvents),
    declaration!(CatalogRecord, CatalogRecord::MultiXactMembers),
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
