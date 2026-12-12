//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dynamic execution bindings are captured explicitly when work changes threads or requests.

use super::{
    active::{ActiveIORegistry, BackendIO, FileTransfer},
    BlockClass, BlockOperation, IOEvent, IOObservation,
};
use std::sync::atomic::Ordering;
use std::{
    cell::{Cell, RefCell},
    marker::PhantomData,
    rc::Rc,
    time::Instant,
};

thread_local! {
    static CURRENT: RefCell<Binding> = const { RefCell::new(Binding { id: 0, context: IOContext { observation: None, backend: None } }) };
    static NEXT_BINDING: Cell<u64> = const { Cell::new(1) };
}

struct Binding {
    id: u64,
    context: IOContext,
}

#[derive(Clone, Default)]
pub struct IOContext {
    observation: Option<IOObservation>,
    backend: Option<BackendIO>,
}

impl IOContext {
    pub fn new(observation: Option<IOObservation>) -> Self {
        Self {
            observation,
            backend: None,
        }
    }

    pub fn with_backend(mut self, backend: Option<BackendIO>) -> Self {
        self.backend = backend;
        self
    }

    pub fn with_observation(&self, observation: IOObservation) -> Self {
        Self {
            observation: Some(observation),
            backend: self.backend.clone(),
        }
    }

    pub fn current() -> Self {
        CURRENT.with(|current| current.borrow().context.clone())
    }

    /// Keep an active child operation only when it belongs to this invocation owner.
    pub fn for_observation(observation: Option<&IOObservation>) -> Self {
        let Some(observation) = observation else {
            return Self::default();
        };
        CURRENT.with(|current| {
            Self::new(Some(
                current
                    .borrow()
                    .context
                    .observation
                    .as_ref()
                    .filter(|current| current.is_within(observation))
                    .unwrap_or(observation)
                    .clone(),
            ))
        })
    }

    /// Ordinary statements can collect cumulative timings without an EXPLAIN
    /// observation. Both paths read the invoking backend's live setting.
    pub fn timing_enabled(&self) -> bool {
        self.observation.as_ref().map_or_else(
            || {
                self.backend
                    .as_ref()
                    .and_then(|backend| backend.timing.as_ref())
                    .is_some_and(|timing| timing.load(Ordering::Acquire))
            },
            IOObservation::timing_enabled,
        )
    }

    pub fn observation(&self) -> Option<&IOObservation> {
        self.observation.as_ref()
    }

    pub fn temporary_file_reporter(
    ) -> Option<std::sync::Weak<dyn super::active::TemporaryFileReporter>> {
        Self::reporter()
    }

    fn reporter() -> Option<std::sync::Weak<dyn super::active::BackendIOReporter>> {
        CURRENT.with_borrow(|current| current.context.backend.as_ref()?.reporter.clone())
    }

    /// The file owns the slot. Attribute a backend only while it is executing in that same database.
    pub fn file_transfer<R>(
        registry: &ActiveIORegistry,
        request: FileTransfer,
        operation: impl FnOnce() -> R,
        raw_result: impl FnOnce(&R) -> Option<i32>,
    ) -> R {
        let pid = CURRENT.with_borrow(|current| {
            current
                .context
                .backend
                .as_ref()
                .and_then(|backend| backend.pid_for(registry))
        });
        registry.execute(pid, request, operation, raw_result)
    }

    #[must_use]
    pub fn enter(&self) -> IOScope {
        let id = NEXT_BINDING.with(|next| {
            let id = next.get();
            next.set(id.checked_add(1).expect("I/O binding identities exhausted"));
            id
        });
        let previous = CURRENT.with(|current| {
            current.replace(Binding {
                id,
                context: self.clone(),
            })
        });
        IOScope {
            id,
            previous,
            _thread: PhantomData,
        }
    }

    pub fn record(event: IOEvent) {
        if let IOEvent::WAL(usage) = event {
            if let Some(reporter) = Self::reporter().and_then(|weak| weak.upgrade()) {
                reporter.wal(usage);
            }
        }
        CURRENT.with(|current| {
            if let Some(observation) = &current.borrow().context.observation {
                observation.record(event);
            }
        });
    }

    /// Capture attribution before starting physical work. No clock is read when timing is disabled, and failed I/O is not reported as a completed block operation.
    pub fn block_operation(
        class: BlockClass,
        operation: BlockOperation,
        count: u64,
    ) -> Option<ObservedBlockOperation> {
        CURRENT.with(|current| {
            let observation = current.borrow().context.observation.clone()?;
            let requested = observation.0.requested;
            if !requested.buffers {
                return None;
            }
            let started = (matches!(operation, BlockOperation::Read | BlockOperation::Write)
                && observation.0.timing.load(Ordering::Acquire))
            .then(Instant::now);
            Some(ObservedBlockOperation {
                observation,
                class,
                operation,
                count,
                started,
            })
        })
    }
}

pub struct IOScope {
    id: u64,
    previous: Binding,
    _thread: PhantomData<Rc<()>>,
}

impl IOScope {
    /// A suspended worker replaces its request, including explicit absence. Suspended operation guards belong to the replaced binding and cannot restore it later.
    pub fn replace(&self, context: &IOContext) {
        CURRENT.with(|current| {
            *current.borrow_mut() = Binding {
                id: self.id,
                context: context.clone(),
            }
        });
    }
}

impl Drop for IOScope {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            if current.id == self.id {
                *current = Binding {
                    id: self.previous.id,
                    context: self.previous.context.clone(),
                };
            }
        });
    }
}

#[must_use]
pub struct ObservedBlockOperation {
    observation: IOObservation,
    class: BlockClass,
    operation: BlockOperation,
    count: u64,
    pub(super) started: Option<Instant>,
}

impl ObservedBlockOperation {
    pub fn complete(self) {
        self.observation.record(IOEvent::Blocks {
            class: self.class,
            operation: self.operation,
            count: self.count,
            elapsed: self
                .started
                .map_or(std::time::Duration::ZERO, |started| started.elapsed()),
        });
    }
}
