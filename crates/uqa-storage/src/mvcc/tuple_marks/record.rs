//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Each installed physical row version can be identified before its first lock and after rollback or heap pruning.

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

impl TupleVersionOrigin {
    pub fn from_document(document: DocId, metadata: crate::DocumentMetadata) -> Self {
        Self {
            document,
            xmin: metadata.tuple_xmin(),
        }
    }

    /// Attach this slot to its inserting row. A lock already published at this address wins over the lock inherited when the row was formed.
    pub(in crate::mvcc) fn install(
        self,
        previous: Option<TupleVersionRecord>,
        inherited: Option<TupleXmax>,
    ) -> VersionResult<TupleVersionRecord> {
        self.bind(previous.or_else(|| {
            inherited.map(|xmax| super::TupleMarkChange::Lock(xmax).apply(None).into())
        }))
    }

    pub(super) fn bind(
        self,
        previous: Option<TupleVersionRecord>,
    ) -> VersionResult<TupleVersionRecord> {
        if previous == Some(TupleVersionRecord::Dead) {
            return Err(VersionError::InvalidEncoding(
                "cannot install a tuple at a dead line pointer",
            ));
        }
        if previous
            .and_then(TupleVersionRecord::origin)
            .is_some_and(|existing| existing != self)
        {
            return Err(VersionError::InvalidEncoding(
                "physical tuple address has a different row origin",
            ));
        }
        Ok(match previous.and_then(TupleVersionRecord::mark) {
            Some(mark) => TupleVersionRecord::Marked {
                origin: Some(self),
                mark,
            },
            None => TupleVersionRecord::Installed(self),
        })
    }
}

/// A new row can carry a lock inherited from the version it replaces. Older marked records acquire their origin when the same row is observed again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TupleVersionRecord {
    /// A pruned line pointer still referenced by indexes. The tuple header is gone.
    Dead,
    Installed(TupleVersionOrigin),
    Marked {
        origin: Option<TupleVersionOrigin>,
        mark: TupleVersionMark,
    },
}

impl From<TupleVersionMark> for TupleVersionRecord {
    fn from(mark: TupleVersionMark) -> Self {
        Self::Marked { origin: None, mark }
    }
}

impl TryFrom<TupleVersionRecord> for TupleVersionMark {
    type Error = VersionError;

    fn try_from(record: TupleVersionRecord) -> VersionResult<Self> {
        record
            .mark()
            .ok_or(VersionError::InvalidEncoding("physical tuple has no xmax"))
    }
}

impl TupleVersionRecord {
    // Distinct tags keep a truncated marked header from decoding as an unmarked installation.
    const WITH_ORIGIN: u8 = 0xff;
    const INSTALLED: u8 = 0xfd;
    const DEAD: u8 = 0xfb;
    const MAX_BYTES: usize =
        2 + size_of::<DocId>() + size_of::<u32>() + TupleXmax::ENCODED_LEN + size_of::<u32>();

    pub const fn origin(self) -> Option<TupleVersionOrigin> {
        match self {
            Self::Dead => None,
            Self::Installed(origin) => Some(origin),
            Self::Marked { origin, .. } => origin,
        }
    }

    pub const fn mark(self) -> Option<TupleVersionMark> {
        match self {
            Self::Dead | Self::Installed(_) => None,
            Self::Marked { mark, .. } => Some(mark),
        }
    }

    pub fn encode(self, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let mut bytes = BudgetedVec::new(control.memory());
        if self == Self::Dead {
            bytes.push(Self::DEAD)?;
            return Ok(bytes);
        }
        let word = size_of::<u32>();
        let origin_len = self.origin().map_or(0, |origin| {
            2 + size_of::<DocId>() + usize::from(origin.xmin.is_some()) * word
        });
        let mark = self.mark();
        let mark_len = mark.map_or(0, |m| {
            TupleXmax::ENCODED_LEN + usize::from(m.retiring_command.is_some()) * word
        });
        bytes.reserve(origin_len + mark_len)?;
        if let Some(origin) = self.origin() {
            bytes.push(if mark.is_some() {
                Self::WITH_ORIGIN
            } else {
                Self::INSTALLED
            })?;
            bytes.push(u8::from(origin.xmin.is_some()))?;
            bytes.extend_from_slice(&origin.document.to_le_bytes())?;
            if let Some(xmin) = origin.xmin {
                bytes.extend_from_slice(&xmin.to_le_bytes())?;
            }
        }
        if let Some(mark) = mark {
            bytes.extend_from_slice(&mark.xmax.to_le_bytes())?;
            if let Some(command) = mark.retiring_command {
                bytes.extend_from_slice(&command.to_le_bytes())?;
            }
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> VersionResult<Self> {
        if bytes == [Self::DEAD] {
            return Ok(Self::Dead);
        }
        if let [tag @ (Self::WITH_ORIGIN | Self::INSTALLED), with_xmin, body @ ..] = bytes {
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
            let origin = TupleVersionOrigin {
                document: DocId::from_le_bytes(*document),
                xmin,
            };
            if *tag == Self::INSTALLED {
                if !mark.is_empty() {
                    return Err(invalid());
                }
                Ok(Self::Installed(origin))
            } else {
                Ok(Self::Marked {
                    origin: Some(origin),
                    mark: TupleVersionMark::decode_payload(mark)?,
                })
            }
        } else {
            TupleVersionMark::decode_payload(bytes).map(Into::into)
        }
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
        if used == bytes.len() {
            input.end().await?;
        }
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
        if previous == Some(TupleVersionRecord::Dead) {
            return Err(VersionError::InvalidEncoding(
                "dead line pointer has no tuple header",
            ));
        }
        let previous = match self.origin {
            Some(origin) => Some(origin.bind(previous)?),
            None => previous,
        };
        Ok(
            (previous.and_then(TupleVersionRecord::mark) == self.expected).then_some(
                TupleVersionRecord::Marked {
                    origin: previous.and_then(TupleVersionRecord::origin),
                    mark: self.replacement,
                },
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mvcc::{MultiXactStatus, TupleMarkChange};
    use std::num::NonZeroU32;

    #[test]
    fn physical_record_images_consume_the_end_once_and_reject_trailing_bytes() {
        use std::io::{Read, Result};
        struct End(bool);
        impl Read for End {
            fn read(&mut self, _: &mut [u8]) -> Result<usize> {
                assert!(!self.0, "physical record requested input after EOF");
                self.0 = true;
                Ok(0)
            }
        }
        let control = StorageReadControl::with_limit(4096);
        let decode = |bytes: &[u8]| {
            uqa_core::image_io::decode_image(
                &mut bytes.chain(End(false)),
                control.memory(),
                control.cancellation(),
                async |mut input| TupleVersionRecord::read_image(&mut input).await,
            )
        };
        let origin = TupleVersionOrigin {
            document: 7,
            xmin: Some(11),
        };
        let mark = TupleVersionMark {
            xmax: TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::Update),
            retiring_command: Some(0),
        };
        for record in [
            TupleVersionRecord::Dead,
            TupleVersionRecord::Installed(origin),
            mark.into(),
            TupleVersionRecord::Marked {
                origin: Some(origin),
                mark,
            },
        ] {
            let bytes = record.encode(&control).unwrap();
            assert_eq!(decode(&bytes).unwrap(), record);
            let mut extra = bytes.to_vec();
            extra.push(0);
            assert!(decode(&extra).is_err());
        }
    }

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
                    let record = TupleVersionRecord::Marked {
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
    fn an_installed_slot_encodes_its_origin_without_a_lock_or_retiring_word() {
        let control = StorageReadControl::with_limit(4096);
        for xmin in [None, Some(0), Some(u32::MAX)] {
            let origin = TupleVersionOrigin {
                document: u64::MAX,
                xmin,
            };
            let record = origin.bind(None).unwrap();
            assert_eq!(record, TupleVersionRecord::Installed(origin));
            let bytes = record.encode(&control).unwrap();
            assert_eq!(TupleVersionRecord::decode(&bytes).unwrap(), record);
            assert_eq!(record.mark(), None);
            assert!(TupleVersionMark::decode(&bytes).is_err());
            for end in 0..bytes.len() {
                assert!(TupleVersionRecord::decode(&bytes[..end]).is_err());
            }
            let mut extra = bytes.to_vec();
            extra.push(0);
            assert!(TupleVersionRecord::decode(&extra).is_err());
            let mark = TupleMarkChange::Lock(TupleXmax::single(
                NonZeroU32::MIN,
                MultiXactStatus::ForShare,
            ))
            .apply(None);
            let marked = TupleMarkWrite::unbound(None, mark)
                .apply(Some(record))
                .unwrap()
                .unwrap();
            assert_eq!(marked.origin(), Some(origin));
            assert_eq!(marked.mark(), Some(mark));
            assert_eq!(origin.bind(Some(marked)).unwrap(), marked);
            assert!(TupleVersionOrigin { document: 0, xmin }
                .bind(Some(record))
                .is_err());
        }
    }

    #[test]
    fn dead_line_pointers_have_no_header_and_reject_stale_writes() {
        let origin = TupleVersionOrigin {
            document: 1,
            xmin: Some(3),
        };
        let xmax = TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::Update);
        let mark = TupleMarkChange::Retire { xmax, command: 1 }.apply(None);
        let dead = Some(TupleVersionRecord::Dead);
        assert!(origin.install(dead, None).is_err());
        assert!(TupleMarkWrite::unbound(None, mark).apply(dead).is_err());
        assert!(TupleVersionMark::try_from(TupleVersionRecord::Dead).is_err());
        assert!(TupleVersionRecord::decode(&[TupleVersionRecord::DEAD, 0]).is_err());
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
            TupleVersionRecord::Marked {
                origin: Some(origin),
                mark: retired
            }
        );
        assert_eq!(
            TupleMarkWrite::unbound(Some(retired), locked)
                .apply(Some(record))
                .unwrap()
                .unwrap()
                .origin(),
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
