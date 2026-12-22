//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact claim identities. Hashes choose probe positions, never equality.

use super::{LockRelationIdentity, RelationLockMode};
use crate::row_locks::{TransactionLockId, VirtualTransactionId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::row_locks) enum ClaimIdentity {
    Relation {
        generation: u64,
        doc_id: u64,
    },
    Key {
        digest: [u8; 32],
        doc_id: u64,
    },
    Transaction(TransactionLockId),
    BackendActivity(u32),
    StrongRelation(u64),
    StrongPartition(u16),
    RelationMode {
        generation: u64,
        mode: RelationLockMode,
    },
}

impl ClaimIdentity {
    pub(in crate::row_locks) fn encode(self) -> [u8; 48] {
        let mut bytes = [0; 48];
        match self {
            Self::Relation { generation, doc_id } => {
                bytes[0] = 1;
                bytes[8..16].copy_from_slice(&generation.to_be_bytes());
                bytes[40..48].copy_from_slice(&doc_id.to_be_bytes());
            }
            Self::Key { digest, doc_id } => {
                bytes[0] = 2;
                bytes[8..40].copy_from_slice(&digest);
                bytes[40..48].copy_from_slice(&doc_id.to_be_bytes());
            }
            Self::StrongRelation(generation) => {
                bytes[0] = 6;
                bytes[8..16].copy_from_slice(&generation.to_be_bytes());
            }
            Self::StrongPartition(partition) => {
                bytes[0] = 7;
                bytes[8..10].copy_from_slice(&partition.to_be_bytes());
            }
            Self::BackendActivity(number) => {
                bytes[0] = 8;
                bytes[8..12].copy_from_slice(&number.to_be_bytes());
            }
            Self::Transaction(TransactionLockId::Assigned(xid)) => {
                bytes[0] = 4;
                bytes[8..12].copy_from_slice(&xid.to_be_bytes());
            }
            Self::Transaction(TransactionLockId::Virtual(id)) => {
                bytes[0] = 5;
                bytes[8..12].copy_from_slice(&id.backend.to_be_bytes());
                bytes[12..16].copy_from_slice(&id.local.to_be_bytes());
            }
            Self::RelationMode { generation, mode } => {
                bytes[0] = 3;
                bytes[8..16].copy_from_slice(&generation.to_be_bytes());
                bytes[16] = mode as u8;
            }
        }
        bytes
    }

    pub(in crate::row_locks) fn decode(bytes: &[u8]) -> Option<Self> {
        let doc_id = u64::from_be_bytes(bytes.get(40..48)?.try_into().ok()?);
        if bytes.get(1..8)? != [0; 7] {
            return None;
        }
        match bytes[0] {
            1 if bytes.get(16..40)? == [0; 24] => {
                let generation = u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?);
                (generation != 0).then_some(Self::Relation { generation, doc_id })
            }
            2 => Some(Self::Key {
                digest: bytes.get(8..40)?.try_into().ok()?,
                doc_id,
            }),
            3 if bytes.get(17..48)? == [0; 31] => {
                let generation = u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?);
                let mode = *RelationLockMode::ALL.get(usize::from(bytes[16]))?;
                (generation != 0).then_some(Self::RelationMode { generation, mode })
            }
            6 if bytes.get(16..48)? == [0; 32] => {
                let generation = u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?);
                (generation != 0).then_some(Self::StrongRelation(generation))
            }
            7 if bytes.get(10..48)? == [0; 38] => {
                let partition = u16::from_be_bytes(bytes.get(8..10)?.try_into().ok()?);
                (partition < 1024).then_some(Self::StrongPartition(partition))
            }
            4 if bytes.get(12..48)? == [0; 36] => {
                let xid = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?);
                (xid >= 3).then_some(Self::Transaction(TransactionLockId::Assigned(xid)))
            }
            8 if bytes.get(12..48)? == [0; 36] => Some(Self::BackendActivity(u32::from_be_bytes(
                bytes.get(8..12)?.try_into().ok()?,
            ))),
            5 if bytes.get(16..48)? == [0; 32] => {
                let backend = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?);
                let local = u32::from_be_bytes(bytes.get(12..16)?.try_into().ok()?);
                (local != 0).then_some(Self::Transaction(TransactionLockId::Virtual(
                    VirtualTransactionId { backend, local },
                )))
            }
            _ => None,
        }
    }

    pub(in crate::row_locks) fn hash(self) -> u64 {
        super::stable_hash(&[&self.encode()])
    }
}

/// A reservation already has a complete identity. Other relations need a
/// stable name until the native coordinator has pinned their generation.
pub(in crate::row_locks) enum RowRelation {
    Reservation([u8; 32]),
    Named(Vec<u8>),
}

impl From<LockRelationIdentity> for RowRelation {
    fn from(identity: LockRelationIdentity) -> Self {
        match identity {
            LockRelationIdentity::KeyReservation(digest) => Self::Reservation(digest),
            relation => Self::Named(relation.stable_bytes()),
        }
    }
}
