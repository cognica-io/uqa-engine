//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Convert a JSON field with the target column's input function and retain
//! existing values for absent fields of a supplied base record.

use super::super::{cast_json_value_with_control, lexical_access};
use crate::{
    error::{Result, SQLError},
    expr::{composites, EngineHook},
    ColumnType,
};
use uqa_core::{
    json::{JSONStringPolicy, JSONToken},
    memory::{Produced, ProductionControl, ProductionVec},
    ArrayValue, Value,
};

#[derive(Clone, Copy)]
struct Member<'a> {
    token: JSONToken<'a>,
    text: &'a str,
}

pub(super) struct Fields<'a>(Produced<Vec<(String, Member<'a>)>>);

impl<'a> Fields<'a> {
    pub(super) fn read(source: &'a str, control: &ProductionControl<'_>) -> Result<Self> {
        let mut fields = ProductionVec::new(*control);
        lexical_access::visit_members(
            source,
            JSONStringPolicy::NulFreeText,
            control,
            |token| match token {
                JSONToken::StartObject => Ok(JSONToken::EndObject),
                JSONToken::StartArray => {
                    Err(super::invalid("cannot call populate_composite on an array"))
                }
                _ => Err(super::invalid("cannot call populate_composite on a scalar")),
            },
            |key, token, text| {
                let (key, memory) = key
                    .ok_or_else(|| SQLError::Internal("missing JSON field name".into()))?
                    .into_parts();
                fields.push_produced(control.finish((key, Member { token, text }), memory)?)?;
                Ok(())
            },
        )?;
        Ok(Self(fields.finish()?))
    }

    fn lookup(&self, name: &str) -> Option<Member<'a>> {
        self.0
            .iter()
            .rev()
            .find_map(|(key, text)| (key == name).then_some(*text))
    }
}

pub(super) struct Conversion<'a, 'c> {
    pub engine: &'a dyn EngineHook,
    pub control: &'a ProductionControl<'c>,
}

impl Conversion<'_, '_> {
    pub fn field(
        &self,
        fields: Option<&Fields<'_>>,
        name: &str,
        ty: &ColumnType,
        base: Option<&Value>,
    ) -> Result<Produced<Value>> {
        self.control.check()?;
        let source = fields.and_then(|object| object.lookup(name));
        let previous = match base {
            Some(Value::Record(record)) => record
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, v)| self.control.copy_value(v))
                .transpose()?,
            Some(Value::Datum(datum)) => {
                Some(crate::expr::datums::read_composite_field_with_control(
                    datum,
                    name,
                    self.engine.composite_types(),
                    self.control,
                )?)
            }
            _ => None,
        };
        if source.is_none() {
            if let Some(value) = previous {
                return Ok(value);
            }
        }
        self.convert(source, ty, previous.as_deref(), name)
    }

    /// Anonymous constructors retain the source typmods and the default ROW
    /// field names, even when a caller supplies different column labels.
    pub fn anonymous(
        &self,
        fields: Option<&Fields<'_>>,
        row: &uqa_core::RowValue,
        target: Option<&[ColumnType]>,
    ) -> Result<Produced<Vec<Value>>> {
        use crate::routines::result_check::{validate_record_field, validate_record_width};
        let control = self.control;
        if let Some(types) = target {
            validate_record_width(row.values().len(), types.len())?;
        }
        let catalog = crate::expr::EngineValueCatalog(self.engine);
        let mut values = ProductionVec::new(*control);
        let source = row
            .field_types()
            .ok_or_else(|| SQLError::Internal("anonymous row has no field descriptor".into()))?;
        for (index, field) in source.iter().enumerate() {
            control.check()?;
            let ty = crate::expr::value_catalog::field_type_with_control(
                field.oid,
                field.type_modifier,
                Some(&catalog),
                control,
            )?;
            if let Some(types) = target {
                validate_record_field(
                    index,
                    Some(&ty),
                    &types[index],
                    Some(&catalog),
                    |ty| Ok(ty.display_name()),
                    control,
                )?;
            }
            let key = control.format(format_args!("{}", composites::AnonymousFieldName(index)))?;
            let original = &row.values()[index];
            let value = if let Some(item) = fields.and_then(|fields| fields.lookup(&key)) {
                self.convert(Some(item), &ty, Some(original), &key)?
            } else {
                control.copy_value(original)?
            };
            values.push_produced(value)?;
        }
        Ok(values.finish()?)
    }

    pub fn named(
        &self,
        fields: &Fields<'_>,
        descriptor: &composites::CompositeTypeDescriptor,
        base: Option<&Value>,
    ) -> Result<Produced<Value>> {
        composites::constructor::construct_current_with_control(
            descriptor,
            self.engine.composite_types(),
            self.control,
            |index| {
                let attr = &descriptor.attributes[index];
                self.field(Some(fields), &attr.name, &attr.ty, base)
            },
        )
    }

    fn convert(
        &self,
        source: Option<Member<'_>>,
        ty: &ColumnType,
        base: Option<&Value>,
        name: &str,
    ) -> Result<Produced<Value>> {
        let control = self.control;
        control.check()?;
        let Some(Member { token, text }) = source.filter(|member| member.token != JSONToken::Null)
        else {
            return crate::expr::read_postgres_text_with_control(None, ty, self.engine, control);
        };
        if let ColumnType::Domain { base: inner, .. } = ty {
            let value = self.convert(source, inner, base, name)?;
            return self
                .engine
                .cast_domain_with_control(&value, None, ty, control)?
                .ok_or_else(|| SQLError::Internal("unresolved record column domain".into()));
        }
        if matches!(ty, ColumnType::JSON | ColumnType::JSONB) {
            let raw = lexical_access::render(text, false, control)?;
            return if matches!(ty, ColumnType::JSONB) {
                cast_json_value_with_control(&raw, true, control)
            } else {
                Ok(raw)
            };
        }
        if !matches!(token, JSONToken::String(_)) {
            if let ColumnType::Array(element) = ty {
                return self.array(
                    text,
                    element,
                    name,
                    [0; crate::ast::MAX_ARRAY_SUBSCRIPT_DIMENSIONS],
                    0,
                );
            }
            if let Some(reference) = ty.composite_reference() {
                let descriptor = composites::descriptor_with_control(
                    self.engine.composite_types(),
                    reference.oid,
                    control,
                )?;
                let fields = Fields::read(text, control)?;
                return self.named(&fields, &descriptor, base);
            }
        }
        let rendered = lexical_access::render(text, true, control)?;
        let Value::Str(value) = &*rendered else {
            return Err(SQLError::Internal(
                "JSON field text was not a string".into(),
            ));
        };
        crate::expr::read_postgres_text_with_control(Some(value), ty, self.engine, control)
    }

    fn array(
        &self,
        text: &str,
        element: &ColumnType,
        name: &str,
        path: [usize; crate::ast::MAX_ARRAY_SUBSCRIPT_DIMENSIONS],
        depth: usize,
    ) -> Result<Produced<Value>> {
        let control = self.control;
        crate::ast::validate_array_dimensions(depth + 1)?;
        let mut nested = None;
        let mut values = ProductionVec::new(*control);
        lexical_access::visit_members(
            text,
            JSONStringPolicy::NulFreeText,
            control,
            |token| match token {
                JSONToken::StartArray => Ok(JSONToken::EndArray),
                _ => Err(expected_array(name, &path[..depth])),
            },
            |_, token, item| {
                let is_array = token == JSONToken::StartArray;
                let value = if *nested.get_or_insert(is_array) {
                    let mut child = path;
                    child[depth] = values.len();
                    self.array(item, element, name, child, depth + 1)?
                } else {
                    self.convert(Some(Member { token, text: item }), element, None, name)?
                };
                values.push_produced(value)?;
                Ok(())
            },
        )?;
        let (array, memory) = ArrayValue::try_new_with_control(values.finish()?, control)?
            .ok_or_else(|| SQLError::Diagnostic {
                sqlstate: "22P02".into(),
                message: "malformed JSON array".into(),
                detail: Some(crate::expr::casting::ARRAY_SHAPE_DETAIL.into()),
                hint: None,
            })?
            .into_parts();
        let array = if depth == 0 && array.dimensions().contains(&0) {
            ArrayValue::try_new(Vec::new()).expect("valid empty array")
        } else {
            array
        };
        let oid = u32::try_from(crate::catalog::type_metadata::pg_type_oid(element)).ok();
        Ok(control.finish(Value::Array(array.with_element_type_oid(oid)), memory)?)
    }
}

fn expected_array(name: &str, path: &[usize]) -> SQLError {
    use std::fmt::Write;
    let hint = if path.is_empty() {
        format!("See the value of key \"{name}\".")
    } else {
        let mut location = String::new();
        for index in path {
            write!(&mut location, "[{index}]").expect("format array element");
        }
        format!("See the array element {location} of key \"{name}\".")
    };
    SQLError::Diagnostic {
        sqlstate: "22P02".into(),
        message: "expected JSON array".into(),
        detail: None,
        hint: Some(hint),
    }
}
