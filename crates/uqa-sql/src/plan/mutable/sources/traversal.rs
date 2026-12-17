//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow source fields and their reservations together. Pending siblings
//! and predicates stay in the owning plan even when a visitor yields or fails.

use super::{
    child_memory, predicate_memory, query_memory, RewriteMemory, SQLError, ScalarExpr, SourcePlan,
};
use crate::{
    construction::Stack,
    plan::{scalar::ScalarMemory, QueryPlan},
};
use uqa_core::memory::ProductionControl;

type Memory<'a> = Option<&'a mut RewriteMemory>;

pub(in crate::plan::mutable) enum Field<'a> {
    Join,
    Query(&'a mut QueryPlan, Option<&'a mut Option<RewriteMemory>>),
    Predicate(&'a mut ScalarExpr, Option<&'a mut Option<ScalarMemory>>),
    Scalars(&'a mut SourcePlan, Memory<'a>),
}

enum Pending<'a> {
    Source(&'a mut SourcePlan, Memory<'a>),
    Predicate(&'a mut ScalarExpr, Option<&'a mut Option<ScalarMemory>>),
}

pub(in crate::plan::mutable) struct Sources<'a>(Stack<Pending<'a>, 1>);
impl<'a> Sources<'a> {
    pub(in crate::plan::mutable) fn new(
        source: &'a mut SourcePlan,
        memory: Memory<'a>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut pending = Stack::new(*control);
        pending.push(Pending::Source(source, memory))?;
        Ok(Self(pending))
    }

    /// One step per checkpoint, including joins without a predicate.
    pub(in crate::plan::mutable) fn next(&mut self) -> Result<Option<Field<'a>>, SQLError> {
        let Some(next) = self.0.pop() else {
            return Ok(None);
        };
        Ok(Some(match next {
            Pending::Predicate(predicate, memory) => Field::Predicate(predicate, memory),
            Pending::Source(
                SourcePlan::Join {
                    left, right, on, ..
                },
                memory,
            ) => {
                let (l, r, predicate) = memory.map_or((None, None, None), |memory| {
                    let [l, r, predicate] = memory.fields_mut(["left", "right", "on"]);
                    (
                        child_memory(l).as_mut(),
                        child_memory(r).as_mut(),
                        Some(predicate),
                    )
                });
                if let Some(on) = on {
                    self.0
                        .push(Pending::Predicate(on, predicate.map(predicate_memory)))?;
                }
                self.0.push(Pending::Source(right, r))?;
                self.0.push(Pending::Source(left, l))?;
                Field::Join
            }
            Pending::Source(SourcePlan::Subquery { body, .. }, memory) => {
                Field::Query(body, memory.map(|memory| query_memory(memory, "body")))
            }
            Pending::Source(source, memory) => Field::Scalars(source, memory),
        }))
    }
}
