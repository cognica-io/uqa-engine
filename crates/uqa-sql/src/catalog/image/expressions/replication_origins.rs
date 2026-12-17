//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream one origin name and its local catalog number at a time.

use super::DefinitionImageReader;
use crate::{catalog::replication_origins::CapturedReplicationOrigins, SQLError};
use uqa_core::{memory::MemoryBudget, CancellationToken};

impl CapturedReplicationOrigins {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        DefinitionImageReader::with_root(
            super::Root::ReplicationOrigins(self.iter()),
            super::super::REPLICATION_ORIGINS,
            self.len(),
            memory,
            cancellation,
        )
    }
}

impl<'a> DefinitionImageReader<'a> {
    pub(super) fn replication_origin_entry(
        &mut self,
        name: &'a str,
        id: &'a crate::catalog::replication_origins::ReplicationOriginID,
    ) {
        self.fields.text(name);
        self.fields.scalar(id.oid().get().to_le_bytes());
    }
}
