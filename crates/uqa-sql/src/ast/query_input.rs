//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored query constructors share scalar input admission and retain native children without evaluating their expressions.

use super::{
    stored_input::{invalid, Input, InputError, Values},
    AssignmentStep, AssignmentTarget, AssignmentTargets, CTEBody, CTECycleClause,
    CTEMaterialization, CTESearchClause, ColumnType, DeleteStmt, Expr, FrameBound, FrameExclusion,
    FrameMode, FromClause, FunctionBinding, InsertStmt, InternalRelationId, JoinKind, JoinUsing,
    LockStrength, LockWait, LockingClause, MergeStmt, MergeTargetColumnBinding, MergeWhen,
    MultipleAssignmentTargets, NullsOrder, OnConflict, OnConflictAction, OperatorJoinRelations,
    OrderBy, OverridingKind, Projection, Quantifier, ReturningAliases, SelectStmt, SetOp,
    SetOpKind, TableFunction, UpdateStmt, WindowCallModifiers, WindowDefinition, WindowFrame,
    WindowReference, WindowReferenceKind, WindowSpec, CTE,
};
use crate::{ast::ComparisonOperator, ir::BoundSubqueryTest};
use uqa_core::{json::JSONToken, memory::Produced};

#[macro_use]
mod fields;
mod assignments;
mod mutations;
mod projected;
mod queries;
mod sources;
#[cfg(test)]
mod tests;

trait Stored: Sized {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<Self>, InputError>;
}

mod construction;
pub(in crate::ast) use construction::Native;
use construction::Parts;

impl<'a> Input<'a, '_> {
    fn stored<T: Stored>(
        &mut self,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<T>, InputError> {
        T::read(self, token, values)
    }

    pub(in crate::ast) fn query_payload(
        &mut self,
        tag: &str,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<Expr>, InputError> {
        match tag {
            "ScalarSubquery" => {
                let mut parts = Parts::new(self.control);
                let body = parts.take(self.stored(token, values)?);
                parts.finish(Expr::ScalarSubquery(body))
            }
            "ArraySubquery" => {
                let mut parts = Parts::new(self.control);
                let body = parts.take(self.stored(token, values)?);
                parts.finish(Expr::ArraySubquery(body))
            }
            "Exists" => fields!(
                self,
                token,
                values,
                Expr::Exists {
                    body: required,
                    negated: required
                }
            ),
            "InSubquery" => fields!(
                self,
                token,
                values,
                Expr::InSubquery {
                    expr: required,
                    body: required,
                    negated: required
                }
            ),
            "QuantifiedSubquery" => fields!(
                self,
                token,
                values,
                Expr::QuantifiedSubquery {
                    expr: required,
                    body: required,
                    operator: required,
                    quantifier: required,
                    test: default(None)
                }
            ),
            "WindowCall" => fields!(
                self,
                token,
                values,
                Expr::WindowCall {
                    name: required,
                    args: required,
                    spec: required,
                    filter: default(None),
                    modifiers: default(WindowCallModifiers::default())
                }
            ),
            _ => Err(invalid()),
        }
    }
}

macro_rules! stored_name {
    ($name:ty $(, $convert:ident)?) => {
        impl Stored for $name {
            fn read<'a>(
                input: &mut Input<'a, '_>,
                token: JSONToken<'a>,
                _: &Values<'_>,
            ) -> Result<Native<Self>, InputError> {
                let mut parts = Parts::new(input.control);
                let name = input.text(token)?;
                $(let name = name.$convert(&input.control)?;)?
                let name = parts.take(name);
                parts.finish(name.into())
            }
        }
    };
}
stored_name!(crate::catalog::languages::RoutineLanguage);
stored_name!(crate::ast::CallName, into_boxed_str);
stored_name!(crate::ast::TableQualifier);
impl Stored for String {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        _: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        Native::new(input.text(token)?, input.control)
    }
}
impl Stored for bool {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        _: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        Native::new(
            input.scalar(super::stored_input::boolean(token)?)?,
            input.control,
        )
    }
}
impl Stored for Expr {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        input.query_expression(token, values)
    }
}
impl Stored for FunctionBinding {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        _: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        Native::new(input.function_binding(token)?, input.control)
    }
}
impl Stored for ColumnType {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        _: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        Native::new(input.column(token)?, input.control)
    }
}
impl<T: Stored> Stored for Option<T> {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        if token == JSONToken::Null {
            return Parts::new(input.control).finish(None);
        }
        let (value, memory) = input.stored::<T>(token, values)?.into_parts();
        Native::new(input.control.finish(Some(value), memory)?, input.control)
    }
}
impl<T: Stored> Stored for Vec<T> {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        let mut output = uqa_core::memory::ProductionVec::new(input.control);
        let mut cursor = input.array_cursor(token)?;
        while let Some(token) = cursor.next(input)? {
            output.push_produced(input.stored(token, values)?.into())?;
        }
        Native::new(output.finish()?, input.control)
    }
}
impl<T: Stored> Stored for Box<T> {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        let value = input.stored::<T>(token, values)?;
        let allocation = input.control.reserve(size_of::<T>())?;
        let (value, memory) = value.into_parts();
        Native::new(
            input
                .control
                .finish(Box::new(value), input.control.combine(memory, allocation))?,
            input.control,
        )
    }
}
impl<A: Stored, B: Stored> Stored for (A, B) {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        if token != JSONToken::StartArray {
            return Err(invalid());
        }
        let mut first = None;
        let mut second = None;
        let mut cursor = input.field_cursor(token, &["0", "1"], [3, 3], false)?;
        while let Some((index, token)) = cursor.next(input)? {
            if index == 0 {
                first = Some(input.stored(token, values)?);
            } else {
                second = Some(input.stored(token, values)?);
            }
        }
        let mut parts = Parts::new(input.control);
        let result = (
            parts.take(first.ok_or_else(invalid)?),
            parts.take(second.ok_or_else(invalid)?),
        );
        parts.finish(result)
    }
}

macro_rules! numbers {
    ($($ty:ty),* $(,)?) => {$(impl Stored for $ty {
        fn read<'a>(input: &mut Input<'a, '_>, token: JSONToken<'a>, _: &Values<'_>) -> Result<Native<Self>, InputError> {
            Native::new(input.scalar(super::stored_input::number(token)?)?, input.control)
        }
    })*};
}
numbers!(u32, u64, usize, i16, std::num::NonZeroU32);

macro_rules! projected_units {
    ($($ty:ident { $($variant:ident),+ $(,)? }),+ $(,)?) => {$(
        const _: fn(&$ty) = |value| match value { $($ty::$variant => (),)+ };
        impl crate::ast::query_input::projected::Projected for $ty {
            fn read_value<'i, 'a>(
                input: crate::ast::query_input::projected::Input<'i>, work: &'a mut crate::ast::query_input::projected::Work<'i>,
            ) -> crate::ast::query_input::projected::Result<crate::ast::query_input::projected::Read<'a, Self>> {
                crate::ast::query_input::projected::frame(input.control, async move {
                    let tag = input.tag(work).await?;
                    let value = input.unit_name::<Self>(tag.name, work).await?;
                    tag.unit(input, work).await?;
                    input.scalar(value)
                })
            }
        }
    )+};
}
macro_rules! units {
    ($($ty:ident { $($variant:ident),+ $(,)? }),+ $(,)?) => {
        projected_units!($($ty { $($variant),+ }),+);
        $(impl Stored for $ty {
            fn read<'a>(input: &mut Input<'a, '_>, token: JSONToken<'a>, _: &Values<'_>) -> Result<Native<Self>, InputError> {
                let tag = input.unit_tag(token)?;
                Native::new(input.scalar(crate::ast::stored_input::unit(&tag)?)?, input.control)
            }
        })+
    };
}
units!(
    ComparisonOperator {
        Equal,
        NotEqual,
        Less,
        LessEqual,
        Greater,
        GreaterEqual
    },
    Quantifier { Any, All },
    NullsOrder { First, Last },
    FrameMode {
        Rows,
        Range,
        Groups
    },
    FrameExclusion {
        NoOthers,
        CurrentRow,
        Group,
        Ties
    },
    WindowReferenceKind { Direct, Copy },
    CTEMaterialization {
        Default,
        Materialized,
        NotMaterialized
    },
    SetOpKind {
        Union,
        Intersect,
        Except
    },
    JoinKind {
        Inner,
        Left,
        Right,
        Full,
        Cross
    },
    LockStrength {
        ForKeyShare,
        ForShare,
        ForNoKeyUpdate,
        ForUpdate
    },
    LockWait {
        Block,
        SkipLocked,
        NoWait
    },
    OverridingKind {
        SystemValue,
        UserValue
    }
);

impl Stored for InternalRelationId {
    fn read<'a>(
        input: &mut Input<'a, '_>,
        token: JSONToken<'a>,
        _: &Values<'_>,
    ) -> Result<Native<Self>, InputError> {
        Native::new(
            input.scalar(Self::from_raw(super::stored_input::number(token)?))?,
            input.control,
        )
    }
}

stored_enum!(BoundSubqueryTest {
    Comparison { strategy: required, operators: required },
    Function { operator: required, binding: required }
});

mod declarations;
