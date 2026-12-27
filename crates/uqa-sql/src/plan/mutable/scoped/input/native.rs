//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored names schedule the shared scoped traversal while detached children keep their original retirement owner.

use super::super::{command, query, source};
use super::{
    Future, Input, MutableCommandPlan, MutableQueryPlan, MutableSourcePlan, ProductionControl,
    Result, Scope,
};
use crate::{
    binding::view_dependencies::owned::fields,
    catalog::work::Work as CatalogWork,
    construction::{self, Caller, Read, Work},
    plan::{
        retirement::construction::{Context, Prefix, Storage},
        MutableExecutablePlan, SourcePlan,
    },
};
use uqa_core::{
    image_io::AsyncImageInput,
    memory::{OwnedProductionControl, Produced},
};

use fields::StoredRelationResolver as Resolver;

mod visitor;
pub(super) use visitor::on_caller;
use visitor::{Hooks, Visit};

struct State<'a> {
    work: Work<'a>,
    retirement: Option<Context>,
    temporary: bool,
}

#[derive(Clone, Copy)]
enum Operations<'a> {
    Stored(&'a Resolver<'a>),
    Visitor(&'a Caller<Visit>),
}

struct Native<'a> {
    state: State<'a>,
    hooks: Operations<'a>,
}

pub(super) enum Task {
    Query(Storage<MutableQueryPlan>),
    Command(Storage<MutableCommandPlan>),
    Source(Storage<MutableSourcePlan>),
}

fn run<'a>(
    mut task: Task,
    scope: Scope,
    owner: OwnedProductionControl,
    work: Work<'a>,
    hooks: Operations<'a>,
) -> Result<Read<'a, Result<(Task, bool)>>> {
    let admission = owner.clone();
    Ok(Read::new(admission.control(), async move {
        let retirement = match &task {
            Task::Query(value) => value.context(),
            Task::Command(value) => value.context(),
            Task::Source(value) => value.context(),
        }
        .cloned();
        let mut input = Native {
            state: State {
                work,
                retirement,
                temporary: false,
            },
            hooks,
        };
        let control = owner.control();
        match &mut task {
            Task::Query(value) => query(value, scope, &control, &mut input).await?,
            Task::Command(value) => command(value, scope, &control, &mut input).await?,
            Task::Source(value) => source(value, scope, &control, &mut input).await?,
        }
        control.check()?;
        Ok((task, input.state.temporary))
    })?)
}

impl<'a> Native<'a> {
    fn child(
        &mut self,
        task: Task,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<Read<'a, Result<(Task, bool)>>> {
        let owner = control.capture();
        let mut work = self.state.work.clone();
        let hooks = self.hooks;
        Ok(Read::new(*control, async move {
            let output = work
                .submit(move |work| async move { run(task, scope, owner, work, hooks)?.await })?;
            construction::receive(output).await
        })?)
    }
}

impl<'a> Input for Native<'a> {
    type Work = Work<'a>;
    fn retirement(&self) -> Option<&Context> {
        self.state.retirement.as_ref()
    }
    fn work(&mut self) -> &mut Self::Work {
        &mut self.state.work
    }
    fn query(
        &mut self,
        value: MutableQueryPlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableQueryPlan>> + Send> {
        let task = Task::Query(Storage::new(value, self.state.retirement.as_ref()));
        let child = self.child(task, scope, control)?;
        Ok(async move {
            let (Task::Query(value), temporary) = child.await? else {
                unreachable!("query binding")
            };
            self.state.temporary |= temporary;
            Ok(value.take())
        })
    }
    fn command(
        &mut self,
        value: MutableCommandPlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableCommandPlan>> + Send> {
        let task = Task::Command(Storage::new(value, self.state.retirement.as_ref()));
        let child = self.child(task, scope, control)?;
        Ok(async move {
            let (Task::Command(value), temporary) = child.await? else {
                unreachable!("command binding")
            };
            self.state.temporary |= temporary;
            Ok(value.take())
        })
    }
    fn source(
        &mut self,
        value: MutableSourcePlan,
        scope: Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableSourcePlan>> + Send> {
        let task = Task::Source(Storage::new(value, self.state.retirement.as_ref()));
        let child = self.child(task, scope, control)?;
        Ok(async move {
            let (Task::Source(value), temporary) = child.await? else {
                unreachable!("source binding")
            };
            self.state.temporary |= temporary;
            Ok(value.take())
        })
    }
    fn source_enter(
        &mut self,
        value: &mut MutableSourcePlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<bool>> + Send> {
        Ok(async move {
            match self.hooks {
                Operations::Stored(resolve) => {
                    resolve.source(&mut self.state, value, scope, control).await
                }
                Operations::Visitor(visitor) => {
                    visitor.source(&mut self.state, value, scope, control).await
                }
            }
        })
    }
    fn command_enter(
        &mut self,
        value: &mut MutableCommandPlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<bool>> + Send> {
        Ok(async move {
            match self.hooks {
                Operations::Stored(resolve) => {
                    resolve
                        .command(&mut self.state, value, scope, control)
                        .await
                }
                Operations::Visitor(visitor) => {
                    visitor
                        .command(&mut self.state, value, scope, control)
                        .await
                }
            }
        })
    }
    fn query_complete(
        &mut self,
        value: &mut MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<()>> + Send> {
        Ok(async move {
            match self.hooks {
                Operations::Stored(resolve) => {
                    resolve.complete(&mut self.state, value, control).await
                }
                Operations::Visitor(visitor) => {
                    visitor.complete(&mut self.state, value, control).await
                }
            }
        })
    }
    async fn visible(
        &mut self,
        scope: &Scope,
        name: Produced<String>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        match self.hooks {
            Operations::Stored(resolve) => {
                resolve.visible(&mut self.state, scope, name, control).await
            }
            Operations::Visitor(visitor) => {
                visitor.visible(&mut self.state, scope, name, control).await
            }
        }
    }
}

mod stored;

impl Prefix<MutableExecutablePlan> {
    pub(in crate::plan) async fn bind_relation_names_from_input(
        self,
        resolve: &Resolver<'_>,
        control: &ProductionControl<'_>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<(Self, bool)> {
        control.check()?;
        input.checkpoint().await?;
        let mut driver = construction::Driver::new(*control)?;
        let context = self.context().clone();
        let task = match self.take() {
            MutableExecutablePlan::Query(value) => {
                Task::Query(Storage::Retained(context.retain(value)))
            }
            MutableExecutablePlan::Command(value) => {
                Task::Command(Storage::Retained(context.retain(value)))
            }
        };
        let owner = control.capture();
        let output = driver.work().submit(move |work| async move {
            run(
                task,
                Scope::root(),
                owner,
                work,
                Operations::Stored(resolve),
            )?
            .await
        })?;
        while driver.advance().await? {
            input.checkpoint().await?;
        }
        control.check()?;
        let (task, temporary) = construction::receive(output).await?;
        let plan = match task {
            Task::Query(value) => value.map(MutableExecutablePlan::Query),
            Task::Command(value) => value.map(MutableExecutablePlan::Command),
            Task::Source(_) => unreachable!("executable binding root"),
        };
        let Storage::Retained(plan) = plan else {
            unreachable!("stored binding retains the original plan owner")
        };
        Ok((plan, temporary))
    }
}
