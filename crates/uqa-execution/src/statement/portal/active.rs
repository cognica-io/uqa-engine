//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The registered cursor executing on this thread. Nested queries and workers retain its identity for their own scope.

use std::{cell::RefCell, marker::PhantomData, rc::Rc, sync::Arc};
use uqa_sql::catalog::session::CursorMetadata;

thread_local! {
    static CURRENT: RefCell<ActivePortal> = const { RefCell::new(ActivePortal(None)) };
}

#[derive(Clone, Default)]
pub struct ActivePortal(Option<Arc<CursorMetadata>>);

impl ActivePortal {
    pub(super) fn registered(cursor: &Arc<CursorMetadata>) -> Self {
        Self(Some(Arc::clone(cursor)))
    }

    pub fn current() -> Self {
        CURRENT.with_borrow(Clone::clone)
    }

    pub fn is_cursor(&self, cursor: &Arc<CursorMetadata>) -> bool {
        self.0
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, cursor))
    }

    #[must_use]
    pub fn enter(&self) -> ActivePortalScope {
        ActivePortalScope {
            previous: CURRENT.replace(self.clone()),
            thread: PhantomData,
        }
    }
}

pub struct ActivePortalScope {
    previous: ActivePortal,
    thread: PhantomData<Rc<()>>,
}

impl Drop for ActivePortalScope {
    fn drop(&mut self) {
        CURRENT.with_borrow_mut(|current| std::mem::swap(current, &mut self.previous));
    }
}
