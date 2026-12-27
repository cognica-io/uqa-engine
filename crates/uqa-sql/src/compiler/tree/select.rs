//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SELECT clauses, grouping, ordering, set operations, and CTEs.

use super::{
    compile_expr, compile_from_list, compile_named_windows, extract_strings, Expr, FromClause,
    JoinKind, Node, NodeEnum, OrderBy, Projection, Result, SQLError, SelectStmt, SetOp, SetOpKind,
    Value, CTE,
};
use crate::semantics::locking::null_rejection::{
    combine_truth_values, negate_truth_values, TRUTH_ANY, TRUTH_FALSE, TRUTH_NULL, TRUTH_TRUE,
};
mod cte;
pub(in crate::compiler) use cte::compile_with_clause;

pub(in crate::compiler) fn compile_select(
    stmt: &pg_query::protobuf::SelectStmt,
) -> Result<SelectStmt> {
    let head = SelectHead::compile(stmt)?;
    head.finish(compile_projections(&stmt.target_list)?)
}

/// The clauses evaluated before the target list in a SELECT. A suspended
/// subquery keeps these values and resumes with its completed projections.
struct SelectHead<'a> {
    stmt: &'a pg_query::protobuf::SelectStmt,
    locking: Vec<crate::ast::LockingClause>,
    named_windows: super::window::NamedWindows,
    with_ties: bool,
    from: Option<FromClause>,
}

impl<'a> SelectHead<'a> {
    fn compile(stmt: &'a pg_query::protobuf::SelectStmt) -> Result<Self> {
        let locking = super::locking::compile_locking_clauses(&stmt.locking_clause)?;
        if stmt.into_clause.is_some() {
            return Err(SQLError::Unsupported("SELECT INTO is not supported".into()));
        }
        let named_windows = compile_named_windows(&stmt.window_clause)?;
        let with_ties = stmt.limit_option() == pg_query::protobuf::LimitOption::WithTies;
        if with_ties && stmt.sort_clause.is_empty() {
            return Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: "WITH TIES cannot be specified without ORDER BY clause".into(),
            });
        }
        if stmt.op != pg_query::protobuf::SetOperation::SetopNone as i32 && !locking.is_empty() {
            return Err(SQLError::Unsupported(format!(
                "{} is not allowed with UNION/INTERSECT/EXCEPT",
                locking[0].strength.sql_name()
            )));
        }
        if stmt.op != pg_query::protobuf::SetOperation::SetopNone as i32 {
            for operand in [stmt.larg.as_deref(), stmt.rarg.as_deref()]
                .into_iter()
                .flatten()
            {
                let operand_locking =
                    super::locking::compile_locking_clauses(&operand.locking_clause)?;
                if let Some(clause) = operand_locking.first() {
                    return Err(SQLError::Unsupported(format!(
                        "{} is not allowed with UNION/INTERSECT/EXCEPT",
                        clause.strength.sql_name()
                    )));
                }
            }
        }
        Ok(Self {
            stmt,
            locking,
            named_windows,
            with_ties,
            from: compile_from_list(&stmt.from_clause)?,
        })
    }

    #[expect(clippy::too_many_lines, reason = "preserves PostgreSQL lowering order")]
    fn finish(self, mut projections: Vec<Projection>) -> Result<SelectStmt> {
        let Self {
            stmt,
            locking,
            mut named_windows,
            with_ties,
            mut from,
        } = self;
        let mut values = compile_values_lists(&stmt.values_lists)?;
        let r#where = stmt
            .where_clause
            .as_ref()
            .map(|w| compile_expr(w))
            .transpose()?;
        let order_by = compile_order_by(&stmt.sort_clause)?;
        let limit = compile_limit_offset_expr(stmt.limit_count.as_deref(), !with_ties)?;
        let offset = compile_limit_offset_expr(stmt.limit_offset.as_deref(), true)?;
        let (group_by, grouping_sets) = compile_group_clause(&stmt.group_clause)?;
        // A wildcard can contribute any number of targets. Its ordinals belong to the bound list.
        let group_by = resolve_group_by_ordinals(group_by, &projections);
        // A grouping set needs the target number itself even when the output
        // width is already known. Two equal targets may participate independently.
        let having = stmt
            .having_clause
            .as_ref()
            .map(|h| compile_expr(h))
            .transpose()?;
        let with = match stmt.with_clause.as_ref() {
            Some(wc) => compile_with_clause(wc)?,
            None => Vec::new(),
        };
        // A bare VALUES statement can use the compact Statement::Values path, but ordering or slicing turns VALUES into a complete query expression. Put its rows below a star projection so those clauses are planned instead of being discarded by the standalone VALUES executor.
        if !values.is_empty() && (!order_by.is_empty() || limit.is_some() || offset.is_some()) {
            from = Some(FromClause::Values {
                lateral: false,
                rows: std::mem::take(&mut values),
                alias: None,
                column_aliases: Vec::new(),
                internal_relation: None,
                internal_column_types: Vec::new(),
                internal_column_collations: Vec::new(),
            });
            projections = vec![Projection {
                expr: Expr::Star,
                alias: None,
            }];
        }
        let mut set_op = compile_set_op(stmt)?;

        // For UNION / INTERSECT / EXCEPT shapes the outer SelectStmt carries:
        //   * its own `sortClause` / `limitCount` / `limitOffset` -> the
        //     *combined* ORDER BY / LIMIT / OFFSET applied to `lhs <op> rhs`
        //     (those land on `set_op.combined_*`).
        //   * empty `targetList` / `fromClause`; the LHS branch (with its
        //     own clauses, including its own optional `ORDER BY` / `LIMIT`)
        //     lives in `stmt.larg`. We preserve that full subtree on `SetOp::left`
        //     and mirror its basic clauses on the parent for output-column
        //     discovery and backward compatibility with serialized AST users.
        let (projections, values, mut from, r#where, group_by, order_by, limit, with_ties, offset) =
            if set_op.is_some() {
                // Promote the outer (combined) clauses onto the SetOp and
                // replace the parent's clauses with the LHS branch's.
                if let Some(so) = set_op.as_mut() {
                    so.combined_order_by = order_by;
                    so.combined_limit = limit;
                    so.combined_with_ties = with_ties;
                    so.combined_offset = offset;
                }
                let lhs_node = stmt
                    .larg
                    .as_deref()
                    .ok_or_else(|| SQLError::Internal("set op missing left".into()))?;
                let lhs = compile_select(lhs_node)?;
                if let Some(so) = set_op.as_mut() {
                    so.left = Some(Box::new(lhs.clone()));
                }
                (
                    lhs.projections,
                    lhs.values,
                    lhs.from,
                    lhs.r#where,
                    lhs.group_by,
                    lhs.order_by,
                    lhs.limit,
                    lhs.with_ties,
                    lhs.offset,
                )
            } else {
                (
                    projections,
                    values,
                    from,
                    r#where,
                    group_by,
                    order_by,
                    limit,
                    with_ties,
                    offset,
                )
            };

        if let Some(from) = from.as_mut() {
            reduce_null_rejected_outer_joins_to_fixpoint(from, r#where.as_ref());
        }

        let (distinct, distinct_on) = compile_distinct_clause(&stmt.distinct_clause)?;
        let mut compiled = SelectStmt {
            windows: Vec::new(),
            projections,
            values,
            from,
            r#where,
            group_by,
            grouping_sets,
            group_distinct: stmt.group_distinct,
            having,
            order_by,
            limit,
            with_ties,
            offset,
            with,
            set_op,
            distinct,
            distinct_on,
            locking,
        };
        super::resolve_named_windows_in_select(&mut compiled, &mut named_windows)?;
        super::locking::validate_select_locking(&compiled)?;
        super::locking::propagate_select_locking(&mut compiled)?;
        Ok(compiled)
    }
}

/// `PostgreSQL`'s planner reduces an outer join before row-lock validation when a qualification cannot be true for the join's null-extended side. The WHERE clause always qualifies; once a join is (or becomes) inner, its ON condition also filters every row and joins nested below it can reduce through it, so the rewrite iterates to a fixpoint. Keeping the rewrite in the typed tree lets execution and validation see the same effective join kind.
fn reduce_null_rejected_outer_joins_to_fixpoint(from: &mut FromClause, predicate: Option<&Expr>) {
    loop {
        let mut quals: Vec<Expr> = predicate.iter().map(|expr| (*expr).clone()).collect();
        collect_inner_join_quals(from, &mut quals);
        let mut changed = false;
        for qual in &quals {
            changed |= reduce_null_rejected_outer_joins(from, qual);
        }
        if !changed {
            break;
        }
    }
}

/// ON conditions of joins that are inner (or reduced to inner) and every join above them is inner as well, so the condition applies to all rows the enclosing FROM item can produce.
fn collect_inner_join_quals(from: &FromClause, quals: &mut Vec<Expr>) {
    let FromClause::Join {
        left,
        right,
        kind,
        on,
        ..
    } = from
    else {
        return;
    };
    if !matches!(kind, JoinKind::Inner) {
        return;
    }
    if let Some(on) = on.as_ref() {
        quals.push(on.clone());
    }
    collect_inner_join_quals(left, quals);
    collect_inner_join_quals(right, quals);
}

fn reduce_null_rejected_outer_joins(from: &mut FromClause, predicate: &Expr) -> bool {
    let FromClause::Join {
        left, right, kind, ..
    } = from
    else {
        return false;
    };
    let mut left_names = std::collections::BTreeSet::new();
    let mut right_names = std::collections::BTreeSet::new();
    collect_visible_qualifiers(left, &mut left_names);
    collect_visible_qualifiers(right, &mut right_names);
    let rejects_left = predicate_rejects_null_extended_side(predicate, &left_names);
    let rejects_right = predicate_rejects_null_extended_side(predicate, &right_names);
    let reduced = match (*kind, rejects_left, rejects_right) {
        (JoinKind::Left, _, true) | (JoinKind::Right, true, _) => JoinKind::Inner,
        (JoinKind::Full, true, true) => JoinKind::Inner,
        (JoinKind::Full, true, false) => JoinKind::Left,
        (JoinKind::Full, false, true) => JoinKind::Right,
        (kind, _, _) => kind,
    };
    let mut changed = reduced != *kind;
    *kind = reduced;
    changed |= reduce_null_rejected_outer_joins(left, predicate);
    changed |= reduce_null_rejected_outer_joins(right, predicate);
    changed
}

fn collect_visible_qualifiers(from: &FromClause, names: &mut std::collections::BTreeSet<String>) {
    match from {
        crate::ast::FromClause::RetainedRows(_) => {}
        FromClause::Table {
            name,
            qualifier,
            alias,
            ..
        } => {
            if let Some(alias) = alias {
                names.insert(alias.clone());
            } else {
                names.insert(qualifier.clone());
                names.insert(name.clone());
                if let Some((_, local)) = name.rsplit_once('.') {
                    names.insert(local.to_string());
                }
            }
        }
        FromClause::Join {
            left, right, alias, ..
        } => {
            if let Some(alias) = alias {
                names.insert(alias.clone());
            } else {
                collect_visible_qualifiers(left, names);
                collect_visible_qualifiers(right, names);
            }
        }
        FromClause::Values { alias, .. }
        | FromClause::Subquery { alias, .. }
        | FromClause::Function { alias, .. }
        | FromClause::FunctionGroup { alias, .. } => {
            if let Some(alias) = alias {
                names.insert(alias.clone());
            }
        }
    }
}

fn predicate_rejects_null_extended_side(
    expression: &Expr,
    qualifiers: &std::collections::BTreeSet<String>,
) -> bool {
    !qualifiers.is_empty() && truth_values_with_null_side(expression, qualifiers) & TRUTH_TRUE == 0
}

fn truth_values_with_null_side(
    expression: &Expr,
    qualifiers: &std::collections::BTreeSet<String>,
) -> u8 {
    match expression {
        Expr::Literal(Value::Bool(value)) => {
            if *value {
                TRUTH_TRUE
            } else {
                TRUTH_FALSE
            }
        }
        Expr::Literal(Value::Null) => TRUTH_NULL,
        Expr::IsNull { expr, negated } if expression_is_null_with_side(expr, qualifiers) => {
            if *negated {
                TRUTH_FALSE
            } else {
                TRUTH_TRUE
            }
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            let value_is_null = expression_is_null_with_side(expr, qualifiers);
            let low_is_null = expression_is_null_with_side(low, qualifiers);
            let high_is_null = expression_is_null_with_side(high, qualifiers);
            if value_is_null || (low_is_null && high_is_null) {
                TRUTH_NULL
            } else if low_is_null || high_is_null {
                TRUTH_FALSE | TRUTH_NULL
            } else {
                TRUTH_ANY
            }
        }
        expression if expression_is_null_with_side(expression, qualifiers) => TRUTH_NULL,
        Expr::Not(inner) => negate_truth_values(truth_values_with_null_side(inner, qualifiers)),
        Expr::And(items) => items.iter().fold(TRUTH_TRUE, |left, right| {
            combine_truth_values(left, truth_values_with_null_side(right, qualifiers), true)
        }),
        Expr::Or(items) => items.iter().fold(TRUTH_FALSE, |left, right| {
            combine_truth_values(left, truth_values_with_null_side(right, qualifiers), false)
        }),
        _ => TRUTH_ANY,
    }
}

/// Whether `expression` is certainly NULL when every column of the given qualifiers is NULL.
fn expression_is_null_with_side(
    expression: &Expr,
    qualifiers: &std::collections::BTreeSet<String>,
) -> bool {
    match expression {
        Expr::Literal(Value::Null) => true,
        Expr::QualifiedColumn { qualifier, .. } => qualifiers.contains(qualifier),
        Expr::Binary { lhs, rhs, .. } => {
            expression_is_null_with_side(lhs, qualifiers)
                || expression_is_null_with_side(rhs, qualifiers)
        }
        Expr::UnaryMinus(inner) | Expr::Cast { expr: inner, .. } => {
            expression_is_null_with_side(inner, qualifiers)
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            expression_is_null_with_side(expr, qualifiers)
                || (expression_is_null_with_side(low, qualifiers)
                    && expression_is_null_with_side(high, qualifiers))
        }
        Expr::InList { expr, .. } => expression_is_null_with_side(expr, qualifiers),
        Expr::Func {
            order_syntax: _,
            name,
            args,
            distinct: _,
            order_by: _,
            filter: _,
            binding,
        } if crate::expr::bound_scalar_function_strictness(name, binding.as_ref(), args.len())
            == Some(true) =>
        {
            args.iter()
                .map(crate::expr::call_argument_value)
                .any(|argument| expression_is_null_with_side(argument, qualifiers))
        }
        _ => false,
    }
}

pub(in crate::compiler) fn compile_values_lists(nodes: &[Node]) -> Result<Vec<Vec<Expr>>> {
    nodes
        .iter()
        .map(|node| {
            let Some(NodeEnum::List(list)) = node.node.as_ref() else {
                return Err(SQLError::Internal("VALUES contains a malformed row".into()));
            };
            list.items.iter().map(super::compile_list_item).collect()
        })
        .collect()
}

pub(in crate::compiler) fn compile_distinct_clause(nodes: &[Node]) -> Result<(bool, Vec<Expr>)> {
    if nodes.is_empty() {
        return Ok((false, Vec::new()));
    }
    let mut distinct_on = Vec::new();
    for node in nodes {
        match node.node.as_ref() {
            None => return Ok((true, Vec::new())),
            Some(NodeEnum::AConst(c)) if c.isnull || c.val.is_none() => {
                return Ok((true, Vec::new()));
            }
            Some(_) => distinct_on.push(compile_expr(node)?),
        }
    }
    Ok((true, distinct_on))
}

pub(in crate::compiler) fn resolve_group_by_ordinals(
    group_by: Vec<Expr>,
    projections: &[Projection],
) -> Vec<Expr> {
    if projections.iter().any(|p| p.expr.expands_in_list()) {
        return group_by;
    }
    group_by
        .into_iter()
        .map(|g| match &g {
            // GROUP BY <ordinal>: refers to the Nth projection.
            Expr::Literal(Value::Int(n)) if *n >= 1 => match usize::try_from(*n) {
                Ok(position) if position <= projections.len() => {
                    projections[position - 1].expr.clone()
                }
                _ => g,
            },
            _ => g,
        })
        .collect()
}

#[expect(clippy::too_many_lines, reason = "preserves PostgreSQL lowering order")]
pub(in crate::compiler) fn compile_group_clause(
    nodes: &[pg_query::protobuf::Node],
) -> Result<(Vec<Expr>, Vec<Vec<Expr>>)> {
    use pg_query::protobuf::{CoercionForm, GroupingSetKind};

    fn simple_item(node: &pg_query::protobuf::Node) -> Result<Vec<Expr>> {
        match node.node.as_ref() {
            Some(NodeEnum::GroupingSet(grouping)) => match grouping.kind() {
                GroupingSetKind::GroupingSetEmpty => Ok(Vec::new()),
                GroupingSetKind::GroupingSetSimple => grouping
                    .content
                    .iter()
                    .map(simple_item)
                    .collect::<Result<Vec<_>>>()
                    .map(|items| items.into_iter().flatten().collect()),
                other => Err(SQLError::Unsupported(format!(
                    "nested grouping item {other:?} is not a simple grouping key"
                ))),
            },
            Some(NodeEnum::RowExpr(row))
                if row.row_format() == CoercionForm::CoerceImplicitCast =>
            {
                row.args.iter().map(compile_expr).collect()
            }
            Some(_) => Ok(vec![compile_expr(node)?]),
            None => Err(SQLError::Internal(
                "GROUP BY contains an empty parse node".into(),
            )),
        }
    }

    fn expand(grouping: &pg_query::protobuf::GroupingSet) -> Result<Vec<Vec<Expr>>> {
        match grouping.kind() {
            GroupingSetKind::GroupingSetEmpty => Ok(vec![Vec::new()]),
            GroupingSetKind::GroupingSetSimple => Ok(vec![grouping
                .content
                .iter()
                .map(simple_item)
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect()]),
            GroupingSetKind::GroupingSetRollup => {
                let items = grouping
                    .content
                    .iter()
                    .map(simple_item)
                    .collect::<Result<Vec<_>>>()?;
                let set_count = items.len().checked_add(1).ok_or_else(|| {
                    SQLError::Unsupported("ROLLUP has too many grouping items".into())
                })?;
                let mut sets = Vec::new();
                sets.try_reserve(set_count).map_err(|error| {
                    SQLError::Unsupported(format!(
                        "ROLLUP expansion of {set_count} grouping sets is too large: {error}"
                    ))
                })?;
                for prefix in (0..=items.len()).rev() {
                    sets.push(items[..prefix].iter().flatten().cloned().collect());
                }
                Ok(sets)
            }
            GroupingSetKind::GroupingSetCube => {
                let items = grouping
                    .content
                    .iter()
                    .map(simple_item)
                    .collect::<Result<Vec<_>>>()?;
                let shift = u32::try_from(items.len()).map_err(|_| {
                    SQLError::Unsupported(format!(
                        "CUBE has too many grouping items: {}",
                        items.len()
                    ))
                })?;
                let set_count = 1_usize.checked_shl(shift).ok_or_else(|| {
                    SQLError::Unsupported(format!(
                        "CUBE has too many grouping items: {}",
                        items.len()
                    ))
                })?;
                let mut sets = Vec::new();
                sets.try_reserve(set_count).map_err(|error| {
                    SQLError::Unsupported(format!(
                        "CUBE expansion of {set_count} grouping sets is too large: {error}"
                    ))
                })?;
                for mask in 0..set_count {
                    let mut set = Vec::new();
                    for (index, item) in items.iter().enumerate() {
                        if mask & (1_usize << index) != 0 {
                            set.extend(item.iter().cloned());
                        }
                    }
                    sets.push(set);
                }
                Ok(sets)
            }
            GroupingSetKind::GroupingSetSets => {
                let mut sets = Vec::new();
                for child in &grouping.content {
                    match child.node.as_ref() {
                        Some(NodeEnum::GroupingSet(nested)) => sets.extend(expand(nested)?),
                        Some(_) => sets.push(simple_item(child)?),
                        None => {
                            return Err(SQLError::Internal(
                                "GROUPING SETS contains an empty parse node".into(),
                            ))
                        }
                    }
                }
                Ok(sets)
            }
            other => Err(SQLError::Unsupported(format!(
                "GROUP BY grouping-set kind {other:?}"
            ))),
        }
    }

    let mut plain = Vec::new();
    let mut combined_sets = vec![Vec::new()];
    let mut has_grouping_set = false;
    for node in nodes {
        let alternatives = match node.node.as_ref() {
            Some(NodeEnum::GroupingSet(grouping)) => {
                has_grouping_set = true;
                expand(grouping)?
            }
            Some(_) => {
                let expression = compile_expr(node)?;
                plain.push(expression.clone());
                vec![vec![expression]]
            }
            None => {
                return Err(SQLError::Internal(
                    "GROUP BY contains an empty parse node".into(),
                ))
            }
        };

        let mut product = Vec::new();
        let product_count = combined_sets
            .len()
            .checked_mul(alternatives.len())
            .ok_or_else(|| {
                SQLError::Unsupported("GROUP BY expansion count overflowed usize".into())
            })?;
        product.try_reserve(product_count).map_err(|error| {
            SQLError::Unsupported(format!("GROUP BY expansion is too large: {error}"))
        })?;
        for prefix in &combined_sets {
            for alternative in &alternatives {
                let mut set = prefix.clone();
                set.extend(alternative.iter().cloned());
                product.push(set);
            }
        }
        combined_sets = product;
    }

    if has_grouping_set {
        Ok((Vec::new(), combined_sets))
    } else {
        Ok((plain, Vec::new()))
    }
}

struct Target<'a> {
    name: &'a str,
    value: &'a Node,
}

impl<'a> Target<'a> {
    fn read(node: &'a Node) -> Result<Self> {
        let inner = node
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("SELECT contains an empty target".into()))?;
        let NodeEnum::ResTarget(target) = inner else {
            return Err(SQLError::Internal(format!("unexpected target {inner:?}")));
        };
        Ok(Self {
            name: &target.name,
            value: target
                .val
                .as_deref()
                .ok_or_else(|| SQLError::Internal("ResTarget without value".into()))?,
        })
    }

    fn finish(self, expr: Expr) -> Projection {
        let alias = if !self.name.is_empty() {
            Some(self.name.to_owned())
        } else if names_implicitly(self.value) {
            implicit_projection_name(self.value)
        } else {
            None
        };
        Projection { expr, alias }
    }
}

struct PendingTarget<'a> {
    head: SelectHead<'a>,
    link: &'a pg_query::protobuf::SubLink,
    target: Target<'a>,
    siblings: &'a [Node],
    projections: Vec<Projection>,
}

/// Lower target lists left to right. A sublink suspends its parent list until
/// its SELECT is complete, preserving clause and diagnostic order at every depth.
pub(in crate::compiler) fn compile_projections(mut targets: &[Node]) -> Result<Vec<Projection>> {
    use super::expression_core::{finish_sublink, sublink_query};

    let owner = crate::compiler::source::current_control();
    let control = owner.control();
    control.check()?;
    let mut pending = crate::construction::Stack::<PendingTarget<'_>>::new(control);
    let mut projections = Vec::with_capacity(targets.len());
    loop {
        control.check()?;
        if let Some((node, siblings)) = targets.split_first() {
            let target = Target::read(node)?;
            if let Some(NodeEnum::SubLink(link)) = target.value.node.as_ref() {
                let stmt = sublink_query(link)?;
                pending.reserve(1)?;
                pending.push(PendingTarget {
                    head: SelectHead::compile(stmt)?,
                    link,
                    target,
                    siblings,
                    projections,
                })?;
                targets = &stmt.target_list;
                projections = Vec::with_capacity(targets.len());
            } else {
                let expr = super::compile_list_item(target.value)?;
                projections.push(target.finish(expr));
                targets = siblings;
            }
        } else if let Some(parent) = pending.pop() {
            let expr = finish_sublink(parent.link, parent.head.finish(projections)?)?;
            projections = parent.projections;
            projections.push(parent.target.finish(expr));
            targets = parent.siblings;
        } else {
            return Ok(projections);
        }
    }
}

/// Whether the compiler names an unaliased target of this form; column references and plain function calls keep the name their bound expression gives them.
fn names_implicitly(node: &Node) -> bool {
    !matches!(
        node.node.as_ref(),
        Some(NodeEnum::ColumnRef(_) | NodeEnum::FuncCall(_)) | None
    )
}

/// How firmly `FigureColnameInternal` names an expression: a cast's type name and `case` are weak, and an enclosing cast or `CASE` replaces them.
enum TargetName {
    Weak(String),
    Strong(String),
    /// A scalar subquery whose output must be expanded during analysis.
    Analyzed,
}

/// `FigureColname`: the name of an unaliased target, or `None` when the expression gives itself none and the target is `?column?`.
pub(super) fn implicit_projection_name(node: &Node) -> Option<String> {
    match figure_colname(node)? {
        TargetName::Weak(name) | TargetName::Strong(name) => Some(name),
        TargetName::Analyzed => None,
    }
}

/// `FigureColnameInternal`.
fn figure_colname(node: &Node) -> Option<TargetName> {
    use pg_query::protobuf::{AExprKind, JsonExprOp, MinMaxOp, SubLinkType, XmlExprOp};
    use TargetName::{Analyzed, Strong, Weak};

    let last_name = |nodes: &[Node]| {
        nodes
            .iter()
            .rev()
            .find_map(|node| match node.node.as_ref() {
                Some(NodeEnum::String(name)) => Some(name.sval.clone()),
                _ => None,
            })
    };
    let strong = |name: &str| Some(Strong(name.to_owned()));
    match node.node.as_ref()? {
        NodeEnum::ColumnRef(column) => last_name(&column.fields).map(Strong),
        // The last field name, ignoring `*` and subscripts, or else the name of the subscripted expression.
        NodeEnum::AIndirection(indirection) => match last_name(&indirection.indirection) {
            Some(name) => Some(Strong(name)),
            None => indirection.arg.as_deref().and_then(figure_colname),
        },
        NodeEnum::FuncCall(function) => last_name(&function.funcname).map(Strong),
        NodeEnum::AExpr(expression) if expression.kind == AExprKind::AexprNullif as i32 => {
            strong("nullif")
        }
        NodeEnum::TypeCast(cast) => {
            let argument = cast.arg.as_deref().and_then(figure_colname);
            if matches!(argument, Some(Strong(_) | Analyzed)) {
                return argument;
            }
            cast.type_name
                .as_ref()
                .and_then(|ty| last_name(&ty.names))
                .map(Weak)
                .or(argument)
        }
        NodeEnum::CollateClause(collate) => collate.arg.as_deref().and_then(figure_colname),
        NodeEnum::GroupingFunc(_) => strong("grouping"),
        NodeEnum::MergeSupportFunc(_) => strong("merge_action"),
        NodeEnum::SubLink(link) => match SubLinkType::try_from(link.sub_link_type) {
            Ok(SubLinkType::ExistsSublink) => strong("exists"),
            Ok(SubLinkType::ArraySublink) => strong("array"),
            Ok(SubLinkType::ExprSublink) => {
                link.subselect.as_deref().and_then(subquery_target_name)
            }
            // As with other operator-like nodes, these have no names.
            _ => None,
        },
        NodeEnum::CaseExpr(case) => match case.defresult.as_deref().and_then(figure_colname) {
            strong @ Some(Strong(_) | Analyzed) => strong,
            _ => Some(Weak("case".into())),
        },
        NodeEnum::AArrayExpr(_) => strong("array"),
        NodeEnum::RowExpr(_) => strong("row"),
        NodeEnum::CoalesceExpr(_) => strong("coalesce"),
        NodeEnum::MinMaxExpr(expression) => match MinMaxOp::try_from(expression.op) {
            Ok(MinMaxOp::IsGreatest) => strong("greatest"),
            Ok(MinMaxOp::IsLeast) => strong("least"),
            _ => None,
        },
        NodeEnum::SqlvalueFunction(function) => {
            crate::ast::SQLValueExpression::from_parser(function.op(), function.typmod)
                .map(crate::ast::SQLValueExpression::name)
                .and_then(strong)
        }
        NodeEnum::XmlExpr(expression) => match XmlExprOp::try_from(expression.op) {
            Ok(XmlExprOp::IsXmlconcat) => strong("xmlconcat"),
            Ok(XmlExprOp::IsXmlelement) => strong("xmlelement"),
            Ok(XmlExprOp::IsXmlforest) => strong("xmlforest"),
            Ok(XmlExprOp::IsXmlparse) => strong("xmlparse"),
            Ok(XmlExprOp::IsXmlpi) => strong("xmlpi"),
            Ok(XmlExprOp::IsXmlroot) => strong("xmlroot"),
            Ok(XmlExprOp::IsXmlserialize) => strong("xmlserialize"),
            _ => None,
        },
        NodeEnum::XmlSerialize(_) => strong("xmlserialize"),
        NodeEnum::JsonParseExpr(_) => strong("json"),
        NodeEnum::JsonScalarExpr(_) => strong("json_scalar"),
        NodeEnum::JsonSerializeExpr(_) => strong("json_serialize"),
        NodeEnum::JsonObjectConstructor(_) => strong("json_object"),
        NodeEnum::JsonArrayConstructor(_) | NodeEnum::JsonArrayQueryConstructor(_) => {
            strong("json_array")
        }
        NodeEnum::JsonObjectAgg(_) => strong("json_objectagg"),
        NodeEnum::JsonArrayAgg(_) => strong("json_arrayagg"),
        NodeEnum::JsonFuncExpr(expression) => match JsonExprOp::try_from(expression.op) {
            Ok(JsonExprOp::JsonExistsOp) => strong("json_exists"),
            Ok(JsonExprOp::JsonQueryOp) => strong("json_query"),
            Ok(JsonExprOp::JsonValueOp) => strong("json_value"),
            _ => None,
        },
        _ => None,
    }
}

/// The result name of a scalar subquery's single target, which names the subquery: the target's alias, or else its own implicit name or `?column?`. A set operation takes the names of its leftmost query.
fn subquery_target_name(node: &Node) -> Option<TargetName> {
    let NodeEnum::SelectStmt(select) = node.node.as_ref()? else {
        return None;
    };
    let mut select: &pg_query::protobuf::SelectStmt = select;
    while let Some(left) = select.larg.as_deref() {
        select = left;
    }
    if !select.values_lists.is_empty() {
        return Some(TargetName::Analyzed);
    }
    let Some(NodeEnum::ResTarget(target)) = select.target_list.first()?.node.as_ref() else {
        return None;
    };
    if !target.name.is_empty() {
        return Some(TargetName::Strong(target.name.clone()));
    }
    let value = target.val.as_deref()?;
    if matches!(value.node.as_ref(),Some(NodeEnum::ColumnRef(column))
        if matches!(column.fields.last().and_then(|n|n.node.as_ref()),Some(NodeEnum::AStar(_))))
    {
        return Some(TargetName::Analyzed);
    }
    Some(match figure_colname(value) {
        Some(TargetName::Strong(name) | TargetName::Weak(name)) => TargetName::Strong(name),
        Some(TargetName::Analyzed) => TargetName::Analyzed,
        None => TargetName::Strong(crate::semantics::UNNAMED_COLUMN.into()),
    })
}

pub(in crate::compiler) fn compile_order_by(
    sort_clause: &[pg_query::protobuf::Node],
) -> Result<Vec<OrderBy>> {
    let mut out = Vec::with_capacity(sort_clause.len());
    for sort_node in sort_clause {
        let inner = sort_node
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("ORDER BY contains an empty item".into()))?;
        let NodeEnum::SortBy(sb) = inner else {
            return Err(SQLError::Internal(format!(
                "ORDER BY expected SortBy, got {inner:?}"
            )));
        };
        let expr_node = sb
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("SortBy without expr".into()))?;
        let expr = compile_expr(expr_node)?;
        let (descending, nulls) = compile_sort_options(sb, "ORDER BY")?;
        out.push(OrderBy {
            expr,
            descending,
            nulls,
        });
    }
    Ok(out)
}

pub(in crate::compiler) fn compile_sort_options(
    sort: &pg_query::protobuf::SortBy,
    context: &str,
) -> Result<(bool, Option<crate::ast::NullsOrder>)> {
    use pg_query::protobuf::{SortByDir, SortByNulls};

    let direction = SortByDir::try_from(sort.sortby_dir).map_err(|_| {
        SQLError::Internal(format!(
            "{context} has invalid sort direction {}",
            sort.sortby_dir
        ))
    })?;
    let descending = match direction {
        SortByDir::SortbyDefault | SortByDir::SortbyAsc => false,
        SortByDir::SortbyDesc => true,
        SortByDir::SortbyUsing => {
            return Err(SQLError::Unsupported(format!(
                "{context} USING operators are not represented by OrderBy"
            )));
        }
        SortByDir::Undefined => {
            return Err(SQLError::Internal(format!(
                "{context} has an undefined sort direction"
            )));
        }
    };
    let null_order = SortByNulls::try_from(sort.sortby_nulls).map_err(|_| {
        SQLError::Internal(format!(
            "{context} has invalid NULLS ordering {}",
            sort.sortby_nulls
        ))
    })?;
    let nulls = match null_order {
        SortByNulls::SortbyNullsDefault => None,
        SortByNulls::SortbyNullsFirst => Some(crate::ast::NullsOrder::First),
        SortByNulls::SortbyNullsLast => Some(crate::ast::NullsOrder::Last),
        SortByNulls::Undefined => {
            return Err(SQLError::Internal(format!(
                "{context} has an undefined NULLS ordering"
            )));
        }
    };
    Ok((descending, nulls))
}

pub(in crate::compiler) fn compile_set_op(
    stmt: &pg_query::protobuf::SelectStmt,
) -> Result<Option<Box<SetOp>>> {
    let kind = match stmt.op() {
        pg_query::protobuf::SetOperation::SetopNone => return Ok(None),
        pg_query::protobuf::SetOperation::SetopUnion => SetOpKind::Union,
        pg_query::protobuf::SetOperation::SetopIntersect => SetOpKind::Intersect,
        pg_query::protobuf::SetOperation::SetopExcept => SetOpKind::Except,
        other => return Err(SQLError::Unsupported(format!("set op {other:?}"))),
    };
    if stmt.larg.is_none() {
        return Err(SQLError::Internal("set op missing left".into()));
    }
    let right_node = stmt
        .rarg
        .as_deref()
        .ok_or_else(|| SQLError::Internal("set op missing right".into()))?;
    let right = compile_select(right_node)?;
    Ok(Some(Box::new(SetOp {
        kind,
        all: stmt.all,
        left: None,
        right,
        // The outer SelectStmt's ORDER BY / LIMIT / OFFSET land here
        // when `compile_select` finishes - the caller fills these in
        // because at this point we don't have the parent's clauses
        // resolved yet. Default to empty / None until then.
        combined_order_by: Vec::new(),
        combined_limit: None,
        combined_with_ties: false,
        combined_offset: None,
    })))
}

/// Compile a `LIMIT` / `OFFSET` operand into an [`Expr`]. The expression is coerced to bigint at execute time, so parameter-bearing forms work end-to-end. Ordinary `LIMIT NULL` is absent, while `FETCH ... WITH TIES` preserves NULL to raise `PostgreSQL`'s clause-specific error.
pub(in crate::compiler) fn compile_limit_offset_expr(
    node: Option<&Node>,
    null_is_absent: bool,
) -> Result<Option<Expr>> {
    let Some(node) = node else { return Ok(None) };
    let inner = node
        .node
        .as_ref()
        .ok_or_else(|| SQLError::Internal("LIMIT/OFFSET contains an empty expression".into()))?;
    // `SELECT ... LIMIT NULL` parses as an `AConst` with no `val` --
    // treat it like an absent clause.
    if let NodeEnum::AConst(c) = inner {
        if c.val.is_none() && null_is_absent {
            return Ok(None);
        }
    }
    Ok(Some(compile_expr(node)?))
}

// -------------------------------------------------------------------------
// Expression compiler
// -------------------------------------------------------------------------
