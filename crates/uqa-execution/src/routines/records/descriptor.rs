//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A procedural record keeps its assignment-time field layout and original tuple.

use std::sync::Arc;
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::expr::composites::AnonymousFieldName;
use uqa_sql::{
    expr::{
        composites::{CompositeTypeCatalog, CompositeTypeDescriptor},
        EngineHook, EngineValueCatalog, SQLRecordView,
    },
    RowSchema, SQLError,
};

#[derive(Clone)]
pub(in crate::routines) struct RecordVariableDescriptor {
    pub schema: RowSchema,
    physical: Option<Arc<CompositeTypeDescriptor>>,
}

impl From<RowSchema> for RecordVariableDescriptor {
    fn from(schema: RowSchema) -> Self {
        Self {
            schema,
            physical: None,
        }
    }
}

impl RecordVariableDescriptor {
    pub(in crate::routines) fn from_physical(physical: Arc<CompositeTypeDescriptor>) -> Self {
        let schema = RowSchema::with_column_metadata(
            None,
            physical.attributes.iter().map(|attribute| {
                (
                    attribute.name.clone(),
                    Some(attribute.ty.clone()),
                    attribute.collation_oid,
                )
            }),
        );
        Self {
            schema,
            physical: Some(physical),
        }
    }

    pub fn bind(
        value: Value,
        source: Option<&uqa_sql::ColumnType>,
        schema: Option<RowSchema>,
        declared_type_oid: Option<u32>,
        engine: &dyn uqa_sql::assignment::routines::RoutineValueContext,
    ) -> Result<(Value, Option<Self>), SQLError> {
        let Some(oid) = declared_type_oid else {
            return Self::bind_anonymous(value, schema, engine);
        };
        let target = uqa_sql::expr::composites::descriptor(engine.composite_types(), oid)?;
        if matches!(value, Value::Null) {
            return Ok((value, Some(Self::from_physical(target))));
        }
        let same_row_type = match &value {
            Value::Datum(datum) => datum.type_oid() == oid,
            Value::Record(record) => record.type_oid() == Some(oid),
            _ => false,
        };
        if same_row_type {
            return Self::bind_anonymous(value, schema, engine);
        }
        let composite = match &value {
            Value::Row(_) | Value::Record(_) => true,
            Value::Datum(datum) => uqa_sql::expr::composites::datum_is_composite(datum, engine)?,
            _ => false,
        };
        if !composite {
            let inferred;
            let ty = if let Some(ty) = source {
                ty
            } else {
                inferred = uqa_sql::routines::invocation::runtime_column_type(
                    &value,
                    Some(&EngineValueCatalog(engine)),
                )?
                .unwrap_or(uqa_sql::ColumnType::Pseudo(
                    uqa_sql::ast::ExpressionPseudoType::Unknown,
                ));
                &inferred
            };
            let text = uqa_sql::result::format_postgres_text(&value, ty, Some(engine))?;
            let converted = uqa_sql::expr::composites::composite_from_text(engine, &text, oid)?;
            return Self::bind_anonymous(converted, schema, engine);
        }
        let control = ProductionControl::uncontrolled();
        let catalog = EngineValueCatalog(engine);
        let view = SQLRecordView::new(&value, source, Some(&catalog), &control)?;
        let record = uqa_sql::expr::composites::constructor::construct_current_with_control(
            &target,
            engine.composite_types(),
            &control,
            |index| {
                let field = view
                    .field_with_control(index, Some(&catalog), &control)?
                    .map(|field| {
                        field
                            .into_uncontrolled()
                            .expect("procedural assignment field")
                    });
                let (value, ty) = match field {
                    Some(uqa_sql::SQLParam::TypedScalar { value, ty }) => (value, Some(ty)),
                    Some(uqa_sql::SQLParam::Scalar(value)) => (value, None),
                    None => (Value::Null, None),
                    _ => unreachable!("record fields are scalar"),
                };
                let source = ty
                    .as_ref()
                    .or_else(|| schema.as_ref().and_then(|s| s.column_type(index)));
                uqa_sql::assignment::conversion::coerce_assignment_value_with_control(
                    engine,
                    control.retain_external_value(value)?,
                    &target.attributes[index].ty,
                    source,
                    &control,
                )
            },
        )?;
        let value = target
            .expand_record_with_control(&record, &control)?
            .into_uncontrolled()
            .expect("declared record assignment");
        Ok((value, Some(Self::from_physical(target))))
    }

    fn bind_anonymous(
        value: Value,
        schema: Option<RowSchema>,
        engine: &dyn EngineHook,
    ) -> Result<(Value, Option<Self>), SQLError> {
        match value {
            Value::Datum(ref datum)
                if uqa_sql::expr::composites::datum_is_composite(datum, engine)? =>
            {
                let control = ProductionControl::uncontrolled();
                let catalog = EngineValueCatalog(engine);
                let physical = if let Some(descriptor) =
                    CompositeTypeDescriptor::expanded_with_control(datum, Some(&catalog), &control)?
                {
                    Arc::new(
                        descriptor
                            .into_uncontrolled()
                            .expect("procedural record descriptor"),
                    )
                } else {
                    SQLRecordView::new(&value, None, Some(&catalog), &control)?
                        .into_descriptor()
                        .expect("physical record descriptor")
                };
                // Each assigned variable owns its expanded record while the flat tuple can be shared.
                let tuple = Value::Datum(datum.clone().without_record_fields());
                Ok((
                    physical
                        .expand_record_with_control(&tuple, &control)?
                        .into_uncontrolled()
                        .expect("procedural expanded record"),
                    Some(Self::from_physical(physical)),
                ))
            }
            Value::Record(record) if record.type_oid().is_some() => {
                let oid = record.type_oid().expect("named record");
                let descriptor =
                    uqa_sql::expr::composites::descriptor(engine.composite_types(), oid)?;
                Ok((
                    Value::Record(record.into_assigned_record()),
                    Some(Self::from_physical(descriptor)),
                ))
            }
            Value::Record(_) | Value::Null => Ok((value, schema.map(Self::from))),
            Value::Row(row) => {
                let value = Value::Record(
                    row.into_values()
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| (AnonymousFieldName(index).to_string(), value))
                        .collect::<Vec<_>>()
                        .into(),
                );
                Ok((value, schema.map(Self::from)))
            }
            _ => Err(SQLError::Routine {
                sqlstate: "42804".into(),
                message: "cannot assign non-composite value to a record variable".into(),
            }),
        }
    }

    pub fn type_oid(&self) -> Option<u32> {
        self.physical.as_ref().map(|descriptor| descriptor.type_oid)
    }

    pub fn field_index(&self, field: &str) -> Option<usize> {
        self.schema.columns().iter().position(|name| name == field)
    }

    pub fn read_field(&self, value: &Value, field: &str) -> Result<Option<Value>, SQLError> {
        if self.field_index(field).is_none() {
            return Ok(None);
        }
        let Value::Datum(datum) = value else {
            return Ok(None);
        };
        uqa_sql::expr::datums::read_composite_field_with_control(
            datum,
            field,
            Some(self),
            &ProductionControl::uncontrolled(),
        )
        .map(|value| Some(value.into_uncontrolled().expect("procedural record field")))
    }

    pub fn replace_field(
        &self,
        record: &Value,
        field: &str,
        value: &Value,
        engine: &dyn EngineHook,
    ) -> Result<Value, SQLError> {
        let descriptor = self.physical.as_ref().ok_or_else(|| {
            SQLError::Internal("physical record has no assignment descriptor".into())
        })?;
        let control = ProductionControl::uncontrolled();
        uqa_sql::expr::composites::constructor::construct_current_with_control(
            descriptor,
            engine.composite_types(),
            &control,
            |index| {
                let name = &descriptor.attributes[index].name;
                let value = if name == field {
                    value.clone()
                } else {
                    self.read_field(record, name)?
                        .expect("assigned record field")
                };
                Ok(control.retain_external_value(value)?)
            },
        )
        .and_then(|value| {
            descriptor
                .expand_record_with_control(&value, &control)
                .map(|value| {
                    value
                        .into_uncontrolled()
                        .expect("procedural record assignment")
                })
        })
    }
}

impl CompositeTypeCatalog for RecordVariableDescriptor {
    fn composite_type(&self, oid: u32) -> Result<Option<Arc<CompositeTypeDescriptor>>, SQLError> {
        Ok(self
            .physical
            .as_ref()
            .filter(|descriptor| descriptor.type_oid == oid)
            .cloned())
    }
}
