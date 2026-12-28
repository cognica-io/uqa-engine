//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Pull-based scalar-subquery protocol and result consumers.

use crate::RowSchemaExecution;
use uqa_core::Value;
use uqa_sql::ast::Quantifier;
use uqa_sql::expr::{QuantifiedTruth, RowLookup};
use uqa_sql::{ResultRow, SQLError, SQLParam};

use crate::batch::{OwnedPhysicalRow, PhysicalRow, RowSchema};

use super::SubqueryId;

/// A SQL membership operand with lazy declared-type validation. The cache invokes `can_hash` once when selecting its representation, never once per probe or input row.
pub struct SubqueryNeedle<'a> {
    pub value: &'a Value,
    pub engine: Option<&'a dyn uqa_sql::expr::EngineHook>,
    pub control: uqa_core::memory::ProductionControl<'a>,
    pub can_hash: &'a mut dyn FnMut(Option<&uqa_sql::ColumnType>) -> Result<bool, SQLError>,
}

/// The comparison requests its SELECT output when it reaches the first right-hand field. A correlated subplan invokes the comparison only after producing a row.
pub type SingleRowTest<'a> = dyn Fn(
        &mut dyn FnMut() -> Result<Option<OwnedPhysicalRow>, SQLError>,
    ) -> Result<Option<bool>, SQLError>
    + 'a;

pub type QuantifiedComparison<'a> =
    dyn Fn(&OwnedPhysicalRow, Option<&[Value]>) -> Result<Option<bool>, SQLError> + 'a;

/// Input evaluation depends on whether a predicate probes a complete uncorrelated result or observes rows as they arrive.
pub struct QuantifiedRowTest<'a> {
    pub quantifier: Quantifier,
    pub can_hash: &'a dyn Fn(&RowSchema) -> Result<bool, SQLError>,
    pub evaluate_probe: &'a dyn Fn() -> Result<uqa_core::memory::Produced<Vec<Value>>, SQLError>,
    pub compare: &'a QuantifiedComparison<'a>,
}

pub enum RowSubqueryTest<'a> {
    Single(&'a SingleRowTest<'a>),
    Quantified(QuantifiedRowTest<'a>),
}

/// Runtime callback for query children referenced by [`SubqueryId`]. The planner owns the actual query-plan arena; execution only needs this stable slot interface.
pub trait ScalarSubqueryRunner {
    /// The analyzed result descriptor is available before the first row, even
    /// when a correlated invocation produces no rows.
    fn output_schema(&self, _subquery: SubqueryId) -> Option<&RowSchema> {
        None
    }

    fn subquery_contains_selected(
        &self,
        subquery: SubqueryId,
        needle: SubqueryNeedle<'_>,
        outer_row: Option<&dyn RowLookup>,
        params: &[SQLParam],
    ) -> Result<Option<bool>, SQLError> {
        needle.control.check()?;
        self.execute_subquery(subquery, outer_row, params)?
            .contains_with_engine_and_control(needle.value, needle.engine, &needle.control)
    }

    fn subquery_contains_selected_physical(
        &self,
        subquery: SubqueryId,
        needle: SubqueryNeedle<'_>,
        outer_schema: &RowSchema,
        outer_row: &PhysicalRow,
        params: &[SQLParam],
    ) -> Result<Option<bool>, SQLError> {
        needle.control.check()?;
        self.execute_subquery_physical(subquery, outer_schema, outer_row, params)?
            .contains_with_engine_and_control(needle.value, needle.engine, &needle.control)
    }

    fn execute_subquery(
        &self,
        subquery: SubqueryId,
        outer_row: Option<&dyn RowLookup>,
        params: &[SQLParam],
    ) -> Result<SubqueryResult, SQLError>;

    fn execute_subquery_physical(
        &self,
        subquery: SubqueryId,
        outer_schema: &RowSchema,
        outer_row: &PhysicalRow,
        params: &[SQLParam],
    ) -> Result<SubqueryResult, SQLError> {
        let outer = outer_schema.view(outer_row);
        self.execute_subquery(subquery, Some(&outer), params)
    }

    fn scalar_subquery_value(
        &self,
        subquery: SubqueryId,
        outer_row: Option<&dyn RowLookup>,
        params: &[SQLParam],
    ) -> Result<Value, SQLError> {
        self.execute_subquery(subquery, outer_row, params)?
            .into_scalar_value()
    }

    fn compare_row_subquery(
        &self,
        subquery: SubqueryId,
        outer_row: Option<&dyn RowLookup>,
        params: &[SQLParam],
        test: &RowSubqueryTest<'_>,
    ) -> Result<Option<bool>, SQLError> {
        self.execute_subquery(subquery, outer_row, params)?
            .compare_rows(test)
    }

    fn compare_row_subquery_physical(
        &self,
        subquery: SubqueryId,
        outer_schema: &RowSchema,
        outer_row: &PhysicalRow,
        params: &[SQLParam],
        test: &RowSubqueryTest<'_>,
    ) -> Result<Option<bool>, SQLError> {
        self.execute_subquery_physical(subquery, outer_schema, outer_row, params)?
            .compare_rows(test)
    }

    fn scalar_subquery_value_physical(
        &self,
        subquery: SubqueryId,
        outer_schema: &RowSchema,
        outer_row: &PhysicalRow,
        params: &[SQLParam],
    ) -> Result<Value, SQLError> {
        self.execute_subquery_physical(subquery, outer_schema, outer_row, params)?
            .into_scalar_value()
    }

    fn subquery_exists(
        &self,
        subquery: SubqueryId,
        outer_row: Option<&dyn RowLookup>,
        params: &[SQLParam],
    ) -> Result<bool, SQLError> {
        self.execute_subquery(subquery, outer_row, params)?
            .into_exists()
    }

    fn subquery_exists_physical(
        &self,
        subquery: SubqueryId,
        outer_schema: &RowSchema,
        outer_row: &PhysicalRow,
        params: &[SQLParam],
    ) -> Result<bool, SQLError> {
        self.execute_subquery_physical(subquery, outer_schema, outer_row, params)?
            .into_exists()
    }

    fn subquery_contains(
        &self,
        subquery: SubqueryId,
        needle: &Value,
        outer_row: Option<&dyn RowLookup>,
        params: &[SQLParam],
    ) -> Result<Option<bool>, SQLError> {
        self.execute_subquery(subquery, outer_row, params)?
            .contains(needle)
    }

    fn subquery_contains_physical(
        &self,
        subquery: SubqueryId,
        needle: &Value,
        outer_schema: &RowSchema,
        outer_row: &PhysicalRow,
        params: &[SQLParam],
    ) -> Result<Option<bool>, SQLError> {
        self.execute_subquery_physical(subquery, outer_schema, outer_row, params)?
            .contains(needle)
    }
}

/// Pull-based scalar-subquery result. Scalar, EXISTS, and IN consumers never need to materialize the complete child relation: they respectively inspect at most two rows, one row, or one row at a time.
pub struct SubqueryResult {
    pub columns: Vec<String>,
    pub rows: Box<dyn Iterator<Item = Result<OwnedPhysicalRow, SQLError>> + Send>,
}

impl SubqueryResult {
    pub fn from_rows(columns: Vec<String>, rows: Vec<ResultRow>) -> Self {
        let schema = RowSchema::new(columns.clone());
        Self {
            columns,
            rows: Box::new(rows.into_iter().map(move |row| {
                Ok(OwnedPhysicalRow::new(
                    schema.clone(),
                    PhysicalRow::from_result_row(&schema, row),
                ))
            })),
        }
    }

    fn map_single_row<T>(
        mut self,
        observe: impl FnOnce(OwnedPhysicalRow) -> Result<T, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        let Some(first) = self.rows.next().transpose()? else {
            return Ok(None);
        };
        let value = observe(first)?;
        if self.rows.next().transpose()?.is_some() {
            return Err(single_row_cardinality_error());
        }
        Ok(Some(value))
    }

    pub fn into_single_row(self) -> Result<Option<OwnedPhysicalRow>, SQLError> {
        self.map_single_row(Ok)
    }

    pub(crate) fn compare_rows(self, test: &RowSubqueryTest<'_>) -> Result<Option<bool>, SQLError> {
        match test {
            RowSubqueryTest::Single(compare) => Ok(self
                .map_single_row(|row| compare(&mut || Ok(Some(row.clone()))))?
                .flatten()),
            RowSubqueryTest::Quantified(test) => self.compare_quantified(test, false),
        }
    }

    pub(crate) fn compare_quantified(
        self,
        test: &QuantifiedRowTest<'_>,
        prepare_probe: bool,
    ) -> Result<Option<bool>, SQLError> {
        let mut truth = QuantifiedTruth::new(test.quantifier);
        let mut probe = None;
        for (index, row) in self.rows.enumerate() {
            let row = row?;
            if index == 0 && prepare_probe {
                probe = Some((test.evaluate_probe)()?);
            }
            if truth
                .observe((test.compare)(
                    &row,
                    probe.as_ref().map(|values| values.as_slice()),
                )?)
                .is_break()
            {
                break;
            }
        }
        Ok(truth.value())
    }

    pub(super) fn into_array(
        self,
        output: Option<&RowSchema>,
        catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Value>, SQLError> {
        use crate::aggregation::array_inputs::ArrayInputShape;
        use uqa_core::memory::ProductionVec;
        use uqa_sql::ColumnType;
        let mut rows = self.rows;
        let mut values = ProductionVec::new(*control);
        let mut shape = ArrayInputShape::default();
        control.check()?;
        let first = rows.next().transpose()?;
        let ty = output
            .or_else(|| first.as_ref().map(|row| &row.schema))
            .and_then(|schema| schema.column_type(0));
        let mut push = |row: &OwnedPhysicalRow| -> Result<(), SQLError> {
            let value = row
                .positional_column(0)
                .ok_or_else(|| SQLError::Internal("array subquery returned no column".into()))?;
            let item = match value {
                Value::Datum(datum) if matches!(ty, Some(ColumnType::Array(_))) => {
                    uqa_sql::expr::datums::read_with_value_catalog_and_control(
                        datum, catalog, control,
                    )?
                }
                _ => control.copy_value(value)?,
            };
            if matches!(ty, Some(ColumnType::Array(_))) {
                shape.accept(&item)?;
            }
            values.push_produced(item)?;
            Ok(())
        };
        if let Some(first) = &first {
            push(first)?;
            loop {
                control.check()?;
                let Some(row) = rows.next().transpose()? else {
                    break;
                };
                push(&row)?;
            }
        }
        uqa_sql::expr::finish_array_with_control(
            values.finish()?,
            ty,
            shape.lower_bounds(),
            control,
        )
    }

    pub fn into_scalar_value(self) -> Result<Value, SQLError> {
        let has_columns = !self.columns.is_empty();
        let Some(first_row) = self.into_single_row()? else {
            return Ok(Value::Null);
        };
        if !has_columns {
            return Err(SQLError::TypeMismatch(
                "scalar subquery returned no columns".into(),
            ));
        }
        Ok(first_row
            .positional_column(0)
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub fn into_exists(mut self) -> Result<bool, SQLError> {
        Ok(self.rows.next().transpose()?.is_some())
    }

    pub fn contains(self, needle: &Value) -> Result<Option<bool>, SQLError> {
        self.contains_matching(
            needle,
            &uqa_core::memory::ProductionControl::uncontrolled(),
            |value, _| Ok(value == needle),
        )
    }

    /// Test a streamed SQL subquery with the same selected field operators as its cached membership path.
    pub fn contains_with_catalog(
        self,
        needle: &Value,
        catalog: &dyn uqa_sql::expr::SQLValueCatalog,
    ) -> Result<Option<bool>, SQLError> {
        self.contains_matching(
            needle,
            &uqa_core::memory::ProductionControl::uncontrolled(),
            |value, ty| {
                uqa_sql::expr::equal_selected_values_with_catalog(
                    needle,
                    value,
                    ty,
                    &uqa_core::memory::ProductionControl::uncontrolled(),
                    Some(catalog),
                )
            },
        )
    }

    pub fn contains_with_engine(
        self,
        needle: &Value,
        engine: Option<&dyn uqa_sql::expr::EngineHook>,
    ) -> Result<Option<bool>, SQLError> {
        self.contains_with_engine_and_control(
            needle,
            engine,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
    }

    pub fn contains_with_engine_and_control(
        self,
        needle: &Value,
        engine: Option<&dyn uqa_sql::expr::EngineHook>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<bool>, SQLError> {
        self.contains_matching(needle, control, |value, ty| {
            uqa_sql::expr::equal_selected_values_with_engine(needle, value, ty, control, engine)
        })
    }

    fn contains_matching(
        self,
        needle: &Value,
        control: &uqa_core::memory::ProductionControl<'_>,
        mut equal: impl FnMut(&Value, Option<&uqa_sql::ColumnType>) -> Result<bool, SQLError>,
    ) -> Result<Option<bool>, SQLError> {
        control.check()?;
        if self.columns.is_empty() {
            return Ok(Some(false));
        }
        let mut saw_row = false;
        let mut saw_null = false;
        for row in self.rows {
            control.check()?;
            let row = row?;
            saw_row = true;
            match row.positional_column(0) {
                Some(Value::Null) | None => saw_null = true,
                Some(value)
                    if !matches!(needle, Value::Null)
                        && equal(value, row.schema.column_type(0))? =>
                {
                    return Ok(Some(true));
                }
                Some(_) => {}
            }
        }
        Ok(if !saw_row {
            Some(false)
        } else if matches!(needle, Value::Null) || saw_null {
            None
        } else {
            Some(false)
        })
    }
}

pub(crate) fn single_row_cardinality_error() -> SQLError {
    SQLError::Routine {
        sqlstate: "21000".into(),
        message: "more than one row returned by a subquery used as an expression".into(),
    }
}
