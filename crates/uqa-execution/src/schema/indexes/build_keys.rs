//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sort index keys in the comparison order of a `PostgreSQL` B-tree build.
//! Duplicate diagnostics belong to the comparison, including its left
//! operand's original spelling, so an adjacent scan of sorted rows is too late.

use crate::catalog::index::ordered::IndexOrder;
use crate::mutation::constraints::index_keys::IndexExpressionContext;
use uqa_core::Value;
use uqa_sql::{
    ast::{ColumnType, IndexColumnOrder},
    catalog::index::IndexKeyMetadata,
    expr::SQLValueCatalog,
    SQLError,
};
use uqa_storage::read_control::StorageReadControl;

mod comparison;
mod rows;
mod sort;

pub(crate) struct IndexBuildKeys<'a> {
    name: &'a str,
    order: IndexOrder,
    catalog: Option<&'a dyn SQLValueCatalog>,
    rows: rows::Keys,
    pushed: i64,
    control: StorageReadControl,
}

impl<'c> IndexBuildKeys<'c> {
    pub(crate) fn for_index<'a>(
        expressions: IndexExpressionContext<'c>,
        name: &'c str,
        table: &str,
        source_columns: impl ExactSizeIterator<Item = Option<&'a str>>,
        types: &[ColumnType],
        order: &[IndexColumnOrder],
        control: &StorageReadControl,
    ) -> Result<Self, SQLError> {
        let columns = expressions
            .catalog
            .try_describe_table(table)
            .map_err(SQLError::Internal)?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        let metadata = source_columns.enumerate().map(|(position, column)| {
            IndexKeyMetadata::from_declaration(
                column,
                types.get(position),
                order.get(position),
                &columns,
            )
        });
        let catalog = expressions
            .values
            .map(|values| values as &dyn SQLValueCatalog);
        let rows = rows::Keys::new(control.memory());
        let order = IndexOrder::select(order, metadata, catalog, &control.production_control())?;
        Ok(Self {
            name,
            order,
            catalog,
            rows,
            pushed: 0,
            control: control.clone(),
        })
    }

    pub(crate) fn push(&mut self, values: Vec<Value>) -> Result<(), SQLError> {
        self.control.cancellation().check()?;
        self.rows.push(self.pushed, values, &self.control)?;
        self.pushed += 1;
        Ok(())
    }

    /// Equal keys retain input order when clustering the heap.
    pub(crate) fn visit_order(
        mut self,
        mut visit: impl FnMut(usize) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.sort_keys(None, Some(&mut visit))?;
        Ok(())
    }

    pub(crate) fn first_duplicate(
        mut self,
        unique: bool,
        nulls_not_distinct: bool,
    ) -> Result<Option<Vec<Value>>, SQLError> {
        self.sort_keys(unique.then_some(nulls_not_distinct), None)
    }

    /// Feed one source relation into the sorted build, ignoring rows rejected by the index predicate.
    pub(super) fn read_table(
        &mut self,
        context: super::unique_build::UniqueBuildContext<'_>,
        table: &str,
        build: &super::unique_build::UniqueIndexBuild<'_>,
        progress: Option<&dyn super::progress::IndexBuildProgress>,
        mut capture: impl FnMut(uqa_core::DocId, Option<&[Value]>) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        use crate::mutation::constraints::index_keys::{index_key_values, index_predicate_accepts};
        let scan_error = |error| crate::storage_errors::storage_error("index heap scan", &error);
        let mut scan =
            super::progress::IndexHeapScan::begin(progress, table).map_err(scan_error)?;
        // Freeze the owning command's visible identities before SQL expressions run, including when the capture spills.
        let ids = crate::mutation::candidate_ids::CandidateIds::from_live_heap(
            context.reads,
            table,
            self.control.memory().limit() / 4,
            context.cancellation,
        )?;
        let expressions = context.expressions;
        for item in ids.read_rows()? {
            let (_, id) = item?;
            if let Some(scan) = &mut scan {
                scan.visit(std::slice::from_ref(&id)).map_err(scan_error)?;
            }
            let document = context
                .reads
                .get_document(table, id)?
                .ok_or_else(|| SQLError::Internal("index build lost a visible row".into()))?;
            if index_predicate_accepts(expressions, table, build.predicate, &document)? {
                let values = index_key_values(expressions, table, build.keys, &document)?;
                capture(id, Some(&values))?;
                self.push(values)?;
            } else {
                capture(id, None)?;
            }
        }
        Ok(())
    }

    pub(super) fn finish_scan(&self, progress: Option<&dyn super::progress::IndexBuildProgress>) {
        if let Some(progress) = progress {
            progress.report(super::progress::BuildEvent::Sort {
                tuples: self.pushed,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{ArrayValue, LegacyVectorKind, LegacyVectorValue};

    fn untyped_keys(width: usize, budget: usize) -> IndexBuildKeys<'static> {
        let control = StorageReadControl::with_limit(budget);
        let metadata = std::iter::repeat_n(
            IndexKeyMetadata {
                ty: None,
                array_dimensions: 0,
                collation_oid: None,
            },
            width,
        );
        IndexBuildKeys {
            name: "test",
            order: IndexOrder::select(
                &[],
                metadata,
                None,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )
            .unwrap(),
            rows: rows::Keys::new(control.memory()),
            pushed: 0,
            control,
            catalog: None,
        }
    }

    #[test]
    fn index_builds_check_duplicates_and_null_policy_in_internal_slots() {
        for budget in [1, 1 << 20] {
            for (values, unique, nulls_not_distinct, expected) in [
                (vec![Value::Int(2), Value::Int(1)], true, false, false),
                (vec![Value::Int(1), Value::Int(1)], true, false, true),
                (vec![Value::Int(1), Value::Int(1)], false, false, false),
                (vec![Value::Null, Value::Null], true, false, false),
                (vec![Value::Null, Value::Null], true, true, true),
            ] {
                let mut keys = untyped_keys(1, budget);
                for value in values.iter().cloned() {
                    keys.push(vec![value]).unwrap();
                }
                let first = values.first().cloned();
                assert_eq!(
                    keys.first_duplicate(unique, nulls_not_distinct).unwrap(),
                    expected.then(|| vec![first.expect("duplicated key")])
                );
            }
        }
    }

    #[test]
    fn legacy_vector_index_builds_compare_only_when_another_key_exists() {
        let invalid = Value::LegacyVector(
            LegacyVectorValue::try_from_array(
                LegacyVectorKind::Oid,
                ArrayValue::with_lower_bounds(vec![], vec![]).unwrap(),
            )
            .unwrap(),
        );
        for budget in [1, 1 << 20] {
            let mut single = untyped_keys(1, budget);
            single.push(vec![invalid.clone()]).unwrap();
            assert_eq!(single.first_duplicate(true, false).unwrap(), None);
            for unique in [false, true] {
                for null_prefix in [false, true] {
                    let key = if null_prefix {
                        vec![Value::Null, invalid.clone()]
                    } else {
                        vec![invalid.clone()]
                    };
                    let mut duplicate = untyped_keys(key.len(), budget);
                    duplicate.push(key.clone()).unwrap();
                    duplicate.push(key).unwrap();
                    let error = duplicate.first_duplicate(unique, false).unwrap_err();
                    assert_eq!(error.sqlstate(), Some("42804"));
                    assert_eq!(error.to_string(), "array is not a valid oidvector");
                }
            }
            let mut distinct_prefix = untyped_keys(2, budget);
            for prefix in [1, 0] {
                distinct_prefix
                    .push(vec![Value::Int(prefix), invalid.clone()])
                    .unwrap();
            }
            assert_eq!(distinct_prefix.first_duplicate(true, false).unwrap(), None);
        }
    }

    #[test]
    fn insertion_sort_reports_the_first_row_that_repeats_an_earlier_key() {
        for budget in [1, 1 << 20] {
            for (values, nulls_not_distinct, expected) in [
                (vec![Some(2), Some(2), Some(1), Some(1)], false, Some(2)),
                (vec![Some(2), Some(1), Some(1), Some(2)], false, Some(1)),
                (
                    vec![Some(3), Some(1), Some(2), Some(3), Some(1)],
                    false,
                    Some(3),
                ),
                (vec![None, None, Some(1), Some(1)], false, Some(1)),
                (vec![Some(1), Some(1), Some(1)], false, Some(1)),
            ] {
                let mut keys = untyped_keys(1, budget);
                for value in values {
                    keys.push(vec![value.map_or(Value::Null, Value::Int)])
                        .unwrap();
                }
                assert_eq!(
                    keys.first_duplicate(true, nulls_not_distinct).unwrap(),
                    expected.map(|value| vec![Value::Int(value)])
                );
            }
            let mut keys = untyped_keys(1, budget);
            for value in [Value::Int(1), Value::Null, Value::Null, Value::Int(1)] {
                keys.push(vec![value]).unwrap();
            }
            assert_eq!(
                keys.first_duplicate(true, true).unwrap(),
                Some(vec![Value::Null])
            );
        }
    }

    #[test]
    fn repeated_keys_follow_partition_comparisons_on_disk_and_in_memory() {
        for budget in [1, 1 << 20] {
            for (input, expected) in [
                ([5, 4, 2, 3, 4, 2, 5], 2),
                ([2, 3, 1, 4, 1, 4, 3], 4),
                ([1, 2, 3, 3, 4, 4, 5], 3),
            ] {
                let mut keys = untyped_keys(1, budget);
                for n in input {
                    keys.push(vec![Value::Int(n)]).unwrap();
                }
                assert_eq!(
                    keys.first_duplicate(true, false).unwrap(),
                    Some(vec![Value::Int(expected)])
                );
            }
            let mut keys = untyped_keys(1, budget);
            for i in 0..67 {
                keys.push(vec![Value::Int(((i * 31 + 7) % 23) - 4)])
                    .unwrap();
            }
            assert_eq!(
                keys.first_duplicate(true, false).unwrap(),
                Some(vec![Value::Int(7)])
            );
        }
    }

    #[test]
    fn equal_cluster_keys_keep_their_heap_order_across_partition_exchanges() {
        for budget in [1, 1 << 20] {
            let mut keys = untyped_keys(1, budget);
            for n in [5, 4, 2, 3, 4, 2, 5] {
                keys.push(vec![Value::Int(n)]).unwrap();
            }
            let mut positions = Vec::new();
            keys.visit_order(|i| {
                positions.push(i);
                Ok(())
            })
            .unwrap();
            assert_eq!(positions, [2, 5, 3, 1, 4, 0, 6]);
        }
    }

    fn spilled_unicode_keys(count: usize, budget: usize) -> IndexBuildKeys<'static> {
        let mut keys = untyped_keys(1, budget);
        let memory = keys.control.memory().clone();
        let unicode = uqa_sql::catalog::collations::builtin_collation_oid("unicode").unwrap();
        keys.order = IndexOrder::select(
            &[],
            [IndexKeyMetadata {
                ty: Some(&ColumnType::Text),
                array_dimensions: 0,
                collation_oid: Some(u32::try_from(unicode).unwrap()),
            }]
            .into_iter(),
            None,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .unwrap();

        // The scan has other live owners. Its workspace becomes available for sorting.
        let scan = memory.reserve(memory.limit()).unwrap();
        let prefix = "a".repeat(48);
        for i in (0..count).rev() {
            keys.push(vec![Value::Str(format!("{prefix}{i:03}"))])
                .unwrap();
        }
        assert!(matches!(&keys.rows, rows::Keys::Spilled(_)));
        drop(scan);
        keys
    }

    #[test]
    fn spilled_unicode_comparisons_keep_their_scratch_and_current_heap_order() {
        let count = 64;
        let keys = spilled_unicode_keys(count, (32 << 10) + count * size_of::<u32>());
        let memory = keys.control.memory().clone();
        let mut order = Vec::new();
        keys.visit_order(|ordinal| {
            order.push(ordinal);
            Ok(())
        })
        .unwrap();
        assert!(order.into_iter().eq((0..count).rev()));
        assert_eq!(memory.used(), 0);
        assert!(memory.peak() <= memory.limit());
    }

    #[test]
    fn a_comparison_that_cannot_fit_without_the_cache_still_fails() {
        let keys = spilled_unicode_keys(2, 1);
        let memory = keys.control.memory().clone();
        assert!(matches!(
            keys.first_duplicate(true, true),
            Err(SQLError::Memory(
                uqa_core::memory::MemoryError::Limit { .. }
            ))
        ));
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn releasing_a_permutation_preserves_exchanges_and_is_one_way() {
        let mut keys = untyped_keys(1, 4096);
        let control = keys.control.clone();
        let scan = control.memory().reserve(control.memory().limit()).unwrap();
        for i in 0..4 {
            keys.push(vec![Value::Int(i)]).unwrap();
        }
        drop(scan);
        let mut rows = keys.rows.sort_rows(&control, true).unwrap();
        rows.swap(0, 2).unwrap();
        rows.swap(2, 3).unwrap();
        assert!(control.memory().used() > 0);
        assert!(rows.release_cache(&control).unwrap());
        assert_eq!(control.memory().used(), 0);
        assert!(!rows.release_cache(&control).unwrap());
        rows.swap(1, 2).unwrap();
        assert_eq!([0, 1, 2, 3].map(|i| rows.ordinal(i).unwrap()), [2, 3, 1, 0]);
    }

    #[test]
    fn wide_keys_keep_heap_order_through_the_bounded_permutation() {
        let mut keys = untyped_keys(1, 64 << 10);
        let memory = keys.control.memory().clone();
        let mut expected = Vec::new();
        for index in 0..97 {
            let rank = (index * 11) % 29;
            keys.push(vec![Value::Str(format!("{rank:04}{}", "q".repeat(1024)))])
                .unwrap();
            expected.push((rank, index));
        }
        assert!(matches!(&keys.rows, rows::Keys::Spilled(_)));
        expected.sort_unstable();
        let mut order = Vec::new();
        keys.visit_order(|ordinal| {
            order.push(ordinal);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            order,
            expected
                .into_iter()
                .map(|(_, index)| index)
                .collect::<Vec<_>>()
        );
        assert_eq!(memory.used(), 0);
        assert!(memory.peak() <= memory.limit());
    }
}
