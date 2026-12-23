//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Command input analysis, mutation parameter coercion and RETURNING descriptions at preparation time.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::{error, ExpressionType, Preparation, QueryPlan, RowSchema, SQLError, ScalarExpr};
use crate::assignment::targets;
use crate::ast::AssignmentTarget;
use crate::plan::{
    AssignmentPlan, CommandPlan, ConflictActionPlan, ConflictPlan, InsertPlan, MergeWhenPlan,
};
use crate::semantics::sets::placement::SetPlacement;
use std::borrow::Cow;

mod references;

impl<'a> Preparation<'a, (), ()> {
    fn for_command_schema(
        scope: &'a mut super::SchemaScope,
        routines: &'a dyn super::RoutineResolution,
        params: &'a [crate::SQLParam],
    ) -> Result<Self, SQLError> {
        Ok(Self {
            parameters: super::ParameterTypes::fixed_with_control(params, &scope.control())?,
            scope,
            routines,
            schema_expression: (),
            bound_condition_queries: None,
        })
    }
}

impl super::SchemaScope {
    pub(in crate::binding) fn analyze_command_schema(
        &mut self,
        routines: &dyn super::RoutineResolution,
        command: &CommandPlan,
        params: &[crate::SQLParam],
    ) -> Result<Option<RowSchema>, SQLError> {
        Preparation::for_command_schema(self, routines, params)?.command(command)
    }
}

/// Analyze action clauses against the target and source row schemas supplied by execution.
pub(crate) fn analyze_merge_action_scopes(
    routines: &dyn super::RoutineResolution,
    merge: &crate::plan::MergePlan,
    target: &RowSchema,
    source: &RowSchema,
    params: &[crate::SQLParam],
    binding: &super::BindingContext<'_>,
) -> Result<(), SQLError> {
    let mut scope = super::SchemaScope::for_analysis(binding)?;
    let matched = RowSchema::join_with_control(
        target,
        source,
        std::iter::empty::<String>(),
        &scope.control(),
    )?;
    let mut analysis = Preparation::for_command_schema(&mut scope, routines, params)?;
    analysis.placed_condition(
        SetPlacement::JoinCondition,
        &merge.join_condition,
        &matched,
        &merge.subqueries,
        "JOIN/ON",
    )?;
    crate::semantics::merge::validate_full_join_condition(merge, target, source)?;
    let (target_only, source_only) =
        merge.unmatched_scopes(target, source, None, &analysis.scope.control())?;
    analysis.merge_actions(merge, target, &matched, &target_only, &source_only)
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn executable_result(
        &mut self,
        plan: crate::plan::PlanRef<'_>,
    ) -> Result<(crate::binding::statements::AnalyzedResult, bool), SQLError> {
        use crate::{binding::statements::AnalyzedResult, plan::PlanRef};
        match plan {
            PlanRef::Query(query) => Ok((AnalyzedResult::Schema(self.query(query, None)?), false)),
            PlanRef::Command(command) if command.mutation_target().is_some() => Ok((
                self.command(command)?
                    .map_or(AnalyzedResult::Command, AnalyzedResult::Schema),
                true,
            )),
            PlanRef::Command(
                command @ (CommandPlan::Call { .. }
                | CommandPlan::CreateView { .. }
                | CommandPlan::CreateTableAs { .. }
                | CommandPlan::CreateMaterializedView { .. }
                | CommandPlan::DeclareCursor { .. }),
            ) => {
                self.command(command)?;
                Ok((AnalyzedResult::Command, false))
            }
            PlanRef::Command(_) => Ok((AnalyzedResult::Command, false)),
        }
    }

    pub(super) fn command(&mut self, command: &CommandPlan) -> Result<Option<RowSchema>, SQLError> {
        let lookup = self.scope.resolution.lookup_mode();
        self.scope.set_command_lookup_mode(command);
        let result = (|| {
            let parameters = self.scope.routine_parameters.clone();
            let outer = parameters
                .as_ref()
                .map(crate::binding::RoutineParameterScope::schema);
            let previous = self.ctes(command.ctes(), outer)?;
            let result = self.in_query_level(|analysis| analysis.command_inner(command, outer));
            self.scope.restore_cte_schemas(previous);
            let result = result?;
            self.parameters
                .collations
                .validate_command(command, self.routines)?;
            Ok(result)
        })();
        self.scope.resolution.set_lookup_mode(lookup);
        result
    }

    fn command_inner(
        &mut self,
        command: &CommandPlan,
        outer: Option<&RowSchema>,
    ) -> Result<Option<RowSchema>, SQLError> {
        match command {
            CommandPlan::Call { args, .. } => {
                crate::routines::call::validate_call_arguments(args)?;
                let (decoded, _) = crate::ir::analyze_expression_call_arguments_with_control(
                    args,
                    &self.scope.control(),
                )?;
                let input = RowSchema::empty_with_control(&self.scope.control())?;
                self.in_placement(SetPlacement::CallArgument, |analysis| {
                    for argument in decoded.iter() {
                        analysis.expression(argument.value, outer.unwrap_or(&input), &[])?;
                    }
                    Ok(())
                })?;
            }
            CommandPlan::Explain { body, .. } => {
                self.plan(body)?;
            }
            CommandPlan::CreateView { query, .. }
            | CommandPlan::CreateTableAs { query, .. }
            | CommandPlan::CreateMaterializedView { query, .. }
            | CommandPlan::DeclareCursor { query, .. } => {
                self.query(query, None)?;
            }
            _ if command.mutation_target().is_some() => return self.mutation(command, outer),
            _ => {
                for query in command.query_inputs() {
                    self.query(query, outer)?;
                }
            }
        }
        Ok(None)
    }

    fn mutation(
        &mut self,
        command: &CommandPlan,
        outer: Option<&RowSchema>,
    ) -> Result<Option<RowSchema>, SQLError> {
        let target =
            self.scope
                .bind_command_target(self.routines, command, &self.parameters.values()?)?;
        let preceding = crate::binding::SourceScope::command_target(command, &target);
        let source = command
            .source_input()
            .map(|source| {
                self.source_in_scope(
                    source,
                    command.scalar_subqueries(),
                    crate::binding::SourceScope {
                        outer,
                        preceding: preceding.as_ref(),
                        inherited_lateral: false,
                        retain_names: true,
                    },
                )
            })
            .transpose()?;
        let (returning, input) =
            self.command_clause_schemas(command, &target, source.as_ref(), outer)?;
        let subqueries = command.scalar_subqueries();
        if matches!(
            self.scope.scalar_binding,
            crate::binding::ScalarBindingMode::RoutineParameters
        ) {
            self.observe_mutation_parameter_references(
                command,
                &target,
                source.as_ref(),
                &input,
                outer,
            )?;
            return self.command_result(command, &target, &returning, source.as_ref());
        }
        match command {
            CommandPlan::Insert(insert) => {
                self.insert(insert, &target, &input, outer, subqueries)?;
            }
            CommandPlan::Update(update) => {
                if let Some(predicate) = &update.predicate {
                    self.placed_condition(
                        SetPlacement::Where,
                        predicate,
                        &input,
                        subqueries,
                        "WHERE",
                    )?;
                }
                let result = self.command_result(command, &target, &returning, source.as_ref())?;
                self.in_placement(SetPlacement::Update, |analysis| {
                    analysis.assignments(
                        &update.table,
                        &update.assignments,
                        &target,
                        &input,
                        subqueries,
                    )
                })?;
                return Ok(result);
            }
            CommandPlan::Delete(delete) => {
                if let Some(predicate) = &delete.predicate {
                    self.placed_condition(
                        SetPlacement::Where,
                        predicate,
                        &input,
                        subqueries,
                        "WHERE",
                    )?;
                }
            }
            CommandPlan::Merge(merge) => {
                self.placed_condition(
                    SetPlacement::JoinCondition,
                    &merge.join_condition,
                    &input,
                    subqueries,
                    "JOIN/ON",
                )?;
                let result = self.command_result(command, &target, &returning, source.as_ref())?;
                self.merge(
                    merge,
                    &target,
                    &input,
                    source.as_ref().expect("MERGE source"),
                )?;
                return Ok(result);
            }
            _ => {}
        }
        self.command_result(command, &target, &returning, source.as_ref())
    }

    fn command_clause_schemas(
        &self,
        command: &CommandPlan,
        target: &RowSchema,
        source: Option<&RowSchema>,
        outer: Option<&RowSchema>,
    ) -> Result<(RowSchema, RowSchema), SQLError> {
        let returning = crate::semantics::returning_expression_schema_with_control(
            target,
            command.target_qualifier().unwrap_or_default(),
            command.returning_aliases().ok_or_else(|| {
                SQLError::Internal("command CTE has no RETURNING namespace".into())
            })?,
            source,
            &self.scope.control(),
        )?;
        let returning = if target.columns_are_open(None) {
            RowSchema::with_open_columns_with_control(
                &returning,
                command.target_qualifier(),
                &self.scope.control(),
            )?
        } else {
            returning
        };
        let returning = super::super::overlay_outer_schema_with_control(
            &returning,
            outer,
            &self.scope.control(),
        )?;
        let input = crate::semantics::mutation_clause_schema_with_control(
            target,
            command.target_qualifier().unwrap_or_default(),
            source,
            &self.scope.control(),
        )?;
        let input = if target.columns_are_open(None) {
            RowSchema::with_open_columns_with_control(
                &input,
                command.target_qualifier(),
                &self.scope.control(),
            )?
        } else {
            input
        };
        let input =
            super::super::overlay_outer_schema_with_control(&input, outer, &self.scope.control())?;
        Ok((returning, input))
    }

    /// Analyze an INSERT's VALUES rows or source query and its ON CONFLICT clause.
    fn insert(
        &mut self,
        insert: &InsertPlan,
        target: &RowSchema,
        input: &RowSchema,
        outer: Option<&RowSchema>,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        targets::validate_repeated_targets(&insert.columns, true)?;
        validate_target_columns(&insert.table, insert.columns.iter(), target)?;
        let values_input = insert.value_scope(target, outer, &self.scope.control())?;
        // A single VALUES row is processed like a target list, so its set-returning calls expand rows; a multiple-row list admits none.
        let placement = if insert.rows.len() > 1 {
            SetPlacement::Values
        } else {
            SetPlacement::Expanding
        };
        for row in &insert.rows {
            self.insert_row(
                row,
                placement,
                &insert.columns,
                target,
                &values_input,
                subqueries,
            )?;
        }
        if let Some(source) = &insert.source {
            let mut output = self.query_output(source, Some(&values_input), true)?;
            if let Some(values) = &insert.rule_values_input {
                let width = values.value_width(output.types.len())?;
                output.types.truncate(width);
            }
            self.insert_values(
                &mut output.types,
                &insert.columns,
                target,
                input,
                subqueries,
            )?;
        }
        if let Some(conflict) = &insert.on_conflict {
            self.conflict(&insert.table, conflict, target, input, subqueries)?;
        }
        Ok(())
    }

    /// Analyze an ON CONFLICT clause: its inference expressions and predicate as index expressions and predicates, then a DO UPDATE action as an UPDATE.
    fn conflict(
        &mut self,
        table: &str,
        conflict: &ConflictPlan,
        target: &RowSchema,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        self.in_placement(SetPlacement::IndexExpression, |analysis| {
            for (position, expression) in conflict.expressions.iter().enumerate() {
                analysis.expression(expression, input, subqueries)?;
                if let Some(name) = conflict.constraint.collation(position) {
                    crate::catalog::collations::expression::select_with_control(
                        name,
                        None,
                        None,
                        Some(analysis.routines),
                        &analysis.scope.control(),
                    )?;
                }
            }
            Ok(())
        })?;
        if let Some(predicate) = &conflict.predicate {
            self.in_placement(SetPlacement::IndexPredicate, |analysis| {
                analysis.expression(predicate, input, subqueries)
            })?;
        }
        if let ConflictActionPlan::Update {
            assignments,
            predicate,
        } = &conflict.action
        {
            let conflict_input = self.conflict_update_scope(target, input)?;
            self.in_placement(SetPlacement::Update, |analysis| {
                analysis.assignments(table, assignments, target, &conflict_input, subqueries)
            })?;
            if let Some(predicate) = predicate {
                self.placed_condition(
                    SetPlacement::Where,
                    predicate,
                    &conflict_input,
                    subqueries,
                    "WHERE",
                )?;
            }
        }
        Ok(())
    }

    fn conflict_update_scope(
        &self,
        target: &RowSchema,
        input: &RowSchema,
    ) -> Result<RowSchema, SQLError> {
        let control = self.scope.control();
        let excluded =
            RowSchema::with_relation_qualifier_with_control(target, "excluded", &control)?;
        RowSchema::join_with_control(input, &excluded, std::iter::empty::<String>(), &control)
    }

    /// Analyze a condition `construct` requires to be boolean as the expression kind `placement`.
    fn placed_condition(
        &mut self,
        placement: SetPlacement,
        condition: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        construct: &str,
    ) -> Result<(), SQLError> {
        self.in_placement(placement, |analysis| {
            analysis.require_boolean(condition, input, subqueries, construct)
        })
    }

    fn command_result(
        &mut self,
        command: &CommandPlan,
        target: &RowSchema,
        input: &RowSchema,
        source: Option<&RowSchema>,
    ) -> Result<Option<RowSchema>, SQLError> {
        let returning = command.returning().unwrap_or_default();
        if returning.is_empty() {
            return Ok(None);
        }
        let returning =
            crate::semantics::returning::command_returning_projections(command, target)?;
        let star =
            crate::semantics::returning::command_returning_star_schema(command, target, source)?;
        let control = self.scope.control();
        let aliases = command.returning_aliases().expect("returning mutation");
        let images = super::super::ReturningImages {
            target: control.copy_text(command.target_qualifier().expect("returning target"))?,
            old: control.copy_text(&aliases.old)?,
            new: control.copy_text(&aliases.new)?,
        };
        let previous_images = self.scope.returning_images.replace(images);
        let previous = self.scope.merge_returning;
        self.scope.merge_returning |= matches!(command, CommandPlan::Merge(_));
        let result = self.in_placement(SetPlacement::Returning, |analysis| {
            analysis.projections(
                returning.iter().map(AsRef::as_ref),
                &star,
                input,
                command.scalar_subqueries(),
            )
        });
        self.scope.merge_returning = previous;
        self.scope.returning_images = previous_images;
        let mut output = result?;
        crate::semantics::returning::validate_returning_width(
            command.returning().unwrap_or_default(),
            output.columns.len(),
        )?;
        self.resolve_targets(&mut output)?;
        Ok(Some(output.schema(&self.scope.control())?))
    }

    fn merge(
        &mut self,
        merge: &crate::plan::MergePlan,
        target: &RowSchema,
        input: &RowSchema,
        source: &RowSchema,
    ) -> Result<(), SQLError> {
        if let Some(predicate) = &merge.target_predicate {
            self.placed_condition(
                SetPlacement::Where,
                predicate,
                input,
                &merge.subqueries,
                "WHERE",
            )?;
        }
        let parameters = self.scope.routine_parameters.clone();
        let outer = parameters
            .as_ref()
            .map(crate::binding::RoutineParameterScope::schema);
        let (target_only, source_only) =
            merge.unmatched_scopes(target, source, outer, &self.scope.control())?;
        self.merge_actions(merge, target, input, &target_only, &source_only)
    }

    fn merge_actions(
        &mut self,
        merge: &crate::plan::MergePlan,
        target: &RowSchema,
        matched: &RowSchema,
        target_input: &RowSchema,
        source_input: &RowSchema,
    ) -> Result<(), SQLError> {
        let subqueries = &merge.subqueries;
        for clause in &merge.when_clauses {
            let input = clause.input_scope(matched, target_input, source_input);
            let condition = match clause {
                MergeWhenPlan::UpdateMatched { condition, .. }
                | MergeWhenPlan::UpdateNotMatchedBySource { condition, .. }
                | MergeWhenPlan::DeleteMatched { condition }
                | MergeWhenPlan::DeleteNotMatchedBySource { condition }
                | MergeWhenPlan::InsertNotMatched { condition, .. }
                | MergeWhenPlan::NothingMatched { condition }
                | MergeWhenPlan::NothingNotMatched { condition }
                | MergeWhenPlan::NothingNotMatchedBySource { condition } => condition,
            };
            if let Some(condition) = condition {
                self.placed_condition(
                    SetPlacement::MergeWhen,
                    condition,
                    input,
                    subqueries,
                    "WHEN",
                )?;
            }
            match clause {
                MergeWhenPlan::UpdateMatched { assignments, .. }
                | MergeWhenPlan::UpdateNotMatchedBySource { assignments, .. } => {
                    self.in_placement(SetPlacement::Update, |analysis| {
                        analysis.assignments(&merge.target, assignments, target, input, subqueries)
                    })?;
                }
                MergeWhenPlan::InsertNotMatched {
                    columns, values, ..
                } => {
                    validate_target_columns(&merge.target, columns.iter(), target)?;
                    self.insert_row(
                        values,
                        SetPlacement::Expanding,
                        columns,
                        target,
                        input,
                        subqueries,
                    )?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn assignments(
        &mut self,
        table: &str,
        assignments: &[AssignmentPlan],
        target: &RowSchema,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        let mut values = Vec::with_capacity(assignments.len());
        for assignment in assignments {
            values.push(match &assignment.target {
                crate::ast::AssignmentTargets::Single(_) => {
                    vec![self.expression(&assignment.value, input, subqueries)?]
                }
                crate::ast::AssignmentTargets::Multiple(targets) => {
                    let ScalarExpr::ScalarSubquery(index) = &assignment.value else {
                        return Err(error(
                            "XX000",
                            "multiple-column assignment lost its query source".into(),
                        ));
                    };
                    let query = subqueries.get(*index).ok_or_else(|| {
                        error(
                            "XX000",
                            "assignment subquery slot is outside its plan".into(),
                        )
                    })?;
                    let output = self.query(query, Some(input))?;
                    if targets.source_width != output.columns().len() {
                        return Err(error(
                            "42601",
                            "number of columns does not match number of values".into(),
                        ));
                    }
                    targets
                        .source_positions
                        .iter()
                        .copied()
                        .map(|position| {
                            ExpressionType::resolved(output.column_type(position).cloned())
                        })
                        .collect()
                }
            });
        }
        validate_target_columns(
            table,
            assignments
                .iter()
                .flat_map(|assignment| assignment.target.targets()),
            target,
        )?;
        targets::validate_repeated_targets(
            assignments
                .iter()
                .flat_map(|assignment| assignment.target.targets()),
            false,
        )?;
        for (assignment, values) in assignments.iter().zip(&mut values) {
            for (column, value) in assignment.target.targets().iter().zip(values) {
                if matches!(assignment.value, ScalarExpr::Default) {
                    targets::validate_assignment_default(column)?;
                }
                self.assignment(value, column, target, input, subqueries)?;
            }
        }
        Ok(())
    }

    /// Analyze one VALUES row as `placement`, then its target columns, whose subscripts may expand rows as INSERT targets do.
    fn insert_row(
        &mut self,
        row: &[ScalarExpr],
        placement: SetPlacement,
        columns: &[crate::ast::AssignmentTarget<ScalarExpr>],
        target: &RowSchema,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        let mut values = self.in_placement(placement, |analysis| {
            let control = analysis.scope.control().capture();
            let control = control.control();
            let mut values = super::ownership::AnalysisVec::new(&control);
            let mut defaults = super::ownership::AnalysisVec::new(&control);
            for expression in row {
                if let Some(fields) = crate::catalog::work::inline(analysis.expand_list_item(
                    expression,
                    input,
                    subqueries,
                    &mut (),
                ))? {
                    for (_, field, _) in fields {
                        values.push(field, &control)?;
                    }
                } else {
                    if matches!(expression, ScalarExpr::Default) {
                        defaults.push(values.len(), &control)?;
                    }
                    values.push(
                        analysis.expression(expression, input, subqueries)?,
                        &control,
                    )?;
                }
            }
            for position in defaults {
                if let Some(column) = columns.get(position) {
                    targets::validate_assignment_default(column)?;
                }
            }
            Ok(values)
        })?;
        self.insert_values(&mut values, columns, target, input, subqueries)
    }

    fn insert_values(
        &mut self,
        values: &mut [ExpressionType],
        columns: &[crate::ast::AssignmentTarget<ScalarExpr>],
        target: &RowSchema,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        targets::validate_repeated_targets(columns, true)?;
        let names: Cow<'_, [AssignmentTarget<ScalarExpr>]> = if columns.is_empty() {
            Cow::Owned(
                target
                    .columns()
                    .iter()
                    .cloned()
                    .map(AssignmentTarget::from)
                    .collect::<Vec<_>>(),
            )
        } else {
            Cow::Borrowed(columns)
        };
        if values.len() > names.len() {
            return Err(error(
                "42601",
                "INSERT has more expressions than target columns".into(),
            ));
        }
        if !columns.is_empty() && values.len() < columns.len() {
            return Err(error(
                "42601",
                "INSERT has more target columns than expressions".into(),
            ));
        }
        for (value, column) in values.iter_mut().zip(names.iter()) {
            self.assignment(value, column, target, input, subqueries)?;
        }
        Ok(())
    }

    fn assignment(
        &mut self,
        value: &mut ExpressionType,
        assignment: &AssignmentTarget<ScalarExpr>,
        target: &RowSchema,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        let column = &assignment.column;
        if target.columns_are_open(None) && target.unqualified_position(column).is_none() {
            return targets::validate_assignment_type(assignment, None);
        }
        let index = target
            .columns()
            .iter()
            .position(|name| name == column)
            .ok_or_else(|| error("42703", format!("column \"{column}\" does not exist")))?;
        let Some(declared) = target.column_type(index) else {
            return targets::validate_assignment_type(assignment, None);
        };
        let required = if targets::has_field_step(assignment) {
            targets::field_assignment_types(
                assignment,
                declared,
                crate::type_resolution::FunctionTypeResolver::composite_types(self.routines),
            )?
            .pop()
            .ok_or_else(|| SQLError::Internal("field assignment has no value type".into()))?
        } else {
            targets::assignment_value_type(assignment, declared)?
        };
        for bound in assignment.expressions() {
            let mut ty = self.expression(bound, input, subqueries)?;
            self.parameters
                .coerce_unknown(&mut ty, &crate::ColumnType::Integer)?;
            if ty.ty.as_deref().is_some_and(|ty| {
                !crate::assignment_type_compatible(ty, &crate::ColumnType::Integer)
            }) {
                return Err(error(
                    "42804",
                    "array subscript must have type integer".into(),
                ));
            }
            if let ScalarExpr::Literal(value @ uqa_core::Value::Str(_)) = bound {
                crate::expr::cast_value(value, "integer")?;
            }
        }
        self.parameters.coerce_unknown(value, &required)?;
        targets::validate_assignment_source(
            assignment,
            &required,
            value.ty.as_deref(),
            self.routines.enum_labels(),
        )?;
        targets::validate_assignment_result(assignment, declared)
    }
}

fn validate_target_columns<'a>(
    table: &str,
    columns: impl Iterator<Item = &'a AssignmentTarget<ScalarExpr>>,
    target: &RowSchema,
) -> Result<(), SQLError> {
    if target.columns_are_open(None) {
        return Ok(());
    }
    for assignment in columns {
        let column = &assignment.column;
        if !target.columns().contains(column) {
            let identity =
                crate::RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
            return Err(error(
                "42703",
                format!(
                    "column \"{column}\" of relation \"{}\" does not exist",
                    identity.name
                ),
            ));
        }
    }
    Ok(())
}
