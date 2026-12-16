//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The same fixed-width values form both the streaming memory image and a provider record.

use super::{
    OperatorArguments, OperatorImplementation, OperatorLinks, OperatorSymbol, StoredOperator,
};
use std::num::NonZeroU32;
use uqa_core::catalog_role::RoleIdentity;

type Word = u32;
const WORD_BYTES: usize = size_of::<Word>();
const NAME_BYTES: usize = crate::catalog::name::STORAGE_BYTES;
const NAME_WORDS: usize = NAME_BYTES / WORD_BYTES;
const ID_BYTES: usize = size_of::<[u8; 16]>();
const ID_WORDS: usize = ID_BYTES / WORD_BYTES;
const MERGES: Word = 1;
const HASHES: Word = MERGES << 1;

fn write_bytes(bytes: &[u8], fields: &mut [Word]) {
    for (source, field) in bytes.as_chunks::<WORD_BYTES>().0.iter().zip(fields) {
        *field = Word::from_le_bytes(*source);
    }
}

fn read_bytes<const N: usize>(fields: &[Word]) -> [u8; N] {
    let mut bytes = [0; N];
    for (target, field) in bytes.as_chunks_mut::<WORD_BYTES>().0.iter_mut().zip(fields) {
        *target = field.to_le_bytes();
    }
    bytes
}

impl StoredOperator {
    const HEADER: usize = 12;
    pub const WIDTH: usize = Self::HEADER + ID_WORDS + NAME_WORDS;

    pub fn fields(self, key: u32) -> [Word; Self::WIDTH] {
        debug_assert_eq!(key, self.oid.get());
        let mut fields = [0; Self::WIDTH];
        let flags = self.implementation.map_or(0, |op| {
            (Word::from(op.merges) * MERGES) | (Word::from(op.hashes) * HASHES)
        });
        let header: [Word; Self::HEADER] = [
            key,
            self.namespace.get(),
            u32::try_from(self.owner.oid).expect("valid operator owner"),
            self.arguments.left.map_or(0, NonZeroU32::get),
            self.arguments.right.get(),
            self.links.commutator.map_or(0, NonZeroU32::get),
            self.links.negator.map_or(0, NonZeroU32::get),
            self.implementation.map_or(0, |op| op.function.get()),
            self.implementation.map_or(0, |op| op.result.get()),
            self.implementation
                .and_then(|op| op.restriction)
                .map_or(0, NonZeroU32::get),
            self.implementation
                .and_then(|op| op.join)
                .map_or(0, NonZeroU32::get),
            flags,
        ];
        let (prefix, tail) = fields.split_at_mut(Self::HEADER);
        prefix.copy_from_slice(&header);
        let (owner, symbol) = tail.split_at_mut(ID_WORDS);
        write_bytes(&self.owner.object_id, owner);
        write_bytes(&self.symbol.0, symbol);
        fields
    }

    pub fn from_fields(fields: [Word; Self::WIDTH]) -> Option<(u32, Self)> {
        let (header, tail) = fields.split_first_chunk::<{ Self::HEADER }>()?;
        let [oid, namespace, role, left, right, commutator, negator, function, result, restriction, join, flags] =
            *header;
        if flags & !(MERGES | HASHES) != 0 {
            return None;
        }
        let implementation = if function != 0 {
            Some(OperatorImplementation {
                function: NonZeroU32::new(function)?,
                result: NonZeroU32::new(result)?,
                restriction: NonZeroU32::new(restriction),
                join: NonZeroU32::new(join),
                merges: flags & MERGES != 0,
                hashes: flags & HASHES != 0,
            })
        } else if [result, restriction, join, flags] == [0; 4] {
            None
        } else {
            return None;
        };
        let (owner, symbol) = tail.split_at(ID_WORDS);
        let row = Self {
            oid: NonZeroU32::new(oid)?,
            namespace: NonZeroU32::new(namespace)?,
            symbol: OperatorSymbol::from_bytes(read_bytes(symbol))?,
            owner: RoleIdentity {
                oid: i64::from(role),
                object_id: read_bytes(owner),
            },
            arguments: OperatorArguments {
                left: NonZeroU32::new(left),
                right: NonZeroU32::new(right)?,
            },
            links: OperatorLinks {
                commutator: NonZeroU32::new(commutator),
                negator: NonZeroU32::new(negator),
            },
            implementation,
            temporary: false,
        };
        row.validate(oid).ok()?;
        Some((oid, row))
    }
}
