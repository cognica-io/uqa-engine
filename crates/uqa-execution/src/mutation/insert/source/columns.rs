//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Capture a complete source shape before publishing the retained INSERT consumer's binding.

use super::{InsertSelectConsumer, InsertSourceContext};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    assignment::targets::whole_column_with_control, ast::AssignmentTarget,
    catalog::errors::dml_storage_error_with_control, plan::InsertPlan, SQLError, ScalarExpr,
};

pub(super) enum InsertSelectColumns {
    Explicit,
    Implicit(Produced<Vec<AssignmentTarget<ScalarExpr>>>),
}

impl InsertSelectColumns {
    fn for_source(
        catalog: &dyn uqa_sql::semantics::mutation_rows::MutationRowCatalog,
        statement: &InsertPlan,
        source_columns: &[String],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        if !statement.columns.is_empty() {
            return Ok(Self::Explicit);
        }
        let mut names = ProductionVec::new(*control);
        catalog
            .visit_column_names_with_control(&statement.table, control, &mut |name| {
                names.push_produced(whole_column_with_control(name, control)?)?;
                Ok(())
            })
            .map_err(|error| dml_storage_error_with_control("INSERT SELECT", error, control))?;
        let names = names.finish()?;
        if !names.is_empty() {
            return Ok(Self::Implicit(names));
        }
        let mut names = ProductionVec::new(*control);
        names.reserve(source_columns.len())?;
        for name in source_columns {
            names.push_produced(whole_column_with_control(name, control)?)?;
        }
        Ok(Self::Implicit(names.finish()?))
    }

    pub(super) fn as_slice<'a>(
        &'a self,
        statement: &'a InsertPlan,
    ) -> &'a [AssignmentTarget<ScalarExpr>] {
        match self {
            Self::Explicit => &statement.columns,
            Self::Implicit(columns) => columns,
        }
    }
}

impl<S: Clone + 'static> InsertSelectConsumer<S> {
    pub fn begin(
        &self,
        services: InsertSourceContext<'_, S>,
        source_columns: &[String],
        schema: &crate::RowSchema,
    ) -> Result<(), SQLError> {
        let control = self.production.control();
        control.check()?;
        let mut state = self.state.borrow_mut();
        let result_width = source_columns.len();
        let implicit_columns = state.stmt.columns.is_empty();
        let selected = InsertSelectColumns::for_source(
            services.rows.referential.assignment.rows.relations,
            &state.stmt,
            source_columns,
            &control,
        )?;
        let columns = selected.as_slice(&state.stmt);
        uqa_sql::assignment::columns::validate_mutation_targets_with_control(
            services.rows.referential.assignment.columns,
            &state.stmt.table,
            columns.iter(),
            "INSERT SELECT",
            true,
            &control,
        )?;
        if result_width > columns.len() || (!implicit_columns && result_width != columns.len()) {
            return Err(SQLError::TypeMismatch(
                control
                    .format(format_args!(
                        "INSERT SELECT width {result_width} != column count {}",
                        columns.len()
                    ))?
                    .into_parts()
                    .0,
            ));
        }
        if let (Some(existing_columns), Some(existing_width)) =
            (state.columns.as_ref(), state.result_width)
        {
            if existing_columns.as_slice(&state.stmt) != columns || existing_width != result_width {
                return Err(SQLError::Internal(
                    control
                        .copy_text(
                            "INSERT SELECT row consumer was rebound to a different source shape",
                        )?
                        .into_parts()
                        .0,
                ));
            }
            return Ok(());
        }
        let discarded_identities =
            super::super::identity_targets::user_value_identity_columns_with_control(
                services.identities,
                &state.stmt,
                columns.iter().map(|column| column.column.as_str()),
                &control,
            )?;
        let statement_relation = crate::mutation::constraints::statement_relation_with_control(
            services.rows.referential.constraints,
            &state.stmt.table,
            &control,
        )?;
        let mut supplied_columns = ProductionVec::new(control);
        for name in columns
            .iter()
            .take(result_width)
            .map(|column| &column.column)
            .chain(state.conflict_update_columns.iter())
        {
            supplied_columns.push_produced(control.copy_text(name)?)?;
        }
        let supplied_columns = supplied_columns.finish()?;
        let tuple_input_columns = if state
            .snapshot_scope
            .tuple_header_projection
            .retains_header()
            && discarded_identities.is_empty()
        {
            use uqa_sql::catalog::node_tree::expressions::ExpressionRelations;
            let relation = services
                .rows
                .referential
                .assignment
                .rows
                .catalog
                .range_relation(&state.stmt.table)?;
            tuple_input_columns(&relation.descriptor, columns, schema, &control)?
        } else {
            None
        };
        state.discarded_identities = discarded_identities;
        state.statement_relation = statement_relation;
        state.supplied_columns = supplied_columns;
        state.columns = Some(selected);
        state.tuple_input_columns = tuple_input_columns;
        state.result_width = Some(result_width);
        Ok(())
    }
}

/// Forward a stored header only if every physical target attribute receives an uncoerced source position.
fn tuple_input_columns(
    target: &uqa_sql::expr::composites::CompositeTypeDescriptor,
    assignments: &[AssignmentTarget<ScalarExpr>],
    source: &crate::RowSchema,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Vec<usize>>>, SQLError> {
    if !target.dropped.is_empty()
        || source.len() != target.attributes.len()
        || assignments.len() != source.len()
    {
        return Ok(None);
    }
    let mut by_name = ProductionVec::new(*control);
    by_name.reserve(assignments.len())?;
    for (index, assignment) in assignments.iter().enumerate() {
        if !assignment.indirection.is_empty() {
            return Ok(None);
        }
        by_name.push_copy((assignment.column.as_str(), index))?;
    }
    by_name.as_mut_slice().sort_unstable_by_key(|entry| entry.0);
    let mut positions = ProductionVec::new(*control);
    positions.reserve(assignments.len())?;
    for attribute in &target.attributes {
        let Ok(index) = by_name.binary_search_by_key(&attribute.name.as_str(), |entry| entry.0)
        else {
            return Ok(None);
        };
        let position = by_name[index].1;
        if source.column_type(position) != Some(&attribute.ty) {
            return Ok(None);
        }
        positions.push_copy(position)?;
    }
    Ok(Some(positions.finish()?))
}
