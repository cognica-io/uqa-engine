//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Large object calls use the session's transactional page stores and descriptor directory.

mod context;
mod grants;
pub use context::{DefinitionOperation, LargeObjectContext, LargeObjectSession};
mod descriptors;
pub use descriptors::{LargeObjectDescriptors, PageStore, PageView};

use uqa_core::{
    memory::{Produced, ProductionControl},
    Value, ValueRetentionError,
};
use uqa_sql::{
    semantics::large_objects::{LargeObjectFunction as Function, INV_READ, INV_WRITE},
    SQLError,
};
use uqa_storage::{
    large_object::{self, LargeObjectError},
    read_control::StorageReadControl,
    DocumentStore,
};

pub enum PageChange<'a> {
    Write(i64, &'a [u8]),
    Truncate(i64),
    Clear,
}

impl PageChange<'_> {
    pub fn apply(
        &self,
        store: &mut dyn DocumentStore,
        control: &StorageReadControl,
    ) -> Result<(), LargeObjectError> {
        match self {
            Self::Write(offset, bytes) => large_object::write(store, *offset, bytes, control),
            Self::Truncate(size) => large_object::truncate(store, *size, control),
            Self::Clear => Ok(store.clear()?),
        }
    }
}

fn error(code: &str, message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: code.into(),
        message: message.into(),
    }
}

pub fn page_error(error_value: LargeObjectError) -> SQLError {
    match error_value {
        LargeObjectError::Storage(error_value) => {
            crate::storage_errors::storage_error("access large object pages", &error_value)
        }
        other => error("22023", other.to_string()),
    }
}

const MAX_BYTEA: i64 = (1 << 30) - 1 - 4;

fn size(store: Option<&dyn DocumentStore>, storage: &StorageReadControl) -> Result<i64, SQLError> {
    store.map_or(Ok(0), |store| {
        large_object::size(store, storage)
            .map_err(|error| crate::storage_errors::storage_error("read large object size", &error))
    })
}

fn valid_offset(offset: i64) -> Result<i64, SQLError> {
    if (0..=large_object::MAX_BYTES).contains(&offset) {
        Ok(offset)
    } else {
        Err(page_error(LargeObjectError::Seek(offset)))
    }
}

fn read_bytes(
    store: Option<&dyn DocumentStore>,
    offset: i64,
    requested: Option<i32>,
    storage: &StorageReadControl,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let available = size(store, storage)?.saturating_sub(offset).max(0);
    let count = requested.map_or(available, |len| available.min(i64::from(len)));
    if count > MAX_BYTEA {
        return Err(error("54000", "large object read request is too large"));
    }
    valid_offset(offset)?;
    let count = usize::try_from(count)
        .map_err(|_| error("22023", "requested length cannot be negative"))?;
    let lease = control.reserve(count)?;
    let _storage_lease = if control.budget().is_none() {
        Some(
            storage
                .memory()
                .reserve(count)
                .map_err(ValueRetentionError::from)?,
        )
    } else {
        None
    };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(count)
        .map_err(uqa_core::memory::MemoryError::from)
        .map_err(ValueRetentionError::from)?;
    bytes.resize(count, 0);
    if let Some(store) = store {
        let actual = large_object::read(store, offset, &mut bytes, storage).map_err(page_error)?;
        bytes.truncate(actual);
    }
    Ok(control.finish(Value::Bytes(bytes), lease)?)
}

struct Arguments<'a>([Option<&'a Value>; 3]);

impl<'a> Arguments<'a> {
    fn integer(&self, index: usize) -> Result<i64, SQLError> {
        match self.0[index] {
            Some(Value::Int(value)) => Ok(*value),
            _ => Err(SQLError::TypeMismatch(
                "large object argument requires an integer".into(),
            )),
        }
    }
    fn int4(&self, index: usize) -> Result<i32, SQLError> {
        i32::try_from(self.integer(index)?).map_err(|_| error("22003", "integer out of range"))
    }
    fn oid(&self) -> Result<u32, SQLError> {
        u32::try_from(self.integer(0)?).map_err(|_| error("22003", "oid out of range"))
    }
    fn bytes(&self, index: usize) -> Result<&'a [u8], SQLError> {
        match self.0[index] {
            Some(Value::Bytes(bytes)) => Ok(bytes),
            _ => Err(SQLError::TypeMismatch(
                "large object argument requires bytea".into(),
            )),
        }
    }
}

pub fn evaluate<'a>(
    session: &LargeObjectContext<'_>,
    function: Function,
    mut values: impl Iterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    control.check()?;
    let args = Arguments(std::array::from_fn(|_| values.next()));
    if values.next().is_some() {
        return Err(SQLError::TypeMismatch(
            "too many large object arguments".into(),
        ));
    }
    let plain = |value| -> Result<Produced<Value>, SQLError> {
        Ok(control.finish(value, control.empty_reservation())?)
    };
    if args
        .0
        .iter()
        .any(|value| matches!(value, Some(Value::Null)))
    {
        return plain(Value::Null);
    }
    let mode = (function == Function::Open)
        .then(|| args.int4(1))
        .transpose()?;
    if session.state.read_only() {
        if let Some(command) = function.read_only_command(mode) {
            return Err(uqa_sql::semantics::effects::read_only::read_only_error(
                command,
            ));
        }
    }
    let storage = session.state.page_control(control)?;
    let result = match function {
        Function::Create | Function::CreateAutomatic | Function::FromBytes => {
            let oid = if function == Function::CreateAutomatic {
                0
            } else {
                args.oid()?
            };
            let initial = (function == Function::FromBytes)
                .then(|| args.bytes(1))
                .transpose()?;
            Value::Int(i64::from(session.create(oid, initial, &storage, control)?))
        }
        Function::Get => {
            let oid = args.oid()?;
            let (offset, length) = if args.0[1].is_some() {
                let length = args.int4(2)?;
                if length < 0 {
                    return Err(error("22023", "requested length cannot be negative"));
                }
                (args.integer(1)?, Some(length))
            } else {
                (0, None)
            };
            return read_bytes(
                session.read_snapshot(oid, control)?.as_deref(),
                offset,
                length,
                &storage,
                control,
            );
        }
        Function::Put => {
            let oid = args.oid()?;
            session.check_write(oid, control)?;
            session.state.change_pages(
                oid,
                PageChange::Write(args.integer(1)?, args.bytes(2)?),
                &storage,
            )?;
            Value::Void
        }
        Function::Unlink => {
            session.unlink(args.oid()?, &storage)?;
            Value::Int(1)
        }
        Function::Open => {
            let oid = args.oid()?;
            let mode = mode.expect("open mode");
            if mode & (INV_READ | INV_WRITE) == 0 {
                return Err(error(
                    "22023",
                    format!("invalid flags for opening a large object: {mode}"),
                ));
            }
            let write = mode & INV_WRITE != 0;
            let view = if write {
                session.check_write(oid, control)?;
                PageView::Current
            } else {
                PageView::Snapshot(session.read_snapshot(oid, control)?)
            };
            Value::Int(i64::from(
                session.state.descriptors().lock().open(oid, view)?,
            ))
        }
        Function::Close => {
            session.state.descriptors().lock().close(args.int4(0)?)?;
            Value::Int(0)
        }
        _ => return descriptor_call(session, function, &args, &storage, control),
    };
    plain(result)
}

fn descriptor_call(
    session: &LargeObjectContext<'_>,
    function: Function,
    args: &Arguments<'_>,
    storage: &StorageReadControl,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let fd = args.int4(0)?;
    if function == Function::Read {
        let requested = args.int4(1)?.max(0);
        if i64::from(requested) > MAX_BYTEA {
            // be_loread checks the bytea allocation before resolving the descriptor.
            let size = requested.wrapping_add(4) as usize;
            return Err(error(
                "XX000",
                format!("invalid memory alloc request size {size}"),
            ));
        }
    }
    let descriptor = session.state.descriptors().lock().get(fd)?;
    let store = || match &descriptor.view {
        PageView::Snapshot(store) => store.clone(),
        PageView::Current => session.state.current_pages(descriptor.oid),
    };
    let mut offset = descriptor.offset.lock();
    let result = match function {
        Function::Read => {
            let bytes = read_bytes(
                store().as_deref(),
                *offset,
                Some(args.int4(1)?.max(0)),
                storage,
                control,
            )?;
            let Value::Bytes(data) = &*bytes else {
                unreachable!("byte reader produces bytea")
            };
            *offset += data.len() as i64;
            return Ok(bytes);
        }
        Function::Write | Function::Truncate | Function::Truncate64 => {
            if !matches!(descriptor.view, PageView::Current) {
                return Err(error(
                    "55000",
                    format!("large object descriptor {fd} was not opened for writing"),
                ));
            }
            if function == Function::Write {
                let bytes = args.bytes(1)?;
                session.state.change_pages(
                    descriptor.oid,
                    PageChange::Write(*offset, bytes),
                    storage,
                )?;
                let written = bytes.len() as i64;
                *offset += written;
                written
            } else {
                session.state.change_pages(
                    descriptor.oid,
                    PageChange::Truncate(args.integer(1)?),
                    storage,
                )?;
                0
            }
        }
        Function::Seek | Function::Seek64 | Function::Tell | Function::Tell64 => {
            if matches!(function, Function::Seek | Function::Seek64) {
                let origin = match args.int4(2)? {
                    0 => 0,
                    1 => *offset,
                    2 => size(store().as_deref(), storage)?,
                    whence => {
                        return Err(error("22023", format!("invalid whence setting: {whence}")))
                    }
                };
                *offset = valid_offset(origin.wrapping_add(args.integer(1)?))?;
            }
            if matches!(function, Function::Seek | Function::Tell)
                && i32::try_from(*offset).is_err()
            {
                let name = if function == Function::Seek {
                    "lo_lseek"
                } else {
                    "lo_tell"
                };
                return Err(error(
                    "22003",
                    format!("{name} result out of range for large-object descriptor {fd}"),
                ));
            }
            *offset
        }
        _ => unreachable!("descriptor operation"),
    };
    Ok(control.finish(Value::Int(result), control.empty_reservation())?)
}
