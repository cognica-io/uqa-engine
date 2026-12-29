//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind a view's output expressions to private raw input attributes without executing them.

use super::{DeferredOuterRewrite, ViewRewriteContext};
use crate::{
    ast::{InternalColumnRef, InternalRelationId},
    plan::{ExpressionPlan, QueryPlan, SourcePlan},
    ColumnIdentity, RowSchema, SQLError,
};
use std::collections::BTreeMap;
mod owned;
pub use owned::{capture_view_projection_owned, OwnedCapturedViewProjection};

pub struct CapturedViewProjection {
    pub source: SourcePlan,
    pub expressions: BTreeMap<InternalColumnRef, ExpressionPlan>,
}

/// The caller decides whether the selected expressions may cross the producer boundary. The replacement source retains the view predicate, namespace and owner.
pub fn capture_view_projection(
    services: ViewRewriteContext<'_>,
    relation: InternalRelationId,
    query: &QueryPlan,
) -> Result<Option<CapturedViewProjection>, SQLError> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let Some(captured) = capture_view_projection_owned(services, relation, query, &control)? else {
        return Ok(None);
    };
    let source = captured
        .source
        .finish(&control)?
        .into_uncontrolled()
        .expect("ordinary view source");
    let expressions = captured
        .expressions
        .into_iter()
        .map(|(column, expression)| {
            (
                column,
                expression
                    .into_uncontrolled()
                    .expect("ordinary view expression"),
            )
        })
        .collect();
    Ok(Some(CapturedViewProjection {
        source,
        expressions,
    }))
}

fn virtual_columns(schema: &RowSchema) -> impl Iterator<Item = &ColumnIdentity> {
    schema
        .typed_virtual_identities()
        .map(|(identity, _)| identity)
        .filter(|identity| identity.qualifier().is_some())
}
