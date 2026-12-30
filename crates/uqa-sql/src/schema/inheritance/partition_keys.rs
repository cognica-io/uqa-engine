//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` partition key validation. `transformPartitionSpec` analyzes every key expression first; `ComputePartitionAttrs` then checks each key in order for missing, system and generated columns, mutable functions, and constant expressions.

use super::InheritanceContext;
use crate::ast::{ColumnDef, CreateTable, Expr, PartitionStrategy};
use crate::catalog::{work::ReferenceWork, CatalogWork};
use crate::schema::columns::POSTGRES_SYSTEM_COLUMNS;
use crate::schema::dependencies::{observe_schema_expression, SchemaObserver};
use crate::semantics::partition::{partition_key_type, validate_partition_key_type};
use crate::SQLError;
use std::collections::BTreeSet;

/// `PARTITION_MAX_KEYS`.
pub(crate) const PARTITION_MAX_KEYS: usize = 32;

pub(super) fn validate_partition_keys(
    context: &InheritanceContext<'_>,
    bindings: &dyn crate::semantics::conflict::InferenceBindingScope,
    table: &mut CreateTable,
) -> Result<(), SQLError> {
    let Some(spec) = table.hierarchy.partition_spec.as_mut() else {
        return Ok(());
    };
    if spec.keys.len() > PARTITION_MAX_KEYS {
        return Err(error(
            "54011",
            &format!("cannot partition using more than {PARTITION_MAX_KEYS} columns"),
        ));
    }
    // `transformPartitionSpec` counts the key columns before it resolves any of them.
    if spec.strategy == PartitionStrategy::List && spec.keys.len() != 1 {
        return Err(error(
            "42P17",
            "cannot use \"list\" partition strategy with more than one column",
        ));
    }
    let mut regroles = crate::catalog::regrole_dependencies::StoredRegroleConstants::default();
    let declarations = std::mem::take(&mut table.partition_key_collations);
    let mut expressions = Vec::with_capacity(spec.keys.len());
    let mut analysis = None;
    for key in &mut spec.keys {
        if !matches!(key, Expr::Column(_)) {
            let (scope, schema) = match &mut analysis {
                Some(input) => input,
                entry @ None => entry.insert((
                    bindings.binding_scope()?,
                    crate::schema::expressions::row_schema(&table.columns),
                )),
            };
            let mut plan = crate::plan::ExpressionPlan::lower(key.clone());
            crate::binding::analyze_schema_expression(
                context.partitions.schema,
                &mut plan,
                schema,
                &scope.context(),
                crate::binding::SchemaExpressionKind::PartitionKey,
            )?;
            regroles.collect_scalar_expression(&plan.scalar);
        }
        expressions.push(crate::catalog::collations::expression::take_key_collation(
            key,
            context.partitions.types,
            |operand| partition_key_type(context.partitions.types, operand, &table.columns),
        )?);
    }
    let mut collations = Vec::with_capacity(spec.keys.len());
    for (position, (key, expression)) in spec.keys.iter_mut().zip(expressions).enumerate() {
        let natural = match &mut *key {
            Expr::Column(name) => {
                let column = check_column_key(&table.columns, name)?;
                u32::try_from(crate::catalog::collations::declarations::column_oid(column))
                    .map_err(|_| SQLError::Internal("invalid partition column collation".into()))?
            }
            expression => {
                let planned = check_expression_key(context, &table.columns, expression)?;
                *expression = planned.expression;
                planned.collation
            }
        };
        let ty = partition_key_type(context.partitions.types, key, &table.columns)?;
        let oid = if let Some(Some(name)) = declarations.get(position) {
            crate::catalog::collations::declarations::select(
                context.partitions.types,
                &ty,
                Some(name),
            )?
        } else {
            expression
                .or_else(|| {
                    spec.collations
                        .get(position)
                        .filter(|selection| selection.overrides_collation)
                        .map(|selection| selection.oid)
                })
                .unwrap_or(natural)
        };
        collations.push(crate::ast::PartitionKeyCollation {
            oid,
            overrides_collation: oid != natural,
        });
        validate_partition_key_type(spec.strategy, &ty)?;
    }
    spec.collations = collations;
    regroles.reject(context.roles)
}

fn check_column_key<'a>(columns: &'a [ColumnDef], name: &str) -> Result<&'a ColumnDef, SQLError> {
    crate::catalog::work::inline(check_column_key_with_work(
        columns,
        name,
        &mut ReferenceWork {
            control: &uqa_core::memory::ProductionControl::uncontrolled(),
            work: &mut (),
        },
    ))
}

async fn check_column_key_with_work<'a, W: CatalogWork + Send>(
    columns: &'a [ColumnDef],
    name: &str,
    input: &mut ReferenceWork<'_, '_, W>,
) -> Result<&'a ColumnDef, SQLError> {
    input.control.check()?;
    if POSTGRES_SYSTEM_COLUMNS.contains(&name) {
        return Err(error(
            "42P17",
            &format!("cannot use system column \"{name}\" in partition key"),
        ));
    }
    let column = super::find_column(columns, name, input)
        .await?
        .ok_or_else(|| {
            error(
                "42703",
                &format!("column \"{name}\" named in partition key does not exist"),
            )
        })?;
    if column.generated.is_some() {
        return Err(generated_column_key(name));
    }
    Ok(column)
}

/// Captured keys retain structural column restrictions without reapplying the declaration-time volatility of their selected functions.
pub(crate) async fn validate_stored_key_references<W: CatalogWork + Send>(
    expression: &Expr,
    columns: &[ColumnDef],
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut W,
) -> Result<(), SQLError> {
    let mut keys = StoredKeys {
        columns,
        control,
        referenced: false,
    };
    observe_schema_expression(expression, control, work, &mut keys).await?;
    if !keys.referenced {
        return Err(error(
            "42P17",
            "cannot use constant expression as partition key",
        ));
    }
    Ok(())
}

struct StoredKeys<'a, 'c> {
    columns: &'a [ColumnDef],
    control: &'a uqa_core::memory::ProductionControl<'c>,
    referenced: bool,
}

impl SchemaObserver for StoredKeys<'_, '_> {
    async fn expression<W: CatalogWork + Send>(
        &mut self,
        node: &Expr,
        work: &mut W,
    ) -> Result<(), SQLError> {
        if let Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } = node {
            check_column_key_with_work(
                self.columns,
                name,
                &mut ReferenceWork {
                    control: self.control,
                    work,
                },
            )
            .await?;
            self.referenced = true;
        }
        Ok(())
    }
}

fn check_expression_key(
    context: &InheritanceContext<'_>,
    columns: &[ColumnDef],
    expression: &Expr,
) -> Result<crate::schema::expressions::PlannedSchemaExpression, SQLError> {
    let scalar = crate::plan::ExpressionPlan::lower(expression.clone()).scalar;
    let mut referenced = BTreeSet::new();
    scalar.collect_columns(&mut referenced);
    if referenced
        .iter()
        .any(|name| POSTGRES_SYSTEM_COLUMNS.contains(&name.as_str()))
    {
        return Err(error(
            "42P17",
            "partition key expressions cannot contain system column references",
        ));
    }
    for name in &referenced {
        if columns
            .iter()
            .any(|column| column.name == *name && column.generated.is_some())
        {
            return Err(generated_column_key(name));
        }
    }
    let planned = context
        .partitions
        .schema
        .plan_schema_expression(expression, &crate::schema::expressions::row_schema(columns))?;
    if !planned.immutable {
        return Err(error(
            "42P17",
            "functions in partition key expression must be marked IMMUTABLE",
        ));
    }
    if planned.constant {
        return Err(error(
            "42P17",
            "cannot use constant expression as partition key",
        ));
    }
    Ok(planned)
}

fn generated_column_key(name: &str) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42P17".into(),
        message: "cannot use generated column in partition key".into(),
        detail: Some(format!("Column \"{name}\" is a generated column.")),
        hint: None,
    }
}

fn error(sqlstate: &str, message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message: message.into(),
    }
}
