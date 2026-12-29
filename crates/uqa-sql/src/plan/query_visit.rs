//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Mutable query traversal without moving the analyzed syntax nodes.

use super::{CommandPlan, QueryPlan, UnifiedPlan};

pub(super) enum PlanMut<'a> {
    Executable(&'a mut UnifiedPlan),
    Query(&'a mut QueryPlan),
    Command(&'a mut CommandPlan),
}

impl UnifiedPlan {
    pub fn visit_queries_mut(&mut self, visit: &mut dyn FnMut(&mut QueryPlan)) {
        self.try_visit_queries_mut(&mut |query| {
            visit(query);
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {});
    }

    /// Visit command-owned query roots without descending into their query children.
    pub fn visit_query_roots_mut(&mut self, visit: &mut dyn FnMut(&mut QueryPlan)) {
        self.visit_queries_while_mut(&mut |query| {
            visit(query);
            Ok::<_, std::convert::Infallible>(false)
        })
        .unwrap_or_else(|never| match never {});
    }

    /// Visit query owners in pre-order, stopping immediately on the first error.
    pub fn try_visit_queries_mut<E>(
        &mut self,
        visit: &mut dyn FnMut(&mut QueryPlan) -> Result<(), E>,
    ) -> Result<(), E> {
        self.visit_queries_while_mut(&mut |query| visit(query).map(|()| true))
    }

    fn visit_queries_while_mut<E>(
        &mut self,
        visit: &mut dyn FnMut(&mut QueryPlan) -> Result<bool, E>,
    ) -> Result<(), E> {
        PlanMut::Executable(self).queries(visit)
    }
}

impl QueryPlan {
    pub fn visit_queries_mut(&mut self, visit: &mut dyn FnMut(&mut Self)) {
        self.try_visit_queries_mut(&mut |query| {
            visit(query);
            Ok::<_, std::convert::Infallible>(())
        })
        .unwrap_or_else(|never| match never {});
    }

    /// Visit this query and its children in ownership order, stopping immediately on error.
    pub fn try_visit_queries_mut<E>(
        &mut self,
        visit: &mut dyn FnMut(&mut Self) -> Result<(), E>,
    ) -> Result<(), E> {
        self.visit_queries_while_mut(&mut |query| visit(query).map(|()| true))
    }

    fn visit_queries_while_mut<E>(
        &mut self,
        visit: &mut dyn FnMut(&mut Self) -> Result<bool, E>,
    ) -> Result<(), E> {
        PlanMut::Query(self).queries(visit)
    }
}

impl CommandPlan {
    pub fn visit_query_roots_mut(&mut self, visit: &mut dyn FnMut(&mut QueryPlan)) {
        PlanMut::Command(self)
            .queries(&mut |query| {
                visit(query);
                Ok::<_, std::convert::Infallible>(false)
            })
            .unwrap_or_else(|never| match never {});
    }
}
