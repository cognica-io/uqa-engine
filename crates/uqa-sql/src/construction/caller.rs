//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A constructor can yield an owned value for a callback that belongs to its caller's thread.

use super::Work;
use std::sync::Mutex;

pub(crate) struct Caller<T>(Mutex<Option<Exchange<T>>>);

enum Exchange<T> {
    Requested(T),
    Completed(T),
}

impl<T> Default for Caller<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T> Caller<T> {
    pub(crate) fn request<'a, 'w: 'a>(
        &'a self,
        value: T,
        work: &'a mut Work<'w>,
    ) -> impl std::future::Future<Output = T> + Send + 'a + use<'a, 'w, T>
    where
        T: Send,
    {
        *self.0.lock().expect("constructor callback") = Some(Exchange::Requested(value));
        async move {
            work.checkpoint().await;
            let returned = self.0.lock().expect("constructor callback").take();
            let Some(Exchange::Completed(value)) = returned else {
                unreachable!("the driver services a callback before resuming its constructor")
            };
            value
        }
    }

    pub(crate) fn service<E>(
        &self,
        callback: impl FnOnce(&mut T) -> Result<(), E>,
    ) -> Result<(), E> {
        let pending = self
            .0
            .lock()
            .expect("constructor callback")
            .take_if(|exchange| matches!(exchange, Exchange::Requested(_)));
        if let Some(Exchange::Requested(mut value)) = pending {
            callback(&mut value)?;
            *self.0.lock().expect("constructor callback") = Some(Exchange::Completed(value));
        }
        Ok(())
    }
}
