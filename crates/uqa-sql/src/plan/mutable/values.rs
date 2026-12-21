//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! VALUES roots transfer existing row storage into projections or a correlated relational source.

use super::{
    Copying, MutableQueryPlan, MutableSourcePlan, OwnedProjection, OwnedScalarExpr, RelationalPlan,
    RewriteMemory, ScalarQueryArena,
};
use crate::{ast::InternalRelationId, SQLError, ScalarExpr};
use uqa_core::memory::ProductionControl;

#[derive(Debug)]
pub(in crate::plan) struct OwnedRows {
    pub(in crate::plan) rows: Vec<Vec<ScalarExpr>>,
    pub(in crate::plan) memory: Option<RewriteMemory>,
}

pub struct OwnedValueRow {
    values: std::vec::IntoIter<ScalarExpr>,
    memory: Option<RewriteMemory>,
    position: usize,
}

impl Iterator for OwnedValueRow {
    type Item = OwnedScalarExpr;
    fn next(&mut self) -> Option<Self::Item> {
        let expression = self.values.next()?;
        let memory = self.memory.as_mut().map(|memory| {
            memory
                .scalar_item_mut(self.position)
                .take()
                .expect("VALUES scalar")
        });
        self.position += 1;
        Some(OwnedScalarExpr::from_rewrite_parts(expression, memory))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.values.size_hint()
    }
}
impl ExactSizeIterator for OwnedValueRow {}

impl Drop for OwnedValueRow {
    fn drop(&mut self) {
        for value in self.values.as_mut_slice() {
            crate::ir::ownership::retire(value);
        }
    }
}

impl Drop for OwnedRows {
    fn drop(&mut self) {
        crate::plan::retirement::Retire::retire(&mut self.rows);
    }
}

impl OwnedRows {
    pub(in crate::plan) fn into_parts(mut self) -> (Vec<Vec<ScalarExpr>>, Option<RewriteMemory>) {
        (std::mem::take(&mut self.rows), self.memory.take())
    }

    pub(in crate::plan) fn take_row(&mut self, index: usize) -> OwnedValueRow {
        OwnedValueRow::take(
            &mut self.rows[index],
            self.memory
                .as_mut()
                .and_then(|memory| memory.item_mut(index).take()),
        )
    }
}

impl MutableQueryPlan {
    /// Transform VALUES rows through independently owned scalars while keeping the query namespace and metadata unchanged.
    pub fn map_value_rows<I: ExactSizeIterator<Item = OwnedScalarExpr>>(
        mut self,
        control: &ProductionControl<'_>,
        map: impl FnMut(OwnedValueRow) -> Result<I, SQLError>,
    ) -> Result<Self, SQLError> {
        self.assert_owner(control);
        control.check()?;
        let RelationalPlan::Values { rows, .. } = &mut self.query.root else {
            return Err(SQLError::Internal(
                "VALUES row edit requires a VALUES root".into(),
            ));
        };
        let input = OwnedRows {
            rows: std::mem::take(rows),
            memory: self.memory.as_mut().and_then(|memory| {
                memory
                    .field_mut("root")
                    .as_mut()
                    .expect("VALUES root")
                    .field_mut("rows")
                    .take()
            }),
        };
        let (rows, memory) = input.map_columns(control, map)?;
        let RelationalPlan::Values { rows: output, .. } = &mut self.query.root else {
            unreachable!()
        };
        *output = rows;
        if let Some(owner) = self.memory.as_mut() {
            *owner
                .field_mut("root")
                .as_mut()
                .expect("VALUES root")
                .field_mut("rows") = memory;
        }
        control.check()?;
        Ok(self)
    }

    /// Keep the original query scope and scalar arena while exposing VALUES as an ordinary projection block. A single row becomes the projection list; multiple rows retain their buffers in a lateral captured source.
    pub fn project_values(mut self, control: &ProductionControl<'_>) -> Result<Self, SQLError> {
        self.assert_owner(control);
        control.check()?;
        if !matches!(self.query.root, RelationalPlan::Values { .. }) {
            return Ok(self);
        }
        let root = std::mem::replace(
            &mut self.query.root,
            RelationalPlan::Values {
                rows: Vec::new(),
                subqueries: Vec::new(),
            },
        );
        let RelationalPlan::Values { rows, subqueries } = root else {
            unreachable!()
        };
        let mut memory = self
            .memory
            .as_mut()
            .and_then(|memory| memory.field_mut("root").take());
        let mut rows = OwnedRows {
            rows,
            memory: memory
                .as_mut()
                .and_then(|memory| memory.field_mut("rows").take()),
        };
        let arena = ScalarQueryArena {
            queries: subqueries,
            memory: memory
                .as_mut()
                .and_then(|memory| memory.field_mut("subqueries").take()),
        };
        drop(memory);
        let mut generated = if rows.rows.len() == 1 {
            let row = rows.take_row(0);
            drop(rows);
            Self::projected(
                row.map(|expression| OwnedProjection {
                    expression,
                    alias: None,
                }),
                control,
            )?
        } else {
            let relation = InternalRelationId::allocate();
            let width = rows.rows.first().map_or(0, Vec::len);
            let mut projections = crate::production::Buffer::new(control);
            for position in 0..width {
                projections.push(
                    OwnedProjection {
                        expression: ScalarExpr::InternalColumn(relation.column(position))
                            .copy_for_rewrite(control)?,
                        alias: None,
                    },
                    control,
                )?;
            }
            let query = Self::projected(projections.into_iter(), control)?;
            let source = if let Some(mut copying) = Copying::for_rewrite(*control) {
                let source = copying.captured_rows_source(rows, relation, width)?;
                MutableSourcePlan {
                    source,
                    memory: Some(copying.into_rewrite_memory()).into(),
                }
            } else {
                MutableSourcePlan {
                    source: crate::plan::SourcePlan::Values {
                        lateral: true,
                        rows: rows.into_parts().0,
                        alias: None,
                        column_aliases: Vec::new(),
                        internal_relation: Some(relation),
                        internal_column_types: vec![None; width],
                        internal_column_collations: vec![None; width],
                    },
                    memory: None.into(),
                }
            };
            query.replace_source(Some(source), control)?
        };
        std::mem::swap(&mut self.query.root, &mut generated.query.root);
        if let Some(memory) = self.memory.as_mut() {
            *memory.field_mut("root") = generated
                .memory
                .as_mut()
                .expect("generated root owner")
                .field_mut("root")
                .take();
        }
        self.restore_arena(arena);
        Ok(self)
    }
}

impl OwnedRows {
    pub(super) fn map_columns<I: ExactSizeIterator<Item = OwnedScalarExpr>>(
        self,
        control: &ProductionControl<'_>,
        mut map: impl FnMut(OwnedValueRow) -> Result<I, SQLError>,
    ) -> Result<(Vec<Vec<ScalarExpr>>, Option<RewriteMemory>), SQLError> {
        let mut input = self;
        let (rows, memory) = if let Some(mut copying) = Copying::for_rewrite(*control) {
            let rows = copying.map(0..input.rows.len(), |copying, index| {
                copying.scalar_values(map(input.take_row(index))?.map(Ok))
            })?;
            (rows, Some(copying.into_rewrite_memory()))
        } else {
            let rows = (0..input.rows.len())
                .map(|index| {
                    map(input.take_row(index))?
                        .map(|value| {
                            Ok(value
                                .finish(control)?
                                .into_uncontrolled()
                                .expect("ordinary VALUES scalar"))
                        })
                        .collect::<Result<Vec<_>, SQLError>>()
                })
                .collect::<Result<Vec<_>, SQLError>>()?;
            (rows, None)
        };
        Ok((rows, memory))
    }
}

impl OwnedValueRow {
    pub(super) fn take(row: &mut Vec<ScalarExpr>, memory: Option<RewriteMemory>) -> Self {
        Self {
            values: std::mem::take(row).into_iter(),
            memory,
            position: 0,
        }
    }

    pub(super) fn next_expression(&self) -> Option<&ScalarExpr> {
        self.values.as_slice().first()
    }
}
