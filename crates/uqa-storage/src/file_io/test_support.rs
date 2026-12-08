//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Synchronize a native provider test at the transfer issued by its SQL thread.

use super::FileOperation;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

struct Pending {
    path: PathBuf,
    operation: FileOperation,
    entered: Box<dyn FnOnce(u64, usize)>,
}

thread_local! {
    static NEXT: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

pub fn during_next_transfer<T>(
    path: &Path,
    operation: FileOperation,
    entered: impl FnOnce(u64, usize) + 'static,
    run: impl FnOnce() -> T,
) -> T {
    let _previous = Scope(NEXT.replace(Some(Pending {
        path: path.to_owned(),
        operation,
        entered: Box::new(entered),
    })));
    run()
}

struct Scope(Option<Pending>);

impl Drop for Scope {
    fn drop(&mut self) {
        NEXT.set(self.0.take());
    }
}

pub(super) fn before(path: &Path, operation: FileOperation, offset: u64, length: usize) {
    let pending = NEXT.with_borrow_mut(|next| {
        if next
            .as_ref()
            .is_some_and(|hook| hook.path == path && hook.operation == operation)
        {
            next.take()
        } else {
            None
        }
    });
    if let Some(pending) = pending {
        (pending.entered)(offset, length);
    }
}
