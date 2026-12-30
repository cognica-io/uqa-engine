//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind nested scalar returns in their lexical scopes. A parent resumes its
//! ordinary projection analysis with the schema produced by its direct child.

use super::{
    analysis, LiteralInput, Preparation, QueryPlan, RelationalPlan, RowSchema, SQLError,
    SchemaContext, SetPlacement, Work,
};
use crate::{
    binding::preparation::ownership::AnalysisIdentity, catalog::resolution::RelationLookupMode,
    construction::Stack,
};

struct ScalarReturn<'q> {
    query: &'q QueryPlan,
    child: &'q QueryPlan,
    outer: Option<RowSchema>,
    level: (SetPlacement, usize, bool),
    lookup: RelationLookupMode,
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) async fn scalar_return_schema<W: Work + Send>(
        &mut self,
        query: &QueryPlan,
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut parents: Stack<ScalarReturn<'_>> = Stack::new(control);
        let mut query = query;
        let mut outer = outer.cloned();
        let mut result = loop {
            let Some(child) = query.forwarded_scalar_input() else {
                break self
                    .query_output_with_work(query, outer.as_ref(), false, work)
                    .await
                    .and_then(|output| self.output_schema(query, &output));
            };
            let RelationalPlan::QueryBlock(block) = &query.root else {
                unreachable!("a scalar return belongs to a query block");
            };
            let context: Result<RowSchema, SQLError> = (|| {
                let empty = RowSchema::empty_with_control(&control)?;
                let source =
                    analysis::with_query_source_columns_with_control(&empty, block, &control)?;
                let input = self.block_input(&source, outer.as_ref())?;
                let level = self.enter_query(Some(query), outer.as_ref())?;
                let lookup = self
                    .scope
                    .resolution
                    .set_lookup_mode(query.relation_lookup_mode());
                if let Some(levels) = self.schema_expression.aggregate_levels() {
                    levels.replace_source(Some(source));
                }
                if let Err(error) = parents.push(ScalarReturn {
                    query,
                    child,
                    outer: outer.take(),
                    level,
                    lookup,
                }) {
                    self.scope.resolution.set_lookup_mode(lookup);
                    self.leave_query(level);
                    return Err(error.into());
                }
                Ok(input)
            })();
            match context {
                Ok(input) => {
                    outer = Some(input);
                    query = child;
                }
                Err(error) => break Err(error),
            }
            if let Err(error) = (super::ReferenceWork {
                control: &control,
                work,
            })
            .checkpoint()
            .await
            {
                break Err(error);
            }
        };
        while let Some(parent) = parents.pop() {
            self.scope.resolution.set_lookup_mode(parent.lookup);
            if let Some(levels) = self.schema_expression.aggregate_levels() {
                levels.replace_source(None);
            }
            if let Ok(schema) = result {
                let prior = self
                    .parameters
                    .completed_scalar_input
                    .replace((AnalysisIdentity::from(parent.child), schema));
                let output = self
                    .query_level_output(parent.query, parent.outer.as_ref(), false, work)
                    .await;
                self.parameters.completed_scalar_input = prior;
                result = output.and_then(|output| self.output_schema(parent.query, &output));
            }
            self.leave_query(parent.level);
        }
        result
    }
}
