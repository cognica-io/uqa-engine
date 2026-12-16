//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Schema binding and positional output shaping for `PostgreSQL` qualified joins.

use uqa_core::memory::ProductionControl;

mod production;
pub use production::{
    join_using_column_names_with_control, join_using_predicate_owned,
    join_using_shape_with_control, resolve_join_using_with_control,
    resolve_join_using_with_resolver,
};

use crate::ast::{ColumnType, JoinKind, JoinUsing};
use crate::schema::join_output::JoinOutputSource;
use crate::SQLError;
use crate::{ColumnIdentity, RowSchema, ScalarExpr};

#[derive(Debug, Clone)]
pub struct ResolvedJoinUsing {
    columns: Vec<ResolvedJoinColumn>,
    alias: Option<String>,
}

pub type JoinUsingLayout = (
    Vec<(String, ColumnIdentity, JoinOutputSource)>,
    Vec<(ColumnIdentity, JoinOutputSource)>,
);

#[derive(Debug, Clone)]
struct ResolvedJoinColumn {
    name: String,
    left: usize,
    right: usize,
    comparison_type: Option<ColumnType>,
    operator: Option<Box<JoinOperator>>,
    output_type: Option<ColumnType>,
}

#[derive(Debug, Clone)]
struct JoinOperator {
    procedure: crate::ast::FunctionBinding,
    arguments: Vec<ColumnType>,
}

#[derive(Clone, Copy)]
enum JoinColumnOwner {
    Left(usize),
    Right(usize),
    Both,
}

impl ResolvedJoinColumn {
    /// An inner join prefers the first uncoerced input, preserving representations that compare equal.
    fn owner(&self, kind: JoinKind, left: &RowSchema, right: &RowSchema) -> JoinColumnOwner {
        match kind {
            JoinKind::Inner
                if self.output_type.is_some()
                    && left.column_type(self.left) != self.output_type.as_ref()
                    && right.column_type(self.right) == self.output_type.as_ref() =>
            {
                JoinColumnOwner::Right(self.right)
            }
            JoinKind::Inner | JoinKind::Left => JoinColumnOwner::Left(self.left),
            JoinKind::Right => JoinColumnOwner::Right(self.right),
            JoinKind::Full => JoinColumnOwner::Both,
            JoinKind::Cross => unreachable!("qualified cross join rejected by column selection"),
        }
    }
}

fn missing_using_column(column: &str, side: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42703".into(),
        message: format!(
            "column \"{column}\" specified in USING clause does not exist in {side} table"
        ),
    }
}

fn ambiguous_using_column(column: &str, side: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42702".into(),
        message: format!("common column name \"{column}\" appears more than once in {side} table"),
    }
}

pub fn resolve_join_using(
    explicit: Option<&JoinUsing>,
    natural: bool,
    left: &RowSchema,
    right: &RowSchema,
) -> Result<Option<ResolvedJoinUsing>, SQLError> {
    resolve_join_using_with_control(
        explicit,
        natural,
        left,
        right,
        &ProductionControl::uncontrolled(),
    )
    .map(|using| {
        using.map(|using| {
            using
                .into_uncontrolled()
                .expect("ordinary USING resolution has no reservation")
        })
    })
}

impl ResolvedJoinUsing {
    pub(crate) fn inputs(&self) -> impl Iterator<Item = (&str, usize, usize)> {
        self.columns
            .iter()
            .map(|col| (col.name.as_str(), col.left, col.right))
    }

    pub(crate) fn comparison_inputs(
        &self,
    ) -> impl Iterator<
        Item = (
            usize,
            usize,
            Option<(&crate::ast::FunctionBinding, &[ColumnType])>,
        ),
    > {
        self.columns.iter().map(|column| {
            (
                column.left,
                column.right,
                column
                    .operator
                    .as_ref()
                    .map(|op| (&op.procedure, op.arguments.as_slice())),
            )
        })
    }

    /// Visit the original input positions in the same order as the merged SQL output.
    pub(crate) fn visit_output_inputs(
        &self,
        kind: JoinKind,
        left: usize,
        right: usize,
        mut visit: impl FnMut([Option<usize>; 2]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        production::visit_column_order(
            kind,
            left,
            right,
            self,
            &ProductionControl::uncontrolled(),
            |field| {
                visit(match field {
                    production::OutputColumn::Merged(column) => {
                        [Some(column.left), Some(column.right)]
                    }
                    production::OutputColumn::Left(pos) => [Some(pos), None],
                    production::OutputColumn::Right(pos) => [None, Some(pos)],
                })
            },
        )
    }

    /// Borrow the physical inputs consumed by the USING equality predicates without constructing their scalar trees. Logical positions and NULL slots resolve through the original child layouts, with cancellation checked even when a pair contributes no physical input.
    pub fn visit_input_slots(
        &self,
        left: &RowSchema,
        right: &RowSchema,
        control: &ProductionControl<'_>,
        visitor: &mut impl FnMut(usize) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        control.check()?;
        for column in &self.columns {
            for slot in [
                left.slot(column.left),
                right
                    .slot(column.right)
                    .map(|slot| left.physical_width() + slot),
            ] {
                control.check()?;
                if let Some(slot) = slot {
                    visitor(slot)?;
                }
            }
        }
        Ok(())
    }
}

pub fn join_using_predicate(
    using: &ResolvedJoinUsing,
    left: &RowSchema,
    right: &RowSchema,
) -> Option<ScalarExpr> {
    let control = ProductionControl::uncontrolled();
    join_using_predicate_owned(using, left, right, &control)
        .expect("ordinary USING predicate")
        .map(|predicate| {
            predicate
                .finish(&control)
                .expect("ordinary USING scalar")
                .into_uncontrolled()
                .expect("ordinary USING scalar has no reservation")
        })
}

/// Bind the visible and hidden output identities of a qualified join without
/// constructing or executing the join. Static source-schema binding and the
/// physical operator share this layout so an empty or correlated right side
/// cannot lose its declared types.
pub fn join_using_output_schema(
    kind: JoinKind,
    left: &RowSchema,
    right: &RowSchema,
    using: &ResolvedJoinUsing,
) -> Result<RowSchema, SQLError> {
    join_using_output_schema_with_control(
        kind,
        left,
        right,
        using,
        &ProductionControl::uncontrolled(),
    )
}

/// Add a parenthesized JOIN alias to the input-side schemas for null-rejection analysis. Merged FULL JOIN columns belong to neither side exclusively because their value is a coalesce of both inputs.
pub fn join_alias_input_schemas(
    kind: JoinKind,
    left: &RowSchema,
    right: &RowSchema,
    using: Option<&ResolvedJoinUsing>,
    alias: &str,
    column_aliases: &[String],
) -> Result<(RowSchema, RowSchema), SQLError> {
    join_alias_input_schemas_with_control(
        kind,
        left,
        right,
        using,
        alias,
        column_aliases,
        &ProductionControl::uncontrolled(),
    )
}

mod input_aliases;
pub use input_aliases::join_alias_input_schemas_with_control;

pub fn join_using_layout(
    kind: JoinKind,
    left: &RowSchema,
    right: &RowSchema,
    using: &ResolvedJoinUsing,
) -> Result<JoinUsingLayout, SQLError> {
    Ok(join_using_layout_with_control(
        kind,
        left,
        right,
        using,
        &ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .expect("ordinary JOIN output has no reservation"))
}

mod output;
pub use output::{join_using_layout_with_control, join_using_output_schema_with_control};

#[cfg(test)]
mod tests {
    use super::*;

    struct Types;
    impl crate::FunctionTypeResolver for Types {
        fn resolve_function_type(
            &self,
            _: &str,
            _: Option<&crate::ast::FunctionBinding>,
            _: &[Option<String>],
            _: &[Option<ColumnType>],
            _: bool,
        ) -> Result<Option<ColumnType>, SQLError> {
            Ok(None)
        }
    }
    impl crate::routines::RoutineResolution for Types {}

    #[test]
    fn natural_columns_follow_left_input_order() {
        let left = RowSchema::with_qualified_types(
            "l",
            vec!["b".into(), "a".into(), "only".into()],
            vec![None; 3],
        );
        let right = RowSchema::with_qualified_types(
            "r",
            vec!["a".into(), "b".into(), "other".into()],
            vec![None; 3],
        );
        let resolved = resolve_join_using(None, true, &left, &right)
            .unwrap()
            .unwrap();
        assert_eq!(
            resolved
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
    }

    #[test]
    fn nested_using_predicate_preserves_resolved_input_positions() {
        let base = |alias: &str| {
            RowSchema::with_qualified_types(
                alias,
                vec!["payload".into(), "id".into()],
                vec![Some(ColumnType::Text), Some(ColumnType::Integer)],
            )
        };
        let using = JoinUsing {
            columns: vec!["id".into()],
            alias: None,
        };
        let nested = |a: &str, b: &str, kind| {
            let (a, b) = (base(a), base(b));
            let resolved = resolve_join_using(Some(&using), false, &a, &b)
                .unwrap()
                .unwrap();
            join_using_output_schema(kind, &a, &b, &resolved).unwrap()
        };
        for kind in [
            JoinKind::Inner,
            JoinKind::Left,
            JoinKind::Right,
            JoinKind::Full,
        ] {
            let left = nested("a", "b", kind);
            let right = nested("c", "d", kind);
            let resolved = resolve_join_using(Some(&using), false, &left, &right)
                .unwrap()
                .unwrap();
            let predicate = join_using_predicate(&resolved, &left, &right).unwrap();
            let joined = RowSchema::join(&left, &right, []);
            let mut slots = Vec::new();
            resolved
                .visit_input_slots(
                    &left,
                    &right,
                    &ProductionControl::uncontrolled(),
                    &mut |slot| {
                        slots.push(slot);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(
                slots,
                [
                    left.physical_slot(0).unwrap(),
                    left.physical_width() + right.physical_slot(0).unwrap(),
                ]
            );
            let crate::plan::UnifiedPlan::Query(query) =
                crate::plan::UnifiedPlan::lower(crate::compile("SELECT 1").unwrap().remove(0))
            else {
                panic!("query")
            };
            let crate::plan::RelationalPlan::QueryBlock(mut block) = query.root else {
                panic!("block")
            };
            block.r#where = Some(predicate);
            crate::binding::validate_query_block_references(
                &Types,
                &block,
                &joined,
                &[],
                &crate::binding::fixture::empty_binding_context(),
                None,
            )
            .unwrap();
            assert_ne!(
                left.physical_slot(0),
                Some(0),
                "logical positions must not be physical offsets"
            );
        }
    }

    #[test]
    fn using_requires_one_column_on_each_side() {
        let left = RowSchema::with_identities(
            vec!["id".into(), "id".into()],
            vec![
                ColumnIdentity::qualified("l", "id"),
                ColumnIdentity::qualified("other", "id"),
            ],
            vec![None; 2],
        );
        let right = RowSchema::with_qualified_types("r", vec!["id".into()], vec![None]);
        let error = resolve_join_using(
            Some(&JoinUsing {
                columns: vec!["id".into()],
                alias: None,
            }),
            false,
            &left,
            &right,
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("42702"));
    }
}
