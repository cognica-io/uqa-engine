//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Both the view and the procedure read the same coherent file-handle snapshots.

use crate::catalog::context::CatalogContext;
use uqa_core::{
    io_usage::active::{ActiveFileIO, FileIOState, FileOperation, FileResult},
    memory::{MemoryError, ProductionControl},
    Value,
};
use uqa_sql::{catalog::lock_observation::LockObservation, SQLError};

fn values(io: ActiveFileIO) -> Result<[Value; 15], SQLError> {
    let mut fields = [const { Value::Null }; 15];
    fields[0] = io.pid.map_or(Value::Null, |pid| Value::Int(i64::from(pid)));
    fields[1] = Value::Int(i64::from(
        i32::try_from(io.id).map_err(|_| MemoryError::SizeOverflow)?,
    ));
    fields[2] = Value::Int(io.generation.cast_signed());
    let (state, raw, outcome) = match io.state {
        FileIOState::HandedOut => ("HANDED_OUT", None, None),
        FileIOState::Defined => ("DEFINED", None, None),
        FileIOState::Submitted => ("SUBMITTED", None, None),
        FileIOState::CompletedIO(raw) => ("COMPLETED_IO", Some(raw), None),
        FileIOState::CompletedShared(raw, result) => ("COMPLETED_SHARED", Some(raw), Some(result)),
        FileIOState::CompletedLocal(raw, result) => ("COMPLETED_LOCAL", Some(raw), Some(result)),
    };
    fields[3] = Value::Str(state.into());
    if let Some(transfer) = io.transfer {
        let operation = match transfer.operation {
            FileOperation::Read => "readv",
            FileOperation::Write => "writev",
        };
        fields[4] = Value::Str(operation.into());
        fields[5] =
            Value::Int(i64::try_from(transfer.offset).map_err(|_| MemoryError::SizeOverflow)?);
        fields[6] =
            Value::Int(i64::try_from(transfer.length).map_err(|_| MemoryError::SizeOverflow)?);
        fields[7] = Value::Str("smgr".into());
        fields[8] = Value::Int(i64::from(
            i16::try_from(transfer.handle_data_len).map_err(|_| MemoryError::SizeOverflow)?,
        ));
        fields[9] = raw.map_or(Value::Null, |value| Value::Int(i64::from(value)));
        fields[10] = Value::Str(
            match outcome {
                None => "UNKNOWN",
                Some(FileResult::Ok) => "OK",
                Some(FileResult::Partial) => "PARTIAL",
                Some(FileResult::Error) => "ERROR",
            }
            .into(),
        );
        fields[11] = Value::Str(format!("file \"{}\"", transfer.path.display()));
        fields[12] = Value::Bool(transfer.flags.synchronous);
        fields[13] = Value::Bool(transfer.flags.local_memory);
        fields[14] = Value::Bool(transfer.flags.buffered);
    }
    Ok(fields)
}

fn snapshot(
    context: &CatalogContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<impl Iterator<Item = Result<[Value; 15], SQLError>> + Send + use<>, SQLError> {
    let (handles, memory) = context
        .locks
        .active_io()
        .snapshot(control)
        .map_err(|error| match error {
            uqa_core::io_usage::active::FileObservationError::Retention(error) => {
                SQLError::from(error)
            }
            uqa_core::io_usage::active::FileObservationError::Native(error) => {
                SQLError::Internal(format!("read active file requests: {error}"))
            }
        })?
        .into_parts();
    let resources = control.capture();
    Ok(handles.into_iter().map(move |handle| {
        let _retained = &memory;
        resources.control().check()?;
        values(handle)
    }))
}

pub(super) fn rows(context: &CatalogContext<'_>) -> Result<super::CatalogRowIterator, SQLError> {
    let resources = context.session.catalog_row_resources()?;
    Ok(Box::new(snapshot(context, &resources.control())?.map(
        |fields| {
            Ok(super::helpers::rows::row(
                LockObservation::ActiveIO
                    .output_names()
                    .iter()
                    .copied()
                    .zip(fields?),
            ))
        },
    )))
}

pub fn stream(
    context: &CatalogContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    Ok(crate::SQLRowStream::new(snapshot(context, control)?.map(
        |fields| Ok(crate::PhysicalRow::from_values(Vec::from(fields?))),
    )))
}
