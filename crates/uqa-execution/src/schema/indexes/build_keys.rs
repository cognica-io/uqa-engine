//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Index builds compare SQL keys in bounded sorted runs before checking uniqueness.

use crate::catalog::index::ordered::comparison_order;
use crate::mutation::constraints::index_keys::IndexExpressionContext;
use crate::{
    physical::physical_exec_error, Batch, PhysicalOperator, PhysicalRow, RowSchema, ScalarExpr,
    Sort, SortKey, SpillBuffer, SpillScan,
};
use uqa_core::Value;
use uqa_sql::ast::{ColumnType, IndexColumnOrder};
use uqa_sql::catalog::index::IndexKeyMetadata;
use uqa_sql::SQLError;
use uqa_storage::read_control::StorageReadControl;

mod evaluator;

mod tree;

pub(crate) struct IndexBuildKeys<'a> {
    input: Input<'a>,
    budget: usize,
    width: usize,
    pushed: i64,
}

enum Input<'a> {
    Runs(Box<Runs>),
    Tree(Box<tree::Tree<'a>>),
}

struct Runs {
    rows: SpillBuffer,
    schema: RowSchema,
    relation: uqa_sql::ast::InternalRelationId,
}

struct Duplicates {
    unique: bool,
    nulls_not_distinct: bool,
    repeated: bool,
    first: Option<(i64, Vec<Value>)>,
}

impl Duplicates {
    fn observe(
        &mut self,
        ordering: std::cmp::Ordering,
        position: i64,
        previous: &[Value],
        current: &[Value],
    ) {
        if !ordering.is_eq() {
            self.repeated = false;
        } else if self.unique
            && !self.repeated
            && (self.nulls_not_distinct || !current.iter().any(|v| matches!(v, Value::Null)))
        {
            // Report the second row's position and the first operand's original spelling.
            self.repeated = true;
            if self
                .first
                .as_ref()
                .is_none_or(|(earliest, _)| position < *earliest)
            {
                self.first = Some((position, previous.to_vec()));
            }
        }
    }

    fn finish(self) -> Option<Vec<Value>> {
        self.first.map(|(_, key)| key)
    }
}

struct OrderedKeys<'a> {
    sorted: Sort<'a>,
    keys: Vec<SortKey>,
    types: crate::relational::SortKeyTypes,
}

impl<'c> IndexBuildKeys<'c> {
    /// Preserve the index declaration through both run sorting and duplicate comparison.
    pub(crate) fn for_index<'a>(
        expressions: IndexExpressionContext<'c>,
        name: &'c str,
        table: &str,
        source_columns: impl ExactSizeIterator<Item = Option<&'a str>>,
        types: &[ColumnType],
        order: &[IndexColumnOrder],
        control: &StorageReadControl,
    ) -> Result<Self, SQLError> {
        let budget = control.memory().limit();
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
        if comparison_order(order, types) {
            return Ok(Self {
                width: metadata.len(),
                pushed: 0,
                budget,
                input: Input::Tree(Box::new(tree::Tree::new(
                    name,
                    order,
                    metadata,
                    expressions
                        .values
                        .map(|values| values as &dyn uqa_sql::expr::SQLValueCatalog),
                    control.clone(),
                )?)),
            });
        }
        Ok(Self::new(metadata, budget))
    }

    fn new<'a>(keys: impl ExactSizeIterator<Item = IndexKeyMetadata<'a>>, budget: usize) -> Self {
        let width = keys.len();
        let relation = uqa_sql::ast::InternalRelationId::allocate();
        let columns = keys
            .map(|key| (key.ty.cloned(), key.collation_oid))
            .chain([(Some(ColumnType::BigInteger), None)]);
        Self {
            input: Input::Runs(Box::new(Runs {
                rows: SpillBuffer::new(budget),
                schema: RowSchema::with_internal_relation_metadata(relation, columns),
                relation,
            })),
            budget,
            width,
            pushed: 0,
        }
    }

    pub(crate) fn push(&mut self, mut values: Vec<Value>) -> Result<(), SQLError> {
        match &mut self.input {
            Input::Tree(tree) => tree.push(self.pushed, values)?,
            Input::Runs(runs) => {
                values.push(Value::Int(self.pushed));
                runs.rows
                    .push(Batch::from_physical_rows(
                        runs.schema.clone(),
                        vec![PhysicalRow::from_values(values)],
                    ))
                    .map_err(physical_exec_error)?;
            }
        }
        self.pushed += 1;
        Ok(())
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
        let ids = crate::mutation::candidate_ids::CandidateIds::from_pages(
            self.budget / 4,
            context.cancellation,
            |after, limit, control| {
                context
                    .reads
                    .live_table_doc_id_page(table, after, limit, control)
            },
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

impl Runs {
    fn ordered<'a>(
        self,
        width: usize,
        budget: usize,
        declared: &[IndexColumnOrder],
        catalog: Option<&'a (dyn uqa_sql::expr::SQLValueCatalog + Send + Sync)>,
    ) -> Result<OrderedKeys<'a>, SQLError> {
        let column = |index| SortKey {
            expr: ScalarExpr::InternalColumn(self.relation.column(index)),
            descending: declared.get(index).is_some_and(|key| key.descending),
            nulls_first: Some(declared.get(index).is_some_and(|key| key.nulls_first)),
        };
        let keys = (0..width).map(column).collect::<Vec<_>>();
        let evaluator = std::sync::Arc::new(evaluator::IndexKeyEvaluator(catalog));
        let mut types = crate::relational::SortKeyTypes::new(
            &uqa_core::memory::ProductionControl::uncontrolled(),
        );
        types.resolve(&keys, &self.schema, evaluator.as_ref())?;
        // Rows with equal keys follow one another in the order they were pushed.
        let order = (0..=width).map(column).collect::<Vec<_>>();
        let mut sorted = Sort::with_evaluator_and_work_mem(
            Box::new(SpillScan::new(self.schema, self.rows)),
            order,
            evaluator,
            budget,
        );
        sorted.open().map_err(physical_exec_error)?;
        Ok(OrderedKeys {
            sorted,
            keys,
            types,
        })
    }
}

impl IndexBuildKeys<'_> {
    /// Consume heap offsets in the selected index's SQL order, retaining input order for ties.
    pub(crate) fn visit_order(
        self,
        declared: &[IndexColumnOrder],
        catalog: Option<&(dyn uqa_sql::expr::SQLValueCatalog + Send + Sync)>,
        mut visit: impl FnMut(usize) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let width = self.width;
        let runs = match self.input {
            Input::Tree(tree) => return tree.visit(visit),
            Input::Runs(runs) => runs,
        };
        let mut sorted = runs.ordered(width, self.budget, declared, catalog)?.sorted;
        while let Some(batch) = sorted.next().map_err(physical_exec_error)? {
            for row in batch.rows {
                let Some(Value::Int(position)) = row.value(width) else {
                    return Err(SQLError::Internal(
                        "index build key lost its position".into(),
                    ));
                };
                visit(
                    usize::try_from(*position)
                        .map_err(|error| SQLError::Internal(error.to_string()))?,
                )?;
            }
        }
        sorted.close().map_err(physical_exec_error)
    }

    /// Sort the keys, which fails on a comparison that fails, and find the key a unique build reports as duplicated: the key of the first row, in the order the rows were pushed, that repeats the key of an earlier row. A key holding a NULL repeats nothing unless NULLs are not distinct.
    pub(crate) fn first_duplicate(
        self,
        unique: bool,
        nulls_not_distinct: bool,
        catalog: Option<&(dyn uqa_sql::expr::SQLValueCatalog + Send + Sync)>,
    ) -> Result<Option<Vec<Value>>, SQLError> {
        let width = self.width;
        let mut duplicates = Duplicates {
            unique,
            nulls_not_distinct,
            repeated: false,
            first: None,
        };
        let runs = match self.input {
            Input::Tree(tree) => return tree.first_duplicate(duplicates),
            Input::Runs(runs) => runs,
        };
        let OrderedKeys {
            mut sorted,
            keys,
            types,
        } = runs.ordered(width, self.budget, &[], catalog)?;
        let mut previous: Option<Vec<Value>> = None;
        while let Some(batch) = sorted.next().map_err(physical_exec_error)? {
            for row in batch.rows {
                let mut row = row.into_physical_values();
                let Some(Value::Int(position)) = row.pop() else {
                    return Err(SQLError::Internal("missing index build position".into()));
                };
                if let Some(previous) = &previous {
                    let ordering = crate::relational::SortComparison {
                        keys: &keys,
                        types: types.as_slice(),
                        control: uqa_core::memory::ProductionControl::uncontrolled(),
                        enums: catalog
                            .map(|catalog| catalog as &dyn uqa_sql::expr::SQLValueCatalog),
                        states: &[],
                        domain: crate::relational::SortComparisonDomain::SQLOrdering,
                        cancellation: None,
                    }
                    .compare_by(|index| (&previous[index], &row[index]))
                    .map_err(physical_exec_error)?;
                    duplicates.observe(ordering, position, previous, &row);
                }
                previous = Some(row);
            }
        }
        sorted.close().map_err(physical_exec_error)?;
        Ok(duplicates.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{ArrayValue, LegacyVectorKind, LegacyVectorValue};

    fn untyped_keys(width: usize, budget: usize) -> IndexBuildKeys<'static> {
        IndexBuildKeys::new(
            std::iter::repeat_n(
                IndexKeyMetadata {
                    ty: None,
                    array_dimensions: 0,
                    collation_oid: None,
                },
                width,
            ),
            budget,
        )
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
                    keys.first_duplicate(unique, nulls_not_distinct, None)
                        .unwrap(),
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
            assert_eq!(single.first_duplicate(true, false, None).unwrap(), None);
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
                    let error = duplicate.first_duplicate(unique, false, None).unwrap_err();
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
            assert_eq!(
                distinct_prefix.first_duplicate(true, false, None).unwrap(),
                None
            );
        }
    }

    #[test]
    fn a_unique_build_reports_the_first_row_that_repeats_an_earlier_key() {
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
                    keys.first_duplicate(true, nulls_not_distinct, None)
                        .unwrap(),
                    expected.map(|value| vec![Value::Int(value)])
                );
            }
            let mut keys = untyped_keys(1, budget);
            for value in [Value::Int(1), Value::Null, Value::Null, Value::Int(1)] {
                keys.push(vec![value]).unwrap();
            }
            assert_eq!(
                keys.first_duplicate(true, true, None).unwrap(),
                Some(vec![Value::Null])
            );
        }
    }
}
