//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar coercion contexts used while preparing a statement.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::function_calls::{FunctionResult, ObservedFunctionArguments};
use super::ownership::AnalysisType;
use super::queries::ScalarQueryInput;
use super::{
    error, ColumnType, ExpressionType, Preparation, QueryPlan, RowSchema, SQLError, ScalarExpr,
};
use crate::ast::{BinaryOp, FunctionBinding};
use crate::type_resolution::BinaryOperatorInput;
use uqa_core::Value;

mod nodes;
mod type_calls;

struct SubqueryComparison<'a> {
    op: BinaryOperatorInput<'a>,
    lhs: &'a ScalarExpr,
    index: usize,
}

/// A selected scalar field whose owning analyzer can suspend between operands.
enum CatalogOperands<'a> {
    Subquery(&'a QueryPlan),
    SubqueryComparison(SubqueryComparison<'a>),
    Cast,
    Boolean(&'a [ScalarExpr], &'static str),
    Null(&'a ScalarExpr),
    Array(&'a [ScalarExpr]),
    Row(&'a [ScalarExpr]),
    Membership,
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn retain_stored_reference(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        self.scope.control().check()?;
        if let Some(outer) = self.scope.stored_expression_outer.as_ref() {
            let identity = match expression {
                ScalarExpr::Column(column) => Some((None, column.as_str())),
                ScalarExpr::QualifiedColumn { qualifier, column } => {
                    Some((Some(qualifier.as_str()), column.as_str()))
                }
                _ => None,
            };
            if let (Some((qualifier, column)), Some(start)) = (
                identity,
                input.physical_width().checked_sub(outer.physical_width()),
            ) {
                let identity = crate::ColumnIdentity::from_parts_with_control(
                    qualifier,
                    column,
                    &self.scope.control(),
                )?;
                if let Some(slot) = input
                    .physical_slot_for_identity(&identity)
                    .filter(|slot| *slot >= start)
                {
                    if let Some(column) = outer.unique_internal_column_for_slot(slot - start) {
                        self.parameters
                            .retain_stored_reference(expression, column)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn retain_stored_scalar_references(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        expression.try_visit(&mut |node| {
            self.retain_stored_reference(node, input)?;
            if let Some(row) = self.scope.stored_whole_row(node, input) {
                let replacement = row.copy_for_rewrite(&self.scope.control())?;
                self.parameters.retain_stored_expansion(node, replacement)?;
            }
            Ok(true)
        })
    }

    /// The common type of the inputs of the construct `context`, as `select_common_type` chooses it, with the unknown inputs coerced to it.
    pub(super) fn common(
        &mut self,
        context: crate::type_resolution::CommonTypeContext,
        values: &mut [ExpressionType],
    ) -> Result<Option<AnalysisType>, SQLError> {
        crate::catalog::work::inline(self.common_with_work(context, values, &mut ()))
    }

    pub(super) async fn common_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        context: crate::type_resolution::CommonTypeContext,
        values: &mut [ExpressionType],
        work: &mut W,
    ) -> Result<Option<AnalysisType>, SQLError> {
        let control_owner = self.scope.control().capture();
        let control = control_owner.control();
        let mut deferred = false;
        let mut known = false;
        for value in values.iter() {
            crate::catalog::work::ReferenceWork {
                control: &control,
                work,
            }
            .checkpoint()
            .await?;
            if value.ty.is_some() {
                known = true;
                break;
            }
            deferred |= value.is_deferred();
        }
        if !known && deferred {
            return Ok(None);
        }
        let common = crate::type_resolution::select_common_input_type_in_with_work(
            context,
            values
                .iter()
                .filter(|value| !value.is_deferred())
                .map(|value| value.ty.as_deref()),
            &control,
            work,
        )
        .await?;
        for value in values {
            crate::catalog::work::ReferenceWork {
                control: &control,
                work,
            }
            .checkpoint()
            .await?;
            self.parameters.coerce_unknown(value, &common)?;
        }
        Ok(Some(AnalysisType::from_produced(common, &control)?))
    }

    pub(super) fn binary(
        &mut self,
        op: BinaryOp,
        left: &mut ExpressionType,
        right: &mut ExpressionType,
    ) -> Result<AnalysisType, SQLError> {
        let [_, _, result] = self.binary_types(op, left, right)?;
        Ok(result)
    }

    pub(super) fn binary_types<'a>(
        &mut self,
        op: impl Into<BinaryOperatorInput<'a>>,
        left: &mut ExpressionType,
        right: &mut ExpressionType,
    ) -> Result<[AnalysisType; 3], SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let selected = op.into().types(
            left.ty.as_deref(),
            right.ty.as_deref(),
            Some(self.routines),
            &control,
        )?;
        self.apply_binary_types(left, right, &selected)
    }

    pub(super) fn apply_binary_types(
        &mut self,
        left: &mut ExpressionType,
        right: &mut ExpressionType,
        selected: &[ColumnType; 3],
    ) -> Result<[AnalysisType; 3], SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        self.parameters.coerce_unknown(left, &selected[0])?;
        self.parameters.coerce_unknown(right, &selected[1])?;
        Ok([
            AnalysisType::from_produced(selected[0].clone_with_control(&control)?, &control)?,
            AnalysisType::from_produced(selected[1].clone_with_control(&control)?, &control)?,
            AnalysisType::from_produced(selected[2].clone_with_control(&control)?, &control)?,
        ])
    }

    pub(super) fn expression(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        crate::catalog::work::inline(self.expression_with_work(
            expression,
            input,
            subqueries,
            &mut (),
        ))
    }

    pub(super) async fn expression_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        crate::catalog::work::ReferenceWork {
            control: &control,
            work,
        }
        .checkpoint()
        .await?;
        self.parameters.observe_written_type(expression);
        self.retain_stored_reference(expression, input)?;
        let replacement = if let Some(row) = self.scope.stored_whole_row(expression, input) {
            let copied = if W::MAY_SUSPEND {
                let mut input_work = crate::catalog::work::ReferenceWork {
                    control: &control,
                    work,
                };
                let copying = crate::construction::retain_with(control, || {
                    row.copy_for_rewrite_from(&control, &mut input_work)
                })?;
                copying.await?
            } else {
                row.copy_for_rewrite(&control)?
            };
            Some(copied)
        } else {
            None
        };
        let value = self
            .expression_inner(
                replacement.as_deref().unwrap_or(expression),
                input,
                subqueries,
                work,
            )
            .await
            .map_err(|error| match expression {
                ScalarExpr::Column(_)
                | ScalarExpr::QualifiedColumn { .. }
                | ScalarExpr::QualifiedStar(_) => {
                    error.at_position(expression.reference_position())
                }
                _ => error,
            })?;
        if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.observe(expression, input, &control)?;
        }
        if let Some(replacement) = replacement {
            self.parameters
                .retain_stored_expansion(expression, replacement)?;
        }
        self.record_expression_input(expression, value, input, subqueries)
    }

    fn record_expression_input(
        &mut self,
        expression: &ScalarExpr,
        value: ExpressionType,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        self.parameters
            .collations
            .record(expression, value.derivation)?;
        self.parameters
            .retain_result_metadata_for(expression, &value)?;
        if self.parameters.retains_composite_inputs()
            && crate::binding::composite_inputs::owned::selected(expression)
        {
            let control_owner = self.scope.control().capture();
            let control = control_owner.control();
            let parameters = self.parameters.values()?;
            let replacement = self.scope.retain_composite_inputs_in_scope_owned(
                self.routines,
                expression.copy_for_rewrite(&control)?,
                input,
                subqueries,
                &parameters,
            )?;
            self.parameters
                .retain_composite_input(expression, replacement)?;
        }
        Ok(value)
    }

    // Resolve references and declared call behavior before visiting child
    // operands. Their selection temporaries belong to this node only.
    fn resolved_input(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<Option<ExpressionType>, SQLError> {
        if let Some(index) =
            self.scope
                .routine_parameter_reference(expression, input, self.routines)?
        {
            let value = self
                .parameters
                .named_reference(expression, index, self.scope)?;
            if let crate::binding::routine_parameters::ParameterReference::Field(_) = index {
                return self.parameter_field(expression, value).map(Some);
            }
            return Ok(Some(value));
        }
        self.check_schema_subquery(expression)?;
        if let ScalarExpr::Func {
            binding: Some(binding),
            args,
            ..
        } = expression
        {
            if let Some(value) =
                self.bound_call_input(expression, binding, args, input, subqueries)?
            {
                return Ok(Some(value));
            }
        }
        if let Some(clause) = crate::catalog::collations::expression::scalar_clause(expression)? {
            let mut value = self.expression(clause.argument, input, subqueries)?;
            let oid = crate::catalog::collations::expression::select(
                clause.name,
                clause.oid,
                value.ty.as_deref(),
                Some(self.routines),
            )?;
            self.parameters
                .retain_collation(expression, &mut value, oid)?;
            return Ok(Some(value));
        }
        self.check_schema_column(expression, input)?;
        Ok(None)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one ordered dispatch covers every scalar expression"
    )]
    async fn expression_inner<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        if let Some(sites) = self.scope.variable_sites.as_mut() {
            if let Some(site) = sites.site(expression) {
                if super::super::variable_sites::takes(input, &sites.names[site]) {
                    sites.resolutions.as_mut_slice()[site] =
                        super::super::VariableSiteResolution::Column;
                    let owner = self.scope.control().capture();
                    let control = owner.control();
                    let name = self
                        .scope
                        .variable_sites
                        .as_ref()
                        .expect("variable site scope")
                        .names[site]
                        .copy_for_rewrite(&control)?;
                    return crate::construction::retain_with(control, || {
                        self.expression_inner(&name, input, subqueries, work)
                    })?
                    .await;
                }
            }
        }
        if let Some(value) = self.resolved_input(expression, input, subqueries)? {
            return Ok(value);
        }
        let operands = match expression {
            ScalarExpr::ScalarSubquery(index) | ScalarExpr::ArraySubquery(index) => {
                match self.scalar_query_input(*index, input, subqueries)? {
                    ScalarQueryInput::Bound(schema) => {
                        return self.scalar_subquery_result(expression, &schema);
                    }
                    ScalarQueryInput::Query(query) => CatalogOperands::Subquery(query),
                }
            }
            ScalarExpr::Param(index) => return self.parameters.reference(*index),
            ScalarExpr::Literal(Value::Null) => return Ok(ExpressionType::unknown()),
            ScalarExpr::Literal(Value::Str(text)) => {
                return Ok(ExpressionType::unknown_literal_produced(
                    expression,
                    self.scope.control().copy_text(text)?,
                ));
            }
            ScalarExpr::Collated {
                expr,
                ty,
                collation,
            } => return self.collated_expression(expr, ty, *collation, input, subqueries),
            ScalarExpr::Cast { .. } => CatalogOperands::Cast,
            ScalarExpr::Binary { op, lhs, rhs } => match lhs.row_subquery_operands(rhs) {
                Some((_, index)) => {
                    self.check_schema_subquery(rhs)?;
                    CatalogOperands::SubqueryComparison(SubqueryComparison {
                        op: op.uncollated().into(),
                        lhs,
                        index,
                    })
                }
                None => return self.binary_expression(expression, input, subqueries),
            },
            ScalarExpr::Not(inner) => return self.not_expression(inner, input, subqueries),
            ScalarExpr::And(items) | ScalarExpr::Or(items) => {
                let context = if matches!(expression, ScalarExpr::And(_)) {
                    "AND"
                } else {
                    "OR"
                };
                CatalogOperands::Boolean(items, context)
            }
            ScalarExpr::IsNull { expr, .. } => CatalogOperands::Null(expr),
            ScalarExpr::UnaryMinus(inner) => {
                return self.unary_minus_expression(expression, inner, input, subqueries);
            }
            ScalarExpr::Array(items) => CatalogOperands::Array(items),
            ScalarExpr::CompositeRow { items, binding, .. } => {
                return self.composite_row_expression(items, binding, input, subqueries);
            }
            ScalarExpr::Row(items) => CatalogOperands::Row(items),
            ScalarExpr::Func { .. } => {
                let mut result = self.function_expression(expression, input, subqueries)?;
                self.expression_record_fields(&mut result, expression, input, subqueries)?;
                return Ok(result);
            }
            ScalarExpr::InList { .. } => CatalogOperands::Membership,
            ScalarExpr::InSubquery {
                expr,
                subquery,
                negated,
            } => CatalogOperands::SubqueryComparison(SubqueryComparison {
                op: crate::ast::Quantifier::membership(*negated).0.into(),
                lhs: expr,
                index: *subquery,
            }),
            ScalarExpr::QuantifiedSubquery {
                expr,
                subquery,
                operator,
                ..
            } => CatalogOperands::SubqueryComparison(SubqueryComparison {
                op: BinaryOperatorInput::from_parts(operator)?,
                lhs: expr,
                index: *subquery,
            }),
            ScalarExpr::Between { .. }
            | ScalarExpr::Case { .. }
            | ScalarExpr::Exists { .. }
            | ScalarExpr::WindowCall { .. } => {
                let mut result = self.compound_expression(expression, input, subqueries)?;
                self.expression_record_fields(&mut result, expression, input, subqueries)?;
                return Ok(result);
            }
            ScalarExpr::Column(_)
            | ScalarExpr::QualifiedColumn { .. }
            | ScalarExpr::Position(_)
            | ScalarExpr::InternalColumn(_)
            | ScalarExpr::Literal(_)
            | ScalarExpr::TypedLiteral { .. }
            | ScalarExpr::RetainedLiteral(_)
            | ScalarExpr::Star
            | ScalarExpr::QualifiedStar(_)
            | ScalarExpr::Default => return self.leaf_expression(expression, input, subqueries),
        };
        // Construct operand analysis after dispatch. A parent observing a nested call has no catalog operand to retain.
        let owner = self.scope.control().capture();
        let analyze = || self.catalog_operands(operands, expression, input, subqueries, work);
        if W::MAY_SUSPEND {
            crate::construction::retain_with(owner.control(), analyze)?.await
        } else {
            crate::catalog::work::inline_with(analyze)
        }
    }

    async fn catalog_operands<W: crate::catalog::work::Work + Send>(
        &mut self,
        operands: CatalogOperands<'_>,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        match operands {
            CatalogOperands::SubqueryComparison(comparison) => {
                crate::catalog::work::nested!(
                    W::MAY_SUSPEND,
                    self.scope.control(),
                    self.subquery_comparison(expression, comparison, input, subqueries, work)
                )
            }
            CatalogOperands::Subquery(query) => {
                let schema = self.analyze_scalar_query(query, input, work).await?;
                self.scalar_subquery_result(expression, &schema)
            }
            CatalogOperands::Cast => {
                let mut value = if W::MAY_SUSPEND {
                    let owner = self.scope.control().capture();
                    crate::construction::retain_with(owner.control(), || {
                        self.cast_expression(expression, input, subqueries, work)
                    })?
                    .await
                } else {
                    self.cast_expression_inline(expression, input, subqueries, work)
                }?;
                value.bind_literal_site(expression);
                Ok(value)
            }
            CatalogOperands::Boolean(items, context) => {
                if W::MAY_SUSPEND {
                    let owner = self.scope.control().capture();
                    crate::construction::retain_with(owner.control(), || {
                        self.boolean_chain_expression(items, context, input, subqueries, work)
                    })?
                    .await
                } else {
                    self.boolean_chain_expression_inline(items, context, input, subqueries, work)
                }
            }
            CatalogOperands::Null(expr) => {
                if W::MAY_SUSPEND {
                    let owner = self.scope.control().capture();
                    crate::construction::retain_with(owner.control(), || {
                        self.null_test_expression(expr, input, subqueries, work)
                    })?
                    .await
                } else {
                    self.null_test_expression_inline(expr, input, subqueries, work)
                }
            }
            CatalogOperands::Array(items) => {
                if W::MAY_SUSPEND {
                    let owner = self.scope.control().capture();
                    crate::construction::retain_with(owner.control(), || {
                        self.array_expression(items, input, subqueries, work)
                    })?
                    .await
                } else {
                    self.array_expression_inline(items, input, subqueries, work)
                }
            }
            CatalogOperands::Row(items) => {
                if W::MAY_SUSPEND {
                    let owner = self.scope.control().capture();
                    crate::construction::retain_with(owner.control(), || {
                        self.row_expression(expression, items, input, subqueries, work)
                    })?
                    .await
                } else {
                    self.row_expression_inline(expression, items, input, subqueries, work)
                }
            }
            CatalogOperands::Membership => {
                if W::MAY_SUSPEND {
                    let owner = self.scope.control().capture();
                    crate::construction::retain_with(owner.control(), || {
                        self.in_list(expression, input, subqueries, work)
                    })?
                    .await
                } else {
                    self.in_list_inline(expression, input, subqueries, work)
                }
            }
        }
    }

    fn bound_call_input(
        &mut self,
        expression: &ScalarExpr,
        binding: &FunctionBinding,
        args: &[ScalarExpr],
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<Option<ExpressionType>, SQLError> {
        if binding.builtin
            && binding.dispatch == Some(crate::ast::FunctionDispatch::MergeAction)
            && !self.scope.merge_returning
            && !self.parameters.is_output_binding()
        {
            return Err(error(
                "42601",
                "MERGE_ACTION() can only be used in the RETURNING list of a MERGE command".into(),
            ));
        }
        if let Some(symbol) = binding
            .dispatch
            .and_then(|dispatch| dispatch.json_extraction_symbol())
        {
            return self
                .json_extraction(expression, symbol, args, input, subqueries)
                .map(Some);
        }
        if let Some(access) = binding.dispatch.and_then(|dispatch| {
            crate::ast::ArrayAccess::from_dispatch(dispatch, args.len(), |index| {
                matches!(args[index], ScalarExpr::Literal(Value::Null))
            })
        }) {
            let access = access?;
            if binding.dispatch == Some(crate::ast::FunctionDispatch::ArraySlices) {
                let mut selected = binding.clone();
                selected.dispatch = Some(crate::ast::FunctionDispatch::ArraySlicesWithBounds(
                    access.slice_bounds().expect("slice bounds"),
                ));
                self.parameters.retain_call(expression, &selected)?;
            }
            return self.array_access(access, args, input, subqueries).map(Some);
        }
        if let Some(crate::ast::FunctionDispatch::BooleanTest(test)) = binding.dispatch {
            let [argument] = args else {
                return Err(SQLError::Internal("Boolean test takes one input".into()));
            };
            let value = self.boolean_expression(argument, input, subqueries, test.label())?;
            return Ok(Some(ExpressionType::independent(
                Some(ColumnType::Boolean),
                &[value],
            )));
        }
        Ok(None)
    }

    fn expression_record_fields(
        &mut self,
        result: &mut ExpressionType,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        if matches!(result.ty.as_deref(), Some(ColumnType::Record)) {
            use super::parameters::RecordOrigin;
            if crate::type_resolution::field_selection::is_column_reference(expression) {
                result.record_origin = RecordOrigin::Column;
            }
            if let Some(metadata) = input.input_record_metadata(expression) {
                result.record_fields.clone_from(&metadata.types);
                result.record_descriptor.clone_from(&metadata.descriptor);
            } else if let Some(qualifier) =
                crate::type_resolution::field_selection::whole_row_qualifier(expression, input)
            {
                let descriptor =
                    super::fields::whole_row_descriptor(input, qualifier, &self.scope.control())?;
                result.record_origin = RecordOrigin::WholeRow;
                result.record_fields = Some(descriptor.types.clone());
                result.record_descriptor = Some(descriptor);
            } else if result.record_fields.is_none() {
                result.record_fields = self.scope.bind_record_fields(
                    self.routines,
                    expression,
                    input,
                    subqueries,
                    &self.parameters.values()?,
                )?;
            }
        }
        Ok(())
    }

    fn row_expression_inline<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        items: &[ScalarExpr],
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        crate::catalog::work::inline_with(|| {
            self.row_expression(expression, items, input, subqueries, work)
        })
    }

    async fn row_expression<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        items: &[ScalarExpr],
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let control_owner = self.scope.control().capture();
        let control = control_owner.control();
        let mut fields = super::ownership::AnalysisVec::new(&control);
        use super::parameters::RowSelection;
        let mut expanded = self.parameters.take_row_expansion(expression);
        let mut expansion = 0;
        for (position, item) in items.iter().enumerate() {
            if let Some(mut columns) = self.expand_fields(item, input, subqueries, work).await? {
                if expansion == expanded.len() {
                    expanded.push(
                        (position, RowSelection::fields(&mut columns, &control)?),
                        &control,
                    )?;
                }
                expansion += 1;
                for (_, field, _) in columns {
                    fields.push(field, &control)?;
                }
            } else if matches!(item, ScalarExpr::QualifiedStar(_)) {
                if expansion == expanded.len() {
                    let columns =
                        crate::semantics::row_star_fields_with_control(item, input, &control)?
                            .expect("qualified row star");
                    expanded.push((position, RowSelection::Columns(columns)), &control)?;
                }
                let RowSelection::Columns(columns) = &expanded[expansion].1 else {
                    return Err(SQLError::Internal(
                        "ROW expansion changed its input kind".into(),
                    ));
                };
                for column in columns.iter() {
                    fields.push(
                        self.expression_with_work(column, input, subqueries, work)
                            .await?,
                        &control,
                    )?;
                }
                expansion += 1;
            } else {
                fields.push(
                    self.expression_with_work(item, input, subqueries, work)
                        .await?,
                    &control,
                )?;
            }
        }
        self.parameters.retain_row_expansion(expression, expanded)?;
        let mut value = ExpressionType::resolved(Some(ColumnType::Record));
        let record_types = crate::schema::RecordFields::from_types_with_work(
            fields.iter().map(ExpressionType::field_type),
            &control,
            work,
        )
        .await?;
        let mut metadata = uqa_core::memory::ProductionVec::new(control);
        metadata.reserve(fields.len())?;
        for field in &fields {
            crate::catalog::work::ReferenceWork {
                control: &control,
                work,
            }
            .checkpoint()
            .await?;
            value.include_independent(field);
            metadata.push_copy(crate::schema::RecordFieldMetadata {
                collation_oid: u32::try_from(field.derivation.oid())
                    .expect("ROW field collation OID"),
                sql_unknown: field.is_sql_unknown(),
            })?;
        }
        value.record_descriptor = Some(crate::schema::RecordDescriptor::from_parts_with_control(
            record_types.clone(),
            None,
            metadata.finish()?,
            &control,
        )?);
        value.record_fields = Some(record_types);
        value.row_constructor = Some(fields);
        Ok(value)
    }

    fn compound_expression(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        Ok(match expression {
            ScalarExpr::Between { expr, low, high } => {
                let mut value = self.expression(expr, input, subqueries)?;
                let mut low = self.expression(low, input, subqueries)?;
                let mut high = self.expression(high, input, subqueries)?;
                self.binary(BinaryOp::GreaterEqual, &mut value, &mut low)?;
                let first = value.derivation.combine(low.derivation).error_only();
                self.binary(BinaryOp::LessEqual, &mut value, &mut high)?;
                let mut result = ExpressionType::resolved(Some(ColumnType::Boolean));
                result.derivation =
                    first.combine(value.derivation.combine(high.derivation).error_only());
                result
            }
            ScalarExpr::Case {
                base,
                when,
                else_branch,
            } => self.case_expression(
                base.as_deref(),
                when,
                else_branch.as_deref(),
                input,
                subqueries,
            )?,
            ScalarExpr::Exists {
                subquery: index, ..
            } => {
                self.scalar_query_schema(*index, input, subqueries)?;
                ExpressionType::resolved(Some(ColumnType::Boolean))
            }
            ScalarExpr::WindowCall { name, .. } => {
                if let Some(levels) = self.schema_expression.aggregate_levels() {
                    levels.enter_call(false, &self.scope.control())?;
                }
                let result = self.window_call_expression(expression, input, subqueries);
                if let Some(levels) = self.schema_expression.aggregate_levels() {
                    levels.leave_call();
                }
                result.map_err(|error| self.call_diagnostic(name, error))?
            }
            _ => ExpressionType::resolved_owned(self.known_type(expression, input, subqueries)?),
        })
    }

    fn window_call_expression(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        let ScalarExpr::WindowCall {
            name,
            args,
            spec,
            filter,
            modifiers,
        } = expression
        else {
            unreachable!("window expression")
        };
        let calls = self.set_calls();
        let mut arguments =
            self.observe_function_arguments(name, None, args, &[], input, subqueries)?;
        let selected = self.select_function_arguments(name, None, args, &arguments)?;
        self.coerce_function_arguments(name, None, args, &mut arguments, &selected)?;
        let additional =
            self.function_modifier_collations(&[], filter.as_deref(), input, subqueries)?;
        self.reject_set_inputs(calls, || {
            crate::semantics::sets::placement::conditional_set_error(
                "window function calls cannot contain set-returning function calls",
            )
        })?;
        self.place_window(name, (args, filter.is_some(), *modifiers), input)?;
        if self.schema_expression.schema_expression().is_some() {
            self.window_specification(spec, input, subqueries)?;
        }
        Ok(super::function_calls::collated_result(
            self.observed_call_type(expression, &arguments, &additional, input, subqueries)?,
            &arguments.values,
            None,
            additional.diagnostics,
        ))
    }

    fn function_expression(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        let ScalarExpr::Func {
            order_syntax,
            name,
            binding,
            args,
            order_by,
            ..
        } = expression
        else {
            unreachable!("function expression");
        };
        let binding = binding.as_ref();
        let calls = self.set_calls();
        let within_group = super::super::ordered_calls::uses_ordered_arguments(
            *order_syntax,
            name,
            binding,
            order_by.len(),
        );
        let ordered: &[crate::ScalarOrder] = if within_group { order_by } else { &[] };
        if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.enter_call(within_group, &self.scope.control())?;
        }
        let result = self
            .observe_function_arguments(name, binding, args, ordered, input, subqueries)
            .and_then(|arguments| {
                self.finish_function_expression(
                    expression,
                    input,
                    subqueries,
                    calls,
                    within_group,
                    arguments,
                )
            });
        if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.leave_call();
        }
        result.map_err(|error| self.call_diagnostic(name, error))
    }

    // Observe child calls before entering the frame that owns overload selection and result construction. Parent selection scratch must not remain on every recursive argument frame.
    fn finish_function_expression(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        calls: usize,
        within_group: bool,
        mut arguments: ObservedFunctionArguments,
    ) -> Result<ExpressionType, SQLError> {
        let ScalarExpr::Func {
            name,
            binding,
            args,
            distinct,
            order_by,
            filter,
            ..
        } = expression
        else {
            unreachable!("function expression");
        };
        let binding = binding.as_ref();
        let additional = self.function_modifier_collations(
            if within_group { &[] } else { order_by },
            filter.as_deref(),
            input,
            subqueries,
        )?;
        if let Some(mut field) = self.declared_field_selection(binding, args, &arguments, input)? {
            self.place_function(expression, binding, input)?;
            field.derivation = field.derivation.combine(additional.diagnostics);
            return Ok(field);
        }
        let selected = if within_group || super::super::ordered_calls::is_ordered_set(name, binding)
        {
            let ordered: &[crate::ScalarOrder] = if within_group { order_by } else { &[] };
            self.select_ordered_function_arguments(name, binding, args, ordered, &arguments)?
        } else {
            let selected = self.select_function_arguments(name, binding, args, &arguments);
            if let Some(target) = self.type_call_target(expression, &arguments, &selected)? {
                let argument = arguments.values.into_iter().next().expect("one type input");
                self.parameters
                    .retain_type_call(expression, target.clone())?;
                return self.finish_cast(&args[0], argument, &target, None);
            }
            selected?
        };
        selected.validate_call_modifiers(expression, within_group, &arguments)?;
        // Pure name/signature validation must finish before implicit input
        // conversion: a rejected scalar call cannot run a domain CHECK.
        if within_group && selected.overload.is_none() {
            self.known_type(expression, input, subqueries)?;
        }
        if let Some(selected) = selected
            .overload
            .as_ref()
            .filter(|selected| !selected.binding.builtin)
        {
            self.check_selected_scalar_modifiers(
                name,
                &selected.binding,
                *distinct,
                order_by,
                filter.is_some(),
            )?;
        }
        let result =
            self.coerce_function_arguments(name, binding, args, &mut arguments, &selected)?;
        let input_collation =
            arguments.input_collation(args.len(), selected.kind(), within_group)?;
        let selected =
            self.keep_call_selection(expression, &arguments, input_collation, selected)?;
        // Keep the result selected from the observed occurrences: a later sibling can determine a parameter's type after an earlier COLLATE operand was admitted as unknown, so retyping that syntax loses its state.
        let (ty, dispatched) = match (result, &selected) {
            (FunctionResult::Bound(ty, binding), _) => (Some(ty), Some(binding)),
            (FunctionResult::Selected(ty), _) => (ty, None),
            (_, Some(selected)) => (
                Some(super::ownership::AnalysisType::from_produced(
                    selected
                        .return_type
                        .clone_with_control(&self.scope.control())?,
                    &self.scope.control(),
                )?),
                None,
            ),
            (FunctionResult::Unselected, None) => (
                self.observed_call_type(expression, &arguments, &additional, input, subqueries)?,
                None,
            ),
        };
        let retained_binding = selected
            .as_ref()
            .map(|selected| &selected.binding)
            .or(dispatched.as_deref());
        if let Some(retained) = retained_binding {
            self.parameters.retain_call(expression, retained)?;
        }
        let selected_binding = retained_binding.or(binding);
        self.place_function(expression, selected_binding, input)?;
        self.check_set_inputs(name, selected_binding, calls)?;
        self.place_set_call(name, selected_binding, calls)?;
        let mut result = arguments.into_collated_result(
            ty,
            binding,
            additional.diagnostics,
            *distinct,
            within_group.then_some(args.len()),
        );
        result.bind_builtin_record_output(name, selected_binding, &self.scope.control())?;
        Ok(result)
    }

    fn check_selected_scalar_modifiers(
        &self,
        name: &str,
        binding: &FunctionBinding,
        distinct: bool,
        order_by: &[crate::ScalarOrder],
        filtered: bool,
    ) -> Result<(), SQLError> {
        if !self
            .routines
            .is_scalar_function_binding_with_control(binding, &self.scope.control())?
        {
            return Ok(());
        }
        let modifier = if distinct {
            Some("DISTINCT")
        } else if !order_by.is_empty() {
            Some("ORDER BY")
        } else if filtered {
            Some("FILTER")
        } else {
            None
        };
        modifier.map_or(Ok(()), |modifier| {
            Err(error(
                "42809",
                format!("{modifier} specified, but {name} is not an aggregate function"),
            ))
        })
    }

    pub(super) fn call(
        &mut self,
        name: &crate::ast::CallName,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<Option<uqa_core::memory::Produced<FunctionBinding>>, SQLError> {
        let mut arguments =
            self.observe_function_arguments(name, binding, args, &[], input, subqueries)?;
        let types = arguments.types()?;
        if let Some(model) = crate::catalog::extensions::ModelSignature::resolve(
            self.routines,
            name,
            binding,
            args,
            &self.scope.control(),
        )? {
            for (input, ty) in arguments.values.iter_mut().zip(model.parameters.iter()) {
                self.parameters.coerce_unknown(input, ty)?;
            }
            return model.bind(name, &types, &self.scope.control()).map(Some);
        }
        if binding.is_none()
            && crate::type_resolution::function_arguments_have_runtime_types_with_control(
                args,
                &types,
                &self.scope.control(),
            )?
        {
            return Ok(None);
        }
        let selected = crate::semantics::resolve_table_function_binding_for_types_with_control(
            self.routines,
            name,
            binding,
            crate::type_resolution::RoutineCallDescriptor {
                argument_names: &arguments.names,
                argument_types: &types,
                explicit_variadic: arguments.variadic,
            },
            &self.scope.control(),
        )
        .map_err(|error| error.at_position(name.position()))?;
        let chosen = selected.as_deref().or(binding);
        let signature = self
            .select_function_arguments(name, chosen, args, &arguments)
            .map_err(|error| error.at_position(name.position()))?;
        self.coerce_function_arguments(name, chosen, args, &mut arguments, &signature)?;
        let collation = arguments.input_collation(args.len(), None, false)?;
        selected
            .map(|selected| {
                let (mut selected, memory) = selected.into_parts();
                selected.input_collation = collation;
                arguments.observe_argument(&mut selected, signature.observation);
                self.scope
                    .control()
                    .finish(selected, memory)
                    .map_err(Into::into)
            })
            .transpose()
    }
}
