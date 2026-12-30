//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog predicates share their traversal between inline and retained input.

use crate::SQLError;
use std::future::Future;
use uqa_core::{
    image_io::ImageIoError,
    memory::{Produced, ProductionControl},
};
pub use uqa_sql_types::catalog::work::*;

/// Run nested input on the caller's stack for inline work and in an admitted frame when it can suspend.
macro_rules! nested {
    ($suspend:expr, $control:expr, $future:expr) => {{
        if $suspend {
            let control = $control.capture();
            $crate::construction::retain_with(control.control(), || $future)?.await
        } else {
            $crate::catalog::work::inline($future)
        }
    }};
}
pub(crate) use nested;
/// Work checkpoints for a catalog operation that already owns its typed input.
pub struct CatalogSteps(());

impl CatalogSteps {
    pub(crate) fn read<'a, T, F>(
        control: &ProductionControl<'_>,
        create: impl FnOnce(Self) -> F,
    ) -> Result<crate::construction::Read<'a, Result<T, SQLError>>, SQLError>
    where
        F: Future<Output = Result<T, SQLError>> + Send + 'a,
    {
        control.check()?;
        Ok(crate::construction::Read::with_constructor(
            *control,
            || create(Self(())),
        )?)
    }
}

impl Work for CatalogSteps {
    async fn checkpoint(&mut self) -> Result<(), ImageIoError> {
        crate::construction::suspend().await;
        Ok(())
    }

    async fn text(
        &mut self,
        source: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        copy_text(self, source, control).await
    }
}

/// An admitted catalog predicate on immutable native input. Each advance polls only its original validation and releases that input on completion or error.
pub struct CatalogValidation(crate::construction::Read<'static, Result<(), SQLError>>);

impl CatalogValidation {
    pub fn new<F>(
        control: &ProductionControl<'_>,
        create: impl FnOnce(CatalogSteps) -> F,
    ) -> Result<Self, SQLError>
    where
        F: Future<Output = Result<(), SQLError>> + Send + 'static,
    {
        Ok(Self(CatalogSteps::read(control, create)?))
    }

    /// Admit one child operation only while it owns the work channel. Its result
    /// can outlive the child, but the next sibling does not retain its workspace.
    pub async fn scoped<W: Work, T>(
        control: &ProductionControl<'_>,
        work: &mut W,
        operation: impl AsyncFnOnce(&mut W) -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        nested!(W::MAY_SUSPEND, control, operation(work))
    }

    pub fn advance(
        mut self,
        control: &ProductionControl<'_>,
        steps: usize,
    ) -> Result<Option<Self>, SQLError> {
        if steps == 0 {
            return Err(SQLError::Internal(
                "catalog validation requires a nonzero work window".into(),
            ));
        }
        Ok(self
            .0
            .advance_window(control, steps)?
            .is_none()
            .then_some(self))
    }
}

impl<W: Work + Send> crate::plan::ScalarInputWork for ReferenceWork<'_, '_, W> {
    type Error = SQLError;

    async fn checkpoint(&mut self) -> Result<(), SQLError> {
        ReferenceWork::checkpoint(self).await
    }

    async fn text(
        &mut self,
        value: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, SQLError> {
        self.work.text(value, control).await
    }

    async fn ty(
        &mut self,
        value: &crate::ColumnType,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ColumnType>, SQLError> {
        value.clone_with_input_work(control, self).await
    }

    async fn value(
        &mut self,
        value: &uqa_core::Value,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<uqa_core::Value>, SQLError> {
        Ok(value.clone_from_input(control, self).await?)
    }
}
