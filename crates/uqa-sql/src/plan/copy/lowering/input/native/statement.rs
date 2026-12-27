//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete retained statements keep their construction owner through normalization and observation.

use super::{
    build, construct, construction, mutations, AggregateClassifier, Copying, Prefix,
    ProductionControl, Result, SQLError,
};
use crate::{
    ast::Statement,
    plan::{
        copy::ParameterLookup,
        retirement::construction::Context,
        scalar::{ScalarEdit, SequenceBinding},
        MetadataObserver, MetadataTarget, MutableCommandPlan, MutableExecutablePlan, PlanRef,
        QueryReplacement, UnifiedPlan,
    },
};
use uqa_core::image_io::AsyncImageInput;

mod observation;
pub use observation::StoredStatementObserver;
mod legacy;

#[derive(Clone, Copy)]
enum Purpose {
    Executable,
    StoredReferences,
}

/// A completed private executable with its original mutable field leases and admitted retirement workspace. Observation borrows the native plan; dropping the owner retires its complete tree before returning those leases.
#[derive(Debug)]
pub struct RetainedExecutablePlan(Prefix<MutableExecutablePlan>);

impl MetadataTarget for RetainedExecutablePlan {
    fn apply_metadata_from<W: crate::catalog::work::Work + Send, O: MetadataObserver<W>>(
        &mut self,
        observe: &mut O,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<()>> {
        self.0.apply_metadata_from(observe, control, work)
    }
}

impl TryFrom<RetainedExecutablePlan> for QueryReplacement {
    type Error = SQLError;
    fn try_from(value: RetainedExecutablePlan) -> Result<Self> {
        if !matches!(value.as_plan_ref(), PlanRef::Query(_)) {
            return Err(SQLError::Internal(
                "query replacement requires a query constructor".into(),
            ));
        }
        Ok(value
            .0
            .map(|plan| {
                let MutableExecutablePlan::Query(query) = plan else {
                    unreachable!("query constructor")
                };
                query
            })
            .into())
    }
}

#[cfg(test)]
mod tests;

impl RetainedExecutablePlan {
    /// Transfer the complete constructor, including each field's allocation leases, to the next SQL analysis owner.
    pub(crate) fn into_mutable(
        self,
    ) -> (
        MutableExecutablePlan,
        crate::plan::copy::stored_plan::OriginalWorkspace,
    ) {
        let workspace = crate::plan::copy::stored_plan::OriginalWorkspace(self.0.context().clone());
        (self.0.take(), workspace)
    }

    /// Publish the finished native fields and their original workspace for stored call binding.
    pub(crate) async fn into_bound_from(
        self,
        control: &ProductionControl<'_>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<crate::plan::copy::stored_plan::BoundPlan> {
        use crate::plan::copy::stored_plan::{BoundPlan, OriginalWorkspace};
        let workspace = OriginalWorkspace(self.0.context().clone());
        Ok(BoundPlan::new(
            self.0.finish_from(control, input).await?,
            Some(workspace),
        ))
    }

    pub(crate) async fn bind_relation_names_from_input(
        self,
        resolve: &crate::binding::view_dependencies::owned::fields::StoredRelationResolver<'_>,
        control: &ProductionControl<'_>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<(Self, bool)> {
        let (plan, temporary) = self
            .0
            .bind_relation_names_from_input(resolve, control, input)
            .await?;
        Ok((Self(plan), temporary))
    }

    /// Bind sequence references in a freshly lowered statement after its complete relation pass. The retained constructor owns every nested query and mutation; catalog lookup uses the supplied admitted-name producer.
    pub async fn bind_sequence_references_from_input(
        self,
        resolve: &(dyn Fn(&str, &ProductionControl<'_>) -> Result<uqa_core::memory::Produced<String>>
              + Send
              + Sync),
        control: &ProductionControl<'_>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<Self> {
        let (plan, _) = self
            .edit_scalars_from_input(SequenceBinding(resolve), control, input)
            .await?;
        Ok(plan)
    }

    pub(crate) fn stored_projection(
        plan: MutableExecutablePlan,
        workspace: &crate::plan::copy::stored_plan::OriginalWorkspace,
    ) -> Self {
        Self(workspace.0.retain(plan))
    }

    pub(crate) async fn edit_stored_scalars_from<E, I>(
        self,
        edit: E,
        control: &ProductionControl<'_>,
        input: &mut (impl crate::catalog::work::Work + Send),
    ) -> Result<(Self, E)>
    where
        E: crate::plan::ArenaEdit + for<'w> ScalarEdit<construction::Work<'w>, Identity = I> + Send,
        I: Copy + Send,
    {
        let (plan, edit) = self
            .0
            .edit_stored_scalars_from(edit, control, input)
            .await?;
        Ok((Self(plan), edit))
    }

    /// Share the native structural and scalar traversal while preserving each original scalar selection identity.
    pub(crate) async fn edit_scalars_from_input<E, I>(
        self,
        edit: E,
        control: &ProductionControl<'_>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<(Self, E)>
    where
        E: for<'w> ScalarEdit<construction::Work<'w>, Identity = I> + Send,
        I: Copy + Send,
    {
        let (plan, edit) = self.0.edit_scalars_from_input(edit, control, input).await?;
        Ok((Self(plan), edit))
    }

    pub(crate) async fn normalize_windows_from(
        self,
        control: &ProductionControl<'_>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<Self> {
        self.0
            .normalize_windows_from(control, input)
            .await
            .map(Self)
    }

    pub(crate) fn mark_catalog_relations_bound(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        let context = self.0.context().clone();
        let plan = self.0.take().mark_catalog_relations_bound(control)?;
        Ok(Self(context.retain(plan)))
    }

    pub fn as_plan_ref(&self) -> PlanRef<'_> {
        self.0.as_plan_ref()
    }

    pub fn reserved_bytes(&self) -> usize {
        self.0.reserved_bytes()
    }
}

impl UnifiedPlan {
    /// Construct a retained SELECT, VALUES or INSERT/UPDATE/DELETE/MERGE executable through the existing native work channel. Query arenas, catalog aggregate classification and canonical window normalization share ordinary lowering semantics. Source parsing and its immutable syntax owner remain with the caller; utility commands have separate preparation owners.
    pub async fn lower_executable_from_input(
        statement: &Statement,
        aggregates: &(dyn AggregateClassifier + Sync),
        control: &ProductionControl<'_>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<RetainedExecutablePlan> {
        Self::lower_executable_with_parameters_from_input(
            statement, aggregates, control, None, input,
        )
        .await
    }

    pub(in crate::plan) async fn lower_executable_with_parameters_from_input(
        statement: &Statement,
        aggregates: &(dyn AggregateClassifier + Sync),
        control: &ProductionControl<'_>,
        parameters: Option<&ParameterLookup<'_>>,
        input: &mut AsyncImageInput<'_>,
    ) -> Result<RetainedExecutablePlan> {
        Self::lower_retained_statement(
            statement,
            aggregates,
            control,
            parameters,
            Purpose::Executable,
            input,
        )
        .await
    }

    async fn lower_retained_statement<W: crate::catalog::work::Work + Send>(
        statement: &Statement,
        aggregates: &(dyn AggregateClassifier + Sync),
        control: &ProductionControl<'_>,
        parameters: Option<&ParameterLookup<'_>>,
        purpose: Purpose,
        input: &mut W,
    ) -> Result<RetainedExecutablePlan> {
        control.check()?;
        if control.budget().is_none() {
            return Err(SQLError::Internal(
                "native statement construction requires a destination allowance".into(),
            ));
        }
        input.checkpoint().await?;
        let mut driver = construction::Driver::new(*control)?;
        let output = driver.work().submit(move |mut work| async move {
            let mut copying =
                Copying::for_rewrite(*control).expect("admitted statement constructor");
            copying.plan_retirement = Some(Context::new(control)?);
            copying.parameters = parameters;
            let plan = match statement {
                Statement::Select(query) => {
                    let query = build(
                        construct::Source::Select(query),
                        copying,
                        work.clone(),
                        super::AggregateInput::Shared(aggregates),
                    )?
                    .await?;
                    query.map(MutableExecutablePlan::Query)
                }
                Statement::Values { rows } => {
                    let query = build(
                        construct::Source::Values(rows),
                        copying,
                        work.clone(),
                        super::AggregateInput::Shared(aggregates),
                    )?
                    .await?;
                    query.map(MutableExecutablePlan::Query)
                }
                statement => {
                    let command = match crate::plan::copy::lowering::mutations::Source::statement(
                        statement,
                    ) {
                        Some(source) => {
                            mutations::child(
                                source,
                                &mut copying,
                                &mut work,
                                super::AggregateInput::Shared(aggregates),
                            )
                            .await?
                        }
                        None if matches!(purpose, Purpose::StoredReferences) => {
                            copying
                                .stored_utility(statement, aggregates, &mut work)
                                .await?
                        }
                        None => {
                            return Err(SQLError::Unsupported(
                                "native executable construction requires a query or mutation"
                                    .into(),
                            ))
                        }
                    };
                    command.map(|command| {
                        MutableExecutablePlan::Command(MutableCommandPlan::from_rewrite_parts(
                            command,
                            Some(copying.into_rewrite_memory()),
                        ))
                    })
                }
            };
            control.check()?;
            Ok::<_, SQLError>(RetainedExecutablePlan(plan))
        })?;
        while driver.advance().await? {
            input.checkpoint().await?;
        }
        control.check()?;
        construction::receive(output).await
    }
}
