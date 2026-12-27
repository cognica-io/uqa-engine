//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact group keys in insertion order. While the packed keys form a dense
//! prefix of the group array, their positions already identify the groups.

use std::collections::HashMap;

type Index = HashMap<u64, usize, ahash::RandomState>;

// Fit the keys and their length in the space otherwise used by the hash table.
const INLINE_KEYS: usize = (size_of::<Index>() - size_of::<usize>()) / size_of::<u64>();

pub(super) enum PackedGroups {
    Dense {
        keys: [u64; INLINE_KEYS],
        len: usize,
    },
    Indexed(Index),
}

impl Default for PackedGroups {
    fn default() -> Self {
        Self::Dense {
            keys: [0; INLINE_KEYS],
            len: 0,
        }
    }
}

impl PackedGroups {
    #[inline]
    pub(super) fn get(&self, key: u64) -> Option<usize> {
        match self {
            Self::Dense { keys, len } => keys[..*len].iter().position(|&stored| stored == key),
            Self::Indexed(index) => index.get(&key).copied(),
        }
    }

    /// Only a missing key can create a new group. A group stored in the other
    /// index leaves a gap, so the next insertion must retain explicit positions.
    pub(super) fn insert(&mut self, key: u64, position: usize) {
        let index = match self {
            Self::Dense { keys, len } if position == *len && *len < keys.len() => {
                keys[*len] = key;
                *len += 1;
                return;
            }
            Self::Dense { keys, len } => {
                let mut index =
                    Index::with_capacity_and_hasher(*len + 1, ahash::RandomState::new());
                index.extend(keys[..*len].iter().copied().zip(0..));
                index.insert(key, position);
                *self = Self::Indexed(index);
                return;
            }
            Self::Indexed(index) => index,
        };
        index.insert(key, position);
    }

    pub(super) fn clear(&mut self) {
        match self {
            Self::Dense { len, .. } => *len = 0,
            Self::Indexed(index) => index.clear(),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Dense { len, .. } => *len,
            Self::Indexed(index) => index.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_keys_survive_promotion_at_every_gap_and_at_capacity() {
        for prefix in 0..=INLINE_KEYS {
            let mut groups = PackedGroups::default();
            let keys = std::iter::once(u64::MAX)
                .chain(0..)
                .take(prefix + 1)
                .collect::<Vec<_>>();
            for (position, key) in keys[..prefix].iter().copied().enumerate() {
                assert_eq!(groups.get(key), None);
                groups.insert(key, position);
                assert_eq!(groups.get(key), Some(position));
            }
            assert!(matches!(groups, PackedGroups::Dense { .. }));
            let next = if prefix == INLINE_KEYS {
                prefix
            } else {
                prefix + 1
            };
            groups.insert(keys[prefix], next);
            assert!(matches!(groups, PackedGroups::Indexed(_)));
            assert_eq!(groups.get(keys[prefix]), Some(next));
            assert_eq!(groups.len(), prefix + 1);
            for (position, key) in keys[..prefix].iter().copied().enumerate() {
                assert_eq!(groups.get(key), Some(position));
            }
            groups.clear();
            assert!(keys.into_iter().all(|key| groups.get(key).is_none()));
        }
    }

    #[test]
    fn cleared_dense_keys_do_not_match_zero_or_a_reused_slot() {
        let mut groups = PackedGroups::default();
        groups.insert(0, 0);
        groups.clear();
        assert_eq!(groups.get(0), None);
        groups.insert(u64::MAX, 0);
        assert_eq!(groups.get(0), None);
        assert_eq!(groups.get(u64::MAX), Some(0));
    }
}
