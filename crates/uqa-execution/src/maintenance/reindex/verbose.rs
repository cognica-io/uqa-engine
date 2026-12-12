//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! VERBOSE reports completed work. Concurrent replacement spans several transactions but emits one usage summary.

use std::time::{Duration, Instant};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ReindexStmt, ReindexTarget},
    NoticeLevel, SQLNotice,
};
use uqa_storage::{CatalogIndexRow, StorageBackendError, StorageBackendResult};

pub(super) fn index_notice(name: &str) -> SQLNotice {
    SQLNotice::new(
        NoticeLevel::Info,
        format!(r#"index "{name}" was reindexed"#),
    )
}

pub struct ConcurrentReport {
    usage: Usage,
    indexes: Vec<RelationIdentity>,
    table: Option<RelationIdentity>,
}

impl ConcurrentReport {
    pub fn begin(
        command: &ReindexStmt,
        rows: &[CatalogIndexRow],
    ) -> StorageBackendResult<Option<Self>> {
        if !command.verbose {
            return Ok(None);
        }
        let table = if matches!(command.target, ReindexTarget::Index(_)) {
            None
        } else {
            rows.first()
                .map(|row| RelationIdentity::from_legacy_name(&row.table_name))
                .transpose()
                .map_err(StorageBackendError::Other)?
        };
        Ok(Some(Self {
            usage: Usage::start(),
            indexes: rows.iter().map(|row| row.relation.clone()).collect(),
            table,
        }))
    }

    pub fn complete(self, queue: &crate::query::NoticeQueue) {
        for index in self.indexes {
            let notice = index_notice(&format!("{}.{}", index.schema, index.name));
            if self.table.is_none() {
                queue.push(self.usage.finish(notice, true));
            } else {
                queue.push(notice);
            }
        }
        if let Some(table) = self.table {
            let notice = SQLNotice::new(
                NoticeLevel::Info,
                format!(r#"table "{}.{}" was reindexed"#, table.schema, table.name),
            );
            queue.push(self.usage.finish(notice, true));
        }
    }
}

pub(super) struct Usage {
    start: Instant,
    cpu: Option<(Duration, Duration)>,
}

impl Usage {
    pub(super) fn start() -> Self {
        Self {
            start: Instant::now(),
            cpu: process_cpu(),
        }
    }

    pub(super) fn finish(&self, notice: SQLNotice, concurrent: bool) -> SQLNotice {
        let Some(((u0, s0), (u1, s1))) = self.cpu.zip(process_cpu()) else {
            return notice;
        };
        let suffix = if concurrent { "." } else { "" };
        notice.with_detail(format!(
            "CPU: user: {:.2} s, system: {:.2} s, elapsed: {:.2} s{suffix}",
            u1.saturating_sub(u0).as_secs_f64(),
            s1.saturating_sub(s0).as_secs_f64(),
            self.start.elapsed().as_secs_f64()
        ))
    }
}

#[cfg(all(unix, not(target_family = "wasm")))]
#[allow(unsafe_code)] // getrusage initializes the complete output on success.
fn process_cpu() -> Option<(Duration, Duration)> {
    let duration = |time: libc::timeval| {
        Some(
            Duration::from_secs(u64::try_from(time.tv_sec).ok()?)
                + Duration::from_micros(u64::try_from(time.tv_usec).ok()?),
        )
    };
    let mut value = std::mem::MaybeUninit::uninit();
    // SAFETY: The kernel writes one rusage into the aligned slot. No field is read on failure.
    let usage = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, value.as_mut_ptr()) != 0 {
            return None;
        }
        value.assume_init()
    };
    Some((duration(usage.ru_utime)?, duration(usage.ru_stime)?))
}

#[cfg(windows)]
#[allow(unsafe_code)] // Current-process pseudo-handle and independent FILETIME slots.
fn process_cpu() -> Option<(Duration, Duration)> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let duration = |time: FILETIME| {
        let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Duration::from_nanos(ticks * 100)
    };
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: The pseudo-handle is valid for this call. Each output pointer is distinct and writable.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| (duration(user), duration(kernel)))
}

#[cfg(not(any(windows, all(unix, not(target_family = "wasm")))))]
fn process_cpu() -> Option<(Duration, Duration)> {
    None
}
