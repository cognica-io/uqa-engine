//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bound query definitions for catalog views over backend observation functions.

use crate::catalog::{
    backend_progress::view as progress, operators::OperandType, record_function::CatalogRecord,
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
        let operation = CatalogRecord::by_oid(i64::from(self.routine.oid))
            .expect("backend observation routine");
        let binding = routine_binding(
            self.routine,
            crate::ast::FunctionDispatch::CatalogRecord(operation),
        );
        let args = match self.projection {
            RecordProjection::Fields => Vec::new(),
            RecordProjection::Activity(_) => {
                vec![typed(uqa_core::Value::Null, crate::ColumnType::Integer)]
            }
            RecordProjection::Progress(view) => vec![typed(
                uqa_core::Value::Str(view.command.name().into()),
                crate::ColumnType::Text,
            )],
        };
        let source = SourcePlan::Function {
            binding: Some(binding),
            name: name.into(),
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
            RecordProjection::Progress(view) => {
                project_progress(&mut block, source, self.alias, view);
            }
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

fn routine_binding(
    routine: crate::catalog::builtin_routines::BuiltinRoutineIdentity,
    dispatch: crate::ast::FunctionDispatch,
) -> crate::ast::FunctionBinding {
    let name = format!("{}.{}", crate::catalog::PG_CATALOG_SCHEMA, routine.name);
    let mut binding =
        crate::ast::FunctionBinding::builtin_with_oid(name, Some(routine.nonzero_oid()), None);
    binding.dispatch = Some(dispatch);
    binding.argument_types = routine
        .argument_types
        .iter()
        .map(|&oid| {
            OperandType::from_oid(u32::try_from(oid).expect("catalog OID"))
                .expect("bootstrap signature")
                .catalog_name()
                .to_owned()
        })
        .collect();
    binding
}

fn typed(value: uqa_core::Value, ty: crate::ColumnType) -> ScalarExpr {
    cast(ScalarExpr::Literal(value), ty)
}

fn cast(expr: ScalarExpr, ty: crate::ColumnType) -> ScalarExpr {
    ScalarExpr::Cast {
        expr: Box::new(expr),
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
            scan_column_aliases: Vec::new(),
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

fn project_progress(
    block: &mut QueryBlockPlan,
    source: SourcePlan,
    alias: &str,
    view: progress::View,
) {
    use progress::Column;
    block.projections = view
        .columns
        .iter()
        .map(|&field| {
            let name = field.name();
            let (expr, renamed) = match field {
                Column::PID | Column::DatabaseOID | Column::RelationOID => {
                    (column(alias, name), false)
                }
                Column::DatabaseName => (column("d", name), false),
                Column::IndexBuildPhase => (index_build_phase_expression(alias), true),
                Column::Parameter { index, output, .. } => {
                    let value = column(alias, progress::parameter_name(index));
                    (progress_expression(value, output), true)
                }
            };
            ProjectionPlan {
                expr,
                alias: renamed.then(|| name.to_owned()),
            }
        })
        .collect();
    block.from = Some(
        if view
            .columns
            .iter()
            .any(|field| matches!(field, Column::DatabaseName))
        {
            join_catalog(
                source,
                crate::catalog::VirtualRelation::PgDatabase,
                "d",
                column(alias, "datid"),
            )
        } else {
            source
        },
    );
}

fn index_build_phase_expression(alias: &str) -> ScalarExpr {
    use crate::ast::{
        ConditionalExpression, FunctionBinding, FunctionCallSyntax, FunctionDispatch,
    };
    use crate::catalog::{
        access_methods::INDEX_BUILD_PHASE_NAME,
        backend_progress::create_index::{Parameter, Phase, PHASES},
    };
    use crate::ColumnType;
    use uqa_core::Value;

    fn call(binding: FunctionBinding, args: Vec<ScalarExpr>) -> ScalarExpr {
        ScalarExpr::Func {
            name: binding.name.to_string().into(),
            binding: Some(binding),
            args,
            distinct: false,
            order_by: Vec::new(),
            order_syntax: FunctionCallSyntax::default(),
            filter: None,
        }
    }
    let parameter =
        |parameter: Parameter| column(alias, progress::parameter_name(parameter as usize));
    let text = |value: &str| typed(Value::Str(value.into()), ColumnType::Text);
    let concatenate = |left, right| {
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        let binding = crate::type_resolution::concatenation::select(
            Some(&ColumnType::Text),
            Some(&ColumnType::Text),
            &control,
        )
        .expect("text concatenation")
        .binding(&control)
        .expect("bootstrap operator")
        .into_uncontrolled()
        .expect("static expression");
        call(binding, vec![left, right])
    };
    let when = PHASES
        .iter()
        .map(|&(phase, label)| {
            let mut output = text(label);
            if phase == Phase::Build {
                let name = call(
                    routine_binding(
                        INDEX_BUILD_PHASE_NAME.identity(),
                        FunctionDispatch::IndexBuildPhaseName,
                    ),
                    vec![
                        cast(parameter(Parameter::AccessMethodOID), ColumnType::Oid),
                        parameter(Parameter::Subphase),
                    ],
                );
                let suffix = call(
                    FunctionBinding::dispatched(FunctionDispatch::Conditional(
                        ConditionalExpression::Coalesce,
                    )),
                    vec![concatenate(text(": "), name), text("")],
                );
                output = concatenate(output, suffix);
            }
            (ScalarExpr::Literal(Value::Int(phase as i64)), output)
        })
        .collect();
    ScalarExpr::Case {
        base: Some(Box::new(parameter(Parameter::Phase))),
        when,
        else_branch: Some(Box::new(typed(Value::Null, ColumnType::Text))),
    }
}

fn progress_expression(value: ScalarExpr, output: progress::Output) -> ScalarExpr {
    use progress::Output;
    use uqa_core::Value;
    match output {
        Output::Counter => value,
        Output::NullableCounter(missing) => ScalarExpr::Case {
            base: Some(Box::new(value.clone())),
            when: vec![(
                typed(Value::Int(i64::from(missing)), crate::ColumnType::Integer),
                typed(Value::Null, crate::ColumnType::BigInteger),
            )],
            else_branch: Some(Box::new(value)),
        },
        Output::OID => cast(value, crate::ColumnType::Oid),
        Output::Labels(labels) => ScalarExpr::Case {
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
            else_branch: Some(Box::new(typed(Value::Null, crate::ColumnType::Text))),
        },
        Output::Milliseconds => ScalarExpr::Binary {
            op: crate::ast::BinaryOp::Divide,
            lhs: Box::new(cast(value, crate::ColumnType::DoublePrecision)),
            rhs: Box::new(typed(
                Value::Int(i64::from(progress::NANOSECONDS_PER_MILLISECOND)),
                crate::ColumnType::DoublePrecision,
            )),
        },
    }
}
