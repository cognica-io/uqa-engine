//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Structural normalization shares semantics while native child jobs retain their constructor's retirement context.

use super::{
    command, query, query_fields, source, MutableCommandPlan, MutableQueryPlan, MutableSourcePlan,
    SourceScope, Windows,
};
use crate::{
    catalog::work::Work as CatalogWork,
    plan::{
        retirement::construction::{Context, Storage},
        scalar::{OwnedScalarExpr, ScalarInputWork},
    },
    schema::retention::CatalogRetentionError,
    SQLError,
};
use std::future::{ready, Future};
use uqa_core::memory::ProductionControl;

type Result<T> = std::result::Result<T, SQLError>;

pub(super) trait Input: Send {
    type Work: ScalarInputWork<Error: From<CatalogRetentionError> + Into<SQLError>> + CatalogWork;
    fn work(&mut self) -> &mut Self::Work;
    fn retirement(&self) -> Option<&Context>;
    fn scalar(
        &mut self,
        value: OwnedScalarExpr,
        resolved: Windows,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<OwnedScalarExpr>> + Send>;
    fn query(
        &mut self,
        value: MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableQueryPlan>> + Send>;
    fn command(
        &mut self,
        value: MutableCommandPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableCommandPlan>> + Send>;
    fn source(
        &mut self,
        value: MutableSourcePlan,
        scope: SourceScope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableSourcePlan>> + Send>;
}

pub(super) struct Immediate {
    retirement: Option<Context>,
    work: (),
}

impl Immediate {
    pub(super) fn new(retirement: Option<Context>) -> Self {
        Self {
            retirement,
            work: (),
        }
    }

    fn executable(
        &self,
        value: crate::plan::MutableExecutablePlan,
        control: &ProductionControl<'_>,
    ) -> Result<crate::plan::MutableExecutablePlan> {
        let root = Storage::new(value, self.retirement.as_ref());
        let value = crate::catalog::work::inline(native::normalize(root, control, &mut ()))?;
        Ok(value.take())
    }
}

impl Input for Immediate {
    type Work = ();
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
        Ok(ready(crate::catalog::work::inline(
            value.normalize_window_definitions_from(&resolved, control, &mut self.work),
        )))
    }
    fn query(
        &mut self,
        value: MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableQueryPlan>> + Send> {
        let crate::plan::MutableExecutablePlan::Query(value) =
            self.executable(crate::plan::MutableExecutablePlan::Query(value), control)?
        else {
            unreachable!("query normalization preserves its root")
        };
        Ok(ready(Ok(value)))
    }
    fn command(
        &mut self,
        value: MutableCommandPlan,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableCommandPlan>> + Send> {
        let crate::plan::MutableExecutablePlan::Command(value) =
            self.executable(crate::plan::MutableExecutablePlan::Command(value), control)?
        else {
            unreachable!("command normalization preserves its root")
        };
        Ok(ready(Ok(value)))
    }
    fn source(
        &mut self,
        value: MutableSourcePlan,
        scope: SourceScope,
        control: &ProductionControl<'_>,
    ) -> Result<impl Future<Output = Result<MutableSourcePlan>> + Send> {
        let mut value = Storage::new(value, self.retirement.as_ref());
        crate::catalog::work::inline(source(&mut value, scope, control, self))?;
        control.check()?;
        Ok(ready(Ok(value.take())))
    }
}

mod native;
