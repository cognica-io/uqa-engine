//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the lock coordinator's native shared allocations and their physical NUMA placement.

use crate::catalog::context::CatalogContext;
use uqa_core::{QueryCancelled, Value};
use uqa_sql::{catalog::shared_memory::SharedMemoryView, ResultRow, SQLError};

fn values(
    context: &CatalogContext<'_>,
    view: SharedMemoryView,
    check: &dyn Fn() -> Result<(), QueryCancelled>,
) -> Result<Vec<Vec<Value>>, SQLError> {
    match view {
        SharedMemoryView::Allocations => {
            let layout = context.locks.shared_memory_layout()?;
            let anonymous = layout.anonymous_bytes();
            // Every extent is within the native mapping, whose length fits isize.
            let row = |name, offset, bytes: u64| {
                vec![
                    name,
                    offset,
                    Value::Int(bytes as i64),
                    Value::Int(bytes as i64),
                ]
            };
            let mut result = Vec::with_capacity(layout.named.len() + 2);
            for region in layout.named {
                result.push(row(
                    Value::Str(region.name.into()),
                    Value::Int(region.bytes.start as i64),
                    region.bytes.end - region.bytes.start,
                ));
            }
            result.push(row(
                Value::Str("<anonymous>".into()),
                Value::Null,
                anonymous,
            ));
            result.push(row(
                Value::Null,
                Value::Int(layout.allocated as i64),
                layout.mapped - layout.allocated,
            ));
            Ok(result)
        }
        SharedMemoryView::NUMA => {
            let mut result = Vec::new();
            for region in context.locks.shared_memory_placement(check)? {
                let unknown = region.bytes.len() - 1;
                for (node, bytes) in region.bytes.into_iter().enumerate() {
                    let node = if node == unknown {
                        Value::Null
                    } else {
                        Value::Int(node as i64)
                    };
                    result.push(vec![
                        Value::Str(region.name.into()),
                        node,
                        Value::Int(bytes as i64),
                    ]);
                }
            }
            Ok(result)
        }
    }
}

pub(super) fn rows(
    context: &CatalogContext<'_>,
    view: SharedMemoryView,
) -> Result<Vec<ResultRow>, SQLError> {
    let values = values(context, view, &|| context.session.check_interrupt())?;
    Ok(values
        .into_iter()
        .map(|fields| super::helpers::rows::row(view.fields().names.iter().copied().zip(fields)))
        .collect())
}

pub fn stream(
    context: &CatalogContext<'_>,
    view: SharedMemoryView,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    let values = values(context, view, &|| control.check_cancellation())?;
    Ok(crate::SQLRowStream::new(
        values
            .into_iter()
            .map(|fields| Ok(crate::PhysicalRow::from_values(fields))),
    ))
}
