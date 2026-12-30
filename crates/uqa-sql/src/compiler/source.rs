//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The original SQL message supplies parser positions and the resource owners for compiling its statements.

use std::{cell::RefCell, sync::Arc};
use uqa_core::memory::{OwnedProductionControl, ProductionControl};

mod production;

#[derive(Debug)]
pub(super) struct StatementSource {
    control: OwnedProductionControl,
    length: usize,
    excess_bytes: Vec<(usize, usize)>,
    memory: Option<uqa_core::memory::MemoryReservation>,
}

impl StatementSource {
    #[cfg(test)]
    pub(super) fn new(sql: &str) -> Self {
        Self::new_with_control(sql, &uqa_core::memory::ProductionControl::uncontrolled())
            .expect("ordinary source-position index")
    }

    fn position(&self, location: i32) -> Option<u32> {
        let offset = usize::try_from(location).ok()?;
        if offset > self.length {
            return None;
        }
        let before = self.excess_bytes.partition_point(|(end, _)| *end <= offset);
        let excess = before
            .checked_sub(1)
            .map_or(0, |index| self.excess_bytes[index].1);
        u32::try_from(offset.checked_sub(excess)?.checked_add(1)?).ok()
    }
}

/// A standalone syntax consumer has no later catalog analysis to report
/// deferred diagnostics. Store the destination with its statement source so
/// nested compilation always restores both properties together.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Destination {
    Standalone,
    Binding,
}

struct Source {
    positions: Arc<StatementSource>,
    destination: Destination,
}

pub(super) fn binding_follows() -> bool {
    SOURCE.with(|active| {
        active
            .borrow()
            .as_ref()
            .is_some_and(|source| source.destination == Destination::Binding)
    })
}

thread_local! {
    static SOURCE: RefCell<Option<Source>> = const { RefCell::new(None) };
}

pub(super) fn with_source<T>(
    positions: Arc<StatementSource>,
    destination: Destination,
    compile: impl FnOnce() -> T,
) -> T {
    in_source(
        Some(Source {
            positions,
            destination,
        }),
        compile,
    )
}

/// ALTER TABLE transforms stored column defaults and constraints without
/// the original parse state. A nested parse must still retain its own source.
pub(super) fn without_source<T>(compile: impl FnOnce() -> T) -> T {
    in_source(None, compile)
}

fn in_source<T>(source: Option<Source>, compile: impl FnOnce() -> T) -> T {
    struct Restore(Option<Source>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SOURCE.with(|source| {
                source.replace(self.0.take());
            });
        }
    }
    let _restore = Restore(SOURCE.with(|current| current.replace(source)));
    compile()
}

pub(super) fn current_control() -> OwnedProductionControl {
    SOURCE.with_borrow(|source| {
        source.as_ref().map_or_else(
            || ProductionControl::uncontrolled().capture(),
            |s| s.positions.control.clone(),
        )
    })
}

pub(super) fn position(location: i32) -> Option<u32> {
    SOURCE.with(|source| {
        source
            .borrow()
            .as_ref()
            .and_then(|source| source.positions.position(location))
    })
}

/// The first token of a raw expression follows `PostgreSQL`'s `exprLocation`.
/// Walk the left operand chain because an operator can occur before or
/// after its input. The returned offset is in the original SQL message.
pub(crate) fn expression_position(node: &pg_query::Node) -> Option<u32> {
    use pg_query::NodeEnum as N;
    let mut current = Some(node);
    let mut first = None;
    while let Some(node) = current.and_then(|node| node.node.as_ref()) {
        let (location, next) = match node {
            N::ColumnRef(expr) => (expr.location, None),
            N::ParamRef(expr) => (expr.location, None),
            N::AConst(expr) => (expr.location, None),
            N::AExpr(expr) => (expr.location, expr.lexpr.as_deref()),
            N::BoolExpr(expr) => (expr.location, expr.args.first()),
            N::SubLink(expr) => (expr.location, expr.testexpr.as_deref()),
            N::FuncCall(expr) => (expr.location, expr.args.first()),
            N::NamedArgExpr(expr) => (expr.location, expr.arg.as_deref()),
            N::NullTest(expr) => (expr.location, expr.arg.as_deref()),
            N::BooleanTest(expr) => (expr.location, expr.arg.as_deref()),
            N::CollateClause(expr) => (expr.location, expr.arg.as_deref()),
            N::AIndirection(expr) => {
                current = expr.arg.as_deref();
                continue;
            }
            N::TypeCast(expr) => (expr.location, expr.arg.as_deref()),
            N::AArrayExpr(expr) => (expr.location, None),
            N::CaseExpr(expr) => (expr.location, None),
            N::CoalesceExpr(expr) => (expr.location, None),
            N::MinMaxExpr(expr) => (expr.location, None),
            N::GroupingFunc(expr) => (expr.location, None),
            N::RowExpr(expr) => (expr.location, None),
            N::SqlvalueFunction(expr) => (expr.location, None),
            N::XmlExpr(expr) => (expr.location, None),
            N::XmlSerialize(expr) => (expr.location, None),
            _ => break,
        };
        if location >= 0 {
            first = Some(first.map_or(location, |old: i32| old.min(location)));
        }
        current = next;
    }
    first.and_then(position)
}

#[cfg(test)]
mod tests {
    use super::{binding_follows, position, with_source, Destination, StatementSource};
    use std::sync::Arc;

    #[test]
    fn parser_byte_offsets_use_characters_in_the_complete_message() {
        let sql = "SELECT '🙂한글'; SELECT t.x";
        let source = StatementSource::new(sql);
        for (character_index, (byte_index, _)) in sql.char_indices().enumerate() {
            assert_eq!(
                source.position(i32::try_from(byte_index).unwrap()),
                Some(u32::try_from(character_index + 1).unwrap())
            );
        }
        assert_eq!(source.position(-1), None);
        assert_eq!(source.position(i32::try_from(sql.len() + 1).unwrap()), None);
        assert_eq!(
            source.position(i32::try_from(sql.len()).unwrap()),
            Some(u32::try_from(sql.chars().count() + 1).unwrap())
        );
    }

    #[test]
    fn nested_compilation_restores_the_callers_source_after_unwinding() {
        assert_eq!(position(4), None);
        with_source(
            Arc::new(StatementSource::new("한 a")),
            Destination::Binding,
            || {
                assert!(binding_follows());
                assert_eq!(position(4), Some(3));
                let result = std::panic::catch_unwind(|| {
                    with_source(
                        Arc::new(StatementSource::new("abcd")),
                        Destination::Standalone,
                        || {
                            assert!(!binding_follows());
                            assert_eq!(position(4), Some(5));
                            panic!("nested compilation failure");
                        },
                    );
                });
                assert!(result.is_err());
                assert!(binding_follows());
                assert_eq!(position(4), Some(3));
            },
        );
        assert_eq!(position(4), None);
    }
}
