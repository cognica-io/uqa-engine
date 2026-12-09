//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session-owned compiled patterns. Matching never holds the cache lock or borrows another invocation's cancellation or scratch allowance.

use std::{
    cell::RefCell,
    marker::PhantomData,
    rc::Rc,
    sync::{Arc, Mutex},
};
use uqa_core::memory::{
    AllocationUsage, BudgetedString, BudgetedVec, MemoryBudget, MemoryError, MemoryReservation,
};
use uqa_pg_regex::{CompileFlags, RegexCollation, RegexResources, RetainedRegex};

const CAPACITY: usize = 32;

pub(super) struct RetainedAllowance(pub(super) Option<MemoryReservation>);

impl RegexResources for RetainedAllowance {
    fn reserve(&mut self, _: usize) -> bool {
        unreachable!("retained hooks only release compiled memory")
    }
    fn release(&mut self, bytes: usize) {
        if let Some(lease) = self.0.as_mut() {
            drop(lease.split(bytes));
        }
    }
    fn cancel_requested(&mut self) -> bool {
        false
    }
    fn stack_too_deep(&mut self, _: usize) -> bool {
        false
    }
}

/// A catalog OID can acquire a different ctype after rollback. Only the provider properties that affect regex matching belong in this key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderKey<S> {
    Fixed(RegexCollation),
    Libc { collate: S, ctype: S },
}

/// A single admitted buffer holds the pattern and the two operating-system locale names. The lengths preserve their boundaries, including empty names.
pub(super) struct PatternKey {
    bytes: BudgetedString,
    lengths: ProviderKey<usize>,
}

impl PatternKey {
    fn parts(&self) -> (&str, ProviderKey<&str>) {
        match self.lengths {
            ProviderKey::Fixed(strategy) => (&self.bytes, ProviderKey::Fixed(strategy)),
            ProviderKey::Libc { collate, ctype } => {
                let (prefix, ctype) = self.bytes.split_at(self.bytes.len() - ctype);
                let (pattern, collate) = prefix.split_at(prefix.len() - collate);
                (pattern, ProviderKey::Libc { collate, ctype })
            }
        }
    }
}

pub(super) struct Entry {
    pub(super) key: PatternKey,
    pub(super) flags: CompileFlags,
    pub(super) collation: u32,
    pub(super) generation: u64,
    pub(super) regex: RetainedRegex<RetainedAllowance>,
}

pub(super) struct Admission {
    pub(super) key: PatternKey,
    pub(super) generation: u64,
    pub(super) memory: Option<MemoryReservation>,
}

impl Entry {
    fn reserved_bytes(&self) -> usize {
        self.key.bytes.capacity() + self.regex.reserved_bytes()
    }

    fn matches(
        &self,
        pattern: &str,
        flags: CompileFlags,
        collation: u32,
        provider: ProviderKey<&str>,
    ) -> bool {
        self.flags == flags
            && self.collation == collation
            && self.key.parts() == (pattern, provider)
    }
}

#[derive(Default)]
struct Entries {
    values: Vec<Entry>,
    memory: Option<MemoryReservation>,
    generation: u64,
}

/// Borrow the cache allocation and the live compiled patterns while their storage is stable.
pub struct RegexCacheMemory<'a>(std::sync::MutexGuard<'a, Entries>);

impl RegexCacheMemory<'_> {
    pub fn index(&self) -> AllocationUsage {
        AllocationUsage {
            used_bytes: size_of_val(self.0.values.as_slice()),
            allocated_bytes: self.0.values.capacity() * size_of::<Entry>(),
        }
    }

    pub fn patterns(&self) -> impl Iterator<Item = (&str, AllocationUsage, usize)> {
        self.0.values.iter().map(|entry| {
            let (pattern, _) = entry.key.parts();
            let usage = AllocationUsage {
                used_bytes: entry.regex.reserved_bytes() + entry.key.bytes.len(),
                allocated_bytes: entry.reserved_bytes(),
            };
            let blocks =
                entry.regex.allocation_count() + usize::from(entry.key.bytes.capacity() != 0);
            (pattern, usage, blocks)
        })
    }
}

/// A logical session's bounded regular-expression cache. The supplied allowance owns pattern keys, cache slots and compiled contexts. Active calls temporarily remove their entry so independent workers never serialize matching on this lock. In-flight entries remain charged; at most 32 completed patterns are retained.
pub struct RegexCache {
    pub(super) budget: MemoryBudget,
    entries: Mutex<Entries>,
}

impl RegexCache {
    pub fn memory(&self) -> RegexCacheMemory<'_> {
        RegexCacheMemory(
            self.entries
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    pub fn new(budget: MemoryBudget) -> Self {
        Self {
            budget,
            entries: Mutex::new(Entries::default()),
        }
    }

    /// Whether this cache's allocations belong to the supplied retention owner.
    pub fn shares_allowance(&self, budget: &MemoryBudget) -> bool {
        self.budget.shares_allowance(budget)
    }

    /// Reservations currently retained by idle cache entries and their index.
    /// Active invocations temporarily own removed entries and are not included.
    pub fn reserved_bytes(&self) -> usize {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        entries.memory.as_ref().map_or(0, MemoryReservation::bytes)
            + entries
                .values
                .iter()
                .map(Entry::reserved_bytes)
                .sum::<usize>()
    }

    /// Release all idle patterns and their index allocation. Active invocations retain their owned state until they finish, then discard it if still cleared.
    pub fn clear(&self) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *entries = Entries {
            generation: entries.generation.wrapping_add(1),
            ..Entries::default()
        };
    }

    pub(super) fn take(
        &self,
        pattern: &str,
        flags: CompileFlags,
        collation: u32,
        provider: ProviderKey<&str>,
    ) -> Option<Entry> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let index = entries
            .values
            .iter()
            .position(|entry| entry.matches(pattern, flags, collation, provider))?;
        Some(entries.values.remove(index))
    }

    pub(super) fn generation(&self) -> u64 {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .generation
    }

    /// Retain only completed compiled state. Refused retention leaves the ordinary invocation usable with its original resource contract.
    pub(super) fn admit(
        &self,
        pattern: &str,
        provider: ProviderKey<&str>,
        bytes: usize,
        original: Option<&MemoryBudget>,
        generation: u64,
    ) -> Option<Admission> {
        if self.prepare().ok()? != generation {
            return None;
        }
        let shared = original.is_some_and(|budget| self.budget.shares_allowance(budget));
        let additional_state = if shared { 0 } else { bytes };
        let key = self.retain_key(pattern, provider, additional_state)?;
        let memory = if shared {
            None
        } else {
            loop {
                match self.budget.reserve(bytes) {
                    Ok(memory) => break Some(memory),
                    Err(ref error) if self.evict_for(error, 0) => {}
                    Err(_) => return None,
                }
            }
        };
        Some(Admission {
            key,
            generation,
            memory,
        })
    }

    fn retain_key(
        &self,
        pattern: &str,
        provider: ProviderKey<&str>,
        pending: usize,
    ) -> Option<PatternKey> {
        let (lengths, collate, ctype) = match provider {
            ProviderKey::Fixed(strategy) => (ProviderKey::Fixed(strategy), "", ""),
            ProviderKey::Libc { collate, ctype } => (
                ProviderKey::Libc {
                    collate: collate.len(),
                    ctype: ctype.len(),
                },
                collate,
                ctype,
            ),
        };
        let size = pattern
            .len()
            .checked_add(collate.len())?
            .checked_add(ctype.len())?;
        let mut bytes = BudgetedString::new(&self.budget);
        loop {
            match bytes.reserve(size) {
                Ok(()) => break,
                Err(ref error) if self.evict_for(error, pending) => {}
                Err(_) => return None,
            }
        }
        for part in [pattern, collate, ctype] {
            bytes.push_str(part).ok()?;
        }
        Some(PatternKey { bytes, lengths })
    }

    pub(super) fn prepare(&self) -> Result<u64, MemoryError> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if entries.values.capacity() == 0 {
            let mut slots = BudgetedVec::<Entry>::new(&self.budget);
            slots.reserve(CAPACITY)?;
            let (values, memory) = slots.into_parts();
            *entries = Entries {
                values,
                memory: Some(memory),
                generation: entries.generation,
            };
        }
        Ok(entries.generation)
    }

    fn evict_for(&self, error: &MemoryError, pending_bytes: usize) -> bool {
        let MemoryError::Limit { required, limit } = error else {
            return false;
        };
        let Some(missing) = required
            .checked_sub(*limit)
            .and_then(|bytes| bytes.checked_add(pending_bytes))
        else {
            return false;
        };
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // The refusal includes the actual key allocation and any limiting ancestor. Both the key and still-unadmitted compiled state must fit after reclaiming idle entries; active calls and unrelated retained owners cannot be evicted.
        let reclaimable = entries.values.iter().try_fold(0usize, |bytes, entry| {
            bytes.checked_add(entry.reserved_bytes())
        });
        if entries.values.is_empty() || reclaimable.is_none_or(|bytes| bytes < missing) {
            return false;
        }
        entries.values.remove(0);
        true
    }

    pub(super) fn keep(&self, entry: Entry) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (pattern, provider) = entry.key.parts();
        if entry.generation != entries.generation
            || entries.memory.is_none()
            || entries
                .values
                .iter()
                .any(|old| old.matches(pattern, entry.flags, entry.collation, provider))
        {
            return;
        }
        if entries.values.len() == CAPACITY {
            entries.values.remove(0);
        }
        // prepare admitted a full-capacity buffer before compilation; returning an invocation never allocates, including during unwinding or cancellation.
        entries.values.push(entry);
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<RegexCache>>> = const { RefCell::new(None) };
}

/// Capture the current session cache for a worker. Outside a session, no cache survives the call and the ordinary resource contract is unchanged.
pub fn current_regex_cache() -> Option<Arc<RegexCache>> {
    CURRENT.with_borrow(Clone::clone)
}

/// Enter a session's cache on this thread, restoring its caller on every exit.
pub struct RegexCacheScope {
    previous: Option<Arc<RegexCache>>,
    thread: PhantomData<Rc<()>>,
}

impl RegexCacheScope {
    pub fn enter(cache: Option<Arc<RegexCache>>) -> Self {
        Self {
            previous: CURRENT.replace(cache),
            thread: PhantomData,
        }
    }
}

impl Drop for RegexCacheScope {
    fn drop(&mut self) {
        CURRENT.set(self.previous.take());
    }
}

#[cfg(test)]
pub(super) mod tests;
