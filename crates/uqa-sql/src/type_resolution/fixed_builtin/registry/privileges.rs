//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind privilege inquiries to the object selected by their catalog signature.

use super::{overloads, Declaration, Signature};
use crate::{
    ast::{ColumnType, FunctionDispatch},
    catalog::{
        security::privilege_inquiries::ObjectPrivilegeFunction, type_metadata::builtin_scalar_type,
    },
};
use std::sync::LazyLock;

macro_rules! declaration {
    ($function:path) => {
        Declaration {
            names: &[$function.name()],
            overloads: || {
                static TYPES: LazyLock<[Vec<ColumnType>; 3]> = LazyLock::new(|| {
                    $function.overloads().map(|overload| {
                        overload
                            .argument_oids
                            .iter()
                            .map(|&oid| {
                                builtin_scalar_type(u32::try_from(oid).expect("catalog type OID"))
                                    .expect("privilege inquiry argument type")
                                    .clone()
                            })
                            .collect()
                    })
                });
                static SIGNATURES: LazyLock<[Signature; 3]> = LazyLock::new(|| {
                    std::array::from_fn(|index| {
                        Signature::new(&TYPES[index], ColumnType::Boolean)
                            .with_dispatch(FunctionDispatch::ObjectPrivilege($function))
                    })
                });
                overloads!(&*SIGNATURES, 3)
            },
        }
    };
}

pub(super) const DECLARATIONS: &[Declaration] = &[
    declaration!(ObjectPrivilegeFunction::LargeObject),
    declaration!(ObjectPrivilegeFunction::Parameter),
];
