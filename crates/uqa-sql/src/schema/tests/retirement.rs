//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{ColumnType, RowSchema};
fn nested_type(depth: usize) -> ColumnType {
    (0..depth).fold(ColumnType::Text, |child, _| {
        ColumnType::Array(Box::new(child))
    })
}

#[test]
fn deep_analyzed_sources_and_type_metadata_retire_on_a_small_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let base = RowSchema::with_types(vec!["value".into()], vec![Some(nested_type(8192))]);
            let leaf = || crate::plan::AnalyzedSource {
                schema: base.clone(),
                children: None,
            };
            let mut source = leaf();
            for _ in 0..8192 {
                source = crate::plan::AnalyzedSource {
                    schema: base.clone(),
                    children: Some(Box::new((source, leaf()))),
                };
            }
            drop(base);
            let allocation = allocation_counter::measure(|| drop(source));
            assert_eq!(allocation.count_total, 0, "{allocation:?}");
        })
        .unwrap()
        .join()
        .unwrap();
}
