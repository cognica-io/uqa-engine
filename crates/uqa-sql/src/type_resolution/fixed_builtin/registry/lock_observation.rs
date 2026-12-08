//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{overloads, Declaration, Signature};
use crate::{
    ast::FunctionDispatch,
    catalog::{lock_observation::LockObservation, type_metadata::builtin_scalar_type},
    ColumnType,
};
use std::sync::LazyLock;

macro_rules! declaration {
    ($operation:ident) => {{
        const OPERATION: LockObservation = LockObservation::$operation;
        const INPUTS: &[i64] = OPERATION.identity().argument_types;
        Declaration {
            names: &[OPERATION.identity().name],
            overloads: || {
                static TYPES: LazyLock<[ColumnType; INPUTS.len()]> = LazyLock::new(|| {
                    std::array::from_fn(|i| {
                        let oid = u32::try_from(INPUTS[i]).expect("bootstrap argument OID");
                        builtin_scalar_type(oid)
                            .expect("lock observation input type")
                            .clone()
                    })
                });
                static SIGNATURES: LazyLock<[Signature; 1]> = LazyLock::new(|| {
                    [Signature::named(
                        &*TYPES,
                        OPERATION.all_names().split_at(INPUTS.len()).0,
                        ColumnType::Record,
                    )
                    .with_dispatch(FunctionDispatch::LockObservation(OPERATION))]
                });
                overloads!(&*SIGNATURES, 1)
            },
        }
    }};
}
pub(super) const DECLARATIONS: &[Declaration; LockObservation::ALL.len()] = &[
    declaration!(Locks),
    declaration!(WaitEvents),
    declaration!(MultiXactMembers),
    declaration!(Activity),
];
