//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable in-process and cross-process lock identities.

use super::{Arc, DocId};

/// The relation and stored row version addressed by a heavyweight tuple lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TupleLockTag {
    pub relation: u32,
    pub location: uqa_storage::TupleLocation,
}

/// The queue used by waiters for a single stored version or projected catalog row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TupleWaitTarget {
    Stored(TupleLockTag),
    Catalog { relation: u32, row: u64 },
}

impl From<TupleLockTag> for TupleWaitTarget {
    fn from(tag: TupleLockTag) -> Self {
        Self::Stored(tag)
    }
}

impl TupleWaitTarget {
    const CATALOG_PREFIX: &'static [u8] = b"\xffcatalog-row";

    fn stable_bytes(self) -> Vec<u8> {
        match self {
            Self::Stored(tag) => tag.stable_bytes(),
            Self::Catalog { relation, row } => {
                let mut bytes = Vec::with_capacity(Self::CATALOG_PREFIX.len() + 12);
                bytes.extend_from_slice(Self::CATALOG_PREFIX);
                bytes.extend_from_slice(&relation.to_be_bytes());
                bytes.extend_from_slice(&row.to_be_bytes());
                bytes
            }
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        if let Some(tag) = TupleLockTag::decode(bytes) {
            return Some(Self::Stored(tag));
        }
        let (relation, row) = bytes
            .strip_prefix(Self::CATALOG_PREFIX)?
            .split_at_checked(4)?;
        Some(Self::Catalog {
            relation: u32::from_be_bytes(relation.try_into().ok()?),
            row: u64::from_be_bytes(row.try_into().ok()?),
        })
    }
}

impl TupleLockTag {
    const PREFIX: &'static [u8] = b"\xfftuple";

    fn stable_bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(Self::PREFIX.len() + 10);
        bytes.extend_from_slice(Self::PREFIX);
        bytes.extend_from_slice(&self.relation.to_be_bytes());
        bytes.extend_from_slice(&self.location.to_le_bytes());
        bytes
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.strip_prefix(Self::PREFIX)?;
        let (relation, location) = bytes.split_at_checked(4)?;
        Some(Self {
            relation: u32::from_be_bytes(relation.try_into().ok()?),
            location: uqa_storage::TupleLocation::from_le_bytes(location.try_into().ok()?)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum ManagerIdentity {
    Durable(uqa_storage::PersistentStorageIdentity),
    Provider(usize),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(super) enum LockRelationIdentity {
    Table(Arc<str>),
    Tuple(TupleWaitTarget),
    Index([u8; 16]),
    DocumentIdentityReservations(Arc<str>),
    TupleLocationReservations(uqa_storage::document_store::identifiers::DocumentIdNamespace),
    BackendWriter,
    OriginPublication,
    KeyReservation([u8; 32]),
    ScoringParameters(Arc<str>),
    SharedObject {
        class_id: u32,
        oid: u32,
    },
    SharedObjectName {
        class_id: u32,
        name: Arc<str>,
    },
    SharedMemberName {
        class_id: u32,
        owner_class_id: u32,
        owner_object_id: [u8; 16],
        name: Arc<str>,
    },
    SharedObjectTuple {
        class_id: u32,
        oid: u32,
    },
}

impl LockRelationIdentity {
    pub(super) fn stable_bytes(&self) -> Vec<u8> {
        match self {
            Self::Table(name) => name.as_bytes().to_vec(),
            Self::Tuple(target) => target.stable_bytes(),
            Self::Index(identity) => {
                let mut bytes = b"\xffindex".to_vec();
                bytes.extend_from_slice(identity);
                bytes
            }
            Self::DocumentIdentityReservations(name) => {
                let mut bytes = Vec::with_capacity(1 + "document-identities".len() + name.len());
                bytes.extend_from_slice(b"\xffdocument-identities");
                bytes.extend_from_slice(name.as_bytes());
                bytes
            }
            Self::TupleLocationReservations(owner) => {
                let mut bytes = b"\xfftuple-locations".to_vec();
                bytes.extend_from_slice(&owner.object);
                bytes.extend_from_slice(&owner.generation);
                bytes
            }
            Self::OriginPublication => b"\xffreplication-origin-publication".to_vec(),
            Self::BackendWriter => b"\xffbackend-writer".to_vec(),
            Self::ScoringParameters(name) => {
                let mut bytes = b"\xffscoring-parameters".to_vec();
                bytes.extend_from_slice(name.as_bytes());
                bytes
            }
            Self::KeyReservation(digest) => {
                let mut bytes = Vec::with_capacity(1 + "key-reservation".len() + digest.len());
                bytes.extend_from_slice(b"\xffkey-reservation");
                bytes.extend_from_slice(digest);
                bytes
            }
            Self::SharedObject { class_id, oid } => {
                let mut bytes = b"\xffshared-object".to_vec();
                bytes.extend_from_slice(&class_id.to_be_bytes());
                bytes.extend_from_slice(&oid.to_be_bytes());
                bytes
            }
            Self::SharedObjectName { class_id, name } => {
                let mut bytes = b"\xffshared-object-name".to_vec();
                bytes.extend_from_slice(&class_id.to_be_bytes());
                bytes.extend_from_slice(name.as_bytes());
                bytes
            }
            Self::SharedObjectTuple { class_id, oid } => {
                let mut bytes = b"\xffshared-object-tuple".to_vec();
                bytes.extend_from_slice(&class_id.to_be_bytes());
                bytes.extend_from_slice(&oid.to_be_bytes());
                bytes
            }
            Self::SharedMemberName {
                class_id,
                owner_class_id,
                owner_object_id,
                name,
            } => {
                let mut bytes = b"\xffshared-member-name".to_vec();
                bytes.extend_from_slice(&class_id.to_be_bytes());
                bytes.extend_from_slice(&owner_class_id.to_be_bytes());
                bytes.extend_from_slice(owner_object_id);
                bytes.extend_from_slice(name.as_bytes());
                bytes
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RowLockKey {
    pub table: u64,
    pub doc_id: DocId,
}
