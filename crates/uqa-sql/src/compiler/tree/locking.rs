//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `FOR UPDATE` / `FOR SHARE` compilation and `PostgreSQL` 18 validation.

use super::{FromClause, Node, NodeEnum, Result, SQLError, SelectStmt};
use crate::ast::{LockStrength, LockWait, LockingClause, RowLockCause, RowLockProblem};
use crate::semantics::locking::RowLockMark;

pub(in crate::compiler) fn compile_locking_clauses(nodes: &[Node]) -> Result<Vec<LockingClause>> {
    nodes.iter().map(compile_locking_clause).collect()
}

fn compile_locking_clause(node: &Node) -> Result<LockingClause> {
    let Some(NodeEnum::LockingClause(clause)) = node.node.as_ref() else {
        return Err(SQLError::Internal(
            "locking clause node is not LockingClause".into(),
        ));
    };
    let strength = match clause.strength() {
        pg_query::protobuf::LockClauseStrength::LcsForupdate => LockStrength::ForUpdate,
        pg_query::protobuf::LockClauseStrength::LcsFornokeyupdate => LockStrength::ForNoKeyUpdate,
        pg_query::protobuf::LockClauseStrength::LcsForshare => LockStrength::ForShare,
        pg_query::protobuf::LockClauseStrength::LcsForkeyshare => LockStrength::ForKeyShare,
        other => {
            return Err(SQLError::Internal(format!(
                "unsupported locking strength {other:?}"
            )));
        }
    };
    let wait = match clause.wait_policy() {
        pg_query::protobuf::LockWaitPolicy::LockWaitSkip => LockWait::SkipLocked,
        pg_query::protobuf::LockWaitPolicy::LockWaitError => LockWait::NoWait,
        pg_query::protobuf::LockWaitPolicy::LockWaitBlock
        | pg_query::protobuf::LockWaitPolicy::Undefined => LockWait::Block,
    };
    let mut relations = Vec::with_capacity(clause.locked_rels.len());
    for relation in &clause.locked_rels {
        let Some(NodeEnum::RangeVar(range)) = relation.node.as_ref() else {
            return Err(SQLError::Internal(format!(
                "{} OF target is not a relation",
                strength.sql_name()
            )));
        };
        // OF names identify FROM items by their visible name, exactly as written after identifier processing: an alias, or an unqualified relation name. PostgreSQL compares the raw identifier, so `OF "A"` matches the alias `"A"`; the rendered (quoted) form is not used.
        relations.push(range.relname.clone());
    }
    Ok(LockingClause {
        problem: None,
        strength,
        wait,
        relations,
    })
}

pub(in crate::compiler) fn bind_select_locking(
    statement: &mut SelectStmt,
    nodes: &[Node],
) -> Result<()> {
    if statement.locking.is_empty() {
        return Ok(());
    }
    let from = statement.from.as_ref();
    let targets = from
        .map(|from| collect_lock_sources(from, false, &statement.with))
        .unwrap_or_default();
    let defer_nullable_validation = statement.r#where.as_ref().is_some_and(|expression| {
        expression.contains_unqualified_column()
            || expression.contains_function_with_unknown_strictness()
            || from.is_some_and(contains_any_join_alias)
    });
    // PostgreSQL checks the target list and clauses before transforming row
    // marks. Retain the first problem on its clause until those checks finish.
    let mut pushed = vec![None; targets.len()];
    let shape = validate_locking_shape(statement);
    for (index, clause) in statement.locking.iter().enumerate() {
        let result = shape
            .map_err(|cause| RowLockProblem {
                cause,
                position: None,
            })
            .and_then(|()| {
                validate_targets(
                    clause,
                    &targets,
                    from,
                    defer_nullable_validation,
                    nodes.get(index),
                    &mut pushed,
                )
            });
        if let Err(problem) = result {
            if !crate::compiler::source_positions::binding_follows() {
                return Err(
                    problem.error(clause, &uqa_core::memory::ProductionControl::uncontrolled())
                );
            }
            statement.locking[index].problem = Some(problem);
            return Ok(());
        }
    }
    drop(targets);
    if let Some(from) = statement.from.as_mut() {
        apply_pushed_subquery_clauses(from, &mut pushed.into_iter());
    }
    Ok(())
}

fn contains_any_join_alias(from: &FromClause) -> bool {
    match from {
        crate::ast::FromClause::RetainedRows(_) => false,
        FromClause::Join {
            left, right, alias, ..
        } => alias.is_some() || contains_any_join_alias(left) || contains_any_join_alias(right),
        FromClause::Table { .. }
        | FromClause::Values { .. }
        | FromClause::Function { .. }
        | FromClause::FunctionGroup { .. }
        | FromClause::Subquery { .. } => false,
    }
}

fn contains_join_alias(from: &FromClause, target: &str) -> bool {
    match from {
        crate::ast::FromClause::RetainedRows(_) => false,
        FromClause::Join {
            left, right, alias, ..
        } => {
            alias.as_deref() == Some(target)
                || contains_join_alias(left, target)
                || contains_join_alias(right, target)
        }
        FromClause::Table { .. }
        | FromClause::Values { .. }
        | FromClause::Function { .. }
        | FromClause::FunctionGroup { .. }
        | FromClause::Subquery { .. } => false,
    }
}

/// Each leaf consumes one assignment from the validated source order.
/// A derived input propagates its merged mark to every subquery it contains.
fn apply_pushed_subquery_clauses(
    from: &mut FromClause,
    pushed: &mut dyn Iterator<Item = Option<RowLockMark>>,
) {
    match from {
        FromClause::RetainedRows(_) => {}
        FromClause::Join { left, right, .. } => {
            apply_pushed_subquery_clauses(left, pushed);
            apply_pushed_subquery_clauses(right, pushed);
        }
        leaf => {
            let mark = pushed.next().expect("one assignment per visible source");
            if let (FromClause::Subquery { body, .. }, Some(mark)) = (leaf, mark) {
                body.locking.push(LockingClause {
                    strength: mark.strength,
                    wait: mark.wait,
                    relations: Vec::new(),
                    problem: None,
                });
                if let Some(child) = body.from.as_mut() {
                    apply_pushed_subquery_clauses(child, &mut std::iter::repeat(Some(mark)));
                }
            }
        }
    }
}

fn validate_locking_shape(statement: &SelectStmt) -> std::result::Result<(), RowLockCause> {
    if statement.set_op.is_some() {
        return Err(RowLockCause::NotAllowedWith("UNION/INTERSECT/EXCEPT"));
    }
    if statement.distinct {
        return Err(RowLockCause::NotAllowedWith("DISTINCT clause"));
    }
    if !statement.group_by.is_empty() || !statement.grouping_sets.is_empty() {
        return Err(RowLockCause::NotAllowedWith("GROUP BY clause"));
    }
    if statement.having.is_some() {
        return Err(RowLockCause::NotAllowedWith("HAVING clause"));
    }
    if statement
        .projections
        .iter()
        .any(|projection| projection.expr.contains_window())
        || statement
            .order_by
            .iter()
            .any(|ordering| ordering.expr.contains_window())
    {
        return Err(RowLockCause::NotAllowedWith("window functions"));
    }
    if statement
        .projections
        .iter()
        .any(|projection| projection.expr.contains_aggregate())
        || statement
            .order_by
            .iter()
            .any(|ordering| ordering.expr.contains_aggregate())
    {
        return Err(RowLockCause::NotAllowedWith("aggregate functions"));
    }
    if !statement.values.is_empty() {
        return Err(RowLockCause::NotAppliedTo("VALUES"));
    }
    Ok(())
}

struct LockSource<'a> {
    qualifier: &'a str,
    kind: LockSourceKind<'a>,
    nullable: bool,
}

#[derive(Clone, Copy)]
enum LockSourceKind<'a> {
    Relation,
    CTE,
    Values,
    Function,
    Subquery(&'a SelectStmt),
}

fn collect_lock_sources<'a>(
    from: &'a FromClause,
    nullable: bool,
    ctes: &[crate::ast::CTE],
) -> Vec<LockSource<'a>> {
    let is_cte = |name: &str| ctes.iter().any(|cte| cte.name == name);
    match from {
        crate::ast::FromClause::RetainedRows(_) => Vec::new(),
        FromClause::Table {
            name,
            qualifier,
            alias,
            ..
        } => {
            vec![LockSource {
                qualifier: alias.as_deref().unwrap_or(qualifier),
                kind: if is_cte(name) {
                    LockSourceKind::CTE
                } else {
                    LockSourceKind::Relation
                },
                nullable,
            }]
        }
        FromClause::Join {
            left, right, kind, ..
        } => {
            let (left_nullable, right_nullable) = kind.input_nullability(nullable);
            let mut sources = collect_lock_sources(left, left_nullable, ctes);
            sources.extend(collect_lock_sources(right, right_nullable, ctes));
            sources
        }
        FromClause::Values { alias, .. } => vec![LockSource {
            qualifier: alias.as_deref().unwrap_or(""),
            kind: LockSourceKind::Values,
            nullable,
        }],
        FromClause::Function {
            output_name, alias, ..
        } => vec![LockSource {
            qualifier: alias.as_deref().unwrap_or(output_name),
            kind: LockSourceKind::Function,
            nullable,
        }],
        FromClause::FunctionGroup {
            functions, alias, ..
        } => vec![LockSource {
            qualifier: alias
                .as_deref()
                .or_else(|| functions.first().map(|first| first.output_name.as_str()))
                .unwrap_or(""),
            kind: LockSourceKind::Function,
            nullable,
        }],
        FromClause::Subquery { body, alias, .. } => vec![LockSource {
            qualifier: alias.as_deref().unwrap_or(""),
            kind: LockSourceKind::Subquery(body),
            nullable,
        }],
    }
}

impl crate::semantics::locking::RowLockTarget for LockSource<'_> {
    fn implicitly_lockable(&self) -> bool {
        self.kind.implicitly_lockable()
    }

    fn qualifier(&self) -> &str {
        self.qualifier
    }
}

fn raw_target(node: Option<&Node>, slot: usize) -> Option<&pg_query::protobuf::RangeVar> {
    let NodeEnum::LockingClause(clause) = node?.node.as_ref()? else {
        return None;
    };
    let NodeEnum::RangeVar(target) = clause.locked_rels.get(slot)?.node.as_ref()? else {
        return None;
    };
    Some(target)
}

fn validate_targets(
    clause: &LockingClause,
    sources: &[LockSource<'_>],
    from: Option<&FromClause>,
    defer_nullable_validation: bool,
    node: Option<&Node>,
    pushed: &mut [Option<RowLockMark>],
) -> std::result::Result<(), RowLockProblem> {
    clause.resolve_targets(
        sources,
        || Ok(()),
        |slot, index| {
            let written = slot.and_then(|slot| raw_target(node, slot));
            let position =
                written.and_then(|t| crate::compiler::source_positions::position(t.location));
            if let Some(target) = written {
                if !target.catalogname.is_empty() || !target.schemaname.is_empty() {
                    return Err(RowLockProblem {
                        cause: RowLockCause::Qualified,
                        position,
                    });
                }
                if from.is_some_and(|from| contains_join_alias(from, &target.relname)) {
                    return Err(RowLockProblem {
                        cause: RowLockCause::NotAppliedTo("a join"),
                        position,
                    });
                }
            }
            index
                .and_then(|index| {
                    check_source(&sources[index], defer_nullable_validation)?;
                    if matches!(sources[index].kind, LockSourceKind::Subquery(_)) {
                        clause.apply_to(&mut pushed[index]);
                    }
                    Ok(())
                })
                .map_err(|cause| RowLockProblem { cause, position })
        },
    )
}

fn check_source(
    source: &LockSource<'_>,
    defer_nullable_validation: bool,
) -> std::result::Result<(), RowLockCause> {
    match source.kind {
        LockSourceKind::CTE => Err(RowLockCause::NotAppliedTo("a WITH query")),
        LockSourceKind::Values => Ok(()),
        LockSourceKind::Function => Err(RowLockCause::NotAppliedTo("a function")),
        LockSourceKind::Relation => {
            if source.nullable && !defer_nullable_validation {
                return Err(RowLockCause::NotAppliedTo(
                    "the nullable side of an outer join",
                ));
            }
            Ok(())
        }
        LockSourceKind::Subquery(statement) => {
            validate_locking_shape(statement)?;
            let Some(from) = statement.from.as_ref() else {
                return Ok(());
            };
            let sources = collect_lock_sources(
                from,
                source.nullable && !defer_nullable_validation,
                &statement.with,
            );
            for child in &sources {
                if child.kind.implicitly_lockable() {
                    check_source(child, false)?;
                }
            }
            Ok(())
        }
    }
}

impl LockSourceKind<'_> {
    fn implicitly_lockable(self) -> bool {
        matches!(self, Self::Relation | Self::Subquery(_))
    }
}
