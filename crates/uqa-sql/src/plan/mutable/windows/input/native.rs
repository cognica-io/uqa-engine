//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained plans schedule the existing normalization with independent child tasks.

use super::{
    command, query, query_fields, source, Context, Future, Input, MutableCommandPlan,
    MutableQueryPlan, MutableSourcePlan, OwnedScalarExpr, ProductionControl, Result, SourceScope,
    Windows,
};
use crate::{
    construction::{self, Read, Work},
    plan::retirement::construction::{Prefix, Storage},
};
use uqa_core::memory::OwnedProductionControl;

struct Native<'a> {
    work: Work<'a>,
    retirement: Option<Context>,
}

enum Task {
    Query(Storage<MutableQueryPlan>),
    Command(Storage<MutableCommandPlan>),
    Source(Storage<MutableSourcePlan>, SourceScope),
}

fn run(
    mut task: Task,
    owner: OwnedProductionControl,
    work: Work<'_>,
) -> Result<Read<'_, Result<Task>>> {
    let admission = owner.clone();
    Ok(Read::new(admission.control(), async move {
        let retirement = match &task {
            Task::Query(value) => value.context(),
            Task::Command(value) => value.context(),
            Task::Source(value, _) => value.context(),
        }
        .cloned();
        let mut input = Native { work, retirement };
        let control = owner.control();
        match &mut task {
            Task::Query(value) => query(value, &control, &mut input).await?,
            Task::Command(value) => command(value, &control, &mut input).await?,
            Task::Source(value, scope) => {
                source(value, scope.clone(), &control, &mut input).await?;
            }
        }
        control.check()?;
        Ok(task)
    })?)
}

impl<'a> Native<'a> {
    fn child(
        &mut self,
        task: Task,
        control: &ProductionControl<'_>,
    ) -> Result<Read<'a, Result<Task>>> {
        let owner = control.capture();
        let mut work = self.work.clone();
        Ok(Read::new(*control, async move {
            let output = work.submit(move |work| async move { run(task, owner, work)?.await })?;
            construction::receive(output).await
        })?)
    }
}

impl<'a> Input for Native<'a> {
    type Work = Work<'a>;
    fn work(&mut self) -> &mut Self::Work {
        &mut self.work
    }
    fn retirement(&self) -> Option<&Context> {
        self.retirement.as_ref()
    }
    fn scalar(
        &mut self,
        value: OwnedScalarExpr,
        resolved: Windows,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<OwnedScalarExpr>> + Send> {
        let owner = control.capture();
        let output = self.work.submit(move |mut work| async move {
            value
                .normalize_window_definitions_from(&resolved, &owner.control(), &mut work)
                .await
        })?;
        Ok(construction::receive(output))
    }
    fn query(
        &mut self,
        value: MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableQueryPlan>> + Send> {
        let task = Task::Query(Storage::new(value, self.retirement.as_ref()));
        let task = self.child(task, control)?;
        Ok(async move {
            let Task::Query(value) = task.await? else {
                unreachable!("query normalization")
            };
            Ok(value.take())
        })
    }
    fn command(
        &mut self,
        value: MutableCommandPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableCommandPlan>> + Send> {
        let task = Task::Command(Storage::new(value, self.retirement.as_ref()));
        let task = self.child(task, control)?;
        Ok(async move {
            let Task::Command(value) = task.await? else {
                unreachable!("command normalization")
            };
            Ok(value.take())
        })
    }
    fn source(
        &mut self,
        value: MutableSourcePlan,
        scope: SourceScope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableSourcePlan>> + Send> {
        let task = Task::Source(Storage::new(value, self.retirement.as_ref()), scope);
        let task = self.child(task, control)?;
        Ok(async move {
            let Task::Source(value, _) = task.await? else {
                unreachable!("source normalization")
            };
            Ok(value.take())
        })
    }
}

pub(super) async fn normalize<W: crate::catalog::work::Work + Send>(
    root: Storage<crate::plan::MutableExecutablePlan>,
    control: &ProductionControl<'_>,
    input: &mut W,
) -> Result<Storage<crate::plan::MutableExecutablePlan>> {
    use crate::plan::MutableExecutablePlan;
    control.check()?;
    input.checkpoint().await?;
    let context = root.context().cloned();
    let task = match root.take() {
        MutableExecutablePlan::Query(query) => Task::Query(Storage::new(query, context.as_ref())),
        MutableExecutablePlan::Command(command) => {
            Task::Command(Storage::new(command, context.as_ref()))
        }
    };
    let mut driver = construction::Driver::new(*control)?;
    let owner = control.capture();
    let result = driver
        .work()
        .submit(move |work| async move { run(task, owner, work)?.await })?;
    while driver.advance().await? {
        input.checkpoint().await?;
    }
    control.check()?;
    Ok(match construction::receive(result).await? {
        Task::Query(value) => value.map(MutableExecutablePlan::Query),
        Task::Command(value) => value.map(MutableExecutablePlan::Command),
        Task::Source(..) => unreachable!("executable window root"),
    })
}

impl Prefix<crate::plan::MutableExecutablePlan> {
    pub(in crate::plan) async fn normalize_windows_from(
        self,
        control: &ProductionControl<'_>,
        input: &mut uqa_core::image_io::AsyncImageInput<'_>,
    ) -> Result<Self> {
        let Storage::Retained(plan) = normalize(Storage::Retained(self), control, input).await?
        else {
            unreachable!("window normalization retains its original owner")
        };
        Ok(plan)
    }
}

impl Prefix<MutableQueryPlan> {
    /// Child query constructors have already completed their own normalization. Visit only this query's shared scalar scope and arena before returning to its parent.
    pub(in crate::plan) fn normalize_local_window_definitions_from<'a>(
        mut self,
        control: &ProductionControl<'_>,
        work: Work<'a>,
    ) -> Result<Read<'a, Result<Self>>> {
        let owner = control.capture();
        Ok(Read::new(*control, async move {
            let mut input = Native {
                work,
                retirement: Some(self.context().clone()),
            };
            let control = owner.control();
            query_fields(&mut self, &control, &mut input).await?;
            control.check()?;
            Ok(self)
        })?)
    }
}
