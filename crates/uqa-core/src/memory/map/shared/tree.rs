//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admit the complete AVL insertion before mutation; reuse private nodes and rotations.

use std::{cmp::Ordering, sync::Arc};

use super::{Budgeted, Entry, Link, MemoryBudget, MemoryError, Node, SharedNode, MAX_HEIGHT};
use crate::memory::MemoryReservation;

mod removal;
pub(super) use removal::remove;

pub(super) struct PreparedInsert<K, V> {
    key: K,
    path: [Ordering; MAX_HEIGHT],
    depth: usize,
    private_replacement: bool,
    allowance: MemoryReservation,
    value: std::marker::PhantomData<V>,
}

pub(super) fn prepare<K: Ord, V>(
    root: &Link<K, V>,
    key: K,
    memory: &MemoryBudget,
) -> Result<PreparedInsert<K, V>, MemoryError> {
    let mut selected = InsertSelection::new::<K, V>();
    let mut link = root;
    while let Some(node) = link {
        let direction = key.cmp(&node.entry.0);
        selected.observe(node, direction)?;
        link = match direction {
            Ordering::Less => &node.left,
            Ordering::Greater => &node.right,
            Ordering::Equal => break,
        };
    }
    selected.finish(link, key, memory)
}

/// Ordinary and suspended comparisons feed the same structural admission model. Selection owns no tree references or key copies.
pub(super) struct InsertSelection {
    path: [Ordering; MAX_HEIGHT],
    depth: usize,
    required: usize,
    shared: bool,
}

impl InsertSelection {
    pub(super) fn new<K, V>() -> Self {
        Self {
            path: [Ordering::Equal; MAX_HEIGHT],
            depth: 0,
            required: size_of::<Budgeted<(K, V)>>(),
            shared: false,
        }
    }

    pub(super) fn observe<K, V>(
        &mut self,
        node: &SharedNode<K, V>,
        direction: Ordering,
    ) -> Result<(), MemoryError> {
        // Copying a shared ancestor also shares each remaining node on this path.
        self.shared |= Arc::strong_count(node) != 1 || Arc::weak_count(node) != 0;
        if self.shared {
            self.required = self
                .required
                .checked_add(size_of::<Budgeted<Node<K, V>>>())
                .ok_or(MemoryError::SizeOverflow)?;
        }
        self.path[self.depth] = direction;
        self.depth += 1;
        Ok(())
    }

    pub(super) fn finish<K, V>(
        mut self,
        link: &Link<K, V>,
        key: K,
        memory: &MemoryBudget,
    ) -> Result<PreparedInsert<K, V>, MemoryError> {
        let private_replacement = link.is_some()
            && !self.shared
            && link.as_ref().is_some_and(|node| {
                Arc::strong_count(&node.entry) == 1 && Arc::weak_count(&node.entry) == 0
            });
        if link.is_none() {
            self.required = self
                .required
                .checked_add(size_of::<Budgeted<Node<K, V>>>())
                .ok_or(MemoryError::SizeOverflow)?;
        } else if private_replacement {
            self.required = 0;
        }
        Ok(PreparedInsert {
            key,
            path: self.path,
            depth: self.depth,
            private_replacement,
            allowance: memory.reserve(self.required)?,
            value: std::marker::PhantomData,
        })
    }
}

impl<K, V> PreparedInsert<K, V> {
    /// The enclosing map retains exclusive access between preparation and publication.
    pub(super) fn publish(self, root: &mut Link<K, V>, value: V) -> bool {
        let Self {
            key,
            path,
            depth,
            private_replacement,
            mut allowance,
            value: _,
        } = self;
        if private_replacement {
            let mut link = &mut *root;
            for direction in &path[..depth] {
                let node = private(link.as_mut().expect("admitted replacement path"));
                match direction {
                    Ordering::Less => link = &mut node.left,
                    Ordering::Greater => link = &mut node.right,
                    Ordering::Equal => {
                        let entry =
                            Arc::get_mut(&mut node.entry).expect("private replacement entry");
                        let previous = std::mem::replace(&mut entry.value, (key, value));
                        drop(previous);
                        return false;
                    }
                }
            }
            unreachable!("replacement path ends at an equal key");
        }
        let entry = Arc::new(Budgeted::new(
            (key, value),
            allowance.split(size_of::<Budgeted<(K, V)>>()),
        ));
        // Comparisons and admission are complete; publication never calls Ord or reserves memory.
        let (inserted, replaced) =
            insert_prepared(root.take(), entry, &path[..depth], &mut allowance);
        let added = replaced.is_none();
        *root = Some(inserted);
        drop(replaced);
        added
    }
}

fn insert_prepared<K, V>(
    link: Link<K, V>,
    entry: Entry<K, V>,
    path: &[Ordering],
    allowance: &mut MemoryReservation,
) -> (SharedNode<K, V>, Option<Entry<K, V>>) {
    let Some(node) = link else {
        return (make_node(entry, None, None, allowance), None);
    };
    let mut node = unique(node, allowance);
    let (direction, remaining) = path.split_first().expect("admitted insertion path");
    let replaced = match direction {
        Ordering::Less => {
            let (left, replaced) =
                insert_prepared(private(&mut node).left.take(), entry, remaining, allowance);
            private(&mut node).left = Some(left);
            replaced
        }
        Ordering::Greater => {
            let (right, replaced) =
                insert_prepared(private(&mut node).right.take(), entry, remaining, allowance);
            private(&mut node).right = Some(right);
            replaced
        }
        Ordering::Equal => {
            let replaced = std::mem::replace(&mut private(&mut node).entry, entry);
            return (node, Some(replaced));
        }
    };
    (balance(node), replaced)
}

fn height<K, V>(link: &Link<K, V>) -> u8 {
    link.as_ref().map_or(0, |node| node.height)
}

fn make_node<K, V>(
    entry: Entry<K, V>,
    left: Link<K, V>,
    right: Link<K, V>,
    allowance: &mut MemoryReservation,
) -> SharedNode<K, V> {
    let height = 1 + height(&left).max(height(&right));
    Arc::new(Budgeted::new(
        Node {
            entry,
            left,
            right,
            height,
        },
        allowance.split(size_of::<Budgeted<Node<K, V>>>()),
    ))
}

fn unique<K, V>(mut node: SharedNode<K, V>, allowance: &mut MemoryReservation) -> SharedNode<K, V> {
    if Arc::get_mut(&mut node).is_some() {
        node
    } else {
        make_node(
            node.entry.clone(),
            node.left.clone(),
            node.right.clone(),
            allowance,
        )
    }
}

fn private<K, V>(node: &mut SharedNode<K, V>) -> &mut Node<K, V> {
    &mut Arc::get_mut(node).expect("private insertion path").value
}

fn update_height<K, V>(node: &mut SharedNode<K, V>) {
    let node = private(node);
    node.height = 1 + height(&node.left).max(height(&node.right));
}

#[inline(never)]
fn balance<K, V>(mut node: SharedNode<K, V>) -> SharedNode<K, V> {
    update_height(&mut node);
    // Insertion rotations use only pivots on the already private search path.
    if height(&node.left) > height(&node.right) + 1 {
        let child = node.left.as_ref().expect("left-heavy tree");
        if height(&child.left) < height(&child.right) {
            let child = private(&mut node).left.take().expect("left-heavy tree");
            private(&mut node).left = Some(rotate(child, true));
        }
        return rotate(node, false);
    }
    if height(&node.right) > height(&node.left) + 1 {
        let child = node.right.as_ref().expect("right-heavy tree");
        if height(&child.right) < height(&child.left) {
            let child = private(&mut node).right.take().expect("right-heavy tree");
            private(&mut node).right = Some(rotate(child, false));
        }
        return rotate(node, true);
    }
    node
}

#[inline(never)]
fn rotate<K, V>(mut node: SharedNode<K, V>, left: bool) -> SharedNode<K, V> {
    let mut pivot = if left {
        private(&mut node).right.take().expect("left rotation")
    } else {
        private(&mut node).left.take().expect("right rotation")
    };
    if left {
        private(&mut node).right = private(&mut pivot).left.take();
        update_height(&mut node);
        private(&mut pivot).left = Some(node);
    } else {
        private(&mut node).left = private(&mut pivot).right.take();
        update_height(&mut node);
        private(&mut pivot).right = Some(node);
    }
    update_height(&mut pivot);
    pivot
}
