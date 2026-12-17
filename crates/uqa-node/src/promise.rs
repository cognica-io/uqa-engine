//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! libuv tasks and promise settlement for a Node environment. A terminating
//! Worker can drain native work after JavaScript execution has stopped.
//! Always release the native work and its inputs, even if Node can no longer
//! accept a promise resolution or rejection.

use napi::{bindgen_prelude::ToNapiValue, sys, Env, Error, JsValue, Result, Status, Task};
use std::{
    ffi::c_void,
    panic::{catch_unwind, AssertUnwindSafe},
    ptr,
};

pub struct TaskPromise<T>(T);

impl<T> TaskPromise<T> {
    pub fn new(task: T) -> Self {
        Self(task)
    }
}

struct Work<T: Task> {
    task: T,
    output: Option<Result<T::Output>>,
    handle: sys::napi_async_work,
    deferred: sys::napi_deferred,
}

fn checked(status: sys::napi_status) -> Result<()> {
    if status == sys::Status::napi_ok {
        Ok(())
    } else {
        Err(Error::new(
            Status::from(status),
            "native task delivery failed",
        ))
    }
}

pub(crate) fn create(env: &Env) -> Result<(sys::napi_deferred, sys::napi_value)> {
    let mut deferred = ptr::null_mut();
    let mut promise = ptr::null_mut();
    // SAFETY: both output pointers belong to this call on the owning JS thread.
    checked(unsafe { sys::napi_create_promise(env.raw(), &raw mut deferred, &raw mut promise) })?;
    Ok((deferred, promise))
}

impl<T: Task + 'static> ToNapiValue for TaskPromise<T> {
    unsafe fn to_napi_value(raw: sys::napi_env, value: Self) -> Result<sys::napi_value> {
        let env = Env::from_raw(raw);
        let name = env.create_string(std::any::type_name::<T>())?;
        let (deferred, promise) = create(&env)?;
        let data = Box::into_raw(Box::new(Work {
            task: value.0,
            output: None,
            handle: ptr::null_mut(),
            deferred,
        }));
        // SAFETY: data is owned here until queueing succeeds. Node calls
        // execute on a pool worker and complete on this thread in that order.
        let status = unsafe {
            sys::napi_create_async_work(
                raw,
                ptr::null_mut(),
                name.raw(),
                Some(execute::<T>),
                Some(complete::<T>),
                data.cast(),
                &raw mut (*data).handle,
            )
        };
        if let Err(error) = checked(status) {
            // SAFETY: creation failed. No callback can reference data.
            drop(unsafe { Box::from_raw(data) });
            return Err(error);
        }
        // SAFETY: successful creation installed a live handle on data.
        if let Err(error) = checked(unsafe { sys::napi_queue_async_work(raw, (*data).handle) }) {
            // SAFETY: the unqueued handle and data are still ours.
            unsafe {
                sys::napi_delete_async_work(raw, (*data).handle);
                drop(Box::from_raw(data));
            }
            return Err(error);
        }
        Ok(promise)
    }
}

fn attempt<V>(action: impl FnOnce() -> Result<V>) -> Result<V> {
    catch_unwind(AssertUnwindSafe(action))
        .map_err(|_| Error::from_reason("native task panicked"))?
}

unsafe extern "C" fn execute<T: Task>(_env: sys::napi_env, data: *mut c_void) {
    // SAFETY: exclusive between queueing and completion. Both task and
    // output are Send. No JS handles are accessed on the pool thread.
    let work = unsafe { &mut *data.cast::<Work<T>>() };
    work.output = Some(attempt(|| work.task.compute()));
}

unsafe extern "C" fn complete<T: Task>(
    raw: sys::napi_env,
    status: sys::napi_status,
    data: *mut c_void,
) {
    // SAFETY: Node calls complete once after execute, or after cancellation.
    let Work {
        mut task,
        output,
        handle,
        deferred,
    } = unsafe { *Box::from_raw(data.cast::<Work<T>>()) };
    // SAFETY: only the completion callback releases a queued work handle.
    let deleted = checked(unsafe { sys::napi_delete_async_work(raw, handle) });
    let value = attempt(|| {
        checked(status)?;
        let env = Env::from_raw(raw);
        match output.ok_or_else(|| Error::from_reason("native task produced no result"))? {
            Ok(output) => task.resolve(env, output),
            Err(error) => task.reject(env, error),
        }
    });
    let cleanup = attempt(|| task.finally(Env::from_raw(raw)));
    // SAFETY: this work exclusively owns deferred in the current environment.
    unsafe { settle(raw, deferred, deleted.and(cleanup).and(value)) };
}

pub(crate) unsafe fn settle<T: ToNapiValue>(
    env: sys::napi_env,
    deferred: sys::napi_deferred,
    result: Result<T>,
) {
    // SAFETY: only a live owning env reaches conversion; no JS handles crossed
    // threads inside result. Every value type here owns only native data.
    match result.and_then(|value| attempt(|| unsafe { T::to_napi_value(env, value) })) {
        Ok(value) => {
            // SAFETY: context is the deferred created in this same environment.
            unsafe {
                sys::napi_resolve_deferred(env, deferred, value);
            }
        }
        Err(error) => {
            let Ok(length) = isize::try_from(error.reason.len()) else {
                return;
            };
            let mut message = ptr::null_mut();
            let mut value = ptr::null_mut();
            // SAFETY: the string is borrowed only for this call; each following
            // operation is conditional on the previous valid Node handle.
            unsafe {
                if sys::napi_create_string_utf8(
                    env,
                    error.reason.as_ptr().cast(),
                    length,
                    &raw mut message,
                ) == sys::Status::napi_ok
                    && sys::napi_create_error(env, ptr::null_mut(), message, &raw mut value)
                        == sys::Status::napi_ok
                {
                    sys::napi_reject_deferred(env, deferred, value);
                }
            }
        }
    }
}
