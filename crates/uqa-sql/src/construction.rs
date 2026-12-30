//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native SQL constructors retain independent admitted futures. Only the driver polls them, so a suspended parent never adds a recursive poll frame or owns its child's future.

use crate::semantics::sets::placement_scope::SetPlacementMode;
use std::{
    future::{poll_fn, Future},
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::Poll,
};
use uqa_core::{
    memory::{MemoryReservation, Produced, ProductionControl},
    ValueRetentionError,
};

mod caller;
pub(crate) use caller::Caller;
pub(crate) use stack::{OrdinaryStack, Stack};
mod stack;

type Result<T> = std::result::Result<T, ValueRetentionError>;
type Shared<T> = Arc<Produced<Mutex<T>>>;
pub(crate) type Output<T> = Shared<Option<T>>;

pub(crate) struct RetainedFuture<F: Future + ?Sized> {
    future: Pin<Box<F>>,
    memory: Option<MemoryReservation>,
}

pub(crate) type Read<'a, T> = RetainedFuture<dyn Future<Output = T> + Send + 'a>;

impl<T, E: From<uqa_core::ValueRetentionError>> Read<'_, std::result::Result<T, E>> {
    /// Poll a finite number of constructor steps with the active operation's cancellation.
    pub(crate) fn advance_window(
        &mut self,
        control: &ProductionControl<'_>,
        steps: usize,
    ) -> std::result::Result<Option<T>, E> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        for _ in 0..steps {
            control.check()?;
            if let Poll::Ready(value) = Pin::new(&mut *self).poll(&mut context) {
                return value.map(Some);
            }
        }
        Ok(None)
    }
}

pub(crate) fn retain<F: Future>(
    control: ProductionControl<'_>,
    future: F,
) -> Result<RetainedFuture<F>> {
    retain_with(control, || future)
}

/// Admit and construct the future inside its owner, keeping its temporary workspace out of the caller's poll frame.
pub(crate) fn retain_with<F: Future>(
    control: ProductionControl<'_>,
    construct: impl FnOnce() -> F,
) -> Result<RetainedFuture<F>> {
    let memory = control.reserve(size_of::<F>())?;
    Ok(RetainedFuture {
        future: Box::pin(construct()),
        memory,
    })
}

impl<'a, T> Read<'a, T> {
    pub(crate) fn new<F: Future<Output = T> + Send + 'a>(
        control: ProductionControl<'_>,
        future: F,
    ) -> Result<Self> {
        Self::with_constructor(control, || future)
    }

    pub(crate) fn with_constructor<F: Future<Output = T> + Send + 'a>(
        control: ProductionControl<'_>,
        construct: impl FnOnce() -> F,
    ) -> Result<Self> {
        let future = retain_with(control, construct)?;
        Ok(Self {
            future: future.future,
            memory: future.memory,
        })
    }
}

impl<F: Future + ?Sized> Future for RetainedFuture<F> {
    type Output = F::Output;
    fn poll(self: Pin<&mut Self>, context: &mut std::task::Context<'_>) -> Poll<F::Output> {
        self.get_mut().future.as_mut().poll(context)
    }
}

struct Task<'a> {
    future: Read<'a, ()>,
    mode: SetPlacementMode,
}

impl Future for Task<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut std::task::Context<'_>) -> Poll<()> {
        let task = self.get_mut();
        let _scope = task.mode.enter();
        Pin::new(&mut task.future).poll(context)
    }
}

struct Queue<'a> {
    child: Option<Task<'a>>,
    checkpoint: bool,
}

fn shared<T>(value: T, control: ProductionControl<'_>) -> Result<Shared<T>> {
    control
        .finish(Mutex::new(value), control.empty_reservation())?
        .into_shared(&control)
}

#[derive(Clone)]
pub(crate) struct Work<'a> {
    queue: Weak<Produced<Mutex<Queue<'a>>>>,
    control: ProductionControl<'a>,
}

impl<'a> Work<'a> {
    fn prepare_submit(&self) -> Result<(Self, SetPlacementMode)> {
        self.control.check()?;
        Ok((self.clone(), SetPlacementMode::capture()))
    }

    fn enqueue(&self, task: Task<'a>) {
        let queue = self.queue.upgrade().expect("active constructor driver");
        let mut queue = queue.lock().expect("private constructor queue");
        assert!(
            queue.child.is_none() && !queue.checkpoint,
            "one pending constructor operation"
        );
        queue.child = Some(task);
    }

    pub(crate) fn submit<T, F>(&mut self, constructor: impl FnOnce(Self) -> F) -> Result<Output<T>>
    where
        T: Send + 'a,
        F: Future<Output = T> + Send + 'a,
    {
        let (work, mode) = self.prepare_submit()?;
        let output = shared(None, self.control)?;
        let returned = Arc::clone(&output);
        let constructor = constructor(work);
        let future = async move {
            let value = constructor.await;
            *output.lock().expect("private constructor output") = Some(value);
        };
        let task = Task {
            future: Read::new(self.control, future)?,
            mode,
        };
        self.enqueue(task);
        Ok(returned)
    }

    pub(crate) async fn checkpoint(&mut self) {
        {
            let queue = self.queue.upgrade().expect("active constructor driver");
            let mut queue = queue.lock().expect("private constructor queue");
            assert!(
                queue.child.is_none() && !queue.checkpoint,
                "one pending constructor operation"
            );
            queue.checkpoint = true;
        }
        suspend().await;
    }
}

/// Yield once to an externally polled native construction owner.
pub(crate) async fn suspend() {
    let mut suspended = false;
    poll_fn(|_| {
        if suspended {
            Poll::Ready(())
        } else {
            suspended = true;
            Poll::Pending
        }
    })
    .await;
}

enum Step<'a> {
    Child(Task<'a>),
    Checkpoint,
    Complete,
    Done,
}

pub(crate) struct Driver<'a> {
    tasks: Stack<Task<'a>>,
    queue: Shared<Queue<'a>>,
    control: ProductionControl<'a>,
}

impl<'a> Driver<'a> {
    pub(crate) fn new(control: ProductionControl<'a>) -> Result<Self> {
        Ok(Self {
            tasks: Stack::new(control),
            queue: shared(
                Queue {
                    child: None,
                    checkpoint: false,
                },
                control,
            )?,
            control,
        })
    }

    pub(crate) fn work(&self) -> Work<'a> {
        Work {
            queue: Arc::downgrade(&self.queue),
            control: self.control,
        }
    }

    /// Drive the original typed constructors on their caller's work windows and transfer the completed output.
    pub(crate) async fn complete<T>(&mut self, output: Output<T>) -> Result<T> {
        while self.advance().await? {
            suspend().await;
        }
        Ok(receive(output).await)
    }

    /// Return at the next work boundary, or finish after every constructor has returned. The enclosing native input owns suspension, cancellation and operation publication.
    pub(crate) async fn advance(&mut self) -> Result<bool> {
        self.control.check()?;
        let step = poll_fn(|context| {
            if let Some(child) = self
                .queue
                .lock()
                .expect("private constructor queue")
                .child
                .take()
            {
                return Poll::Ready(Step::Child(child));
            }
            let Some(task) = self.tasks.last_mut() else {
                return Poll::Ready(Step::Done);
            };
            let ready = Pin::new(task).poll(context).is_ready();
            let mut queue = self.queue.lock().expect("private constructor queue");
            if let Some(child) = queue.child.take() {
                assert!(!ready, "parent awaits its child");
                Poll::Ready(Step::Child(child))
            } else if std::mem::take(&mut queue.checkpoint) {
                assert!(!ready, "constructor awaits its work owner");
                Poll::Ready(Step::Checkpoint)
            } else if ready {
                Poll::Ready(Step::Complete)
            } else {
                Poll::Pending
            }
        })
        .await;
        match step {
            Step::Child(child) => {
                self.tasks.push(child)?;
                Ok(true)
            }
            Step::Checkpoint => Ok(true),
            Step::Complete => {
                self.tasks.pop();
                Ok(true)
            }
            Step::Done => Ok(false),
        }
    }
}

pub(crate) async fn receive<T>(output: Output<T>) -> T {
    poll_fn(
        |_| match output.lock().expect("private constructor output").take() {
            Some(value) => Poll::Ready(value),
            None => Poll::Pending,
        },
    )
    .await
}

#[cfg(test)]
mod tests;

pub(crate) struct ProducedItems<T> {
    items: std::vec::IntoIter<T>,
    // The iterator owns the allocation until it is exhausted or dropped.
    _memory: Option<MemoryReservation>,
}

impl<T> ProducedItems<T> {
    pub(crate) fn from_produced(values: Produced<Vec<T>>) -> Self {
        Self::from_parts(values.into_parts())
    }

    pub(crate) fn from_parts((items, memory): (Vec<T>, Option<MemoryReservation>)) -> Self {
        Self {
            items: items.into_iter(),
            _memory: memory,
        }
    }
}

impl<T> Iterator for ProducedItems<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.items.next()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.items.size_hint()
    }
}

impl<T> ExactSizeIterator for ProducedItems<T> {}
impl<T> std::iter::FusedIterator for ProducedItems<T> {}
