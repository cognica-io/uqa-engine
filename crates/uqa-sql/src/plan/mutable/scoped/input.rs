//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Inline visitors and scheduled binding share the same scoped child traversal.

use super::{
    MutableCommandPlan, MutableQueryPlan, MutableSourcePlan, OwnedScopedPlanVisitor,
    ProductionControl, SQLError, Scope,
};
use crate::plan::retirement::construction::{Context, Storage};
use crate::{catalog::work::Work, plan::mutable::edits::Editable};
use std::future::{ready, Future};
use uqa_core::memory::Produced;

type Result<T> = std::result::Result<T, SQLError>;

pub(super) trait Input {
    type Work: Work + Send;
    fn retirement(&self) -> Option<&Context>;
    fn work(&mut self) -> &mut Self::Work;
    fn query(
        &mut self,
        value: MutableQueryPlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableQueryPlan>> + Send>;
    fn command(
        &mut self,
        value: MutableCommandPlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableCommandPlan>> + Send>;
    fn source(
        &mut self,
        value: MutableSourcePlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableSourcePlan>> + Send>;
    fn source_enter(
        &mut self,
        value: &mut MutableSourcePlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<bool>> + Send>;
    fn command_enter(
        &mut self,
        value: &mut MutableCommandPlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<bool>> + Send>;
    fn query_complete(
        &mut self,
        value: &mut MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<()>> + Send>;
    fn visible(
        &mut self,
        scope: &Scope,
        name: Produced<String>,
        control: &ProductionControl<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
}

pub(super) struct Immediate<'a> {
    outer: &'a dyn Fn(&str) -> bool,
    visitor: &'a mut dyn OwnedScopedPlanVisitor,
    children: ChildStorage,
    work: (),
}
/// The caller supplies storage for a detached child. Its own descendants are
/// admitted independently, so visiting a leaf requires no retained constructor.
#[derive(Clone, Copy)]
enum ChildStorage {
    Inline,
    Retained,
}

impl<'a> Immediate<'a> {
    pub(super) fn new(
        outer: &'a dyn Fn(&str) -> bool,
        visitor: &'a mut dyn OwnedScopedPlanVisitor,
    ) -> Self {
        Self {
            outer,
            visitor,
            children: ChildStorage::Inline,
            work: (),
        }
    }

    fn child(
        &mut self,
        mut task: native::Task,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<native::Task> {
        use crate::catalog::work::inline_with;
        if matches!(self.children, ChildStorage::Retained) {
            return native::on_caller(self, scope, control, task);
        }
        let mut child = Immediate {
            outer: self.outer,
            visitor: &mut *self.visitor,
            children: ChildStorage::Retained,
            work: (),
        };
        match &mut task {
            native::Task::Query(value) => {
                inline_with(|| super::query(value, scope, control, &mut child))?;
            }
            native::Task::Command(value) => {
                inline_with(|| super::command(value, scope, control, &mut child))?;
            }
            native::Task::Source(value) => {
                inline_with(|| super::source(value, scope, control, &mut child))?;
            }
        }
        Ok(task)
    }
}

fn take<T: Editable>(value: &mut T) -> T {
    std::mem::replace(value, T::from_parts(T::empty(), None))
}

impl Input for Immediate<'_> {
    type Work = ();
    fn retirement(&self) -> Option<&Context> {
        None
    }
    fn work(&mut self) -> &mut Self::Work {
        &mut self.work
    }
    fn query(
        &mut self,
        value: MutableQueryPlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableQueryPlan>> + Send> {
        let node = self.child(
            native::Task::Query(Storage::Ordinary(value)),
            scope,
            control,
        )?;
        let native::Task::Query(value) = node else {
            unreachable!("query visit")
        };
        Ok(ready(Ok(value.take())))
    }
    fn command(
        &mut self,
        value: MutableCommandPlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableCommandPlan>> + Send> {
        let node = self.child(
            native::Task::Command(Storage::Ordinary(value)),
            scope,
            control,
        )?;
        let native::Task::Command(value) = node else {
            unreachable!("command visit")
        };
        Ok(ready(Ok(value.take())))
    }
    fn source(
        &mut self,
        value: MutableSourcePlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableSourcePlan>> + Send> {
        let node = self.child(
            native::Task::Source(Storage::Ordinary(value)),
            scope,
            control,
        )?;
        let native::Task::Source(value) = node else {
            unreachable!("source visit")
        };
        Ok(ready(Ok(value.take())))
    }
    fn source_enter(
        &mut self,
        value: &mut MutableSourcePlan,
        scope: &Scope,
        _control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<bool>> + Send> {
        let (replacement, descend) = self.visitor.source(take(value), &|name| {
            scope.visible(name) || (scope.external && (self.outer)(name))
        })?;
        *value = replacement;
        Ok(ready(Ok(descend)))
    }
    fn command_enter(
        &mut self,
        value: &mut MutableCommandPlan,
        scope: &Scope,
        _control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<bool>> + Send> {
        let (replacement, descend) = self.visitor.command(take(value), &|name| {
            scope.visible(name) || (scope.external && (self.outer)(name))
        })?;
        *value = replacement;
        Ok(ready(Ok(descend)))
    }
    fn query_complete(
        &mut self,
        value: &mut MutableQueryPlan,
        _control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<()>> + Send> {
        *value = self.visitor.query_complete(take(value))?;
        Ok(ready(Ok(())))
    }
    fn visible(
        &mut self,
        scope: &Scope,
        name: Produced<String>,
        _control: &ProductionControl<'_>,
    ) -> impl Future<Output = Result<bool>> + Send {
        ready(Ok(
            scope.visible(&name) || (scope.external && (self.outer)(&name))
        ))
    }
}

mod native;
