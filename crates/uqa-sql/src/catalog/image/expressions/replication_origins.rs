//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream one origin name and its local catalog number at a time.

use super::{DefinitionImageReader, Frame};
use crate::{catalog::replication_origins::CapturedReplicationOrigins, SQLError};
use uqa_core::{memory::MemoryBudget, CancellationToken};

impl CapturedReplicationOrigins {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextReplicationOrigin,
            super::super::REPLICATION_ORIGINS,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.replication_origins = Some(self.iter());
        Ok(reader)
    }
}

impl DefinitionImageReader<'_> {
    pub(super) fn next_replication_origin(&mut self) -> Result<(), SQLError> {
        if let Some((name, id)) = self.replication_origins.as_mut().and_then(Iterator::next) {
            self.fields.text(name);
            self.fields.scalar(id.oid().get().to_le_bytes());
            self.push(Frame::NextReplicationOrigin)?;
        }
        Ok(())
    }
}
