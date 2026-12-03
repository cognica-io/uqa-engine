//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use parking_lot::Mutex;
use uqa_core::memory::Budgeted;
use uqa_storage::{
    memory_capture::CapturedMemoryValue, read_control::StorageReadControl, StorageBackendResult,
};

/// Hold an allocator at the captured position until the caller has selected the matching data generation.
pub(super) fn capture_position<S, P: Copy, T>(
    state: &Mutex<S>,
    control: &StorageReadControl,
    position: impl FnOnce(&S) -> P,
    select: impl FnOnce() -> StorageBackendResult<T>,
) -> StorageBackendResult<(T, CapturedMemoryValue<P>)> {
    control.check()?;
    let memory = control.memory().reserve(size_of::<P>())?;
    let state = loop {
        control.check()?;
        if let Some(state) = state.try_lock_for(std::time::Duration::from_millis(10)) {
            break state;
        }
    };
    let captured = CapturedMemoryValue::new(Budgeted::new(position(&state), memory), control)?;
    let selected = select()?;
    control.check()?;
    drop(state);
    Ok((selected, captured))
}
