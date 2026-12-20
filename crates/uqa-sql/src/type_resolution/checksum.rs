//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compatibility API for checksum overload resolution.

use crate::ast::{ColumnType, FunctionBinding};
use crate::SQLError;

use super::string_binary::{self, ResolvedStringBinaryOverload};
use super::{function_resolution_error, FunctionTypeResolver};
use crate::catalog::builtin_routines::UnaryFunction;

pub type ResolvedChecksumOverload = ResolvedStringBinaryOverload;

#[doc(hidden)]
pub fn resolve_checksum_overload(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
    resolver: Option<&dyn FunctionTypeResolver>,
) -> Result<ResolvedChecksumOverload, SQLError> {
    if !matches!(
        UnaryFunction::lookup(name),
        Some(UnaryFunction::CRC32 | UnaryFunction::CRC32C)
    ) {
        return Err(function_resolution_error(
            "42883",
            name,
            argument_names,
            argument_types,
            "does not exist",
        ));
    }
    string_binary::resolve_overload(name, binding, argument_names, argument_types, resolver)
}
