//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18.4 built-in binary operator signatures from `pg_catalog.pg_operator`.

use crate::catalog::operators::{builtin_operator, BuiltinOperator, OperatorKind, OPERATORS};
use std::sync::{LazyLock, OnceLock};

pub(super) type Signature = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    i64,
    i64,
);

fn signature(op: &BuiltinOperator) -> Signature {
    (
        op.name,
        op.left.catalog_name(),
        op.right.catalog_name(),
        op.result.catalog_name(),
        i64::from(op.oid),
        i64::from(op.function),
    )
}

// The catalog stores rows in OID order. Indexing their positions keeps overload lookup allocation-free and preserves catalog order within each name and kind.
static BY_NAME: LazyLock<[usize; OPERATORS.len()]> = LazyLock::new(|| {
    let mut rows = std::array::from_fn(|row| row);
    rows.sort_unstable_by_key(|&row| (OPERATORS[row].name, OPERATORS[row].operator_kind(), row));
    rows
});

fn overloads(
    name: &str,
    kind: OperatorKind,
) -> impl ExactSizeIterator<Item = &'static BuiltinOperator> {
    let key = (name, kind);
    let row_key = |&row: &usize| (OPERATORS[row].name, OPERATORS[row].operator_kind());
    let index = &*BY_NAME;
    let start = index.partition_point(|row| row_key(row) < key);
    let tail = &index[start..];
    tail[..tail.partition_point(|row| row_key(row) == key)]
        .iter()
        .map(|&row| &OPERATORS[row])
}

pub(in crate::type_resolution) fn binary_overloads(
    name: &str,
) -> impl ExactSizeIterator<Item = &'static BuiltinOperator> {
    overloads(name, OperatorKind::Binary)
}

pub(super) fn named(name: &str) -> impl ExactSizeIterator<Item = Signature> {
    binary_overloads(name).map(signature)
}

pub(super) fn prefix(name: &str) -> impl ExactSizeIterator<Item = &'static BuiltinOperator> {
    overloads(name, OperatorKind::Prefix)
}

pub(super) fn by_oid(oid: i64) -> Option<Signature> {
    builtin_operator(u32::try_from(oid).ok()?)
        .filter(|op| op.operator_kind() == OperatorKind::Binary)
        .map(signature)
}

pub(super) const OPERATOR_NAME_BYTES: usize = {
    let mut maximum = 0;
    let mut row = 0;
    while row < OPERATORS.len() {
        let length = OPERATORS[row].name.len();
        if length > maximum {
            maximum = length;
        }
        row += 1;
    }
    maximum
};

#[cfg(test)]
pub(super) fn binary_signatures() -> impl Iterator<Item = Signature> {
    OPERATORS
        .iter()
        .filter(|op| op.operator_kind() == OperatorKind::Binary)
        .map(signature)
}

/// Decode each bootstrap declaration once in its catalog slot. Even the first lookup of a stored operator borrows its implementation without allocating a table.
pub(super) fn lowering(oid: u32) -> Option<crate::compiler::OperatorLowering> {
    use crate::compiler::OperatorLowering;
    static OPERATIONS: [OnceLock<Option<OperatorLowering>>; OPERATORS.len()] =
        [const { OnceLock::new() }; OPERATORS.len()];
    let index = OPERATORS.binary_search_by_key(&oid, |op| op.oid).ok()?;
    *OPERATIONS[index].get_or_init(|| {
        let op = &OPERATORS[index];
        (op.operator_kind() == OperatorKind::Binary)
            .then(|| OperatorLowering::from_syntax(op.name))
            .flatten()
    })
}
