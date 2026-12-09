//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Encode a database event trigger as a single transaction-visible catalog record.

use super::{DatabaseEvent, EventTriggerSelection, EventTriggers, StoredEventTrigger};
use crate::{
    ast::{
        stored_input::{invalid, number, Input, Parts},
        EventEnableMode,
    },
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    json::JsonToken,
    memory::{Produced, ProductionControl},
};

impl StoredEventTrigger {
    pub fn to_catalog_record(&self) -> Result<String, SQLError> {
        serde_json::to_string(&(
            self.oid,
            self.owner,
            self.function_oid,
            self.enabled.catalog_code(),
            self.selection.event.name(),
            &self.selection.tags,
        ))
        .map_err(|err| SQLError::Internal(format!("serialize event trigger: {err}")))
    }
    /// Decode one stored row independently of a name index. A fixed SQL snapshot can expose multiple physical rows with the same name or OID.
    pub fn from_catalog_record(
        name: &str,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, SQLError> {
        if !Self::valid_name(name) {
            return Err(invalid().into());
        }
        let mut input = Input::new(text, *control);
        let mut parts = Parts::new(*control);
        let first = input.next()?;
        let mut fields = input.array_cursor(first)?;
        let oid = number(fields.next(&mut input)?.ok_or_else(invalid)?)?;
        let owner_token = fields.next(&mut input)?.ok_or_else(invalid)?;
        let owner = input.stored_role_identity(owner_token)?;
        if !owner.is_valid() {
            return Err(invalid().into());
        }
        let function_oid = number(fields.next(&mut input)?.ok_or_else(invalid)?)?;
        let mode = fields.next(&mut input)?.ok_or_else(invalid)?;
        let enabled = EventEnableMode::from_catalog_code(&input.text(mode)?).ok_or_else(invalid)?;
        let event = fields.next(&mut input)?.ok_or_else(invalid)?;
        let event = DatabaseEvent::from_name(&input.text(event)?).ok_or_else(invalid)?;
        let filter = fields.next(&mut input)?.ok_or_else(invalid)?;
        let tags = if filter == JsonToken::Null {
            None
        } else {
            if event == DatabaseEvent::Login {
                return Err(invalid().into());
            }
            let tags = input.array(filter, |input, token| {
                let tag = event.stored_tag(&input.text(token)?).ok_or_else(invalid)?;
                Ok(input
                    .control
                    .finish(tag, input.control.empty_reservation())?)
            })?;
            if tags.is_empty() {
                return Err(invalid().into());
            }
            Some(parts.take(tags))
        };
        if fields.next(&mut input)?.is_some() {
            return Err(invalid().into());
        }
        input.end()?;
        Ok(parts.finish(Self {
            oid,
            owner,
            function_oid,
            enabled,
            selection: EventTriggerSelection { event, tags },
        })?)
    }
}

impl EventTriggers {
    /// A session's replication mode determines which handlers fire. The database flag covers every enabled mode.
    pub fn has_enabled_login(&self) -> bool {
        self.values().any(|row| {
            row.selection.event == DatabaseEvent::Login && row.enabled != EventEnableMode::Disabled
        })
    }

    pub fn read_catalog_record(
        &mut self,
        name: &str,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<NonZeroU32, SQLError> {
        if self.contains_key(name) {
            return Err(invalid().into());
        }
        let row = StoredEventTrigger::from_catalog_record(name, text, control)?
            .into_budgeted()
            .map_err(|_| {
                SQLError::Internal("stored event trigger requires a memory budget".into())
            })?;
        let name = control.copy_text(name)?.into_budgeted().map_err(|_| {
            SQLError::Internal("stored event trigger name requires a memory budget".into())
        })?;
        let oid = row.oid;
        self.insert_image_entry(name, row)?;
        Ok(oid)
    }
}
