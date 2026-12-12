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
        lock_observation::LockObservation,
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
    declaration!(LockObservation, LockObservation::Locks),
    declaration!(LockObservation, LockObservation::WaitEvents),
    declaration!(LockObservation, LockObservation::MultiXactMembers),
    declaration!(LockObservation, LockObservation::Activity),
    declaration!(LockObservation, LockObservation::Progress),
    declaration!(LockObservation, LockObservation::ActiveIO),
    declaration!(LockObservation, LockObservation::Config),
    declaration!(LockObservation, LockObservation::FileSettings),
    declaration!(LockObservation, LockObservation::HBAFileRules),
    declaration!(LockObservation, LockObservation::IdentFileMappings),
    declaration!(LockObservation, LockObservation::SharedMemoryAllocations),
    declaration!(LockObservation, LockObservation::BackendMemoryContexts),
    declaration!(
        LockObservation,
        LockObservation::SharedMemoryAllocationsNUMA
    ),
    declaration!(Backend, BackendFunction::CurrentPID),
    declaration!(Backend, BackendFunction::BlockingPIDs),
    declaration!(Backend, BackendFunction::ClearStatisticsSnapshot),
    declaration!(Backend, BackendFunction::NUMAAvailable),
    declaration!(@entry crate::catalog::access_methods::INDEX_BUILD_PHASE_NAME, FunctionDispatch::IndexBuildPhaseName),
];
