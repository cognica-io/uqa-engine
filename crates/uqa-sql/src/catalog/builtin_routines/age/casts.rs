//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The cast relation, `pg_proc` signature and invoking operation share each AGE declaration.

use super::{
    pg_type_oid, relation_oid, AGEBaseType, AGEFunction, ColumnType, LazyLock, AG_CATALOG_SCHEMA,
};
use crate::{
    ast::CastContext,
    catalog::casts::{CastConversion, CastKey, StoredCast},
    type_resolution::CastCatalogRow,
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    agtype::{self, CypherResultType as T},
    Value,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Type {
    Scalar(T),
    Array(T),
}
use Type::{Array as A, Scalar as S};

pub(super) fn output_type(ty: T) -> ColumnType {
    S(ty).column()
}

impl Type {
    fn column(self) -> ColumnType {
        match self {
            Self::Array(element) => ColumnType::Array(Box::new(Self::Scalar(element).column())),
            Self::Scalar(ty) => match ty {
                T::Int2 => ColumnType::SmallInteger,
                T::Int4 => ColumnType::Integer,
                T::Int8 => ColumnType::BigInteger,
                T::Boolean => ColumnType::Boolean,
                T::Float8 => ColumnType::DoublePrecision,
                T::Text => ColumnType::Text,
                T::JSON => ColumnType::JSON,
                T::JSONB => ColumnType::JSONB,
                T::GraphID => AGEBaseType::GraphID.column_type(),
                T::AGType => AGEBaseType::Value.column_type(),
                T::Vertex | T::Edge => crate::catalog::composite_type::age_composite(ty)
                    .expect("AGE entity definition")
                    .column_type(),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AGECast {
    pub(super) name: &'static str,
    source: Type,
    target: Type,
    pub(crate) context: CastContext,
}

use CastContext::{Assignment, Explicit, Implicit};
impl AGECast {
    const fn new(name: &'static str, source: Type, target: Type, context: CastContext) -> Self {
        Self {
            name,
            source,
            target,
            context,
        }
    }
    pub(crate) const ALL: &[Self] = &[
        Self::new("agtype_to_int8", S(T::AGType), S(T::Int8), Assignment),
        Self::new("agtype_to_bool", S(T::AGType), S(T::Boolean), Implicit),
        Self::new("agtype_to_float8", S(T::AGType), S(T::Float8), Explicit),
        Self::new("agtype_to_graphid", S(T::AGType), S(T::GraphID), Implicit),
        Self::new("agtype_to_int4", S(T::AGType), S(T::Int4), Explicit),
        Self::new("agtype_to_int4_array", S(T::AGType), A(T::Int4), Explicit),
        Self::new("agtype_to_json", S(T::AGType), S(T::JSON), Explicit),
        Self::new("agtype_to_jsonb", S(T::AGType), S(T::JSONB), Explicit),
        Self::new("agtype_to_int2", S(T::AGType), S(T::Int2), Explicit),
        Self::new("agtype_to_text", S(T::AGType), S(T::Text), Explicit),
        Self::new(
            "agtype_array_to_agtype",
            A(T::AGType),
            S(T::AGType),
            Explicit,
        ),
        Self::new("bool_to_agtype", S(T::Boolean), S(T::AGType), Explicit),
        Self::new("vertex_to_agtype", S(T::Vertex), S(T::AGType), Implicit),
        Self::new("vertex_to_json", S(T::Vertex), S(T::JSON), Explicit),
        Self::new("vertex_to_jsonb", S(T::Vertex), S(T::JSONB), Explicit),
        Self::new("edge_to_agtype", S(T::Edge), S(T::AGType), Implicit),
        Self::new("edge_to_json", S(T::Edge), S(T::JSON), Explicit),
        Self::new("edge_to_jsonb", S(T::Edge), S(T::JSONB), Explicit),
        Self::new("float8_to_agtype", S(T::Float8), S(T::AGType), Explicit),
        Self::new("graphid_to_agtype", S(T::GraphID), S(T::AGType), Explicit),
        Self::new("int4_to_agtype", S(T::Int4), S(T::AGType), Explicit),
        Self::new("int8_to_agtype", S(T::Int8), S(T::AGType), Explicit),
        Self::new("jsonb_to_agtype", S(T::JSONB), S(T::AGType), Explicit),
    ];
    pub(super) fn arguments(self) -> &'static [i64] {
        static TYPES: LazyLock<Vec<[i64; 1]>> = LazyLock::new(|| {
            AGECast::ALL
                .iter()
                .map(|cast| {
                    [match cast.target {
                        S(T::Int2 | T::Int4 | T::Int8) | A(T::Int4) => {
                            crate::ast::ExpressionPseudoType::Any as i64
                        }
                        _ => pg_type_oid(&cast.source.column()),
                    }]
                })
                .collect()
        });
        &TYPES[Self::ALL
            .iter()
            .position(|entry| *entry == self)
            .expect("declared cast")]
    }
    pub(super) fn target_type(self) -> ColumnType {
        self.target.column()
    }
    fn declared(self) -> StoredCast {
        let id = |value| {
            NonZeroU32::new(u32::try_from(value).expect("AGE catalog OID")).expect("valid AGE OID")
        };
        StoredCast {
            oid: id(relation_oid("cast", AG_CATALOG_SCHEMA, self.name)),
            context: self.context,
            conversion: CastConversion::Function {
                oid: id(AGEFunction::Cast(self).oid()),
                arguments: 1,
            },
            temporary: false,
        }
    }
    pub(crate) fn rows() -> impl Iterator<Item = CastCatalogRow> {
        static ROWS: LazyLock<Vec<CastCatalogRow>> = LazyLock::new(|| {
            AGECast::signatures()
                .iter()
                .map(|(source, target, cast)| {
                    let key = CastKey::for_types(source, target)
                        .expect("AGE cast types have catalog identities");
                    cast.declared().catalog_row(key)
                })
                .collect()
        });
        ROWS.iter().copied()
    }
    fn signatures() -> &'static [(ColumnType, ColumnType, Self)] {
        static SIGNATURES: LazyLock<Vec<(ColumnType, ColumnType, AGECast)>> = LazyLock::new(|| {
            AGECast::ALL
                .iter()
                .map(|cast| (cast.source.column(), cast.target.column(), *cast))
                .collect()
        });
        &SIGNATURES
    }
    pub(crate) fn accepts_target(target: &ColumnType, context: CastContext) -> bool {
        Self::signatures()
            .iter()
            .any(|(_, t, c)| t == target && c.context.admits(context))
    }
    pub(crate) fn lookup(source: &ColumnType, target: &ColumnType) -> Option<Self> {
        if !matches!(
            source,
            ColumnType::Domain { .. } | ColumnType::Array(_) | ColumnType::Composite(_)
        ) && !matches!(target, ColumnType::Domain { .. })
        {
            return None;
        }
        Self::signatures()
            .iter()
            .find_map(|(s, t, c)| (s == source && t == target).then_some(*c))
    }
    pub(crate) fn selected(
        source: &ColumnType,
        target: &ColumnType,
        context: CastContext,
    ) -> Option<StoredCast> {
        Self::lookup(source, target)
            .filter(|cast| cast.context.admits(context))
            .map(Self::declared)
    }

    pub(crate) fn binding(self) -> crate::ast::FunctionBinding {
        let operation = AGEFunction::Cast(self);
        crate::ast::FunctionBinding::builtin_with_oid(
            operation.name(),
            self.declared().conversion.function_oid(),
            None,
        )
    }
    pub(crate) fn sql_result(
        target: T,
        value: Value,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        match agtype::Typecast::SQL(target).apply(value)? {
            Value::Json(text) | Value::JsonB(text) => crate::expr::cast_json_value_with_control(
                &Value::Str(text),
                target == T::JSONB,
                control,
            ),
            result => Ok(control.retain_external_value(result)?),
        }
    }
    pub(crate) fn apply(
        self,
        input: &Value,
        engine: Option<&dyn crate::expr::EngineHook>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        if matches!(input, Value::Null) {
            return Ok(control.finish(Value::Null, control.empty_reservation())?);
        }
        let decode = |value: &Value| -> Result<Value, SQLError> {
            let decoded;
            let value = if let Value::Datum(datum) = value {
                decoded =
                    crate::expr::datums::read_with_catalog_and_control(datum, engine, control)?;
                &*decoded
            } else {
                value
            };
            Ok(match agtype::rendered(value) {
                Some(text) => agtype::decode_text(text)?,
                None => value.clone(),
            })
        };
        let result = match (self.source, self.target) {
            (S(T::AGType), S(ty)) => return Self::sql_result(ty, decode(input)?, control),
            (S(T::AGType), A(T::Int4)) => {
                let Value::List(values) = decode(input)? else {
                    return Err(SQLError::Routine {
                        sqlstate: "22023".into(),
                        message: "expected an agtype array".into(),
                    });
                };
                let values = values
                    .into_iter()
                    .map(|value| agtype::Typecast::SQL(T::Int4).apply(value))
                    .collect::<Result<Vec<_>, _>>()?;
                let oid = u32::try_from(pg_type_oid(&ColumnType::Integer)).expect("integer OID");
                Value::Array(
                    uqa_core::ArrayValue::try_new(values)
                        .ok_or_else(|| SQLError::Internal("invalid integer array shape".into()))?
                        .with_element_type_oid(Some(oid)),
                )
            }
            (A(T::AGType), S(T::AGType)) => {
                let Value::Array(array) = input else {
                    return Err(SQLError::TypeMismatch("expected agtype[]".into()));
                };
                let values = array
                    .elements()
                    .iter()
                    .map(decode)
                    .collect::<Result<Vec<_>, _>>()?;
                Value::Str(agtype::render(&Value::List(values)))
            }
            (S(source @ (T::Vertex | T::Edge)), S(target)) => {
                let definition =
                    crate::catalog::composite_type::age_composite(source).expect("entity cast");
                let Value::Record(row) = input else {
                    return Err(SQLError::TypeMismatch("expected an AGE composite".into()));
                };
                let mut fields = std::collections::BTreeMap::new();
                for (attribute, value) in definition.attributes.iter().zip(row.values()) {
                    fields.insert(attribute.name.clone(), decode(value)?);
                }
                fields.insert(
                    agtype::AGTYPE_KIND_KEY.into(),
                    Value::Str(definition.identity.name.clone()),
                );
                let entity = Value::Map(fields);
                if target == T::AGType {
                    Value::Str(agtype::render(&entity))
                } else {
                    return Self::sql_result(target, entity, control);
                }
            }
            (_, S(T::AGType)) => Value::Str(agtype::render(input)),
            _ => unreachable!("declared AGE cast"),
        };
        Ok(control.retain_external_value(result)?)
    }
}
