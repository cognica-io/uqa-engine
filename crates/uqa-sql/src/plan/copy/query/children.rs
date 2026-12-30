//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Each query copies its own fields once. A child keeps the constructor for
//! its original slot until its complete value and ownership record can return.

use super::{Copying, QueryPlan, Result};
use crate::{
    construction::Stack,
    plan::{
        copy::stored_plan::Original,
        mutable::memory::{RewriteField, RewriteMemory},
        retirement::empty_query,
        QueryChildSlot, RelationalPlan,
    },
};
use std::{cell::RefCell, vec::IntoIter};
use uqa_core::memory::{MemoryError, MemoryReservation, ProductionVec};

pub(super) trait Children<'q, 'c> {
    fn query(
        &self,
        copying: &mut Copying<'c>,
        slot: QueryChildSlot,
        query: &'q QueryPlan,
    ) -> Result<QueryPlan>;

    fn arena(&self, copying: &mut Copying<'c>, queries: &'q [QueryPlan]) -> Result<Vec<QueryPlan>> {
        copying.map(queries.iter().enumerate(), |copying, (index, query)| {
            self.query(copying, QueryChildSlot::Subquery(index), query)
        })
    }
}

pub(super) struct Direct;

impl<'q, 'c> Children<'q, 'c> for Direct {
    fn query(
        &self,
        copying: &mut Copying<'c>,
        _: QueryChildSlot,
        query: &'q QueryPlan,
    ) -> Result<QueryPlan> {
        copying.query(query)
    }
}

struct Child<'q, 'c> {
    slot: QueryChildSlot,
    input: &'q QueryPlan,
    copying: Copying<'c>,
}

struct Pending<'q, 'c>(RefCell<ProductionVec<'c, Child<'q, 'c>>>);

impl<'q, 'c> Children<'q, 'c> for Pending<'q, 'c> {
    fn query(
        &self,
        copying: &mut Copying<'c>,
        slot: QueryChildSlot,
        input: &'q QueryPlan,
    ) -> Result<QueryPlan> {
        let child = Child {
            slot,
            input,
            copying: copying.query_destination()?,
        };
        if let Some(fields) = &mut copying.fields {
            fields.push(RewriteField {
                name: "query",
                memory: None,
            })?;
        }
        self.0.borrow_mut().push_produced(
            copying
                .control
                .finish(child, copying.control.empty_reservation())?,
        )?;
        Ok(empty_query())
    }
}

enum Ownership<'c> {
    Rewrite(RewriteMemory),
    Flat(Copying<'c>),
}

impl Copying<'_> {
    fn query_destination(&mut self) -> Result<Self> {
        if let Some(child) = self.enter_rewrite_field()? {
            return Ok(child);
        }
        let mut child = Self::capture(self.control, self.purpose);
        child.parameters = self.parameters;
        child.plan_retirement.clone_from(&self.plan_retirement);
        Ok(child)
    }

    fn absorb_query(&mut self, child: Self) -> Result<()> {
        self.retained_children = self
            .retained_children
            .checked_add(child.retained_children)
            .ok_or(MemoryError::SizeOverflow)?;
        self.has_merge_targets |= child.has_merge_targets;
        self.absorb(child.memory);
        Ok(())
    }
}

struct Frame<'q, 'c> {
    value: Original<QueryPlan>,
    ownership: Ownership<'c>,
    children: IntoIter<Child<'q, 'c>>,
    _buffer: Option<MemoryReservation>,
}

impl<'q, 'c> Frame<'q, 'c> {
    fn new(mut copying: Copying<'c>, input: &'q QueryPlan) -> Result<Self> {
        let children = Pending(RefCell::new(ProductionVec::new(copying.control)));
        let value = copying.query_fields_from(input, &input.ctes, &children, |copying| {
            copying.relational_from(&input.root, &children)
        })?;
        let value = Original::new(value, copying.plan_retirement.as_ref());
        let (children, buffer) = children.0.into_inner().finish()?.into_parts();
        Ok(Self {
            value,
            ownership: if copying.fields.is_some() {
                Ownership::Rewrite(copying.into_rewrite_memory())
            } else {
                Ownership::Flat(copying)
            },
            children: children.into_iter(),
            _buffer: buffer,
        })
    }

    fn install(&mut self, slot: QueryChildSlot, child: Self) -> Result<()> {
        match (&mut self.ownership, child.ownership) {
            (Ownership::Rewrite(parent), Ownership::Rewrite(memory)) => {
                *slot.memory_mut(parent) = Some(memory);
            }
            (Ownership::Flat(parent), Ownership::Flat(child)) => parent.absorb_query(child)?,
            _ => unreachable!("nested queries retain their parent constructor's ownership mode"),
        }
        *slot.query_mut(&mut self.value) = child.value.take();
        Ok(())
    }
}

pub(super) fn copy_query<'q, 'c>(
    copying: &mut Copying<'c>,
    input: &'q QueryPlan,
) -> Result<QueryPlan> {
    let leaf = match &input.root {
        RelationalPlan::QueryBlock(block) => block.subqueries.is_empty(),
        RelationalPlan::Values { subqueries, .. } => subqueries.is_empty(),
        RelationalPlan::SetOp { .. } => false,
    };
    if leaf && input.ctes.is_empty() {
        return copying.field("query", |copying| copying.query_fields(input));
    }
    let mut parents = Stack::<(Frame<'q, 'c>, QueryChildSlot)>::new(copying.control);
    let mut frame = Frame::new(copying.query_destination()?, input)?;
    loop {
        if let Some(child) = frame.children.next() {
            parents.push((frame, child.slot))?;
            frame = Frame::new(child.copying, child.input)?;
        } else if let Some((mut parent, slot)) = parents.pop() {
            parent.install(slot, frame)?;
            frame = parent;
        } else {
            match frame.ownership {
                Ownership::Rewrite(memory) => copying
                    .fields
                    .as_mut()
                    .expect("query rewrite destination")
                    .push(RewriteField {
                        name: "query",
                        memory: Some(memory),
                    })?,
                Ownership::Flat(child) => copying.absorb_query(child)?,
            }
            return Ok(frame.value.take());
        }
    }
}
