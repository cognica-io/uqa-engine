//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read the command-visible key fields for a physical tuple rewrite.

use super::{
    document_store_read_error, DocId, Document, Engine, MultiXactStatus, SQLError, TableState,
    Value,
};
use uqa_storage::document_store::read_selected_field;

pub(super) struct PreviousTuple<'a> {
    engine: &'a Engine,
    table: &'a str,
    state: &'a TableState,
    id: DocId,
    control: uqa_storage::read_control::StorageReadControl,
}

impl PreviousTuple<'_> {
    /// Compare a command-visible field without copying unrelated columns.
    pub(super) fn field_changed(
        &self,
        field: &str,
        missing: &Value,
        current: &Value,
    ) -> Result<bool, SQLError> {
        let changed = |previous: Option<&Value>| {
            !previous.unwrap_or(missing).has_same_representation(current)
        };
        self.engine
            .command_row_or_else(
                self.table,
                self.id,
                |row| changed(row.fields.get(field)),
                || {
                    let store = self.state.document_store.read();
                    let value = read_selected_field(store.as_ref(), self.id, field, &self.control)
                        .map_err(|error| {
                            document_store_read_error("read previous tuple key", &error)
                        })?;
                    Ok(Some(changed(value.as_deref())))
                },
            )?
            .ok_or_else(|| {
                SQLError::Internal("selected tuple was deleted before its key comparison".into())
            })
    }

    pub(super) fn compare(&self, compare: &dyn Fn(&Document) -> bool) -> Result<bool, SQLError> {
        self.engine
            .command_row_or_else(
                self.table,
                self.id,
                |row| compare(&row.fields),
                || {
                    let store = self.state.document_store.read();
                    let rows = store
                        .get_stored_many_controlled(&[self.id], &self.control)
                        .map_err(|error| {
                            document_store_read_error("read previous index inputs", &error)
                        })?;
                    Ok(rows
                        .first()
                        .and_then(Option::as_ref)
                        .map(|row| compare(row.fields())))
                },
            )?
            .ok_or_else(|| {
                SQLError::Internal("selected tuple was deleted before its index comparison".into())
            })
    }
}

impl Engine {
    pub(super) fn previous_tuple<'a>(
        &'a self,
        table: &'a str,
        state: &'a TableState,
        id: DocId,
    ) -> Result<PreviousTuple<'a>, SQLError> {
        Ok(PreviousTuple {
            engine: self,
            table,
            state,
            id,
            control: self.query_retention_control()?,
        })
    }

    pub(crate) fn tuple_update_status(
        &self,
        table: &str,
        state: &TableState,
        id: DocId,
        old: Option<&Document>,
        new: &Document,
    ) -> Result<MultiXactStatus, SQLError> {
        let keys = self
            .referenceable_keys(table)
            .map_err(|error| document_store_read_error("read tuple key definitions", &error))?;
        let columns = state.columns.snapshot();
        let previous = self.previous_tuple(table, state, id)?;
        uqa_execution::mutation::locking::tuple_update_status(
            &keys,
            &columns,
            &previous.control.production_control(),
            |column| {
                let field = column.name.as_str();
                let missing = column.missing_value.as_ref().unwrap_or(&Value::Null);
                let new_value = new.get(field).unwrap_or(missing);
                if let Some(old) = old {
                    return Ok(!old
                        .get(field)
                        .unwrap_or(missing)
                        .has_same_representation(new_value));
                }
                previous.field_changed(field, missing, new_value)
            },
        )
    }
}
