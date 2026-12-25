//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Set-operation input validation and physical construction.

use super::{
    AlignSchema, ColumnEvaluator, DirectionalAppendPosition, ExternalSetOperation, RowCursor,
    SetOutput,
};
use crate::physical::construction::OperatorBuild;
use crate::relational::SortTerm;
use crate::{
    ExecResult, ExternalSort, PhysicalOperator, RowSchema, ScalarExpr, SharedExpressionEvaluator,
};
use std::sync::Arc;
use uqa_core::memory::{ProductionControl, ProductionVec};
use uqa_sql::ast::{ColumnType, SetOpKind};
use uqa_sql::schema::SetColumnCollation;
use uqa_sql::SQLError;

fn output_schema(
    left: &RowSchema,
    right: &RowSchema,
    output: Option<SetOutput<'_>>,
    allow_indeterminate: bool,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    control.check()?;
    let specified = output.map(|output| match output {
        SetOutput::Bound(schema) => schema.column_types(),
        SetOutput::Types(types) => types,
    });
    if let Some(types) = specified {
        if types.len() != left.len() {
            return Err(SQLError::Internal(format!(
                "set-operation output type width {} does not match input width {}",
                types.len(),
                left.len()
            )));
        }
    }
    if left.len() != right.len() {
        return Err(SQLError::Internal(format!(
            "set-operation inputs have different widths: {} and {}",
            left.len(),
            right.len()
        )));
    }
    if let Some(SetOutput::Bound(schema)) = output {
        return Ok(schema.clone());
    }
    let inferred;
    let types = if let Some(types) = specified {
        types
    } else {
        let mut types = ProductionVec::new(*control);
        for (left, right) in left.column_types().iter().zip(right.column_types()) {
            types.reserve(1)?;
            let ty = match (left, right) {
                (None, None) => None,
                (Some(ty), None) | (None, Some(ty)) => Some(ty.clone_with_control(control)?),
                (Some(left), Some(right)) => {
                    Some(uqa_sql::common_type_with_control(left, right, control)?)
                }
            };
            let (ty, memory) = match ty {
                Some(ty) => {
                    let (value, memory) = ty.into_parts();
                    (Some(value), memory)
                }
                None => (None, control.empty_reservation()),
            };
            types.push_produced(control.finish(ty, memory)?)?;
        }
        inferred = types.finish()?;
        &inferred
    };
    let mut collations = ProductionVec::new(*control);
    for (position, ty) in types.iter().enumerate() {
        collations.push_copy(left.common_column_collation(
            right,
            position,
            ty.as_ref(),
            allow_indeterminate,
            catalog,
        )?)?;
    }
    let collations = collations.finish()?;
    RowSchema::with_column_metadata_with_control(
        None,
        left.columns()
            .iter()
            .zip(types)
            .zip(collations.iter())
            .map(|((name, ty), &oid)| (name.as_str(), ty.as_ref(), oid)),
        control,
    )
}

impl<'a> ExternalSetOperation<'a> {
    pub fn new(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: SetOpKind,
        all: bool,
        work_mem_bytes: usize,
    ) -> ExecResult<Self> {
        Self::new_with_evaluator(
            left,
            right,
            kind,
            all,
            work_mem_bytes,
            Arc::new(ColumnEvaluator),
        )
    }

    pub fn new_with_evaluator(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: SetOpKind,
        all: bool,
        work_mem_bytes: usize,
        evaluator: SharedExpressionEvaluator<'a>,
    ) -> ExecResult<Self> {
        Self::new_with_sort_control(
            left,
            right,
            (kind, all),
            None,
            work_mem_bytes,
            evaluator,
            &ProductionControl::uncontrolled(),
        )
    }

    pub fn new_with_types(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: SetOpKind,
        all: bool,
        output_types: Vec<Option<ColumnType>>,
        work_mem_bytes: usize,
    ) -> ExecResult<Self> {
        Self::new_with_types_and_evaluator(
            left,
            right,
            kind,
            all,
            output_types,
            work_mem_bytes,
            Arc::new(ColumnEvaluator),
        )
    }

    /// Construct a set operation whose ordinary forward pulls remain one-row incremental when a scroll materialization boundary wraps the complete operation.
    pub fn new_directional_with_types(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: SetOpKind,
        all: bool,
        output_types: Vec<Option<ColumnType>>,
        work_mem_bytes: usize,
    ) -> ExecResult<Self> {
        Self::new_with_types(left, right, kind, all, output_types, work_mem_bytes)
            .map(Self::into_directional)
    }

    pub(crate) fn into_directional(mut self) -> Self {
        self.incremental_union_all = true;
        self
    }

    pub fn new_with_types_and_evaluator(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        kind: SetOpKind,
        all: bool,
        output_types: Vec<Option<ColumnType>>,
        work_mem_bytes: usize,
        evaluator: SharedExpressionEvaluator<'a>,
    ) -> ExecResult<Self> {
        Self::new_with_sort_control(
            left,
            right,
            (kind, all),
            Some(SetOutput::Types(&output_types)),
            work_mem_bytes,
            evaluator,
            &ProductionControl::uncontrolled(),
        )
    }

    pub(crate) fn new_with_sort_control(
        left: Box<dyn PhysicalOperator + 'a>,
        right: Box<dyn PhysicalOperator + 'a>,
        operation: (SetOpKind, bool),
        output: Option<SetOutput<'_>>,
        work_mem_bytes: usize,
        evaluator: SharedExpressionEvaluator<'a>,
        control: &ProductionControl<'_>,
    ) -> ExecResult<Self> {
        let (kind, all) = operation;
        let (left, right, (schema, memory)) = OperatorBuild::pair(left, right, |left, right| {
            let schema = output_schema(
                left.row_schema(),
                right.row_schema(),
                output,
                matches!((kind, all), (SetOpKind::Union, true)),
                evaluator.enum_labels(),
                control,
            )?;
            let memory = control.reserve(size_of::<Self>() + 2 * size_of::<AlignSchema<'_>>())?;
            for input in [left, right] {
                let needs_coercion = input
                    .row_schema()
                    .column_types()
                    .iter()
                    .zip(schema.column_types())
                    .any(|(source, target)| target.is_some() && source != target);
                input.wrap(|child| {
                    Box::new(AlignSchema {
                        input_pending: crate::physical::demand::PendingRows::default(),
                        child,
                        schema: schema.clone(),
                        needs_coercion,
                    })
                });
                if !matches!((kind, all), (SetOpKind::Union, true)) {
                    // Each input owns its sort and half of the merge's work memory.
                    let per_input = (work_mem_bytes / 2).max(1);
                    input.attach(|child| {
                        let keys = (0..schema.len()).map(|position| SortTerm {
                            expr: ScalarExpr::Position(position),
                            descending: false,
                            nulls_first: Some(true),
                        });
                        Ok(ExternalSort::new_with_control(
                            child,
                            keys,
                            Arc::clone(&evaluator),
                            None,
                            per_input,
                            crate::relational::SortComparisonDomain::Grouping,
                            control,
                        )?)
                    })?;
                }
            }
            Ok((schema, memory))
        })?;
        Ok(Self {
            left: RowCursor::new(left),
            right: RowCursor::new(right),
            evaluator,
            resources: control.capture(),
            kind,
            all,
            schema,
            left_group: None,
            right_group: None,
            pending_row: None,
            pending_count: 0,
            output_bytes: work_mem_bytes,
            union_all_left_done: false,
            incremental_union_all: false,
            directional_position: DirectionalAppendPosition::BeforeFirst,
            _construction_memory: memory,
        })
    }
}
