//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{ScalarExpr, WindowSlot};
use uqa_sql::ast::InternalRelationId;

pub use uqa_sql::semantics::windows::expr_has_window;

/// Move calls out of an owned target. Replacing a call before descent keeps
/// its arguments and partition keys in the input scope of its window.
pub(super) fn rewrite_window_expr(expr: &mut ScalarExpr, slots: &mut Vec<WindowSlot>) -> bool {
    let start = slots.len();
    expr.visit_mut(&mut |node| {
        if matches!(node, ScalarExpr::WindowCall { .. }) {
            let column = InternalRelationId::allocate().column(0);
            let call = std::mem::replace(node, ScalarExpr::InternalColumn(column));
            let ScalarExpr::WindowCall {
                name,
                args,
                spec,
                filter,
                ..
            } = call
            else {
                unreachable!("the current scalar is a window call")
            };
            slots.push(WindowSlot {
                column,
                name,
                args,
                spec,
                filter: filter.map(|predicate| *predicate),
            });
        }
    });
    slots.len() != start
}
