//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable C values borrow native carriers or own admitted parameter copies.

use std::ffi::c_char;
use std::sync::{Arc, OnceLock};
use uqa_core::{
    memory::{
        MemoryReservation, OwnedProductionControl, Produced, ProductionControl, ProductionVec,
    },
    Value,
};
use uqa_sql::{ast::ColumnType, SQLParam};

use crate::{
    abi::{
        UQABytesView, UQAStringView, UQA_DONE, UQA_ERROR_NULL, UQA_ERROR_RANGE, UQA_ERROR_TYPE,
        UQA_OK,
    },
    boundary,
    error::UQAError,
    session::Session,
    types::UQAType,
};

mod cache;
use cache::UQAValueExtras;
mod scalars;
pub use scalars::*;
mod temporal;
pub use temporal::*;
mod input;
pub use input::*;
mod packed;
pub use packed::*;
mod dense;
pub use dense::*;
mod record_input;
pub use record_input::*;
mod records;
pub use records::*;
mod array_input;
mod arrays;
pub use array_input::*;
pub use arrays::*;
mod range_input;
mod ranges;
pub use range_input::*;
pub use ranges::*;

enum ValueSource {
    Owned(Produced<SQLParam>),
    // The enclosing result, parent value or callback owns these addresses.
    Borrowed {
        value: *const Value,
        ty: Option<*const ColumnType>,
    },
    Argument {
        value: *const Value,
        ty: Option<Produced<ColumnType>>,
    },
}

pub struct UQAValue {
    source: ValueSource,
    control: OwnedProductionControl,
    extras: OnceLock<Box<UQAValueExtras>>,
    parameter_type: Option<ColumnType>,
    pub(crate) session: Option<Arc<Session>>,
    _memory: Option<MemoryReservation>,
}

impl UQAValue {
    pub(crate) fn borrowed(
        value: &Value,
        ty: Option<&ColumnType>,
        session: &Arc<Session>,
    ) -> boundary::Result<Box<Self>> {
        Self::borrowed_in(value, ty, Some(session), &session.control())
    }

    fn borrowed_child(
        &self,
        value: &Value,
        ty: Option<&ColumnType>,
    ) -> boundary::Result<Box<Self>> {
        Self::borrowed_in(value, ty, self.session.as_ref(), &self.control())
    }

    fn borrowed_in(
        value: &Value,
        ty: Option<&ColumnType>,
        session: Option<&Arc<Session>>,
        control: &ProductionControl<'_>,
    ) -> boundary::Result<Box<Self>> {
        Self::boxed(
            ValueSource::Borrowed {
                value,
                ty: ty.map(std::ptr::from_ref),
            },
            Self::dense_type(value, ty)?,
            session.cloned(),
            control,
        )
    }

    fn dense_type(value: &Value, ty: Option<&ColumnType>) -> boundary::Result<Option<ColumnType>> {
        let Some(ty) = ty else { return Ok(None) };
        Ok(uqa_sql::params::dense_value_type(ty, value)?)
    }

    /// A callback borrows its value and owns the descriptor for the entire invocation.
    pub(crate) fn argument(
        value: &Value,
        ty: Option<Produced<ColumnType>>,
        session: Option<&Arc<Session>>,
        control: &ProductionControl<'_>,
    ) -> boundary::Result<Box<Self>> {
        let concrete = Self::dense_type(value, ty.as_deref())?;
        Self::boxed(
            ValueSource::Argument { value, ty },
            concrete,
            session.cloned(),
            control,
        )
    }

    pub(crate) fn owned(
        value: Produced<SQLParam>,
        session: Option<&Arc<Session>>,
    ) -> boundary::Result<Box<Self>> {
        let control =
            session.map_or_else(ProductionControl::uncontrolled, |session| session.control());
        Self::owned_in(value, session, &control)
    }

    fn owned_child(&self, value: Produced<SQLParam>) -> boundary::Result<Box<Self>> {
        Self::owned_in(value, self.session.as_ref(), &self.control())
    }

    fn owned_in(
        value: Produced<SQLParam>,
        session: Option<&Arc<Session>>,
        control: &ProductionControl<'_>,
    ) -> boundary::Result<Box<Self>> {
        let parameter_type = match &*value {
            SQLParam::TypedTensor(tensor) => Some(ColumnType::Tensor(tensor.dimensions())),
            SQLParam::Vector(values) => {
                Some(ColumnType::Vector(u32::try_from(values.len()).map_err(
                    |_| UQAError::new(UQA_ERROR_RANGE, "vector dimensions exceed the SQL range"),
                )?))
            }
            _ => None,
        };
        Self::boxed(
            ValueSource::Owned(value),
            parameter_type,
            session.cloned(),
            control,
        )
    }

    fn boxed(
        source: ValueSource,
        parameter_type: Option<ColumnType>,
        session: Option<Arc<Session>>,
        control: &ProductionControl<'_>,
    ) -> boundary::Result<Box<Self>> {
        let memory = control.reserve(size_of::<Self>())?;
        boundary::boxed(Self {
            source,
            control: control.capture(),
            extras: OnceLock::new(),
            parameter_type,
            session,
            _memory: memory,
        })
    }

    pub(crate) fn control(&self) -> ProductionControl<'_> {
        self.control.control()
    }

    /// Copy a borrowed callback result using the SQL parameter conversion for packed values.
    pub(crate) fn copy_native(
        &self,
        control: &ProductionControl<'_>,
    ) -> boundary::Result<Produced<Value>> {
        if let ValueSource::Owned(parameter) = &self.source {
            return Ok(parameter.to_value_with_control(control)?);
        }
        let native = self
            .raw()
            .ok_or_else(|| UQAError::state("missing native value"))?;
        Ok(control.copy_value(native)?)
    }

    pub(crate) fn raw(&self) -> Option<&Value> {
        match &self.source {
            ValueSource::Owned(parameter) => parameter.scalar_value(),
            ValueSource::Borrowed { value, .. } | ValueSource::Argument { value, .. } => {
                // Safety: the result, parent value or callback keeps the input alive throughout observation.
                #[allow(unsafe_code)]
                unsafe {
                    Some(&**value)
                }
            }
        }
    }

    pub(crate) fn ty(&self) -> Option<&ColumnType> {
        if let Some(ty) = &self.parameter_type {
            return Some(ty);
        }
        match &self.source {
            ValueSource::Owned(parameter) => parameter.declared_scalar_type(),
            ValueSource::Argument { ty, .. } => ty.as_deref(),
            ValueSource::Borrowed { ty, .. } => ty.map(|ty| {
                // Safety: the same owner keeps the immutable descriptor alive during observation.
                #[allow(unsafe_code)]
                unsafe {
                    &*ty
                }
            }),
        }
    }

    fn observed(&self) -> boundary::Result<&Value> {
        let Some(value) = self.raw() else {
            return Err(UQAError::new(
                UQA_ERROR_TYPE,
                "value is a vector or tensor parameter",
            ));
        };
        let Value::Datum(datum) = value else {
            return Ok(value);
        };
        let decoded = self.cached(
            |extras| &extras.decoded,
            || {
                Ok(uqa_sql::expr::datums::read_with_catalog_and_control(
                    datum,
                    self.session
                        .as_ref()
                        .map(|session| session.native.as_ref() as &dyn uqa_sql::expr::EngineHook),
                    &self.control(),
                )?)
            },
        )?;
        Ok(decoded)
    }

    fn check_access(&self, access: ScalarAccess) -> boundary::Result<()> {
        if matches!(self.raw(), Some(Value::Null)) {
            return Err(wrong_type(&Value::Null));
        }
        let Some(mut ty) = self.ty() else {
            return Ok(());
        };
        while let ColumnType::Domain { base, .. } = ty {
            ty = base;
        }
        let ty = ty.without_temporal_modifiers();
        let accepted = match access {
            ScalarAccess::Bool => matches!(ty, ColumnType::Boolean),
            ScalarAccess::Int16 => matches!(ty, ColumnType::SmallInteger),
            ScalarAccess::Int32 => matches!(ty, ColumnType::SmallInteger | ColumnType::Integer),
            ScalarAccess::Integer => matches!(
                ty,
                ColumnType::SmallInteger
                    | ColumnType::Integer
                    | ColumnType::BigInteger
                    | ColumnType::Oid
                    | ColumnType::Xid
                    | ColumnType::CommandId
                    | ColumnType::Regproc
                    | ColumnType::Regprocedure
                    | ColumnType::Regoper
                    | ColumnType::Regoperator
                    | ColumnType::Regclass
                    | ColumnType::Regnamespace
                    | ColumnType::Regcollation
                    | ColumnType::Regrole
                    | ColumnType::Regtype
            ),
            ScalarAccess::Float => matches!(ty, ColumnType::Real | ColumnType::DoublePrecision),
            ScalarAccess::Float32 => matches!(ty, ColumnType::Real),
            ScalarAccess::Numeric => matches!(ty, ColumnType::Numeric { .. }),
            ScalarAccess::Void => matches!(ty, ColumnType::Void),
            ScalarAccess::Xml => matches!(ty, ColumnType::Xml),
            ScalarAccess::Xid => matches!(ty, ColumnType::Xid),
            ScalarAccess::InternalChar => matches!(ty, ColumnType::InternalChar),
            ScalarAccess::Oid => matches!(
                ty,
                ColumnType::Oid
                    | ColumnType::Regproc
                    | ColumnType::Regprocedure
                    | ColumnType::Regoper
                    | ColumnType::Regoperator
                    | ColumnType::Regclass
                    | ColumnType::Regnamespace
                    | ColumnType::Regcollation
                    | ColumnType::Regrole
                    | ColumnType::Regtype
            ),
            ScalarAccess::Date => matches!(ty, ColumnType::Date),
            ScalarAccess::Time => matches!(ty, ColumnType::Time),
            ScalarAccess::TimeTz => matches!(ty, ColumnType::TimeTz),
            ScalarAccess::Timestamp => matches!(ty, ColumnType::Timestamp),
            ScalarAccess::TimestampTz => matches!(ty, ColumnType::TimestampTz),
            ScalarAccess::Interval => matches!(ty, ColumnType::Interval),
            ScalarAccess::Json => matches!(ty, ColumnType::JSON),
            ScalarAccess::JsonB => matches!(ty, ColumnType::JSONB),
            ScalarAccess::Text => matches!(
                ty,
                ColumnType::Text
                    | ColumnType::Varchar(_)
                    | ColumnType::Bpchar
                    | ColumnType::Character(_)
                    | ColumnType::Name
                    | ColumnType::RefCursor
                    | ColumnType::Xml
                    | ColumnType::TsVector
                    | ColumnType::Inet
                    | ColumnType::Point
                    | ColumnType::JSONPath
                    | ColumnType::PgNodeTree
                    | ColumnType::ACLItem
            ),
            ScalarAccess::Bytes => matches!(ty, ColumnType::Bytea | ColumnType::Statistics(_)),
            ScalarAccess::Extension => matches!(ty, ColumnType::Base(_)),
            ScalarAccess::Uuid => matches!(ty, ColumnType::Uuid),
            ScalarAccess::Bit => matches!(ty, ColumnType::Bit(_)),
            ScalarAccess::VarBit => matches!(ty, ColumnType::VarBit(_)),
            ScalarAccess::Vector => matches!(ty, ColumnType::Vector(_)),
            ScalarAccess::Tensor => matches!(ty, ColumnType::Tensor(_)),
            ScalarAccess::Array => matches!(
                ty,
                ColumnType::Array(_)
                    | ColumnType::Int2Vector
                    | ColumnType::OidVector
                    | ColumnType::AnyArray
            ),
            ScalarAccess::Record => matches!(ty, ColumnType::Composite(_) | ColumnType::Record),
        };
        if accepted {
            Ok(())
        } else {
            Err(UQAError::new(
                UQA_ERROR_TYPE,
                "SQL type does not support the requested accessor",
            ))
        }
    }

    pub(crate) fn copy_parameter(
        &self,
        control: &ProductionControl<'_>,
    ) -> boundary::Result<Produced<SQLParam>> {
        if let ValueSource::Owned(parameter) = &self.source {
            match &**parameter {
                SQLParam::Vector(values) => {
                    let mut copy = ProductionVec::new(*control);
                    copy.extend_from_slice(values)?;
                    let (values, memory) = copy.finish()?.into_parts();
                    return Ok(control.finish(SQLParam::Vector(values), memory)?);
                }
                SQLParam::Tensor(vectors) => {
                    let mut copy = ProductionVec::new(*control);
                    copy.reserve(vectors.len())?;
                    for values in vectors {
                        let mut vector = ProductionVec::new(*control);
                        vector.extend_from_slice(values)?;
                        copy.push_produced(vector.finish()?)?;
                    }
                    let (vectors, memory) = copy.finish()?.into_parts();
                    return Ok(control.finish(SQLParam::Tensor(vectors), memory)?);
                }
                SQLParam::DeferredError { .. } => {
                    return Err(UQAError::state(
                        "internal deferred parameter is not a C value",
                    ));
                }
                SQLParam::TypedTensor(tensor) => {
                    let (tensor, memory) = tensor.copy_with_control(control)?.into_parts();
                    return Ok(control.finish(SQLParam::TypedTensor(tensor), memory)?);
                }
                SQLParam::Scalar(_) | SQLParam::TypedScalar { .. } => {}
            }
        }
        let value = self
            .raw()
            .ok_or_else(|| UQAError::state("missing native value"))?;
        let value = control.copy_value(value)?;
        if let Some(ty) = self.ty() {
            let ty = ty.clone_with_control(control)?;
            let (value, value_memory) = value.into_parts();
            let (ty, type_memory) = ty.into_parts();
            Ok(control.finish(
                SQLParam::TypedScalar { value, ty },
                control.combine(value_memory, type_memory),
            )?)
        } else {
            let (value, memory) = value.into_parts();
            Ok(control.finish(SQLParam::Scalar(value), memory)?)
        }
    }

    /// Transfer an owned callback result into the native untyped value contract.
    /// Scalar carriers move without a second copy; packed parameters use SQL's
    /// existing conversion while both source and destination leases are live.
    pub(crate) fn into_native(self) -> boundary::Result<Produced<Value>> {
        let ValueSource::Owned(parameter) = self.source else {
            return Err(UQAError::state("callback result must own its value"));
        };
        let control = self.control.control();
        let (parameter, memory) = parameter.into_parts();
        match parameter {
            SQLParam::Scalar(value) | SQLParam::TypedScalar { value, .. } => {
                Ok(control.finish(value, memory)?)
            }
            parameter => Ok(parameter.to_value_with_control(&control)?),
        }
    }
}

fn scalar(value: Value, ty: Option<ColumnType>) -> boundary::Result<*mut UQAValue> {
    let parameter = match ty {
        Some(ty) => SQLParam::typed_scalar(value, ty),
        None => SQLParam::Scalar(value),
    };
    let parameter = ProductionControl::uncontrolled().finish(parameter, None)?;
    Ok(Box::into_raw(UQAValue::owned(parameter, None)?))
}

ffi_fn!(uqa_value_create_null(out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Null, None)?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_int64(value: i64, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Int(value), Some(ColumnType::BigInteger))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_int16(value: i16, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Int(i64::from(value)), Some(ColumnType::SmallInteger))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_int32(value: i32, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Int(i64::from(value)), Some(ColumnType::Integer))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_bool(value: u8, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    if value > 1 { return Err(UQAError::invalid("boolean input must be 0 or 1")); }
    *out = scalar(Value::Bool(value != 0), Some(ColumnType::Boolean))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_float64(value: f64, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Float(value), Some(ColumnType::DoublePrecision))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_float32(value: f32, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Float(f64::from(value)), Some(ColumnType::Real))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_text(value: *const c_char, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Str(boundary::copy_text(boundary::text(value)?)?), Some(ColumnType::Text))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_text_n(value: *const c_char, size: usize, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    *out = scalar(Value::Str(boundary::copy_text(boundary::text_n(value, size)?)?), Some(ColumnType::Text))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_bytes(data: *const u8, size: usize, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    let input = boundary::span(data, size)?;
    let mut bytes = ProductionVec::new(ProductionControl::uncontrolled());
    bytes.extend_from_slice(input)?;
    let (bytes, _) = bytes.finish()?.into_parts();
    *out = scalar(Value::Bytes(bytes), Some(ColumnType::Bytea))?;
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_vector_f32(data: *const f32, dimensions: usize, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    let input = boundary::span(data, dimensions)?;
    let control = ProductionControl::uncontrolled();
    *out = Box::into_raw(UQAValue::owned(SQLParam::vector_with_control(input, &control)?, None)?);
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_create_copy(value: *const UQAValue, out: *mut *mut UQAValue) {
    let out = boundary::new_handle(out)?;
    let value = boundary::input(value)?;
    let _call = value.session.as_ref().map(|session| session.enter_value()).transpose()?;
    *out = Box::into_raw(value.owned_child(value.copy_parameter(&value.control())?)?);
    Ok(UQA_OK)
});
ffi_fn!(uqa_value_destroy(value: *mut *mut UQAValue) { boundary::release(value) });
ffi_fn!(uqa_value_get_is_null(value: *const UQAValue, out: *mut u8) {
    let out = boundary::output(out)?;
    let value = boundary::input(value)?;
    let _call = value.session.as_ref().map(|session| session.enter_value()).transpose()?;
    *out = u8::from(matches!(value.raw(), Some(Value::Null)));
    Ok(UQA_OK)
});

ffi_fn!(uqa_value_get_type(value: *const UQAValue, out: *mut *const UQAType) {
    let out = boundary::output(out)?;
    let value = boundary::input(value)?;
    let _call = value.session.as_ref().map(|session| session.enter_value()).transpose()?;
    match value.ty() {
        Some(ty) => { *out = value.with_views(|extras| extras.types.get(0, ty, value.session.as_ref()))?; Ok(UQA_OK) },
        None => Ok(UQA_DONE),
    }
});

fn wrong_type(value: &Value) -> UQAError {
    if matches!(value, Value::Null) {
        UQAError::new(UQA_ERROR_NULL, "value is SQL NULL")
    } else {
        UQAError::new(
            UQA_ERROR_TYPE,
            "value does not have the requested representation",
        )
    }
}

#[derive(Clone, Copy)]
enum ScalarAccess {
    Bool,
    Int16,
    Int32,
    Integer,
    Float32,
    Float,
    Numeric,
    Void,
    Xml,
    Oid,
    Xid,
    InternalChar,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    Interval,
    Json,
    JsonB,
    Text,
    Bytes,
    Extension,
    Uuid,
    Bit,
    VarBit,
    Vector,
    Tensor,
    Array,
    Record,
}

macro_rules! scalar_getter {
    ($name:ident, $output:ty, $access:ident, $pattern:pat => $value:expr) => {
        ffi_fn!($name(value: *const UQAValue, out: *mut $output) {
            let out = boundary::output(out)?;
            let value = boundary::input(value)?;
            let _call = value.session.as_ref().map(|session| session.enter_value()).transpose()?;
            value.check_access(ScalarAccess::$access)?;
            match value.observed()? {
                $pattern => { *out = $value; Ok(UQA_OK) },
                value => Err(wrong_type(value)),
            }
        });
    };
}
scalar_getter!(uqa_value_get_int64, i64, Integer, Value::Int(value) => *value);
scalar_getter!(uqa_value_get_bool, u8, Bool, Value::Bool(value) => u8::from(*value));
scalar_getter!(uqa_value_get_float64, f64, Float, Value::Float(value) => *value);
scalar_getter!(uqa_value_get_text, UQAStringView, Text, Value::Str(value) | Value::FixedChar(value) => value.as_str().into());
scalar_getter!(uqa_value_get_bytes, UQABytesView, Bytes, Value::Bytes(value) => value.as_slice().into());
scalar_getter!(uqa_value_get_extension, crate::UQAExtensionValueView, Extension, Value::Extension(value) => value.into());
scalar_getter!(uqa_value_get_json, UQAStringView, Json, Value::Json(value) => value.as_str().into());
scalar_getter!(uqa_value_get_jsonb, UQAStringView, JsonB, Value::JsonB(value) => value.as_str().into());
scalar_getter!(uqa_value_get_xml, UQAStringView, Xml, Value::Str(value) => value.as_str().into());

pub struct UQABuffer {
    text: Option<Produced<String>>,
}
ffi_fn!(uqa_buffer_create(out: *mut *mut UQABuffer) {
    let out = boundary::new_handle(out)?;
    *out = Box::into_raw(boundary::boxed(UQABuffer { text: None })?);
    Ok(UQA_OK)
});
ffi_fn!(uqa_buffer_destroy(buffer: *mut *mut UQABuffer) { boundary::release(buffer) });
ffi_fn!(uqa_buffer_get_bytes(buffer: *mut UQABuffer, out: *mut UQABytesView) {
    let out = boundary::output(out)?;
    if let Some(text) = &boundary::input(buffer)?.text {
        *out = UQABytesView { data: text.as_ptr(), size: text.len() };
    }
    Ok(UQA_OK)
});

ffi_fn!(uqa_value_format_sql(value: *const UQAValue, buffer: *mut UQABuffer) {
    let value = boundary::input(value)?;
    boundary::input(buffer)?;
    let _call = value.session.as_ref().map(|session| session.enter_value()).transpose()?;
    let control = value.control();
    let materialized;
    let native = if let Some(native) = value.raw() { native } else {
        let ValueSource::Owned(parameter) = &value.source else { return Err(UQAError::state("missing native value")); };
        materialized = parameter.to_value_with_control(&control)?;
        &materialized
    };
    let fallback;
    let ty = if let Some(ty) = value.ty() { ty } else {
        fallback = match (&value.source, native) {
            (_, Value::Null | Value::Str(_)) => ColumnType::Text,
            (_, Value::Bool(_)) => ColumnType::Boolean,
            (_, Value::Int(_)) => ColumnType::BigInteger,
            (_, Value::Float(_)) => ColumnType::DoublePrecision,
            (_, Value::Bytes(_)) => ColumnType::Bytea,
            (ValueSource::Owned(parameter), _) => match &**parameter {
                SQLParam::Vector(values) => ColumnType::Vector(u32::try_from(values.len()).map_err(|_| UQAError::new(UQA_ERROR_RANGE, "vector dimensions exceed the SQL range"))?),
                _ => return Err(UQAError::state("value has no SQL output descriptor")),
            },
            _ => return Err(UQAError::state("value has no SQL output descriptor")),
        };
        &fallback
    };
    let text = uqa_sql::result::format_postgres_text_with_control(
        native, ty, value.session.as_ref().map(|session| session.native.as_ref() as &dyn uqa_sql::expr::EngineHook), &control,
    )?;
    boundary::input_mut(buffer)?.text = Some(text);
    Ok(UQA_OK)
});
