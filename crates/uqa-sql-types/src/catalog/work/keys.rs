//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{ReferenceWork, Work};
use crate::error::Result;
use std::cmp::Ordering;
use uqa_core::memory::MapKeyInput;
impl<W: Work + Send> MapKeyInput<String> for ReferenceWork<'_, '_, W> {
    type Error = crate::SQLError;

    async fn checkpoint(&mut self) -> Result<()> {
        Self::checkpoint(self).await
    }

    async fn compare(&mut self, left: &String, right: &String) -> Result<Ordering> {
        MapKeyInput::<String, &str>::compare(self, left, &right.as_str()).await
    }
}

macro_rules! fixed_key {
    ($($ty:ty),+) => { $(
        impl<W: Work + Send> MapKeyInput<$ty> for ReferenceWork<'_, '_, W> {
            type Error = crate::SQLError;
            async fn checkpoint(&mut self) -> Result<()> {
                Self::checkpoint(self).await
            }
            async fn compare(&mut self, left: &$ty, right: &$ty) -> Result<Ordering> {
                self.checkpoint().await?;
                Ok(left.cmp(right))
            }
        }
    )+ };
}
fixed_key!(usize, u32);
