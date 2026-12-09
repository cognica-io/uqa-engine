//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the visible physical event trigger tuples, including distinct versions with equal names or OIDs.

use super::super::{
    helpers::rows::{int_value, row, str_value},
    CatalogRequest, CatalogRows,
};
use crate::catalog::{
    context::CatalogContext, event_triggers::persistence, tuples, CatalogReadView,
};
use serde_json::value::RawValue;
use std::ops::Bound;
use uqa_core::{
    memory::{MemoryReservation, OwnedProductionControl, ProductionVec},
    Value,
};
use uqa_sql::{catalog::events::StoredEventTrigger, ResultRow, SQLError};
use uqa_storage::{
    catalog::{
        input::CatalogInputLimits,
        text_input::{CatalogTextInput, CatalogTextStep},
    },
    StorageBackendError,
};

struct RowOutput {
    resources: OwnedProductionControl,
    include_tags: bool,
    tag_memory: Option<MemoryReservation>,
}

impl RowOutput {
    fn row(&mut self, name: &str, trigger: &StoredEventTrigger) -> Result<ResultRow, SQLError> {
        // Keep tag values admitted until the caller has consumed the previous row.
        self.tag_memory = None;
        let control = self.resources.control();
        control.check()?;
        let tags = match trigger
            .selection
            .tags
            .as_ref()
            .filter(|_| self.include_tags)
        {
            Some(tags) => {
                let mut values = ProductionVec::new(control);
                values.reserve(tags.len())?;
                for tag in tags {
                    let (text, memory) = control.copy_text(tag.name())?.into_parts();
                    values.push_produced(control.finish(Value::Str(text), memory)?)?;
                }
                let array = uqa_core::ArrayValue::try_new_with_control(values.finish()?, &control)?
                    .ok_or_else(|| SQLError::Internal("invalid event trigger tag array".into()))?;
                let (array, memory) = array.into_parts();
                self.tag_memory = memory;
                Value::Array(array)
            }
            None => Value::Null,
        };
        Ok(row([
            ("oid", int_value(i64::from(trigger.oid.get()))),
            ("evtname", str_value(name)),
            ("evtevent", str_value(trigger.selection.event.name())),
            ("evtowner", int_value(trigger.owner.oid)),
            ("evtfoid", int_value(i64::from(trigger.function_oid.get()))),
            ("evtenabled", str_value(trigger.enabled.catalog_code())),
            ("evttags", tags),
        ]))
    }

    fn physical(
        &mut self,
        tuple: tuples::PhysicalTuple,
        payload: &RawValue,
    ) -> Result<ResultRow, SQLError> {
        let (name, record) =
            persistence::named_record(payload, &self.resources.control()).map_err(read_error)?;
        let trigger = StoredEventTrigger::from_catalog_record(
            &name,
            record.get(),
            &self.resources.control(),
        )?;
        persistence::check_tuple_oid(tuple, trigger.oid).map_err(read_error)?;
        self.row(&name, &trigger)
    }

    fn next_physical(
        &mut self,
        input: &mut CatalogTextInput,
    ) -> Result<Option<ResultRow>, SQLError> {
        loop {
            match input.advance().map_err(read_error)? {
                CatalogTextStep::Pending => self.resources.control().check()?,
                CatalogTextStep::Complete => return Ok(None),
                CatalogTextStep::Row(record) => {
                    let (tuple, payload) =
                        tuples::read_row(&record.name, &record.value, persistence::CLASS)
                            .map_err(read_error)?;
                    return self.physical(tuple, payload).map(Some);
                }
            }
        }
    }
}

fn read_error(error: StorageBackendError) -> SQLError {
    crate::storage_errors::storage_error("read event trigger catalog", &error)
}

pub(in crate::catalog::projection) fn database_event_triggers(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    request: &CatalogRequest,
) -> Result<CatalogRows, SQLError> {
    let mut output = RowOutput {
        resources: context.session.catalog_row_resources()?,
        include_tags: request.includes("evttags"),
        tag_memory: None,
    };
    let Some(physical) = &catalog.physical_catalog else {
        let triggers = catalog.snapshot().definitions.event_triggers.clone();
        let mut previous = None;
        return Ok(CatalogRows::Stream(Box::new(std::iter::from_fn(
            move || {
                let bound = previous.as_ref().map_or(Bound::Unbounded, Bound::Excluded);
                let (name, trigger) = triggers.first_durable_entry_from(bound)?;
                previous = Some(name.clone());
                Some(output.row(name, trigger))
            },
        ))));
    };
    if let Some(control) = &physical.control {
        let limit = control.memory().limit();
        let limits = CatalogInputLimits {
            maximum_key_bytes: limit,
            maximum_value_bytes: limit,
        };
        let mut input = physical
            .catalog
            .begin_metadata_input(&tuples::row_prefix(persistence::CLASS), limits, control)
            .map_err(read_error)?;
        return Ok(CatalogRows::Stream(Box::new(std::iter::from_fn(
            move || output.next_physical(&mut input).transpose(),
        ))));
    }
    // A caller-supplied ordinary catalog need only support the synchronous visitor.
    let resources = output.resources.clone();
    let control = resources.control();
    let mut rows = ProductionVec::new(control);
    tuples::visit(
        physical.catalog.as_ref(),
        persistence::CLASS,
        &mut |tuple, payload| {
            let row = output
                .physical(tuple, payload)
                .map_err(|error| StorageBackendError::backend("event trigger projection", error))?;
            rows.push_produced(control.finish(row, output.tag_memory.take())?)?;
            Ok(())
        },
    )
    .map_err(read_error)?;
    let (rows, memory) = rows.finish()?.into_parts();
    Ok(CatalogRows::Stream(Box::new(rows.into_iter().map(
        move |row| {
            let _retained = &memory;
            Ok(row)
        },
    ))))
}
