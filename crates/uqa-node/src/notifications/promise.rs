//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Single-result delivery that releases values when a Node environment is closing.

use std::{
    ffi::c_void,
    future::Future,
    marker::PhantomData,
    ptr,
    sync::{Arc, Mutex},
};

use napi::{bindgen_prelude::ToNapiValue, sys, Env, JsValue, Result};
use uqa_core::notifications::NotificationFailureKind as Kind;

use super::failure;

pub struct NativePromise<T> {
    value: sys::napi_value,
    marker: PhantomData<T>,
}

impl<T> ToNapiValue for NativePromise<T> {
    unsafe fn to_napi_value(_env: sys::napi_env, value: Self) -> Result<sys::napi_value> {
        Ok(value.value)
    }
}

struct Function(sys::napi_threadsafe_function);

// SAFETY: Node permits nonblocking calls and release from a producer thread.
// Delivery serializes both operations with Node's thread-safe function finalizer.
unsafe impl Send for Function {}

#[derive(Default)]
struct Delivery(Mutex<Option<Function>>);

impl Delivery {
    fn finish(&self, action: impl FnOnce(sys::napi_threadsafe_function)) {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(function) = slot.take() {
            // Keep the lock through the last native call. A concurrent finalizer must
            // wait for that call before returning the handle to Node for destruction.
            action(function.0);
        }
    }
}

struct Sender<T> {
    delivery: Arc<Delivery>,
    marker: PhantomData<T>,
}

impl<T: ToNapiValue> Sender<T> {
    fn send(self, result: Result<T>) {
        self.delivery.finish(|threadsafe| {
            let data = Box::into_raw(Box::new(result)).cast();
            // SAFETY: the producer holds the live handle through this nonblocking call.
            let status = unsafe {
                sys::napi_call_threadsafe_function(
                    threadsafe,
                    data,
                    sys::ThreadsafeFunctionCallMode::nonblocking,
                )
            };
            if status != sys::Status::napi_ok {
                // SAFETY: only an accepted call transfers ownership to Node.
                drop(unsafe { Box::from_raw(data.cast::<Result<T>>()) });
            }
            if status != sys::Status::napi_closing {
                release(threadsafe);
            }
        });
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        self.delivery.finish(release);
    }
}

fn release(threadsafe: sys::napi_threadsafe_function) {
    // SAFETY: Delivery grants the single producer its last use, before finalization.
    unsafe {
        sys::napi_release_threadsafe_function(
            threadsafe,
            sys::ThreadsafeFunctionReleaseMode::release,
        );
    }
}

unsafe extern "C" fn finalize(_env: sys::napi_env, data: *mut c_void, _hint: *mut c_void) {
    // SAFETY: the successfully created function owns this strong reference until finalization.
    let delivery = unsafe { Arc::from_raw(data.cast::<Delivery>()) };
    delivery.finish(|_| {});
}

pub(super) fn run<T, F>(env: Env, future: F) -> Result<NativePromise<T>>
where
    T: ToNapiValue + Send + 'static,
    F: Future<Output = Result<T>> + Send + 'static,
{
    let name = env.create_string("UQA notification result")?;
    let mut deferred = ptr::null_mut();
    let mut promise = ptr::null_mut();
    // SAFETY: both output pointers belong to this call on the owning JS thread.
    let status =
        unsafe { sys::napi_create_promise(env.raw(), &raw mut deferred, &raw mut promise) };
    if status != sys::Status::napi_ok {
        return Err(failure(Kind::Capacity));
    }
    let mut threadsafe = ptr::null_mut();
    let delivery = Arc::new(Delivery::default());
    let finalizer = Arc::into_raw(Arc::clone(&delivery)).cast_mut().cast();
    // SAFETY: finalize owns its Arc on success. Only deliver uses the deferred on the JS thread.
    let status = unsafe {
        sys::napi_create_threadsafe_function(
            env.raw(),
            ptr::null_mut(),
            ptr::null_mut(),
            name.raw(),
            1,
            1,
            finalizer,
            Some(finalize),
            deferred.cast(),
            Some(deliver::<T>),
            &raw mut threadsafe,
        )
    };
    if status != sys::Status::napi_ok {
        // SAFETY: the failed creation did not register the finalizer.
        drop(unsafe { Arc::from_raw(finalizer.cast::<Delivery>()) });
        return Err(failure(Kind::Capacity));
    }
    *delivery
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Function(threadsafe));
    let sender = Sender {
        delivery,
        marker: PhantomData,
    };
    drop(napi::bindgen_prelude::spawn(async move {
        sender.send(future.await);
    }));
    Ok(NativePromise {
        value: promise,
        marker: PhantomData,
    })
}

unsafe extern "C" fn deliver<T: ToNapiValue>(
    env: sys::napi_env,
    _callback: sys::napi_value,
    context: *mut c_void,
    data: *mut c_void,
) {
    // SAFETY: an accepted result is delivered exactly once, including Node's
    // null-env disposal callback during shutdown.
    let result = unsafe { *Box::from_raw(data.cast::<Result<T>>()) };
    if env.is_null() {
        return;
    }
    // SAFETY: only a live owning env reaches conversion; no JS handles crossed
    // threads inside result. Every value type here owns only native data.
    match result.and_then(|value| unsafe { T::to_napi_value(env, value) }) {
        Ok(value) => {
            // SAFETY: context is the deferred created in this same environment.
            unsafe {
                sys::napi_resolve_deferred(env, context.cast(), value);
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
                    sys::napi_reject_deferred(env, context.cast(), value);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, TryLockError};

    fn pending() -> Arc<Delivery> {
        // These tests observe ownership only. Neither action enters Node.
        Arc::new(Delivery(Mutex::new(Some(Function(ptr::null_mut())))))
    }

    #[test]
    fn notification_finalization_retires_pending_delivery() {
        let delivery = pending();
        let data = Arc::into_raw(Arc::clone(&delivery)).cast_mut().cast();
        // SAFETY: this transfers the finalizer's own Arc as in a live Node environment.
        unsafe { finalize(ptr::null_mut(), data, ptr::null_mut()) };
        let result = Arc::new(());
        let pending_result = Arc::clone(&result);
        delivery.finish(move |_| {
            drop(pending_result);
            panic!("a finalized function admitted a delivery");
        });
        assert_eq!(Arc::strong_count(&result), 1);
        assert_eq!(Arc::strong_count(&delivery), 1);
    }

    #[test]
    fn notification_delivery_keeps_the_function_live_through_its_last_call() {
        let delivery = pending();
        let entered = Barrier::new(2);
        let release = Barrier::new(2);
        std::thread::scope(|scope| {
            let producer = scope.spawn(|| {
                delivery.finish(|_| {
                    entered.wait();
                    release.wait();
                });
            });
            entered.wait();
            let held = matches!(delivery.0.try_lock(), Err(TryLockError::WouldBlock));
            release.wait();
            producer.join().unwrap();
            assert!(held);
        });
        delivery.finish(|_| panic!("the producer reference was used twice"));
    }
}
