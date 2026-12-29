//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};
use crate::{
    ast::Expr,
    construction,
    plan::copy::syntax::native::{Field, Input, Nested},
};
use uqa_core::{memory::ProductionControl, Value};

type StoredExpression = construction::Output<Result<Nested<Expr>>>;

observe_inline!(crate::ast::BinaryOp, crate::ast::FunctionCallSyntax);

syntax_enum!(observe crate::ast::Quantifier { Any, All });

impl SyntaxCopy for crate::ast::BinaryOp {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.check()?;
        Ok(*self)
    }
}

impl SyntaxCopy for crate::ast::ComparisonOperator {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        copying.check()?;
        Ok(*self)
    }
}

macro_rules! copied_variant {
    ($input:ident, $field:ident, $variant:ident $(($($item:ident),+))? $({$($member:ident),*})?) => {
        Self::$variant $(($($field!($input, $item)),+))? $({$($member: $field!($input, $member)),*})?
    };
}

macro_rules! expression_fields {
    ($source:expr, $input:ident, $field:ident; $($variant:ident $(($($item:ident),+))? $({$($member:ident),*})?),* $(,)?) => {
        match $source {
            $(Self::$variant $(($($item),+))? $({$($member),*})? =>
                copied_variant!($input, $field, $variant $(($($item),+))? $({$($member),*})?)),*
        }
    };
}
macro_rules! inline_field {
    ($input:ident, $field:ident) => {
        $input.field(stringify!($field), |copying| $field.copy_syntax(copying))?
    };
}
macro_rules! native_field {
    ($input:ident, $field:ident) => {
        $input.field($field).await?
    };
}

// Choose the variant before reserving its suspended constructor. Each expression then pays only for the fields it will copy.
macro_rules! submit_variant {
    ($work:ident, $control:ident, $variant:ident) => {
        $work.submit(move |work| async move { Input::new($control, work).finish_nested(Self::$variant) })
    };
    ($work:ident, $control:ident, $variant:ident $fields:tt) => {
        $work.submit(move |work| async move {
            let mut input = Input::new($control, work);
            let value = copied_variant!(input, native_field, $variant $fields);
            input.finish_nested(value)
        })
    };
}

impl Field for Expr {
    fn fits(&self, window: &mut crate::plan::copy::syntax::native::Window) -> bool {
        self.fits_stored_window(window)
    }

    async fn copy_from<'s>(&'s self, parent: &mut Input<'s>) -> Result<Self> {
        if matches!(
            self,
            Self::Star
                | Self::Default
                | Self::Param(_)
                | Self::InternalColumn(_)
                | Self::Position(_)
                | Self::Literal(
                    Value::Void | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Float(_)
                )
        ) {
            return parent.inline(self);
        }
        // The driver polls each recursive expression constructor independently of its parent.
        let output = self.submit_stored_fields(parent.control(), &mut parent.work)?;
        parent.take_nested(construction::receive(output).await?)
    }
}

macro_rules! syntax_expression {
    ($($variant:ident $(($($item:ident),+))? $({$($member:ident),*})?),* $(,)?) => {
        uqa_sql_types::observe_syntax!(enum crate::ast::Expr { $($variant $(($($item),+))? $({$($member),*})?),* });
        impl SyntaxCopy for crate::ast::Expr {
            fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
                copying.check()?;
                if copying.purpose == crate::plan::copy::CopyPurpose::Definition && matches!(self, Self::WindowCall { .. } | Self::ScalarSubquery(_) | Self::ArraySubquery(_) | Self::Exists { .. } | Self::InSubquery { .. } | Self::QuantifiedSubquery { .. }) {
                    return Err(crate::SQLError::Internal("stored definition contains a query or window expression".into()));
                }
                if let Some(number) = copying.parameters.and_then(|parameters| parameters(self)) { return Ok(Self::Param(number)); }
                Ok(expression_fields!(self, copying, inline_field; $($variant $(($($item),+))? $({$($member),*})?),*))
            }
        }

        impl Expr {
            fn fits_stored_window(&self, window: &mut crate::plan::copy::syntax::native::Window) -> bool {
                if !window.slots(1) {
                    return false;
                }
                match self {
                    $(Self::$variant $(($($item),+))? $({$($member),*})? =>
                        fields_fit!(window; $($($item,)+)? $($($member,)*)?)
                    ),*
                }
            }

            fn submit_stored_fields<'s>(
                &'s self, control: ProductionControl<'s>, work: &mut construction::Work<'s>,
            ) -> Result<StoredExpression> {
                Ok(match self {
                    $(Self::$variant $(($($item),+))? $({$($member),*})? =>
                        submit_variant!(work, control, $variant $(($($item),+))? $({$($member),*})?)?,)*
                })
            }
        }
    };
}

syntax_expression! {
    Star,
    QualifiedStar(value0),
    Default,
    Column(value0),
    QualifiedColumn { qualifier, column },
    InternalColumn(value0),
    Literal(value0),
    TypedLiteral { value, ty, collation_oid, composite_source },
    Position(value0),
    Param(value0),
    Func { name, binding, args, distinct, order_by, order_syntax, filter },
    Array(value0),
    Row(value0),
    CompositeRow { items, binding },
    Binary { op, lhs, rhs },
    UnaryMinus(value0),
    Not(value0),
    And(value0),
    Or(value0),
    IsNull { expr, negated },
    Between { expr, low, high },
    InList { expr, list, negated },
    WindowCall { name, args, spec, filter, modifiers },
    Case { base, when, else_branch },
    Cast { implicit, expr, ty },
    ScalarSubquery(value0),
    ArraySubquery(value0),
    Exists { body, negated },
    InSubquery { expr, body, negated },
    QuantifiedSubquery { expr, body, operator, quantifier, test },
    RetainedLiteral(value0)
}

native_enum!(observe crate::ast::FrameBound {
    UnboundedPreceding,
    UnboundedFollowing,
    CurrentRow,
    Preceding(value0),
    Following(value0)
});

syntax_enum!(observe crate::ast::FrameExclusion {
    NoOthers,
    CurrentRow,
    Group,
    Ties
});

syntax_enum!(observe crate::ast::FrameMode {
    Rows,
    Range,
    Groups
});

syntax_enum!(observe crate::ast::NullsOrder { First, Last });

native_struct!(observe crate::ast::OrderBy {
    expr,
    descending,
    nulls
});

native_struct!(observe crate::ast::Projection { expr, alias });

syntax_struct!(observe crate::ast::WindowCallModifiers {
    distinct,
    ordered,
    within_group
});

native_struct!(crate::ast::WindowDefinition {
    name,
    inherited,
    spec
});

native_struct!(observe crate::ast::WindowFrame {
    mode,
    start,
    end,
    between,
    exclusion
});

native_struct!(observe crate::ast::WindowReference { name, kind });

syntax_enum!(observe crate::ast::WindowReferenceKind { Direct, Copy });

impl SyntaxCopy for crate::ast::WindowSpec {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        if copying.purpose == crate::plan::copy::CopyPurpose::Stored {
            return crate::plan::copy::stored_plan::Inline::project(self, copying);
        }
        Ok(Self {
            raw_definition: copying.field("raw_definition", |copying| {
                if copying.parameters.is_some() {
                    Ok(None)
                } else {
                    self.raw_definition.copy_syntax(copying)
                }
            })?,
            definition: self.definition,
            reference: copying.field("reference", |copying| self.reference.copy_syntax(copying))?,
            partition_by: copying.field("partition_by", |copying| {
                self.partition_by.copy_syntax(copying)
            })?,
            order_by: copying.field("order_by", |copying| self.order_by.copy_syntax(copying))?,
            frame: copying.field("frame", |copying| self.frame.copy_syntax(copying))?,
        })
    }
}

uqa_sql_types::observe_syntax!(struct crate::ast::WindowSpec {
    raw_definition, definition, reference, partition_by, order_by, frame
});
