//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Backend PID ownership before and after binding to a database coordinator.

use std::sync::OnceLock;

pub(crate) struct BackendProcessID {
    local: i32,
    database: OnceLock<i32>,
}

impl BackendProcessID {
    pub(crate) fn new() -> Self {
        Self {
            local: super::allocate_backend_process_id(),
            database: OnceLock::new(),
        }
    }

    pub(crate) fn get(&self) -> i32 {
        self.database.get().copied().unwrap_or(self.local)
    }

    pub(crate) fn install(&self, pid: i32) {
        self.database
            .set(pid)
            .expect("database backend process identifier installed twice");
        super::release_backend_process_id(self.local);
    }
}

impl Drop for BackendProcessID {
    fn drop(&mut self) {
        if self.database.get().is_none() {
            super::release_backend_process_id(self.local);
        }
    }
}
