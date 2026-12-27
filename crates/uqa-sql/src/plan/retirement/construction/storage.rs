//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A detached field stays under its original retirement owner throughout a plan edit.

use super::{Context, Prefix, Root};
use std::ops::{Deref, DerefMut};

pub(in crate::plan) enum Storage<T: Root> {
    Ordinary(T),
    Retained(Prefix<T>),
}

impl<T: Root> Storage<T> {
    pub(in crate::plan) fn new(value: T, context: Option<&Context>) -> Self {
        match context {
            Some(context) => Self::Retained(context.retain(value)),
            None => Self::Ordinary(value),
        }
    }

    pub(in crate::plan) fn context(&self) -> Option<&Context> {
        match self {
            Self::Ordinary(_) => None,
            Self::Retained(value) => Some(value.context()),
        }
    }

    pub(in crate::plan) fn take(self) -> T {
        match self {
            Self::Ordinary(value) => value,
            Self::Retained(value) => value.take(),
        }
    }

    pub(in crate::plan) fn map<U: Root>(self, map: impl FnOnce(T) -> U) -> Storage<U> {
        match self {
            Self::Ordinary(value) => Storage::Ordinary(map(value)),
            Self::Retained(value) => Storage::Retained(value.map(map)),
        }
    }
}

impl<T: Root> Deref for Storage<T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self {
            Self::Ordinary(value) => value,
            Self::Retained(value) => value,
        }
    }
}

impl<T: Root> DerefMut for Storage<T> {
    fn deref_mut(&mut self) -> &mut T {
        match self {
            Self::Ordinary(value) => value,
            Self::Retained(value) => value,
        }
    }
}
