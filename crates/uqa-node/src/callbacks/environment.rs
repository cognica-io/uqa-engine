//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The JS owner drains a single slot. The wake-up owns no JavaScript
//! arguments, so cancellation and environment shutdown can retire a request
//! even while the owner is synchronously closing its last session.

use napi::{
    sys,
    threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
    Env, Result, Status,
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{mpsc, Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};
use uqa_core::memory::ProductionControl;

type Outcome<T> = std::result::Result<T, String>;
type Work = Box<dyn FnOnce(&Env) + Send>;
type Wake = ThreadsafeFunction<(), bool, (), Status, false, true, 1>;

// A normal wake is immediate. The upper bound is for observing cancellation
// on an engine token, which does not signal the JS queue's condition variable.
const CANCELLATION_INTERVAL: Duration = Duration::from_millis(10);

struct Pending {
    ticket: Arc<()>,
    work: Work,
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
    notified: bool,
    closed: bool,
}

#[derive(Default)]
struct Queue {
    state: Mutex<State>,
    space: Condvar,
}

impl Queue {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take(&self) -> Option<Pending> {
        let mut state = self.state();
        state.notified = false;
        self.space.notify_one();
        state.pending.take()
    }

    fn close(&self) {
        let discarded = {
            let mut state = self.state();
            state.closed = true;
            self.space.notify_all();
            state.pending.take()
        };
        drop(discarded);
    }

    fn cancel(&self, ticket: &Arc<()>) -> bool {
        let discarded = {
            let mut state = self.state();
            if !state
                .pending
                .as_ref()
                .is_some_and(|pending| Arc::ptr_eq(&pending.ticket, ticket))
            {
                return false;
            }
            // The already scheduled empty wake can serve the next request.
            self.space.notify_one();
            state.pending.take()
        };
        discarded.is_some()
    }
}

pub(super) struct Environment {
    queue: Arc<Queue>,
    wake: Wake,
}

thread_local! {
    static ENVIRONMENTS: RefCell<BTreeMap<usize,Arc<Environment>>> = const { RefCell::new(BTreeMap::new()) };
}

impl Environment {
    pub(super) fn acquire(raw: sys::napi_env) -> Result<Arc<Self>> {
        let key = raw as usize;
        ENVIRONMENTS.with_borrow_mut(|environments| {
            if let Some(environment) = environments.get(&key) {
                return Ok(Arc::clone(environment));
            }
            let env = Env::from_raw(raw);
            let queue = Arc::new(Queue::default());
            let consumer = Arc::clone(&queue);
            let wake = env
                .create_function_from_closure::<(), bool, _>("uqaDispatch", move |ctx| {
                    if let Some(pending) = consumer.take() {
                        (pending.work)(ctx.env);
                    }
                    Ok(true)
                })?
                .build_threadsafe_function::<()>()
                .weak::<true>()
                .max_queue_size::<1>()
                .build_callback(|_| Ok(()))?;
            let _hook = env.add_env_cleanup_hook((key, Arc::clone(&queue)), |(key, queue)| {
                queue.close();
                let _ = ENVIRONMENTS.try_with(|environments| {
                    environments.borrow_mut().remove(&key);
                });
            })?;
            let environment = Arc::new(Self { queue, wake });
            environments.insert(key, Arc::clone(&environment));
            Ok(environment)
        })
    }

    fn schedule(&self, task: Pending, control: ProductionControl<'_>) -> Outcome<()> {
        let mut state = self.queue.state();
        while state.pending.is_some() {
            control
                .check_cancellation()
                .map_err(|err| err.to_string())?;
            state = self
                .queue
                .space
                .wait_timeout(state, CANCELLATION_INTERVAL)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        if state.closed {
            return Err("JavaScript environment closed".into());
        }
        control
            .check_cancellation()
            .map_err(|err| err.to_string())?;
        if !state.notified {
            // A terminating Worker drains outstanding native work before
            // running environment cleanup hooks. A queued wake may reach
            // Node after JS calls have stopped, leaving nobody to take the
            // pending slot. Retire it at that failed delivery.
            let queue = Arc::clone(&self.queue);
            let status = self.wake.call_with_return_value(
                (),
                ThreadsafeFunctionCallMode::NonBlocking,
                move |delivered, _| {
                    if !matches!(delivered, Ok(true)) {
                        queue.close();
                    }
                    Ok(())
                },
            );
            if status != Status::Ok {
                return Err(format!("could not schedule JavaScript callback: {status}"));
            }
            state.notified = true;
        }
        state.pending = Some(task);
        Ok(())
    }

    pub(super) fn wait<T: Send + 'static>(
        &self,
        control: ProductionControl<'_>,
        dispatch: impl FnOnce(&Env) -> Outcome<T> + Send + 'static,
    ) -> Outcome<T> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let ticket = Arc::new(());
        let owned = control.capture();
        self.schedule(
            Pending {
                ticket: Arc::clone(&ticket),
                work: Box::new(move |env| {
                    let outcome = owned
                        .control()
                        .check_cancellation()
                        .map_err(|err| err.to_string())
                        .and_then(|()| dispatch(env));
                    let _ = sender.send(outcome);
                }),
            },
            control,
        )?;
        loop {
            match receiver.recv_timeout(CANCELLATION_INTERVAL) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("JavaScript environment closed".into())
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Err(error) = control.check_cancellation() {
                        if self.queue.cancel(&ticket) {
                            return Err(error.to_string());
                        }
                        // The owner already took the slot and exclusively
                        // owns completion. Never race an executing callback.
                        return receiver
                            .recv()
                            .map_err(|_| "JavaScript environment closed")?;
                    }
                }
            }
        }
    }
}
