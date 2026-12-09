//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Synchronize a native provider test at the transfer issued by its SQL thread.

use super::{registry_for_canonical_path, ActiveIORegistry, FileOperation};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::Arc,
};

enum Target {
    File(PathBuf),
    Database(Arc<ActiveIORegistry>),
}

type Submitted = Box<dyn FnOnce(&Path, u64, usize)>;

struct Pending {
    target: Target,
    operation: FileOperation,
    entered: Submitted,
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
    during(
        Target::File(path.to_owned()),
        operation,
        Box::new(move |_, offset, length| entered(offset, length)),
        run,
    )
}

/// Observe the descriptor servicing a request, including `SQLite` pages still in its WAL.
pub fn during_next_database_transfer<T>(
    database: &Path,
    operation: FileOperation,
    entered: impl FnOnce(&Path, u64, usize) + 'static,
    run: impl FnOnce() -> T,
) -> T {
    during(
        Target::Database(registry_for_canonical_path(database)),
        operation,
        Box::new(entered),
        run,
    )
}

fn during<T>(
    target: Target,
    operation: FileOperation,
    entered: Submitted,
    run: impl FnOnce() -> T,
) -> T {
    let _previous = Scope(NEXT.replace(Some(Pending {
        target,
        operation,
        entered,
    })));
    run()
}

struct Scope(Option<Pending>);

impl Drop for Scope {
    fn drop(&mut self) {
        NEXT.set(self.0.take());
    }
}

pub(super) fn before(
    registry: &Arc<ActiveIORegistry>,
    path: &Path,
    operation: FileOperation,
    offset: u64,
    length: usize,
) {
    let pending = NEXT.with_borrow_mut(|next| {
        if next.as_ref().is_some_and(|hook| {
            hook.operation == operation
                && match &hook.target {
                    Target::File(file) => file == path,
                    Target::Database(database) => Arc::ptr_eq(database, registry),
                }
        }) {
            next.take()
        } else {
            None
        }
    });
    if let Some(pending) = pending {
        (pending.entered)(path, offset, length);
    }
}
