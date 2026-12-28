//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retained native SQL descriptors; ABI kind codes never use Rust enum discriminants.

use crate::{
    abi::{
        UQAStringView, UQA_DONE, UQA_ERROR_RANGE, UQA_OK, UQA_TYPE_ACL_ITEM, UQA_TYPE_ANYARRAY,
        UQA_TYPE_ARRAY, UQA_TYPE_BIT, UQA_TYPE_BOOL, UQA_TYPE_BYTEA, UQA_TYPE_CHAR, UQA_TYPE_CID,
        UQA_TYPE_COMPOSITE, UQA_TYPE_DATE, UQA_TYPE_DOMAIN, UQA_TYPE_ENUM, UQA_TYPE_FLOAT32,
        UQA_TYPE_FLOAT64, UQA_TYPE_INT16, UQA_TYPE_INT2VECTOR, UQA_TYPE_INT32, UQA_TYPE_INT64,
        UQA_TYPE_INTERNAL_CHAR, UQA_TYPE_INTERVAL, UQA_TYPE_JSON, UQA_TYPE_JSONB,
        UQA_TYPE_MULTIRANGE, UQA_TYPE_NAME, UQA_TYPE_NUMERIC, UQA_TYPE_OID, UQA_TYPE_OIDVECTOR,
        UQA_TYPE_PG_NODE_TREE, UQA_TYPE_RANGE, UQA_TYPE_RECORD, UQA_TYPE_REFCURSOR,
        UQA_TYPE_REGCLASS, UQA_TYPE_REGCOLLATION, UQA_TYPE_REGNAMESPACE, UQA_TYPE_REGPROC,
        UQA_TYPE_REGPROCEDURE, UQA_TYPE_REGROLE, UQA_TYPE_REGTYPE, UQA_TYPE_TENSOR, UQA_TYPE_TEXT,
        UQA_TYPE_TIME, UQA_TYPE_TIMESTAMP, UQA_TYPE_TIMESTAMPTZ, UQA_TYPE_TIMETZ, UQA_TYPE_UNKNOWN,
        UQA_TYPE_UUID, UQA_TYPE_VARBIT, UQA_TYPE_VARCHAR, UQA_TYPE_VECTOR, UQA_TYPE_VOID,
        UQA_TYPE_XID,
    },
    boundary,
    error::UQAError,
};
use uqa_sql::{ast::ColumnType, catalog::type_metadata};

mod fields;
mod ranges;
pub use ranges::*;
mod views;
use crate::session::Session;
pub use fields::*;
use std::sync::Arc;
use uqa_core::memory::{MemoryReservation, Produced, ProductionControl};
pub(crate) use views::TypeViews;

pub struct UQAType {
    native: Produced<ColumnType>,
    session: Option<Arc<Session>>,
    children: TypeViews,
    fields: fields::FieldViews,
    _memory: Option<MemoryReservation>,
}

impl UQAType {
    fn new(
        ty: &ColumnType,
        session: Option<&Arc<Session>>,
        control: &ProductionControl<'_>,
    ) -> boundary::Result<Box<Self>> {
        let memory = control.reserve(size_of::<Self>())?;
        boundary::boxed(Self {
            native: ty.clone_with_control(control)?,
            session: session.cloned(),
            children: TypeViews::new(control),
            fields: fields::FieldViews::new(control),
            _memory: memory,
        })
    }

    fn control(&self) -> ProductionControl<'_> {
        self.children.control()
    }
}

fn kind(ty: &ColumnType) -> u32 {
    match ty {
        ColumnType::Named(_) | ColumnType::Shell(_) | ColumnType::Pseudo(_) => UQA_TYPE_UNKNOWN,
        ColumnType::Boolean => UQA_TYPE_BOOL,
        ColumnType::SmallInteger => UQA_TYPE_INT16,
        ColumnType::Integer => UQA_TYPE_INT32,
        ColumnType::BigInteger => UQA_TYPE_INT64,
        ColumnType::Real => UQA_TYPE_FLOAT32,
        ColumnType::DoublePrecision => UQA_TYPE_FLOAT64,
        ColumnType::Text => UQA_TYPE_TEXT,
        ColumnType::Bpchar | ColumnType::Character(_) => UQA_TYPE_CHAR,
        ColumnType::Varchar(_) => UQA_TYPE_VARCHAR,
        ColumnType::Bytea => UQA_TYPE_BYTEA,
        ColumnType::Numeric { .. } => UQA_TYPE_NUMERIC,
        ColumnType::Date => UQA_TYPE_DATE,
        ColumnType::Time | ColumnType::TimePrecision(_) => UQA_TYPE_TIME,
        ColumnType::TimeTz | ColumnType::TimeTzPrecision(_) => UQA_TYPE_TIMETZ,
        ColumnType::Timestamp | ColumnType::TimestampPrecision(_) => UQA_TYPE_TIMESTAMP,
        ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_) => UQA_TYPE_TIMESTAMPTZ,
        ColumnType::Interval | ColumnType::IntervalWithFields { .. } => UQA_TYPE_INTERVAL,
        ColumnType::JSON => UQA_TYPE_JSON,
        ColumnType::JSONB => UQA_TYPE_JSONB,
        ColumnType::Uuid => UQA_TYPE_UUID,
        ColumnType::Inet => crate::abi::UQA_TYPE_INET,
        ColumnType::Point => crate::abi::UQA_TYPE_POINT,
        ColumnType::JSONPath => crate::abi::UQA_TYPE_JSONPATH,
        ColumnType::Bit(_) => UQA_TYPE_BIT,
        ColumnType::VarBit(_) => UQA_TYPE_VARBIT,
        ColumnType::Array(_) => UQA_TYPE_ARRAY,
        ColumnType::Record => UQA_TYPE_RECORD,
        ColumnType::Base(_) => crate::abi::UQA_TYPE_EXTENSION,
        ColumnType::Enum(_) => UQA_TYPE_ENUM,
        ColumnType::Composite(_) => UQA_TYPE_COMPOSITE,
        ColumnType::Domain { .. } => UQA_TYPE_DOMAIN,
        ColumnType::Range(_) | ColumnType::DeclaredRange(_) => UQA_TYPE_RANGE,
        ColumnType::Multirange(_) | ColumnType::DeclaredMultirange(_) => UQA_TYPE_MULTIRANGE,
        ColumnType::Vector(_) => UQA_TYPE_VECTOR,
        ColumnType::Tensor(_) => UQA_TYPE_TENSOR,
        ColumnType::Void => UQA_TYPE_VOID,
        ColumnType::Oid => UQA_TYPE_OID,
        ColumnType::Xid => UQA_TYPE_XID,
        ColumnType::CommandId => UQA_TYPE_CID,
        ColumnType::TupleIdentifier => crate::abi::UQA_TYPE_TID,
        ColumnType::LogSequenceNumber => crate::abi::UQA_TYPE_PG_LSN,
        ColumnType::Name => UQA_TYPE_NAME,
        ColumnType::InternalChar => UQA_TYPE_INTERNAL_CHAR,
        ColumnType::RefCursor => UQA_TYPE_REFCURSOR,
        ColumnType::Xml => crate::abi::UQA_TYPE_XML,
        ColumnType::TSVector => crate::abi::UQA_TYPE_TSVECTOR,
        ColumnType::TSQuery => crate::abi::UQA_TYPE_TSQUERY,
        ColumnType::Regproc => UQA_TYPE_REGPROC,
        ColumnType::Regprocedure => UQA_TYPE_REGPROCEDURE,
        ColumnType::Regoper => crate::abi::UQA_TYPE_REGOPER,
        ColumnType::Regoperator => crate::abi::UQA_TYPE_REGOPERATOR,
        ColumnType::Regclass => UQA_TYPE_REGCLASS,
        ColumnType::Regnamespace => UQA_TYPE_REGNAMESPACE,
        ColumnType::Regcollation => UQA_TYPE_REGCOLLATION,
        ColumnType::Regconfig => crate::abi::UQA_TYPE_REGCONFIG,
        ColumnType::Regdictionary => crate::abi::UQA_TYPE_REGDICTIONARY,
        ColumnType::Regrole => UQA_TYPE_REGROLE,
        ColumnType::Regtype => UQA_TYPE_REGTYPE,
        ColumnType::PgNodeTree => UQA_TYPE_PG_NODE_TREE,
        ColumnType::Statistics(uqa_sql::ast::StatisticsKind::NDistinct) => {
            crate::abi::UQA_TYPE_PG_NDISTINCT
        }
        ColumnType::Statistics(uqa_sql::ast::StatisticsKind::Dependencies) => {
            crate::abi::UQA_TYPE_PG_DEPENDENCIES
        }
        ColumnType::Statistics(uqa_sql::ast::StatisticsKind::MCV) => {
            crate::abi::UQA_TYPE_PG_MCV_LIST
        }
        ColumnType::ACLItem => UQA_TYPE_ACL_ITEM,
        ColumnType::Int2Vector => UQA_TYPE_INT2VECTOR,
        ColumnType::OidVector => UQA_TYPE_OIDVECTOR,
        ColumnType::AnyArray => UQA_TYPE_ANYARRAY,
    }
}

ffi_fn!(uqa_type_get_kind(ty: *const UQAType, out: *mut u32) {
    let out = boundary::output(out)?;
    *out = kind(&boundary::input(ty)?.native);
    Ok(UQA_OK)
});
ffi_fn!(uqa_type_get_oid(ty: *const UQAType, out: *mut u32) {
    let out = boundary::output(out)?;
    let ty = &*boundary::input(ty)?.native;
    if matches!(ty, ColumnType::Named(_)) { return Ok(UQA_DONE); }
    let oid = type_metadata::pg_type_oid(ty);
    if oid == 0 { return Ok(UQA_DONE); }
    *out = u32::try_from(oid).map_err(|_| UQAError::new(UQA_ERROR_RANGE, "native type OID is outside its ABI range"))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_type_get_modifier(ty: *const UQAType, out: *mut i32) {
    let out = boundary::output(out)?;
    *out = i32::try_from(type_metadata::pg_type_modifier(&boundary::input(ty)?.native))
        .map_err(|_| UQAError::new(UQA_ERROR_RANGE, "native type modifier is outside its ABI range"))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_type_get_collation_oid(ty: *const UQAType, out: *mut u32) {
    let out = boundary::output(out)?;
    let ty = &*boundary::input(ty)?.native;
    if matches!(ty, ColumnType::Named(_)) { return Ok(UQA_DONE); }
    let oid = type_metadata::pg_type_collation_oid(ty);
    if oid == 0 { return Ok(UQA_DONE); }
    *out = u32::try_from(oid).map_err(|_| UQAError::new(UQA_ERROR_RANGE, "native collation OID is outside its ABI range"))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_type_get_numeric_precision(ty: *const UQAType, out: *mut u32) {
    let out = boundary::output(out)?;
    match &*boundary::input(ty)?.native {
        ColumnType::Numeric { precision: Some(precision), .. } => { *out = *precision; Ok(UQA_OK) },
        _ => Ok(UQA_DONE),
    }
});
ffi_fn!(uqa_type_get_dimensions(ty: *const UQAType, out: *mut u32) {
    let out = boundary::output(out)?;
    match &*boundary::input(ty)?.native {
        ColumnType::Vector(dimensions) | ColumnType::Tensor(dimensions) => {
            *out = *dimensions;
            Ok(UQA_OK)
        }
        _ => Ok(UQA_DONE),
    }
});
ffi_fn!(uqa_type_get_numeric_scale(ty: *const UQAType, out: *mut i32) {
    let out = boundary::output(out)?;
    match &*boundary::input(ty)?.native {
        ColumnType::Numeric { scale: Some(scale), .. } => { *out = *scale; Ok(UQA_OK) },
        _ => Ok(UQA_DONE),
    }
});
ffi_fn!(uqa_type_get_name(ty: *const UQAType, out: *mut UQAStringView) {
    let out = boundary::output(out)?;
    *out = type_metadata::column_type_name(&boundary::input(ty)?.native).into();
    Ok(UQA_OK)
});
ffi_fn!(uqa_type_get_schema(ty: *const UQAType, out: *mut UQAStringView) {
    let out = boundary::output(out)?;
    let schema = match &*boundary::input(ty)?.native {
        ColumnType::Domain { schema, .. } => schema,
        ColumnType::Shell(reference) => &reference.schema,
        ColumnType::Base(reference) => &reference.schema,
        ColumnType::Enum(reference) => &reference.schema,
        ColumnType::Composite(reference) => &reference.schema,
        ColumnType::DeclaredRange(reference) | ColumnType::DeclaredMultirange(reference) => &reference.schema,
        _ => return Ok(UQA_DONE),
    };
    *out = schema.as_str().into();
    Ok(UQA_OK)
});
ffi_fn!(uqa_type_get_base_type(ty: *const UQAType, out: *mut *const UQAType) {
    let out = boundary::output(out)?;
    let ty = boundary::input(ty)?;
    let _call = ty.session.as_ref().map(|session| session.enter_value()).transpose()?;
    match &*ty.native {
        ColumnType::Domain { base, .. } => { *out = ty.children.get(0, base, ty.session.as_ref())?; Ok(UQA_OK) },
        _ => Ok(UQA_DONE),
    }
});
ffi_fn!(uqa_type_get_element_type(ty: *const UQAType, out: *mut *const UQAType) {
    let out = boundary::output(out)?;
    let ty = boundary::input(ty)?;
    let _call = ty.session.as_ref().map(|session| session.enter_value()).transpose()?;
    let element = match &*ty.native {
        native @ ColumnType::Array(_) => native.array_element_type().expect("array element"),
        ColumnType::Int2Vector => &ColumnType::SmallInteger,
        ColumnType::OidVector => &ColumnType::Oid,
        _ => return Ok(UQA_DONE),
    };
    *out = ty.children.get(1, element, ty.session.as_ref())?;
    Ok(UQA_OK)
});
