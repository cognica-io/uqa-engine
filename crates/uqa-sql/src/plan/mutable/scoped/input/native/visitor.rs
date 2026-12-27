//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored resolvers run inside the constructor. Other visitors receive the detached node and its lexical scope on the caller's thread.

use super::super::{
    take, Immediate, Input, MutableCommandPlan, MutableQueryPlan, MutableSourcePlan,
};
use super::{
    construction, run, Future, Operations, Produced, ProductionControl, Result, Scope, State,
    Storage, Task,
};
use crate::{catalog::work::inline, construction::Caller};

pub(super) trait Hooks: Copy + Send + Sync {
    fn source(
        self,
        input: &mut State<'_>,
        value: &mut MutableSourcePlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn command(
        self,
        input: &mut State<'_>,
        value: &mut MutableCommandPlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
    fn complete(
        self,
        input: &mut State<'_>,
        value: &mut MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> impl Future<Output = Result<()>> + Send;
    fn visible(
        self,
        input: &mut State<'_>,
        scope: &Scope,
        name: Produced<String>,
        control: &ProductionControl<'_>,
    ) -> impl Future<Output = Result<bool>> + Send;
}

pub(super) enum Visit {
    Source(Storage<MutableSourcePlan>, Scope, bool),
    Command(Storage<MutableCommandPlan>, Scope, bool),
    Complete(Storage<MutableQueryPlan>),
    Inherited(Produced<String>, bool),
}

impl Visit {
    fn apply(
        &mut self,
        visitor: &mut Immediate<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        match self {
            Self::Source(source, scope, descend) => {
                *descend = inline(visitor.source_enter(source, scope, control)?)?;
            }
            Self::Command(command, scope, descend) => {
                *descend = inline(visitor.command_enter(command, scope, control)?)?;
            }
            Self::Complete(query) => inline(visitor.query_complete(query, control)?)?,
            Self::Inherited(name, visible) => *visible = (visitor.outer)(name),
        }
        Ok(())
    }
}

impl Hooks for &Caller<Visit> {
    async fn source(
        self,
        input: &mut State<'_>,
        value: &mut MutableSourcePlan,
        scope: &Scope,
        _control: &ProductionControl<'_>,
    ) -> Result<bool> {
        let event = Visit::Source(
            Storage::new(take(value), input.retirement.as_ref()),
            scope.clone(),
            false,
        );
        let Visit::Source(node, _, descend) = self.request(event, &mut input.work).await else {
            unreachable!("source visitor")
        };
        *value = node.take();
        Ok(descend)
    }
    async fn command(
        self,
        input: &mut State<'_>,
        value: &mut MutableCommandPlan,
        scope: &Scope,
        _control: &ProductionControl<'_>,
    ) -> Result<bool> {
        let event = Visit::Command(
            Storage::new(take(value), input.retirement.as_ref()),
            scope.clone(),
            false,
        );
        let Visit::Command(node, _, descend) = self.request(event, &mut input.work).await else {
            unreachable!("command visitor")
        };
        *value = node.take();
        Ok(descend)
    }
    async fn complete(
        self,
        input: &mut State<'_>,
        value: &mut MutableQueryPlan,
        _control: &ProductionControl<'_>,
    ) -> Result<()> {
        let event = Visit::Complete(Storage::new(take(value), input.retirement.as_ref()));
        let Visit::Complete(node) = self.request(event, &mut input.work).await else {
            unreachable!("completed query visitor")
        };
        *value = node.take();
        Ok(())
    }
    async fn visible(
        self,
        input: &mut State<'_>,
        scope: &Scope,
        name: Produced<String>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        if scope.contains(&name, control, &mut input.work).await? {
            return Ok(true);
        }
        if !scope.external {
            return Ok(false);
        }
        let Visit::Inherited(_, visible) = self
            .request(Visit::Inherited(name, false), &mut input.work)
            .await
        else {
            unreachable!("inherited relation visibility")
        };
        Ok(visible)
    }
}

pub(in super::super) fn on_caller(
    visitor: &mut Immediate<'_>,
    scope: Scope,
    control: &ProductionControl<'_>,
    task: Task,
) -> Result<Task> {
    let pending = Caller::default();
    let hooks = Operations::Visitor(&pending);
    let owner = control.capture();
    let mut driver = construction::Driver::new(*control)?;
    let output = driver
        .work()
        .submit(move |work| async move { run(task, scope, owner, work, hooks)?.await })?;
    inline(async {
        while driver.advance().await? {
            pending.service(|event| event.apply(visitor, control))?;
        }
        control.check()?;
        Ok(construction::receive(output).await?.0)
    })
}
