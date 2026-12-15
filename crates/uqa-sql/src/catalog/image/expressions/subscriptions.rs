//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream the subscriber's ordered remote publication names without collecting a second list.

use super::{tables::Part, DefinitionImageReader, Frame};
use crate::{catalog::subscriptions::CapturedSubscriptions, SQLError};
use uqa_core::{memory::MemoryBudget, CancellationToken};

impl CapturedSubscriptions {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextSubscription,
            super::super::SUBSCRIPTIONS,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.subscriptions = Some(self.iter());
        Ok(reader)
    }
}

impl DefinitionImageReader<'_> {
    pub(super) fn next_subscription(&mut self) -> Result<(), SQLError> {
        if let Some((name, row)) = self.subscriptions.as_mut().and_then(Iterator::next) {
            self.fields.text(name);
            self.fields.scalar(row.oid.get().to_le_bytes());
            self.fields.identity(row.owner);
            self.fields.scalar(row.skip_lsn.to_le_bytes());
            self.fields.scalar([
                u8::from(row.enabled),
                u8::from(row.binary),
                row.streaming.catalog_code(),
                row.two_phase.catalog_code(),
                u8::from(row.disable_on_error),
                u8::from(row.password_required),
                u8::from(row.run_as_owner),
                u8::from(row.failover),
                u8::from(row.slot_name_from_subscription),
            ]);
            self.fields.text(&row.connection);
            self.fields.optional_text(row.slot_name.as_deref());
            self.fields.text(&row.synchronous_commit);
            self.fields.text(&row.origin);
            self.fields.count(row.publications.len());
            self.fields.count(row.relations.len());
            self.push(Frame::NextSubscription)?;
            self.push(Frame::Table(Part::SubscriptionRelations(&row.relations)))?;
            self.push(Frame::Table(Part::Texts(&row.publications)))?;
        }
        Ok(())
    }
}
