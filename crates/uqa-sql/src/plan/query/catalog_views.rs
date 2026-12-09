//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bound query definitions for catalog views over backend observation functions.

use crate::catalog::{
    backend_progress::ProgressCommand, lock_observation::LockObservation, operators::OperandType,
    RecordProjection,
};
use crate::plan::{
    JoinExecutionStrategy, ProjectionPlan, QueryBlockPlan, QueryPlan, RelationalPlan, ScalarExpr,
    SourcePlan,
};

impl crate::catalog::RecordFunctionView {
    /// The stored SELECT over the bound catalog function, for rendering with the caller's search path.
    pub fn query(&self) -> QueryPlan {
        use crate::plan::mutable::construction::{empty_projection_block, empty_projection_query};
        let mut block = empty_projection_block();
        let name = format!(
            "{}.{}",
            crate::catalog::PG_CATALOG_SCHEMA,
            self.routine.name
        );
        let mut binding = crate::ast::FunctionBinding::builtin_with_oid(
            name.as_str(),
            Some(self.routine.nonzero_oid()),
            None,
        );
        let operation = LockObservation::by_oid(i64::from(self.routine.oid))
            .expect("backend observation routine");
        binding.dispatch = Some(crate::ast::FunctionDispatch::LockObservation(operation));
        binding.argument_types = self
            .routine
            .argument_types
            .iter()
            .map(|&oid| {
                OperandType::from_oid(u32::try_from(oid).expect("catalog OID"))
                    .expect("bootstrap signature")
                    .catalog_name()
                    .to_owned()
            })
            .collect();
        let args = match self.projection {
            RecordProjection::Fields => Vec::new(),
            RecordProjection::Activity(_) => {
                vec![typed(uqa_core::Value::Null, crate::ColumnType::Integer)]
            }
            RecordProjection::CopyProgress => vec![typed(
                uqa_core::Value::Str(ProgressCommand::Copy.name().into()),
                crate::ColumnType::Text,
            )],
        };
        let source = SourcePlan::Function {
            binding: Some(binding),
            name,
            output_name: self.routine.name.into(),
            alias: Some(self.alias.into()),
            column_aliases: self.columns.iter().map(|&name| name.into()).collect(),
            relations: None,
            args,
            ordinality: false,
            column_types: Vec::new(),
        };
        match self.projection {
            RecordProjection::Activity(activity) => {
                activity.project_query(&mut block, source, self.alias);
            }
            RecordProjection::CopyProgress => project_copy(&mut block, source, self.alias),
            RecordProjection::Fields => {
                block.projections = self
                    .columns
                    .iter()
                    .map(|&column| ProjectionPlan {
                        expr: ScalarExpr::Column(column.into()),
                        alias: None,
                    })
                    .collect();
                block.from = Some(source);
            }
        }
        let mut query = empty_projection_query();
        query.root = RelationalPlan::QueryBlock(Box::new(block));
        query.relations_bound = true;
        query
    }
}

impl crate::catalog::backend_activity::ActivityView {
    fn project_query(self, block: &mut QueryBlockPlan, mut source: SourcePlan, alias: &str) {
        use crate::catalog::{
            backend_activity::{Field, ViewColumn},
            VirtualRelation,
        };
        block.projections = self
            .columns()
            .iter()
            .map(|&selected| {
                let (expr, label) = match selected {
                    ViewColumn::Output(field) => (column(alias, field.name()), None),
                    ViewColumn::Alias(field, label) => (column(alias, field.name()), Some(label)),
                    ViewColumn::DatabaseName => (column("d", "datname"), None),
                    ViewColumn::UserName => (column("u", "rolname"), Some(selected.name())),
                };
                ProjectionPlan {
                    expr,
                    alias: label.map(str::to_owned),
                }
            })
            .collect();
        if self == Self::Activity {
            for (relation, right_alias, key) in [
                (VirtualRelation::PgDatabase, "d", Field::DatabaseOID),
                (VirtualRelation::PgAuthid, "u", Field::UserOID),
            ] {
                source = join_catalog(source, relation, right_alias, column(alias, key.name()));
            }
        } else {
            block.r#where = Some(ScalarExpr::IsNull {
                expr: Box::new(column(alias, Field::ClientPort.name())),
                negated: true,
            });
        }
        block.from = Some(source);
    }
}

fn column(qualifier: &str, name: &str) -> ScalarExpr {
    ScalarExpr::QualifiedColumn {
        qualifier: qualifier.into(),
        column: name.into(),
    }
}

fn typed(value: uqa_core::Value, ty: crate::ColumnType) -> ScalarExpr {
    ScalarExpr::Cast {
        expr: Box::new(ScalarExpr::Literal(value)),
        ty: ty.catalog_name(),
        implicit: false,
    }
}

fn join_catalog(
    source: SourcePlan,
    relation: crate::catalog::VirtualRelation,
    right_alias: &str,
    key: ScalarExpr,
) -> SourcePlan {
    SourcePlan::Join {
        left: Box::new(source),
        right: Box::new(SourcePlan::Table {
            name: relation.qualified_name(),
            qualifier: right_alias.into(),
            alias: Some(right_alias.into()),
            column_aliases: Vec::new(),
            bound_columns: Some(
                relation
                    .schema()
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect(),
            ),
            executable_query: None,
            include_descendants: true,
        }),
        kind: crate::ast::JoinKind::Left,
        on: Some(ScalarExpr::Binary {
            op: crate::ast::BinaryOp::Equal,
            lhs: Box::new(key),
            rhs: Box::new(column(right_alias, "oid")),
        }),
        comma: false,
        using: None,
        natural: false,
        alias: None,
        column_aliases: Vec::new(),
        lateral: false,
        strategy: JoinExecutionStrategy::Auto,
    }
}

fn project_copy(block: &mut QueryBlockPlan, source: SourcePlan, alias: &str) {
    use crate::catalog::backend_progress::copy::{Column, COLUMNS};
    use uqa_core::Value;
    block.projections = COLUMNS
        .iter()
        .map(|(field, name, _)| {
            let (expr, renamed) = match field {
                Column::PID | Column::DatabaseOID | Column::RelationOID => {
                    (column(alias, name), false)
                }
                Column::DatabaseName => (column("d", name), false),
                Column::Parameter(parameter) => {
                    let value = column(alias, parameter.output_name());
                    let labels = parameter.labels();
                    let expr = if labels.is_empty() {
                        value
                    } else {
                        ScalarExpr::Case {
                            base: Some(Box::new(value)),
                            when: labels
                                .iter()
                                .map(|&(code, label)| {
                                    (
                                        ScalarExpr::Literal(Value::Int(code)),
                                        typed(Value::Str(label.into()), crate::ColumnType::Text),
                                    )
                                })
                                .collect(),
                            else_branch: Some(Box::new(typed(
                                Value::Null,
                                crate::ColumnType::Text,
                            ))),
                        }
                    };
                    (expr, true)
                }
            };
            ProjectionPlan {
                expr,
                alias: renamed.then(|| (*name).to_owned()),
            }
        })
        .collect();
    block.from = Some(join_catalog(
        source,
        crate::catalog::VirtualRelation::PgDatabase,
        "d",
        column(alias, "datid"),
    ));
}
