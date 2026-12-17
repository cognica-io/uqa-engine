//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! FROM trees share ordered child construction and their original query-local scalar arena.

use super::{
    expressions::construct_optional_scalar,
    input::{text, InlineScalarInput},
    Copying, QueryArena, Result,
};
use crate::{
    ast::{FromClause, SelectStmt},
    construction::{retain_with, Read, Stack},
    plan::{
        retirement::construction::Prefix, AggregateClassifier, JoinExecutionStrategy, QueryPlan,
        SourcePlan,
    },
};
use std::future::{ready, Future};

pub(super) mod leaf;

pub(super) trait Input<'s, 'c>: leaf::Input<'s> {
    fn query(
        &mut self,
        source: &'s SelectStmt,
        copying: &mut Copying<'c>,
    ) -> impl Future<Output = Result<Prefix<QueryPlan>>> + Send;
}

impl Copying<'_> {
    pub(super) fn lower_source(
        &mut self,
        source: &FromClause,
        aggregates: &dyn AggregateClassifier,
        arena: &mut QueryArena<'_>,
    ) -> Result<SourcePlan> {
        let mut scope = self.enter_plan_node()?;
        scope.field("source", |copying| {
            crate::catalog::work::inline(construct(
                source,
                copying,
                &mut InlineScalarInput { aggregates, arena },
            ))
            .map(Prefix::take)
        })
    }
}

impl<'s, 'c> Input<'s, 'c> for InlineScalarInput<'_, '_> {
    fn query(
        &mut self,
        source: &'s SelectStmt,
        copying: &mut Copying<'c>,
    ) -> impl Future<Output = Result<Prefix<QueryPlan>>> + Send {
        ready(
            copying
                .lower_nested_query(source, self.aggregates)
                .map(|query| copying.retain_plan(query)),
        )
    }
}

pub(super) async fn construct<'s, 'c, I: Input<'s, 'c>>(
    source: &'s FromClause,
    copying: &mut Copying<'c>,
    input: &mut I,
) -> Result<Prefix<SourcePlan>> {
    // The query-local arena must see the left source, right source and ON
    // expression in order. Keep unfinished joins on the admitted work stack
    // so neither an inline caller nor a suspended input polls recursively.
    let mut frames = Stack::<JoinFrame<'_, '_>>::new(copying.control);
    let mut source = source;
    'descend: loop {
        let parent = frames
            .last_mut()
            .map_or(&mut *copying, |frame| &mut frame.child);
        parent.check()?;
        let mut result = match source {
            FromClause::Join { left, .. } => {
                input.checkpoint().await?;
                let frame = JoinFrame::begin(source, None, parent)?;
                frames.try_push(frame)?;
                source = left;
                continue;
            }
            FromClause::Subquery { .. } => {
                retain_with(parent.control, || subquery(source, parent, input))?.await?
            }
            _ => {
                let value =
                    retain_with(parent.control, || leaf::construct(source, parent, input))?.await?;
                parent.retain_plan(value.take())
            }
        };
        while let Some(frame) = frames.pop() {
            let parent = frames
                .last_mut()
                .map_or(&mut *copying, |frame| &mut frame.child);
            let JoinFrame {
                source: node,
                left,
                mut edge,
                child,
            } = frame;
            edge.finish_input_field("source", child);
            let value = edge.retain_plan(edge.finish_box(result, Prefix::take)?);
            if let Some(left) = left {
                parent.finish_input_field("right", edge);
                result =
                    retain_with(parent.control, || join(node, left, value, parent, input))?.await?;
            } else {
                parent.finish_input_field("left", edge);
                let FromClause::Join { right, .. } = node else {
                    unreachable!("join frame")
                };
                source = right;
                let frame = JoinFrame::begin(node, Some(value), parent)?;
                frames.try_push(frame)?;
                continue 'descend;
            }
        }
        return Ok(result);
    }
}

struct JoinFrame<'s, 'c> {
    source: &'s FromClause,
    left: Option<Prefix<Box<SourcePlan>>>,
    edge: Copying<'c>,
    child: Copying<'c>,
}

impl<'s, 'c> JoinFrame<'s, 'c> {
    fn begin(
        source: &'s FromClause,
        left: Option<Prefix<Box<SourcePlan>>>,
        parent: &mut Copying<'c>,
    ) -> Result<Self> {
        let mut edge = parent.begin_input_field()?;
        edge.admit_box::<SourcePlan>()?;
        let mut child = edge.begin_input_field()?;
        child.plan_retirement = Some(edge.child_plan_context()?);
        Ok(Self {
            source,
            left,
            edge,
            child,
        })
    }
}

async fn join<'s, 'c, I: Input<'s, 'c>>(
    source: &'s FromClause,
    left: Prefix<Box<SourcePlan>>,
    right: Prefix<Box<SourcePlan>>,
    copying: &mut Copying<'c>,
    input: &mut I,
) -> Result<Prefix<SourcePlan>> {
    let FromClause::Join {
        comma,
        kind,
        on,
        using,
        natural,
        alias,
        column_aliases,
        lateral,
        ..
    } = source
    else {
        unreachable!("join source")
    };
    let on = field!(copying, "on", |field| construct_optional_scalar(
        on.as_ref(),
        &mut field,
        input
    )
    .await?);
    let using = match using {
        Some(using) => Some(crate::ast::JoinUsing {
            columns: text::texts(&using.columns, copying, input).await?,
            alias: text::optional_text(using.alias.as_deref(), copying, input).await?,
        }),
        None => None,
    };
    let alias = text::optional_text(alias.as_deref(), copying, input).await?;
    let column_aliases = text::texts(column_aliases, copying, input).await?;
    Ok(copying.retain_plan(SourcePlan::Join {
        comma: *comma,
        left: left.take(),
        right: right.take(),
        kind: *kind,
        on: on.take(),
        using,
        natural: *natural,
        alias,
        column_aliases,
        lateral: *lateral,
        strategy: JoinExecutionStrategy::Auto,
    }))
}

async fn subquery<'s, 'c, I: Input<'s, 'c>>(
    source: &'s FromClause,
    copying: &mut Copying<'c>,
    input: &mut I,
) -> Result<Prefix<SourcePlan>> {
    let FromClause::Subquery {
        lateral,
        body,
        alias,
        column_aliases,
    } = source
    else {
        unreachable!("derived query")
    };
    input.checkpoint().await?;
    let body = field!(copying, "body", |field| {
        field.admit_box::<QueryPlan>()?;
        let query = Read::new(field.control, input.query(body, &mut field))?.await?;
        let query = field.finish_box(query, Prefix::take)?;
        field.retain_plan(query)
    });
    let alias = text::optional_text(alias.as_deref(), copying, input).await?;
    let column_aliases = text::texts(column_aliases, copying, input).await?;
    Ok(copying.retain_plan(SourcePlan::Subquery {
        captured_output: None,
        lateral: *lateral,
        body: body.take(),
        alias,
        column_aliases,
    }))
}
