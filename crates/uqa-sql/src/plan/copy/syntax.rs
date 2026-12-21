//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Complete syntax copies reuse allocation-owning constructors; field lists and enum matches remain exhaustive.

use super::{Copying, Result};
use uqa_core::memory::{OwnedMap, OwnedSet};

pub(in crate::plan::copy) mod native;

pub(crate) trait SyntaxCopy: Sized {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self>;
}

macro_rules! syntax_field {
    ($copying:ident, $value:expr) => {
        $value.copy_syntax($copying)
    };
    ($copying:ident, $value:expr, $stored:expr) => {
        if $copying.purpose == crate::plan::copy::CopyPurpose::Stored {
            Ok($stored)
        } else {
            $value.copy_syntax($copying)
        }
    };
}

// Copying and observation describe the same owned fields. Observation borrows the live graph and uses the allocation observer's iterative work stack.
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

macro_rules! observe_inline {
    ($($ty:ty),+ $(,)?) => {$(
        impl uqa_core::memory::ObserveAllocations for $ty where $ty: Copy {
            fn observe_allocations<'a>(&'a self, _: &mut uqa_core::memory::AllocationObserver<'a, '_>) -> std::result::Result<(), uqa_core::ValueRetentionError> { Ok(()) }
        }
    )+};
}

macro_rules! syntax_struct {
    (observe [$($ty:ty),+] $fields:tt) => {
        $(syntax_struct!(observe $ty $fields);)+
    };
    (observe $ty:ty { $($fields:tt)* }) => {
        syntax_struct!($ty { $($fields)* });
        observe_syntax!(struct $ty { $($fields)* });
    };
    ([$($ty:ty),+] $fields:tt) => {
        $(syntax_struct!($ty $fields);)+
    };
    ($ty:ty { $($field:ident $(= $stored:expr)?),* $(,)? }) => {
        impl SyntaxCopy for $ty {
            fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
                copying.check()?;
                Ok(Self { $($field: copying.field(stringify!($field), |copying| syntax_field!(copying, self.$field $(, $stored)?))?),* })
            }
        }
    };
}

macro_rules! syntax_enum {
    (observe $ty:ty { $($variants:tt)* }) => {
        syntax_enum!($ty { $($variants)* });
        observe_syntax!(enum $ty { $($variants)* });
    };
    ($ty:ty { $($variant:ident $(($($item:ident),+))? $({$($field:ident $(= $stored:expr)?),*})?),* $(,)? }) => {
        impl SyntaxCopy for $ty {
            fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
                copying.check()?;
                Ok(match self {
                    $(Self::$variant $(($($item),+))? $({$($field),*})? =>
                        Self::$variant $(($(copying.field(stringify!($item), |copying| $item.copy_syntax(copying))?),+))? $({$($field: copying.field(stringify!($field), |copying| syntax_field!(copying, $field $(, $stored)?))?),*})?),*
                })
            }
        }
    };
}

/// Check variable payloads in projection order and stop at the end of the work window.
macro_rules! fields_fit {
    ($window:ident;) => { true };
    ($window:ident; $first:expr $(, $next:expr)* $(,)?) => {
        $window.field($first)
        $(&& $window.field($next))*
    };
}

/// The native field list is shared with the synchronous syntax projection, including allocation and diagnostic order.
macro_rules! native_struct {
    (observe $ty:ty { $($fields:tt)* }) => {
        native_struct!($ty { $($fields)* });
        observe_syntax!(struct $ty { $($fields)* });
    };
    (observe $mode:ident, $ty:ty { $($fields:tt)* } $(observe $visit:ident)?) => {
        native_struct!($mode, $ty { $($fields)* } $(observe $visit)?);
        observe_syntax!(struct $ty { $($fields)* });
    };
    ($ty:ty { $($field:ident),* $(,)? }) => {
        native_struct!(inline, $ty { $($field),* });
    };
    ($mode:ident, $ty:ty { $($field:ident),* $(,)? } $(observe $observe:ident)?) => {
        syntax_struct!($ty { $($field),* });
        crate::plan::copy::stored_plan::projection!($mode, $ty, source, input, {
            $(input.$observe(source);)?
            Self { $($field: input.field(&source.$field).await?),* }
        }; window => fields_fit!(window; $(&source.$field,)*));
    };
}

macro_rules! native_enum {
    (observe $ty:ty { $($variants:tt)* }) => {
        native_enum!($ty { $($variants)* });
        observe_syntax!(enum $ty { $($variants)* });
    };
    (observe $mode:ident, $ty:ty { $($variants:tt)* }) => {
        native_enum!($mode, $ty { $($variants)* });
        observe_syntax!(enum $ty { $($variants)* });
    };
    ($ty:ty { $($variants:tt)* }) => {
        native_enum!(inline, $ty { $($variants)* });
    };
    ($mode:ident, $ty:ty { $($variant:ident $(($item:ident))? $({$($field:ident),*})?),* $(,)? }) => {
        syntax_enum!($ty { $($variant $(($item))? $({$($field),*})?),* });
        crate::plan::copy::stored_plan::projection!($mode, $ty, source, input, match source {
            $(Self::$variant $(($item))? $({$($field),*})? =>
                Self::$variant $((input.field($item).await?))? $({$($field: input.field($field).await?),*})?),*
        }; window => match source {
            $(Self::$variant $(($item))? $({$($field),*})? =>
                fields_fit!(window; $($item,)? $($($field,)*)?)
            ),*
        });
    };
}

macro_rules! copy_inline {
    ($($ty:ty),+ $(,)?) => {$ (
        impl SyntaxCopy for $ty {
            fn copy_syntax(&self, _: &mut Copying<'_>) -> Result<Self> { Ok(*self) }
        }
    )+};
}

copy_inline!(
    bool,
    usize,
    u8,
    u16,
    u32,
    u64,
    i8,
    i16,
    i32,
    i64,
    f32,
    f64,
    crate::ast::InternalColumnRef,
    crate::ast::InternalRelationId,
    crate::ast::ArraySliceBounds,
    crate::ast::FunctionCallSyntax,
    crate::catalog::collations::CollationSelection,
    uqa_core::catalog_identity::CatalogObjectIdentity,
    uqa_core::TupleLocation,
    uqa_core::catalog_role::RoleIdentity,
    crate::catalog::security::rights::ObjectRights,
    uqa_core::catalog_acl::TablePrivileges,
    std::num::NonZeroU32
);

impl<T: Copy, const N: usize> SyntaxCopy for [T; N] {
    fn copy_syntax(&self, _: &mut Copying<'_>) -> Result<Self> {
        Ok(*self)
    }
}
impl SyntaxCopy for String {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        if let super::CopyPurpose::StoredHeader(timing) = copying.purpose {
            if timing == super::HeaderText::WhenSelected {
                return Ok(String::new());
            }
            let mut value = uqa_core::memory::ProductionString::new(copying.control);
            value.reserve(self.len())?;
            return Ok(copying.take(value.finish()?));
        }
        copying.text(self)
    }
}
impl SyntaxCopy for Box<str> {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        let text = copying
            .control
            .copy_text(self)?
            .into_boxed_str(&copying.control)?;
        Ok(copying.take(text))
    }
}
impl<T: SyntaxCopy> SyntaxCopy for Option<T> {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        self.as_ref()
            .map(|value| value.copy_syntax(copying))
            .transpose()
    }
}
impl<T: SyntaxCopy> SyntaxCopy for Vec<T> {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        if matches!(copying.purpose, super::CopyPurpose::StoredHeader(_)) {
            copying.check()?;
            return Ok(Vec::new());
        }
        copying.map(self.iter(), |copying, value| value.copy_syntax(copying))
    }
}
impl<T: SyntaxCopy> SyntaxCopy for Box<T> {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.boxed(|copying| (**self).copy_syntax(copying))
    }
}
impl<A: SyntaxCopy, B: SyntaxCopy> SyntaxCopy for (A, B) {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        Ok((self.0.copy_syntax(copying)?, self.1.copy_syntax(copying)?))
    }
}
impl<T: SyntaxCopy + Ord> SyntaxCopy for OwnedSet<T> {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.set(self, |copying, value| value.copy_syntax(copying))
    }
}
impl<K: SyntaxCopy + Ord, V: SyntaxCopy> SyntaxCopy for OwnedMap<K, V> {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        let mut output = Self::new();
        for (key, value) in self {
            copying.check()?;
            copying.reserve(Self::entry_bytes())?;
            output.insert(key.copy_syntax(copying)?, value.copy_syntax(copying)?);
        }
        Ok(output)
    }
}
impl<T> SyntaxCopy for std::sync::Arc<T> {
    fn copy_syntax(&self, _: &mut Copying<'_>) -> Result<Self> {
        Ok(Self::clone(self))
    }
}
impl SyntaxCopy for uqa_core::Value {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        let value = copying.control.copy_value(self)?;
        Ok(copying.take(value))
    }
}

impl SyntaxCopy for crate::plan::UnifiedPlan {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        Ok(match self {
            Self::Query(query) => Self::Query(copying.boxed(|copying| copying.query(query))?),
            Self::Command(command) if copying.purpose == super::CopyPurpose::Stored => {
                Self::Command(super::stored_plan::Inline::project(command, copying)?)
            }
            Self::Command(command) => Self::Command(copying.boxed(|copying| {
                copying.field("command", |copying| command.as_ref().copy_syntax(copying))
            })?),
        })
    }
}
impl SyntaxCopy for crate::plan::QueryPlan {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.query(self)
    }
}
impl SyntaxCopy for crate::plan::ExpressionPlan {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.expression(self)
    }
}

macro_rules! owned_copy {
    ($($ty:ty => $method:ident),+ $(,)?) => {$ (
        impl SyntaxCopy for $ty {
            fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
                let value = self.$method(&copying.control)?;
                Ok(copying.take(value))
            }
        }
    )+};
}
owned_copy!(crate::ColumnType => clone_with_control,
    crate::ast::EnumTypeReference => clone_with_control,
    crate::ast::CompositeTypeReference => clone_with_control,
    crate::ast::RangeTypeReference => clone_with_control,
    crate::params::SQLTensor => copy_with_control,
    crate::ast::RoutineBodyOrigin => clone_with_control,
    crate::expr::composites::CompositeTypeDescriptor => clone_with_control);

impl SyntaxCopy for crate::ast::ReferenceName {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        Ok(Self::from(copying.text(self.as_str())?)
            .with_position(self.position())
            .with_namespace(self.namespace().map(|s| copying.text(s)).transpose()?))
    }
}

macro_rules! share_input {
    ($($ty:ty),+ $(,)?) => {$ (
        impl SyntaxCopy for $ty {
            fn copy_syntax(&self, _: &mut Copying<'_>) -> Result<Self> { Ok(self.clone()) }
        }
    )+};
}
// These immutable descriptors already retain their payload owners; cloning only shares those handles.
share_input!(crate::ast::WindowDefinitionSyntax, crate::RowSchema);

impl SyntaxCopy for crate::ast::RetainedRowSource {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        if copying.purpose == super::CopyPurpose::Stored {
            return Err(crate::SQLError::Internal(
                "stored syntax contains an execution-scoped row source".into(),
            ));
        }
        Ok(self.clone())
    }
}

impl SyntaxCopy for crate::ast::RetainedInputLiteral {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        if copying.purpose == super::CopyPurpose::Executable {
            return Ok(self.clone());
        }
        let (literal, bytes) = self.0.capture_with_footprint(&copying.control)?;
        copying.retained_children = copying
            .retained_children
            .checked_add(bytes)
            .ok_or(uqa_core::memory::MemoryError::SizeOverflow)?;
        Ok(Self(literal))
    }
}

impl uqa_core::memory::ObserveAllocations for crate::ast::RetainedInputLiteral {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> std::result::Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.0)
    }
}

syntax_enum!(observe crate::SQLParam {
    Scalar(value), TypedScalar { value, ty }, DeferredError { ty, error },
    Vector(values), Tensor(values), TypedTensor(tensor)
});

mod ast;
mod catalog_authority;
mod catalog_collations;
mod catalog_events;
mod catalog_foreign;
mod catalog_graphs;
mod catalog_types;
mod catalog_views;
mod command;

observe_syntax!(struct crate::ast::DefinitionOption {name, value});
observe_syntax!(enum crate::ast::DefinitionOptionValue { Boolean(value), Integer(value), Float(value), String(value) });

syntax_struct!(observe crate::ast::ObjectACLEntry {
    role,
    grantor,
    grant_option
});
native_struct!(crate::expr::composites::CompositeConstantSource { value, descriptors });
syntax_struct!(observe crate::explain::ExplainOptions { options });
syntax_struct!(crate::explain::ExplainOption { name, value });
syntax_enum!(crate::explain::ExplainOptionValue { Boolean(value), Integer(value), Float(value), String(value) });
