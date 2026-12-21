//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind the projection and retain its column privileges before releasing a one-row input.

use super::{
    transforms, Buffer, Input, MutableQueryPlan, ProductionControl, RelationalPlan,
    ResultProjection, SQLError, ScalarExpr, SourcePlan,
};
use crate::optimizer::{
    derived_pullup::{append_where, identity_expression},
    source_constants::output_literal,
};
use uqa_sql::ColumnIdentity;

impl<'a> Input<'a> {
    /// An unused LATERAL output can still require access to its preceding table. Resolve both live references and the dependencies retained by projection pruning in their original scope.
    fn required_columns(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Buffer<&'a ColumnIdentity>>, SQLError> {
        let mut columns = Buffer::new(*control);
        let mut complete = true;
        for position in 0..self.projection.width() {
            self.projection.field(position).try_visit(&mut |node| {
                control.check()?;
                if let Some(identity) = self
                    .preceding
                    .and_then(|schema| transforms::column_identity(node, schema))
                {
                    columns.push(identity)?;
                    return Ok(false);
                }
                complete &= !matches!(
                    node,
                    ScalarExpr::QualifiedColumn { .. }
                        | ScalarExpr::Column(_)
                        | ScalarExpr::QualifiedStar(_)
                        | ScalarExpr::Position(_)
                        | ScalarExpr::Star
                );
                Ok::<_, SQLError>(complete)
            })?;
        }
        if let ResultProjection::Select(block) = self.projection {
            for column in &block.privilege_columns {
                control.check()?;
                let identity = self.preceding.and_then(|schema| {
                    let position = match column.qualifier() {
                        Some(qualifier) => schema.qualified_position(qualifier, column.column()),
                        None => schema.unqualified_position(column.column()),
                    }?;
                    schema.identity(position)
                });
                let Some(identity) = identity else {
                    return Ok(None);
                };
                columns.push(identity)?;
            }
        }
        Ok(complete.then_some(columns))
    }

    pub(super) fn apply(
        &self,
        mut query: MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<Option<MutableQueryPlan>, SQLError> {
        let RelationalPlan::QueryBlock(block) = &query.root else {
            unreachable!()
        };
        // A previous pull-up may have retained a dependency on this input. Keep its namespace in that case.
        if block.privilege_columns.iter().any(|column| {
            column.qualifier().is_some_and(|name| {
                self.removed
                    .qualified_position(name, column.column())
                    .is_some()
            })
        }) {
            return Ok(None);
        }
        let Some(SourcePlan::Join { on, .. }) = &block.from else {
            unreachable!()
        };
        let condition = on
            .as_ref()
            .filter(|_| !self.outer)
            .map(|on| on.copy_for_rewrite(control))
            .transpose()?;
        query = query.map_source(control, |source| source.select_child(self.keep, control))?;
        let Some(columns) = self.required_columns(control)? else {
            return Ok(None);
        };
        for column in columns {
            query = query.include_privilege_column(
                ColumnIdentity::from_parts_with_control(
                    column.qualifier(),
                    column.column(),
                    control,
                )?,
                control,
            )?;
        }
        if let Some(condition) = condition {
            query = append_where(query, condition, control)?;
        }
        let mut valid = true;
        query = transforms::local(query, control, &mut |expression| {
            expression.replace_nodes(control, &mut |node| {
                let ScalarExpr::QualifiedColumn { qualifier, column } = node else {
                    return Ok(None);
                };
                let Some(position) = self.removed.qualified_position(qualifier, column) else {
                    return Ok(None);
                };
                // An outer join supplies a null-extended row if the condition fails. Its target may disappear only when no remaining expression observes that row.
                if self.outer {
                    valid = false;
                    return Ok(None);
                }
                let field = self.projection.field(position);
                if let (ScalarExpr::Literal(value), Some(ty)) =
                    (field, &self.removed.column_types()[position])
                {
                    return Ok(Some(output_literal(
                        value,
                        ty,
                        self.removed.column_collation(position),
                        control,
                    )?));
                }
                let field =
                    field
                        .copy_for_rewrite(control)?
                        .replace_nodes(control, &mut |node| {
                            if let Some(identity) = self
                                .preceding
                                .and_then(|schema| transforms::column_identity(node, schema))
                            {
                                return Ok(Some(identity_expression(identity, control)?));
                            }
                            valid &= !matches!(
                                node,
                                ScalarExpr::Column(_)
                                    | ScalarExpr::QualifiedColumn { .. }
                                    | ScalarExpr::QualifiedStar(_)
                                    | ScalarExpr::Position(_)
                                    | ScalarExpr::Star
                            );
                            Ok(None)
                        })?;
                Ok(Some(field))
            })
        })?;
        Ok(valid.then_some(query))
    }
}
