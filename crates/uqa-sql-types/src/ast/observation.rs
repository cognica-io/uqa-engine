//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::memory::{AllocationObserver, ObserveAllocations};
use uqa_core::ValueRetentionError;

use super::{
    ColumnType, CompositeTypeReference, EnumTypeReference, InternalColumnRef, InternalRelationId,
    IntervalFields, RangeSubtype, RangeTypeReference,
};
impl ObserveAllocations for crate::ast::BaseTypeReference {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.schema)?;
        observer.child(&self.name)
    }
}

impl ObserveAllocations for RangeTypeReference {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let Self {
            schema,
            name,
            oid: _,
            array_oid: _,
            alignment: _,
        } = self;
        observer.child(schema)?;
        observer.child(name)
    }
}

impl ObserveAllocations for ColumnType {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        match self {
            Self::Named(value0) => observer.child(value0)?,
            Self::Array(value0) => observer.child(value0)?,
            Self::IntervalWithFields {
                fields,
                precision: _,
            } => {
                observer.child(fields)?;
            }
            Self::Range(value0) | Self::Multirange(value0) => observer.child(value0)?,
            Self::DeclaredRange(ty) | Self::DeclaredMultirange(ty) => observer.child(ty)?,
            Self::SmallInteger
            | Self::Integer
            | Self::BigInteger
            | Self::Oid
            | Self::Xid
            | Self::CommandId
            | Self::TupleIdentifier
            | Self::LogSequenceNumber
            | Self::Boolean
            | Self::Void
            | Self::Text
            | Self::RefCursor
            | Self::Name
            | Self::Uuid
            | Self::Inet
            | Self::Point
            | Self::JSONPath
            | Self::Varchar(_)
            | Self::Bpchar
            | Self::Character(_)
            | Self::Real
            | Self::DoublePrecision
            | Self::JSON
            | Self::Xml
            | Self::TSVector
            | Self::TSQuery
            | Self::JSONB
            | Self::Bytea
            | Self::Bit(_)
            | Self::VarBit(_)
            | Self::InternalChar
            | Self::Regproc
            | Self::Regprocedure
            | Self::Regoper
            | Self::Regoperator
            | Self::Regclass
            | Self::Regnamespace
            | Self::Regcollation
            | Self::Regconfig
            | Self::Regdictionary
            | Self::Regrole
            | Self::Regtype
            | Self::PgNodeTree
            | Self::Statistics(_)
            | Self::ACLItem
            | Self::Int2Vector
            | Self::OidVector
            | Self::AnyArray
            | Self::Pseudo(_)
            | Self::Record
            | Self::Date
            | Self::Time
            | Self::TimePrecision(_)
            | Self::TimeTz
            | Self::TimeTzPrecision(_)
            | Self::Timestamp
            | Self::TimestampPrecision(_)
            | Self::TimestampTz
            | Self::TimestampTzPrecision(_)
            | Self::Interval
            | Self::Vector(_)
            | Self::Tensor(_)
            | Self::Numeric {
                precision: _,
                scale: _,
            } => {}
            Self::Domain {
                schema,
                name,
                oid: _,
                array_oid: _,
                collation_oid: _,
                base,
            } => {
                observer.child(schema)?;
                observer.child(name)?;
                observer.child(base)?;
            }
            Self::Shell(reference) => {
                observer.child(&reference.schema)?;
                observer.child(&reference.name)?;
            }
            Self::Base(reference) => observer.child(reference)?,
            Self::Enum(value0) => observer.child(value0)?,
            Self::Composite(value0) => observer.child(value0)?,
        }
        Ok(())
    }
}

impl ObserveAllocations for EnumTypeReference {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let Self {
            schema,
            name,
            oid: _,
            array_oid: _,
        } = self;
        observer.child(schema)?;
        observer.child(name)?;
        Ok(())
    }
}

impl ObserveAllocations for CompositeTypeReference {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        let Self {
            schema,
            name,
            oid: _,
            array_oid: _,
            relation_oid: _,
        } = self;
        observer.child(schema)?;
        observer.child(name)?;
        Ok(())
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! observe_syntax {
    (struct $ty:ty { $($field:ident $(= $stored:expr)?),* $(,)? }) => {
        impl uqa_core::memory::ObserveAllocations for $ty {
            fn observe_allocations<'a>(&'a self, observer: &mut uqa_core::memory::AllocationObserver<'a, '_>) -> std::result::Result<(), uqa_core::ValueRetentionError> {
                let Self { $($field),* } = self;
                $(observer.child($field)?;)*
                Ok(())
            }
        }
    };
    (enum $ty:ty { $($variant:ident $(($($item:ident),+))? $({$($field:ident $(= $stored:expr)?),*})?),* $(,)? }) => {
        impl uqa_core::memory::ObserveAllocations for $ty {
            fn observe_allocations<'a>(&'a self, _observer: &mut uqa_core::memory::AllocationObserver<'a, '_>) -> std::result::Result<(), uqa_core::ValueRetentionError> {
                match self {
                    $(Self::$variant $(($($item),+))? $({$($field),*})? => {
                        $($(_observer.child($item)?;)+)?
                        $($(_observer.child($field)?;)*)?
                    }),*
                }
                Ok(())
            }
        }
    };
}

// Copy bounds make these inline-only observations fail to compile if a carrier acquires owned storage.
macro_rules! inline {
    ($($ty:ty),* $(,)?) => {$ (
        impl ObserveAllocations for $ty {
            fn observe_allocations<'a>(&'a self, _: &mut AllocationObserver<'a, '_>) -> Result<(), ValueRetentionError> {
                fn require_copy<T: Copy>(_: &T) {}
                require_copy(self);
                Ok(())
            }
        }
    )*};
}

inline!(
    IntervalFields,
    RangeSubtype,
    InternalRelationId,
    InternalColumnRef,
    super::StatisticsKind,
    crate::catalog::extensions::TypeFunction
);
observe_syntax!(struct crate::ast::DefinitionOption {name, value});
observe_syntax!(enum crate::ast::DefinitionOptionValue { Boolean(value), Integer(value), Float(value), String(value) });
observe_syntax!(struct crate::ast::DeferredSQLError {sqlstate, message, detail, hint});
observe_syntax!(enum crate::SQLParam {
    Scalar(value), TypedScalar { value, ty }, DeferredError { ty, error },
    Vector(values), Tensor(values), TypedTensor(tensor)
});
