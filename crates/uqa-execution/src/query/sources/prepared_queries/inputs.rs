//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Named source inspection and preparation visit the same executable slots. Only siblings need a suspended scope.

use std::iter::Peekable;
use uqa_core::memory::{ProductionControl, ProductionMap, ProductionSmallVec};
use uqa_sql::SQLError;

pub(super) struct Inputs<'c, I: Iterator> {
    branches: std::iter::Flatten<std::option::IntoIter<[I::Item; 2]>>,
    slots: std::iter::Enumerate<I>,
    privilege_only: ProductionMap<'c, usize, ()>,
}

impl<'c, I: Iterator> Inputs<'c, I> {
    pub(super) fn new(
        branches: Option<[I::Item; 2]>,
        slots: I,
        privilege_only: ProductionMap<'c, usize, ()>,
    ) -> Self {
        Self {
            branches: branches.into_iter().flatten(),
            slots: slots.enumerate(),
            privilege_only,
        }
    }
}

impl<I: Iterator> Iterator for Inputs<'_, I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        self.branches.next().or_else(|| {
            self.slots
                .find_map(|(slot, query)| self.privilege_only.get(&slot).is_none().then_some(query))
        })
    }
}

pub(super) enum Step<I, S> {
    Stop,
    Complete,
    Descend(I, S),
}

pub(super) fn walk<Q, S, I: Iterator<Item = Q>>(
    root: Q,
    state: S,
    control: ProductionControl<'_>,
    mut enter: impl FnMut(Q, S) -> Result<Step<I, S>, SQLError>,
    fork: impl Fn(&S) -> Result<S, SQLError>,
) -> Result<bool, SQLError> {
    let mut pending = ProductionSmallVec::<[(Peekable<I>, S); 0]>::new(control);
    let mut current = (root, state);
    loop {
        control.check()?;
        let step = enter(current.0, current.1)?;
        control.check()?;
        let mut children = match step {
            Step::Stop => return Ok(true),
            Step::Complete => None,
            Step::Descend(inputs, scope) => Some((inputs.peekable(), scope)),
        };
        loop {
            let Some((mut inputs, scope)) = children.take().or_else(|| pending.pop()) else {
                return Ok(false);
            };
            let Some(query) = inputs.next() else {
                continue;
            };
            let child = if inputs.peek().is_some() {
                pending.reserve(1)?;
                let child = fork(&scope)?;
                pending.push((inputs, scope))?;
                child
            } else {
                scope
            };
            current = (query, child);
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{walk, Inputs, Step};
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl, ProductionMap},
        CancellationToken,
    };
    use uqa_sql::SQLError;

    #[test]
    fn inputs_visit_both_branches_before_the_live_scalar_slots() {
        let token = CancellationToken::new();
        let budget = MemoryBudget::new(1 << 16);
        let control = ProductionControl::new(&budget, &token, &token);
        let mut privilege_only = ProductionMap::new(control);
        privilege_only.insert_copy(1, ()).unwrap();
        let mut positions = [0; 5];
        let [left, right, tail @ ..] = &mut positions;
        let inputs = Inputs::new(Some([left, right]), tail.iter_mut(), privilege_only);
        for (position, slot) in inputs.enumerate() {
            *slot = position + 1;
        }
        assert_eq!(positions, [1, 2, 3, 0, 4]);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn input_order_preserves_the_parent_namespace_only_across_siblings() {
        let token = CancellationToken::new();
        let budget = MemoryBudget::new(1 << 16);
        let control = ProductionControl::new(&budget, &token, &token);
        let mut seen = Vec::new();
        let forks = std::cell::Cell::new(0);
        let stopped = walk(
            "root",
            None,
            control,
            |name, parent| {
                seen.push((name, parent));
                let children: &[&str] = match name {
                    "root" => &["left", "right"],
                    "left" => &["only"],
                    "right" => &["first", "last"],
                    "first" => return Ok(Step::Stop),
                    _ => return Ok(Step::Complete),
                };
                Ok(Step::Descend(children.iter().copied(), Some(name)))
            },
            |parent| {
                forks.set(forks.get() + 1);
                Ok(*parent)
            },
        )
        .unwrap();
        assert!(stopped);
        assert_eq!(
            seen,
            [
                ("root", None),
                ("left", Some("root")),
                ("only", Some("left")),
                ("right", Some("root")),
                ("first", Some("right")),
            ]
        );
        assert_eq!(forks.get(), 2);
        assert!(budget.peak() > 0);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn single_inputs_transfer_the_scope_without_allocating_a_sibling_list() {
        let token = CancellationToken::new();
        let budget = MemoryBudget::new(0);
        let control = ProductionControl::new(&budget, &token, &token);
        let mut seen = Vec::new();
        walk(
            0,
            (),
            control,
            |n, ()| {
                seen.push(n);
                Ok(Step::Descend((n < 3).then_some(n + 1).into_iter(), ()))
            },
            |()| unreachable!(),
        )
        .unwrap();
        assert_eq!(seen, [0, 1, 2, 3]);
        assert_eq!(budget.peak(), 0);
        let error = walk(
            0,
            (),
            control,
            |_, ()| Ok(Step::Descend([1, 2].into_iter(), ())),
            |()| unreachable!(),
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("53200"));
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn errors_and_either_cancellation_release_pending_inputs() {
        for failure in ["original", "invoking", "input"] {
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            let budget = MemoryBudget::new(1 << 16);
            let control = ProductionControl::new(&budget, &original, &invoking);
            let mut seen = Vec::new();
            let error = walk(
                0,
                (),
                control,
                |n, ()| {
                    seen.push(n);
                    if n == 0 {
                        return Ok(Step::Descend([1, 2].into_iter(), ()));
                    }
                    assert!(budget.used() > 0);
                    match failure {
                        "original" => original.cancel(),
                        "invoking" => invoking.cancel(),
                        _ => return Err(SQLError::Internal("input failed".into())),
                    }
                    Ok(Step::Complete)
                },
                |()| Ok(()),
            )
            .unwrap_err();
            if failure == "input" {
                assert!(matches!(error, SQLError::Internal(message) if message == "input failed"));
            } else {
                assert_eq!(error.sqlstate(), Some("57014"));
            }
            assert_eq!(seen, [0, 1]);
            assert_eq!(budget.used(), 0);
        }
    }
}
