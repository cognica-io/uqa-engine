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

impl Engine {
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
        let control = self.query_retention_control()?;
        uqa_execution::mutation::locking::tuple_update_status(
            &keys,
            &columns,
            &control.production_control(),
            |column| {
                let field = column.name.as_str();
                let missing = column.missing_value.as_ref().unwrap_or(&Value::Null);
                let new_value = new.get(field).unwrap_or(missing);
                let changed = |previous: Option<&Value>| {
                    !previous
                        .unwrap_or(missing)
                        .has_same_representation(new_value)
                };
                if let Some(old) = old {
                    return Ok(changed(old.get(field)));
                }
                self.command_row_or_else(
                    table,
                    id,
                    |row| changed(row.fields.get(field)),
                    || {
                        let value = read_selected_field(
                            state.document_store.read().as_ref(),
                            id,
                            field,
                            &control,
                        )
                        .map_err(|error| {
                            document_store_read_error("read previous tuple key", &error)
                        })?;
                        Ok(Some(changed(value.as_deref())))
                    },
                )?
                .ok_or_else(|| {
                    SQLError::Internal(
                        "selected tuple was deleted before its key comparison".into(),
                    )
                })
            },
        )
    }
}
