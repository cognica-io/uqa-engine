//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A physical header keeps the identity of the row version that was locked or retired, even after its document revision is pruned.

use super::{
    StorageBackendResult, StorageReadControl, TupleVersionMark, TupleXmax, VersionError,
    VersionResult,
};
use uqa_core::{memory::BudgetedVec, DocId};

/// Origin of a particular heap slot. Old documents can carry no inserting XID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TupleVersionOrigin {
    pub document: DocId,
    pub xmin: Option<u32>,
}

/// Older physical records contain only the mutable header. An observed document supplies its origin when it next locks or retires the same slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TupleVersionRecord {
    pub origin: Option<TupleVersionOrigin>,
    pub mark: TupleVersionMark,
}

impl From<TupleVersionMark> for TupleVersionRecord {
    fn from(mark: TupleVersionMark) -> Self {
        Self { origin: None, mark }
    }
}

impl TupleVersionRecord {
    // This tag is outside both the single-XID status tags and the MultiXact tag.
    const WITH_ORIGIN: u8 = 0xff;
    const MAX_BYTES: usize =
        2 + size_of::<DocId>() + size_of::<u32>() + TupleXmax::ENCODED_LEN + size_of::<u32>();

    pub fn encode(self, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut bytes = BudgetedVec::new(control.memory());
        let word = size_of::<u32>();
        let origin_len = self.origin.map_or(0, |origin| {
            2 + size_of::<DocId>() + usize::from(origin.xmin.is_some()) * word
        });
        bytes.reserve(
            origin_len
                + TupleXmax::ENCODED_LEN
                + usize::from(self.mark.retiring_command.is_some()) * word,
        )?;
        if let Some(origin) = self.origin {
            bytes.push(Self::WITH_ORIGIN)?;
            bytes.push(u8::from(origin.xmin.is_some()))?;
            bytes.extend_from_slice(&origin.document.to_le_bytes())?;
            if let Some(xmin) = origin.xmin {
                bytes.extend_from_slice(&xmin.to_le_bytes())?;
            }
        }
        bytes.extend_from_slice(&self.mark.xmax.to_le_bytes())?;
        if let Some(command) = self.mark.retiring_command {
            bytes.extend_from_slice(&command.to_le_bytes())?;
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> VersionResult<Self> {
        let (origin, mark) = if let [Self::WITH_ORIGIN, with_xmin, body @ ..] = bytes {
            let invalid = || VersionError::InvalidEncoding("invalid physical tuple origin");
            let (document, tail) = body.split_first_chunk().ok_or_else(invalid)?;
            let (xmin, mark) = match with_xmin {
                0 => (None, tail),
                1 => {
                    let (xmin, mark) = tail.split_first_chunk().ok_or_else(invalid)?;
                    (Some(u32::from_le_bytes(*xmin)), mark)
                }
                _ => return Err(invalid()),
            };
            (
                Some(TupleVersionOrigin {
                    document: DocId::from_le_bytes(*document),
                    xmin,
                }),
                mark,
            )
        } else {
            (None, bytes)
        };
        Ok(Self {
            origin,
            mark: TupleVersionMark::decode_payload(mark)?,
        })
    }

    pub async fn read_image(
        input: &mut uqa_core::image_io::AsyncImageInput<'_>,
    ) -> StorageBackendResult<Self> {
        let mut bytes = [0; Self::MAX_BYTES];
        let mut used = 0;
        while used < bytes.len() {
            let count = input.read(&mut bytes[used..]).await?;
            if count == 0 {
                break;
            }
            used += count;
        }
        input.end().await?;
        Self::decode(&bytes[..used]).map_err(VersionError::into_storage_error)
    }
}

/// A compare-and-replace of the mutable header. Writers that only know the lock state preserve any previously established row identity.
#[derive(Clone, Copy)]
pub struct TupleMarkWrite {
    pub expected: Option<TupleVersionMark>,
    pub replacement: TupleVersionMark,
    pub origin: Option<TupleVersionOrigin>,
}

impl TupleMarkWrite {
    pub(crate) fn unbound(
        expected: Option<TupleVersionMark>,
        replacement: TupleVersionMark,
    ) -> Self {
        Self {
            expected,
            replacement,
            origin: None,
        }
    }

    pub(in crate::mvcc) fn apply(
        self,
        previous: Option<TupleVersionRecord>,
    ) -> VersionResult<Option<TupleVersionRecord>> {
        let existing = previous.and_then(|record| record.origin);
        if let (Some(existing), Some(origin)) = (existing, self.origin) {
            if existing != origin {
                return Err(VersionError::InvalidEncoding(
                    "physical tuple address has a different row origin",
                ));
            }
        }
        Ok(
            (previous.map(|record| record.mark) == self.expected).then_some(TupleVersionRecord {
                origin: existing.or(self.origin),
                mark: self.replacement,
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mvcc::{MultiXactStatus, TupleMarkChange};
    use std::num::NonZeroU32;

    #[test]
    fn records_preserve_full_document_ids_and_optional_creating_and_retiring_words() {
        let control = StorageReadControl::with_limit(4096);
        let xmax = TupleXmax::single(NonZeroU32::MAX, MultiXactStatus::Update);
        for retiring_command in [None, Some(0), Some(u32::MAX)] {
            let mark = TupleVersionMark {
                xmax,
                retiring_command,
            };
            let original = mark.encode(&control).unwrap();
            assert_eq!(TupleVersionRecord::decode(&original).unwrap(), mark.into());
            for document in [0, u64::MAX] {
                for xmin in [None, Some(0), Some(u32::MAX)] {
                    let record = TupleVersionRecord {
                        origin: Some(TupleVersionOrigin { document, xmin }),
                        mark,
                    };
                    let bytes = record.encode(&control).unwrap();
                    assert_eq!(TupleVersionRecord::decode(&bytes).unwrap(), record);
                    assert_eq!(TupleVersionMark::decode(&bytes).unwrap(), mark);
                    let header = bytes.len() - original.len();
                    for end in 0..header + TupleXmax::ENCODED_LEN {
                        assert!(TupleVersionRecord::decode(&bytes[..end]).is_err());
                    }
                    let mut invalid = bytes.to_vec();
                    invalid[1] = 2;
                    assert!(TupleVersionRecord::decode(&invalid).is_err());
                }
            }
        }
    }

    #[test]
    fn updating_or_relocking_one_address_preserves_its_first_observed_origin() {
        let xmax = TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::ForUpdate);
        let locked = TupleMarkChange::Lock(xmax).apply(None);
        let retired = TupleMarkChange::Retire { xmax, command: 0 }.apply(Some(locked));
        let origin = TupleVersionOrigin {
            document: u64::MAX,
            xmin: Some(7),
        };
        let bind = TupleMarkWrite {
            origin: Some(origin),
            ..TupleMarkWrite::unbound(Some(locked), retired)
        };
        let record = bind.apply(Some(locked.into())).unwrap().unwrap();
        assert_eq!(
            record,
            TupleVersionRecord {
                origin: Some(origin),
                mark: retired
            }
        );
        assert_eq!(
            TupleMarkWrite::unbound(Some(retired), locked)
                .apply(Some(record))
                .unwrap()
                .unwrap()
                .origin,
            Some(origin)
        );
        assert_eq!(bind.apply(Some(record)).unwrap(), None);
        for other in [
            TupleVersionOrigin {
                document: 1,
                ..origin
            },
            TupleVersionOrigin {
                xmin: Some(8),
                ..origin
            },
        ] {
            let reused = TupleMarkWrite {
                expected: Some(retired),
                origin: Some(other),
                ..bind
            };
            assert!(matches!(
                reused.apply(Some(record)),
                Err(VersionError::InvalidEncoding(_))
            ));
        }
    }
}
