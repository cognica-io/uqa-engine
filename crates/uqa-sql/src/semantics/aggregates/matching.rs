//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Grouping identity observes existing metadata and admits only retained value decoding.

use crate::{ir::RetainedScalarLiteral, SQLError, ScalarExpr};
use uqa_core::{memory::ProductionControl, Value};

mod retained;

pub fn exprs_match_with_control(
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    Ok(match (lhs, rhs) {
        (ScalarExpr::RetainedLiteral(left), ScalarExpr::RetainedLiteral(right)) => {
            retained::same(left, right, control)?
        }
        (ScalarExpr::RetainedLiteral(literal), other)
        | (other, ScalarExpr::RetainedLiteral(literal)) => {
            retained::inline(literal, other, control)?
        }
        (
            ScalarExpr::Collated {
                expr: left,
                ty: left_type,
                collation: left_collation,
            },
            ScalarExpr::Collated {
                expr: right,
                ty: right_type,
                collation: right_collation,
            },
        ) => {
            left_type == right_type
                && left_collation == right_collation
                && exprs_match_with_control(left, right, control)?
        }
        (ScalarExpr::Star, ScalarExpr::Star) => true,
        (ScalarExpr::QualifiedStar(a), ScalarExpr::QualifiedStar(b)) => a == b,
        (
            ScalarExpr::Column(a) | ScalarExpr::QualifiedColumn { column: a, .. },
            ScalarExpr::Column(b) | ScalarExpr::QualifiedColumn { column: b, .. },
        ) => {
            a == b
                && lhs
                    .reference_qualifier()
                    .zip(rhs.reference_qualifier())
                    .is_none_or(|(left, right)| left == right)
        }
        (ScalarExpr::Literal(a), ScalarExpr::Literal(b)) => super::literals_equal(a, b),
        (ScalarExpr::TypedLiteral { .. }, ScalarExpr::TypedLiteral { .. }) => {
            typed_literals_match(lhs, rhs)
        }
        (ScalarExpr::Param(a), ScalarExpr::Param(b))
        | (ScalarExpr::Position(a), ScalarExpr::Position(b)) => a == b,
        (ScalarExpr::InternalColumn(a), ScalarExpr::InternalColumn(b)) => a == b,
        (ScalarExpr::WindowCall { .. }, ScalarExpr::WindowCall { .. }) => {
            window_calls_match(lhs, rhs, control)?
        }
        (ScalarExpr::Func { .. }, ScalarExpr::Func { .. }) => {
            function_exprs_match(lhs, rhs, control)?
        }
        (
            ScalarExpr::Binary {
                op: ao,
                lhs: al,
                rhs: ar,
            },
            ScalarExpr::Binary {
                op: bo,
                lhs: bl,
                rhs: br,
            },
        ) => {
            ao == bo
                && exprs_match_with_control(al, bl, control)?
                && exprs_match_with_control(ar, br, control)?
        }
        (ScalarExpr::And(a), ScalarExpr::And(b))
        | (ScalarExpr::Or(a), ScalarExpr::Or(b))
        | (ScalarExpr::Array(a), ScalarExpr::Array(b))
        | (ScalarExpr::Row(a), ScalarExpr::Row(b)) => sequence(a, b, control)?,
        (ScalarExpr::Not(a), ScalarExpr::Not(b))
        | (ScalarExpr::UnaryMinus(a), ScalarExpr::UnaryMinus(b)) => {
            exprs_match_with_control(a, b, control)?
        }
        (
            ScalarExpr::CompositeRow {
                items: a,
                binding: ab,
                bound_type: at,
            },
            ScalarExpr::CompositeRow {
                items: b,
                binding: bb,
                bound_type: bt,
            },
        ) => ab == bb && at == bt && sequence(a, b, control)?,
        (
            ScalarExpr::Cast {
                expr: a, ty: at, ..
            },
            ScalarExpr::Cast {
                expr: b, ty: bt, ..
            },
        ) => at == bt && exprs_match_with_control(a, b, control)?,
        _ => conditional_matches(lhs, rhs, control)?,
    })
}

fn optional(
    left: Option<&ScalarExpr>,
    right: Option<&ScalarExpr>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    match (left, right) {
        (None, None) => Ok(true),
        (Some(a), Some(b)) => exprs_match_with_control(a, b, control),
        _ => Ok(false),
    }
}

fn conditional_matches(
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    use ScalarExpr::{Between, Case, InList, IsNull};
    Ok(match (lhs, rhs) {
        (
            IsNull {
                expr: a,
                negated: an,
            },
            IsNull {
                expr: b,
                negated: bn,
            },
        ) => an == bn && exprs_match_with_control(a, b, control)?,
        (
            Between {
                expr: a,
                low: al,
                high: ah,
            },
            Between {
                expr: b,
                low: bl,
                high: bh,
            },
        ) => {
            exprs_match_with_control(a, b, control)?
                && exprs_match_with_control(al, bl, control)?
                && exprs_match_with_control(ah, bh, control)?
        }
        (
            InList {
                expr: a,
                list: al,
                negated: an,
            },
            InList {
                expr: b,
                list: bl,
                negated: bn,
            },
        ) => an == bn && exprs_match_with_control(a, b, control)? && sequence(al, bl, control)?,
        (
            Case {
                base: a,
                when: aw,
                else_branch: ae,
            },
            Case {
                base: b,
                when: bw,
                else_branch: be,
            },
        ) => {
            if aw.len() != bw.len() || !optional(a.as_deref(), b.as_deref(), control)? {
                return Ok(false);
            }
            for ((ac, av), (bc, bv)) in aw.iter().zip(bw) {
                if !exprs_match_with_control(ac, bc, control)?
                    || !exprs_match_with_control(av, bv, control)?
                {
                    return Ok(false);
                }
            }
            optional(ae.as_deref(), be.as_deref(), control)?
        }
        _ => false,
    })
}

fn sequence(
    left: &[ScalarExpr],
    right: &[ScalarExpr],
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    if left.len() != right.len() {
        return Ok(false);
    }
    for (left, right) in left.iter().zip(right) {
        if !exprs_match_with_control(left, right, control)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn window_calls_match(
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let (
        ScalarExpr::WindowCall {
            name: left,
            args: la,
            spec: ls,
            filter: lf,
            modifiers: lm,
        },
        ScalarExpr::WindowCall {
            name: right,
            args: ra,
            spec: rs,
            filter: rf,
            modifiers: rm,
        },
    ) = (lhs, rhs)
    else {
        return Ok(false);
    };
    Ok(left == right
        && lm == rm
        && ls == rs
        && sequence(la, ra, control)?
        && optional(lf.as_deref(), rf.as_deref(), control)?)
}

fn function_exprs_match(
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let (
        ScalarExpr::Func {
            order_syntax: aos,
            name: an,
            binding: ab,
            args: aa,
            distinct: ad,
            order_by: ao,
            filter: af,
        },
        ScalarExpr::Func {
            order_syntax: bos,
            name: bn,
            binding: bb,
            args: ba,
            distinct: bd,
            order_by: bo,
            filter: bf,
        },
    ) = (lhs, rhs)
    else {
        return Ok(false);
    };
    if !an.eq_ignore_ascii_case(bn)
        || ab != bb
        || ad != bd
        || aos != bos
        || !sequence(aa, ba, control)?
        || ao.len() != bo.len()
    {
        return Ok(false);
    }
    for (left, right) in ao.iter().zip(bo) {
        if left.descending != right.descending
            || left.nulls != right.nulls
            || !exprs_match_with_control(&left.expr, &right.expr, control)?
        {
            return Ok(false);
        }
    }
    optional(af.as_deref(), bf.as_deref(), control)
}

fn typed_literals_match(lhs: &ScalarExpr, rhs: &ScalarExpr) -> bool {
    let (
        ScalarExpr::TypedLiteral {
            value: av,
            ty: at,
            bound_type: ab,
            parameter_index: ap,
            composite_source: ac,
            collation_oid: ao,
        },
        ScalarExpr::TypedLiteral {
            value: bv,
            ty: bt,
            bound_type: bb,
            parameter_index: bp,
            composite_source: bc,
            collation_oid: bo,
        },
    ) = (lhs, rhs)
    else {
        return false;
    };
    at == bt && ab == bb && ap == bp && ac == bc && ao == bo && super::literals_equal(av, bv)
}

fn retained_value_matches(
    literal: &RetainedScalarLiteral,
    value: &Value,
    other: &ScalarExpr,
) -> bool {
    match (&literal.declaration, other) {
        (None, ScalarExpr::Literal(other)) => super::literals_equal(value, other),
        (
            Some(declaration),
            ScalarExpr::TypedLiteral {
                value: other,
                ty,
                bound_type,
                parameter_index,
                composite_source,
                collation_oid,
            },
        ) => {
            declaration == ty
                && literal.ty == *bound_type
                && parameter_index.is_none()
                && composite_source.is_none()
                && literal.collation_oid == *collation_oid
                && super::literals_equal(value, other)
        }
        _ => false,
    }
}
