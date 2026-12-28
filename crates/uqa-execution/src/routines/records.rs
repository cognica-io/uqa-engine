//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Runtime record descriptors and positional trigger-result validation.

use super::{
    ColumnType, Expr, Interpreter, PLpgSQLDatum, PLpgSQLExpression, PLpgSQLReturnValue,
    RoutineOutcome, SQLError, TriggerRoutineContext, Value,
};

mod descriptor;
pub(super) use descriptor::RecordVariableDescriptor;

/// Both the return descriptor and the value belong to the same prepared expression.
pub(super) enum PreparedReturn {
    Expression(super::preparation::SharedFragment),
    Datum(usize),
}

impl<'a> Interpreter<'a> {
    pub(super) fn set_record_target(
        &mut self,
        catalog: &'a dyn uqa_sql::routines::declaration::RoutineTypeCatalog,
        target: Option<&[uqa_sql::routines::result_check::SQLFunctionResultColumn]>,
    ) {
        self.record_target = target.map(|columns| super::RecordReturnTarget {
            catalog,
            columns: columns.to_vec(),
        });
    }

    pub(super) fn validate_record_return(
        &self,
        value: &Value,
        declared: Option<&[Option<ColumnType>]>,
    ) -> Result<(), SQLError> {
        let Some(target) = &self.record_target else {
            return Ok(());
        };
        if matches!(value, Value::Null) {
            return Ok(());
        }
        if let Value::Row(row) = value {
            if let Some(fields) = row.field_types() {
                return uqa_sql::routines::result_check::validate_procedural_record_identity(
                    target.catalog,
                    fields,
                    &target.columns,
                );
            }
        }
        let inferred;
        let source = if let Some(declared) = declared {
            declared
        } else {
            let infer = |value: &Value| {
                uqa_sql::routines::invocation::record_column_type_in(target.catalog, value)
            };
            inferred = match value {
                Value::Row(row) => row.iter().map(infer).collect::<Result<Vec<_>, _>>()?,
                Value::Record(fields) => fields
                    .iter()
                    .map(|(_, value)| infer(value))
                    .collect::<Result<Vec<_>, _>>()?,
                _ => vec![infer(value)?],
            };
            &inferred
        };
        uqa_sql::routines::result_check::validate_anonymous_record_result(
            target.catalog,
            source,
            &target.columns,
            None,
        )
    }
    pub(super) fn datum_type(&self, index: usize) -> Result<Option<ColumnType>, SQLError> {
        self.resolver().datum_type(index)
    }

    pub(super) fn record_expression_schema(
        &self,
        expression: &PLpgSQLExpression,
    ) -> Result<Option<uqa_sql::RowSchema>, SQLError> {
        let prepared = self.prepare_expression(expression)?;
        self.prepared_record_schema(&prepared)
    }

    fn prepared_record_schema(
        &self,
        prepared: &super::preparation::PreparedFragment,
    ) -> Result<Option<uqa_sql::RowSchema>, SQLError> {
        if let Some(schema) = self.raw_record_expression_schema(prepared.expression()?)? {
            return Ok(Some(schema));
        }
        if let Some(fields) = prepared.analysis.result.record_fields(0) {
            return Ok(Some(uqa_sql::RowSchema::with_types(
                (0..fields.len())
                    .map(|i| uqa_sql::expr::composites::AnonymousFieldName(i).to_string())
                    .collect(),
                fields.to_vec(),
            )));
        }
        Ok(None)
    }

    fn raw_record_expression_schema(
        &self,
        expr: &Expr,
    ) -> Result<Option<uqa_sql::RowSchema>, SQLError> {
        match expr {
            Expr::Column(name) | Expr::QualifiedStar(name) => {
                Ok(self.resolver().lookup(name).and_then(|index| {
                    self.record_descriptors
                        .get(&index)
                        .map(|descriptor| descriptor.schema.clone())
                }))
            }
            Expr::Cast { expr, ty, .. }
                if matches!(
                    self.services.expressions.catalog_column_type(ty),
                    Some(ColumnType::Record)
                ) =>
            {
                self.raw_record_expression_schema(expr)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn prepare_return(
        &self,
        value: &PLpgSQLReturnValue,
    ) -> Result<PreparedReturn, SQLError> {
        match value {
            PLpgSQLReturnValue::Expr(expr) => self
                .prepare_expression(expr)
                .map(PreparedReturn::Expression),
            PLpgSQLReturnValue::Datum(index) => Ok(PreparedReturn::Datum(*index)),
        }
    }

    pub(super) fn return_record_types(
        &self,
        value: &PreparedReturn,
    ) -> Result<Option<Vec<Option<ColumnType>>>, SQLError> {
        match value {
            PreparedReturn::Expression(prepared) => Ok(self
                .prepared_record_schema(prepared)?
                .map(|schema| schema.column_types().to_vec())),
            PreparedReturn::Datum(index) => match &self.datums[*index] {
                PLpgSQLDatum::Row { fields } => Ok(Some(
                    fields
                        .iter()
                        .map(|field| self.datum_type(field.varno))
                        .collect::<Result<_, _>>()?,
                )),
                _ => Ok(self
                    .record_descriptors
                    .get(index)
                    .map(|descriptor| descriptor.schema.column_types().to_vec())),
            },
        }
    }

    pub(super) fn return_value_type(
        &self,
        value: &PreparedReturn,
    ) -> Result<Option<ColumnType>, SQLError> {
        match value {
            PreparedReturn::Expression(prepared) => Ok(prepared
                .analysis
                .result
                .column_types()
                .and_then(|types| types.first())
                .cloned()
                .flatten()),
            PreparedReturn::Datum(index) => self.datum_type(*index),
        }
    }
}

pub fn shape_trigger_outcome(
    outcome: RoutineOutcome,
    context: &TriggerRoutineContext,
    catalog: &dyn uqa_sql::routines::declaration::RoutineTypeCatalog,
) -> Result<Value, SQLError> {
    if !context.row || matches!(outcome.value, Value::Null) {
        return Ok(Value::Null);
    }
    let fields = match (&context.new, &context.old) {
        (Value::Record(fields), _) | (_, Value::Record(fields)) => fields,
        _ => return Err(trigger_shape_error()),
    };
    let attributes = &context.row_descriptor.attributes;
    if fields.len() != attributes.len() {
        return Err(trigger_shape_error());
    }
    let target = attributes
        .iter()
        .map(
            |attribute| uqa_sql::routines::result_check::SQLFunctionResultColumn {
                name: attribute.name.clone(),
                ty: attribute.ty.clone(),
            },
        )
        .collect::<Vec<_>>();
    let validate = |types: &[Option<ColumnType>]| {
        uqa_sql::routines::result_check::validate_trigger_record_result(catalog, types, &target)
    };
    let values = if let Some(values) = read_physical_record_fields(
        &outcome.value,
        catalog.composite_types(),
        |datum| {
            uqa_sql::expr::composites::datum_is_composite_with_lookup(datum, |oid| {
                Ok(uqa_sql::catalog::type_metadata::builtin_scalar_type(oid)
                    .map(std::borrow::Cow::Borrowed)
                    .or_else(|| {
                        catalog
                            .resolve_catalog_user_type_by_oid(oid)
                            .map(std::borrow::Cow::Owned)
                    }))
            })
        },
        validate,
    )? {
        values
    } else {
        let values = match outcome.value {
            Value::Record(fields) => fields.into_values(),
            Value::Row(row) => row.into_values(),
            _ => return Err(trigger_shape_error()),
        };
        let types = match outcome.anonymous_record_column_types {
            Some(types) => types,
            None => values
                .iter()
                .map(|value| uqa_sql::routines::invocation::record_column_type_in(catalog, value))
                .collect::<Result<Vec<_>, _>>()?,
        };
        if values.len() != types.len() {
            return Err(trigger_shape_error());
        }
        validate(&types)?;
        values
    };
    let record = uqa_core::RecordValue::from_shared_parts(values, fields.descriptor().clone())
        .map_err(|_| trigger_shape_error())?;
    Ok(Value::Record(record))
}

fn trigger_shape_error() -> SQLError {
    SQLError::Routine {
        sqlstate: "42804".into(),
        message: "returned row structure does not match the structure of the triggering table"
            .into(),
    }
}

pub(super) fn read_physical_record_fields(
    value: &Value,
    catalog: Option<&dyn uqa_sql::expr::composites::CompositeTypeCatalog>,
    is_composite: impl FnOnce(&uqa_core::DatumValue) -> Result<bool, SQLError>,
    validate: impl FnOnce(&[Option<ColumnType>]) -> Result<(), SQLError>,
) -> Result<Option<Vec<Value>>, SQLError> {
    let Value::Datum(datum) = value else {
        return Ok(None);
    };
    if !is_composite(datum)? {
        return Ok(None);
    }
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let view =
        uqa_sql::expr::SQLRecordView::with_composite_catalog(value, None, catalog, &control)?;
    let descriptor = view.descriptor().expect("physical record descriptor");
    validate(
        &descriptor
            .attributes
            .iter()
            .map(|attribute| Some(attribute.ty.clone()))
            .collect::<Vec<_>>(),
    )?;
    (0..view.len())
        .map(|index| {
            let field = view
                .field_with_control(index, None, &control)?
                .expect("record field index")
                .into_uncontrolled()
                .expect("routine field");
            match field {
                uqa_sql::SQLParam::Scalar(value) | uqa_sql::SQLParam::TypedScalar { value, .. } => {
                    Ok(value)
                }
                _ => unreachable!("record fields are scalar"),
            }
        })
        .collect::<Result<Vec<_>, SQLError>>()
        .map(Some)
}
