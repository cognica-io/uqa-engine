//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation binding borrows retained declarations and publishes the selected namespace under the invoking control.

use super::{alias_table_schema, SchemaScope};
use crate::binding::{non_returning_cte_error, projection::rename_schema_with_control};
use crate::semantics::sets::placement_scope::SetPlacementScope;
use crate::{
    catalog::analysis::ViewDefinitionRef, plan::SourcePlan, routines::RoutineResolution, RowSchema,
    SQLError, SQLParam,
};

type CTERead<'a> =
    dyn FnMut(&str, &str, &uqa_core::memory::ProductionControl<'_>) -> Result<(), SQLError> + 'a;

impl SchemaScope {
    /// Retain the selected range identity for diagnostics. Original names do
    /// not participate in successful lookup through a table or CTE alias.
    pub(in crate::binding) fn describe_source_output(
        &self,
        source: &SourcePlan,
        schema: RowSchema,
        scope: super::SourceScope<'_>,
    ) -> Result<RowSchema, SQLError> {
        use crate::schema::{RangeOrigin, ScalarTypeSchema};
        let control = self.control();
        let SourcePlan::Table {
            name,
            alias: Some(alias),
            ..
        } = source
        else {
            if !scope.retain_names {
                return Ok(schema);
            }
            return crate::binding::SourceScope::describe_output_with_control(
                source, schema, &control,
            );
        };
        let original = crate::RelationIdentity::borrowed_reference(name)
            .filter(|reference| reference.schema.is_none())
            .map(|reference| control.format(format_args!("{}", reference.name)))
            .transpose()?;
        let is_cte =
            |local: &str| self.ctes.get(local).is_some() || self.deferred_ctes.contains_key(local);
        let origin = if let Some(local) = original.as_ref().filter(|local| is_cte(local)) {
            RangeOrigin {
                name: Some(local),
                schema: None,
                visible: true,
            }
        } else if let Some(crate::ColumnType::Composite(ty)) = schema.whole_row_type(alias) {
            let visible = if original.is_some() {
                true
            } else if is_cte(&ty.name)
                || self.resolution.lookup_mode()
                    == crate::catalog::resolution::RelationLookupMode::Bound
            {
                false
            } else {
                let local = crate::expr::quote_ident_with_control(&ty.name, &control)?;
                self.catalog
                    .relation_row_type_with_control(&self.resolution, &local, &control)?
                    .is_some_and(|selected| selected.oid == ty.oid)
            };
            RangeOrigin {
                name: Some(&ty.name),
                schema: Some(&ty.schema),
                visible,
            }
        } else {
            RangeOrigin {
                name: original.as_deref().map(String::as_str),
                schema: None,
                visible: original.is_some(),
            }
        };
        RowSchema::with_relation_diagnostic_namespace(&schema, alias, origin, &control)
    }

    pub(in crate::binding) fn bind_relation_source(
        &mut self,
        routines: &dyn RoutineResolution,
        source: &SourcePlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
        observe_cte: &mut CTERead<'_>,
    ) -> Result<RowSchema, SQLError> {
        #[cfg(test)]
        crate::binding::SOURCE_BINDINGS.with(|count| count.set(count.get() + 1));
        let mode = source.relation_lookup_mode(self.resolution.lookup_mode());
        let previous = self.resolution.set_lookup_mode(mode);
        let result =
            self.bind_selected_relation_source(routines, source, params, outer, observe_cte);
        self.resolution.set_lookup_mode(previous);
        result
    }

    #[expect(
        clippy::too_many_lines,
        reason = "preserves ordered CTE, sequence, view and relation selection in one scope"
    )]
    fn bind_selected_relation_source(
        &mut self,
        routines: &dyn RoutineResolution,
        source: &SourcePlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
        observe_cte: &mut CTERead<'_>,
    ) -> Result<RowSchema, SQLError> {
        let SourcePlan::Table {
            name,
            qualifier,
            alias,
            column_aliases,
            bound_columns,
            ..
        } = source
        else {
            unreachable!("relation source")
        };
        let qualifier = alias.as_deref().unwrap_or(qualifier);
        let relation = super::RelationSource {
            name,
            qualifier,
            aliased: alias.is_some(),
        };
        let resources = self.production.clone();
        let control = resources.control();
        let cte_name = crate::RelationIdentity::borrowed_reference(name)
            .filter(|reference| reference.schema.is_none())
            .map(|reference| control.format(format_args!("{}", reference.name)))
            .transpose()?;
        if let Some((name, schema)) = cte_name
            .as_ref()
            .and_then(|name| self.ctes.get(name).map(|schema| (name, schema)))
        {
            if self.non_returning_ctes.contains(name) {
                return Err(non_returning_cte_error(name));
            }
            observe_cte(name, qualifier, &control)?;
            return alias_table_schema(schema, qualifier, column_aliases, &control);
        }
        if let Some(plan) = cte_name
            .as_ref()
            .and_then(|name| self.deferred_ctes.get(name))
        {
            if !plan.body.returns_rows() {
                return Err(non_returning_cte_error(&plan.name));
            }
        }
        if let Some(name) = cte_name
            .as_ref()
            .filter(|name| self.deferred_ctes.contains_key(name))
        {
            let retained = self.deferred_ctes.extract(name);
            let plan = retained.get(name).expect("selected deferred CTE");
            let result = self
                .bind_cte_schemas(routines, std::slice::from_ref(plan.as_ref()), params, outer)
                .and_then(|previous| {
                    let schema = self.ctes.get(&plan.name).expect("CTE schema was bound");
                    let result = alias_table_schema(schema, qualifier, column_aliases, &control);
                    self.restore_cte_schemas(previous);
                    result
                });
            self.deferred_ctes.append(retained);
            let schema = result?;
            observe_cte(name, qualifier, &control)?;
            return Ok(schema);
        }
        if self
            .catalog
            .sequence_exists_with_control(&self.resolution, name, &control)?
        {
            self.record_relation_dependency(name)?;
            let schema = RowSchema::with_column_metadata_with_control(
                Some(qualifier),
                crate::schema::sequences::ROW_COLUMNS.map(|(name, ty)| (name, Some(ty), None)),
                &control,
            )?;
            return self.alias_relation_schema(&schema, relation, column_aliases);
        }
        let catalog = self.catalog.clone();
        let resolution = self.resolution.copy_with_control(&control)?;
        let mut view_schema = None;
        catalog.with_view_definition_with_control(&resolution, name, &control, &mut |view| {
            view_schema = Some(self.bind_view_source(
                routines,
                view,
                relation,
                column_aliases,
                params,
                outer,
            )?);
            Ok(())
        })?;
        if let Some(schema) = view_schema {
            return Ok(schema);
        }
        if let Some(table) = catalog.table_resolved_with_control(&resolution, name, &control)? {
            self.record_relation_dependency(name)?;
            let schema = RowSchema::with_column_metadata_with_control(
                Some(qualifier),
                table
                    .columns
                    .iter()
                    .map(|column| (column.name.as_str(), Some(&column.ty), column.collation_oid)),
                &control,
            )?;
            // The declaration already has the selected qualifier. Only a
            // stored projection or an alias list can change these columns.
            let schema = if bound_columns.is_none() && column_aliases.is_empty() {
                self.relation_row_schema(schema, relation)?
            } else {
                let selected = crate::semantics::bound_source_schema_with_control(
                    &schema,
                    bound_columns.as_deref(),
                    &control,
                )?;
                self.alias_relation_schema(&selected, relation, column_aliases)?
            };
            let schema = if table.columns.is_empty() && !table.columns_declared {
                RowSchema::with_open_columns_with_control(&schema, Some(qualifier), &control)?
            } else {
                schema
            };
            return crate::binding::analysis::with_table_pseudo_columns_with_control(
                schema, qualifier, &control,
            );
        }
        let mut foreign_schema = None;
        catalog.with_foreign_table_columns_with_control(
            &resolution,
            name,
            &control,
            &mut |columns| {
                self.record_relation_dependency(name)?;
                let schema = RowSchema::with_column_metadata_with_control(
                    Some(qualifier),
                    columns.iter().map(|column| {
                        (column.name.as_str(), Some(&column.ty), column.collation_oid)
                    }),
                    &control,
                )?;
                let schema = crate::semantics::bound_source_schema_with_control(
                    &schema,
                    bound_columns.as_deref(),
                    &control,
                )?;
                foreign_schema =
                    Some(self.alias_relation_schema(&schema, relation, column_aliases)?);
                Ok(())
            },
        )?;
        if let Some(schema) = foreign_schema {
            return Ok(schema);
        }
        if let Some(columns) =
            catalog.virtual_relation_schema_with_control(&resolution, name, &control)?
        {
            self.record_relation_dependency(name)?;
            let schema = RowSchema::with_column_metadata_with_control(
                Some(qualifier),
                columns
                    .iter()
                    .map(|(name, ty)| (name.as_str(), Some(ty), None)),
                &control,
            )?;
            return self.alias_relation_schema(&schema, relation, column_aliases);
        }
        if let Some(relation) =
            catalog.unopenable_relation_with_control(&resolution, name, &control)?
        {
            return Err(relation.error_with_control(&control));
        }
        Err(SQLError::UnknownTable(
            control.copy_text(name)?.into_parts().0,
        ))
    }

    fn bind_view_source(
        &mut self,
        routines: &dyn RoutineResolution,
        view: ViewDefinitionRef<'_>,
        relation: super::RelationSource<'_>,
        aliases: &[String],
        params: &[SQLParam],
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        let super::RelationSource {
            name, qualifier, ..
        } = relation;
        self.record_relation_dependency(name)?;
        let resources = self.production.clone();
        let control = resources.control();
        if view.materialized {
            let columns = view.output_columns.unwrap_or_default();
            if columns.len() != view.materialized_column_types.len() {
                return Err(SQLError::Internal(
                    control
                        .format(format_args!(
                            "materialized view `{name}` has {} columns but {} stored column types",
                            columns.len(),
                            view.materialized_column_types.len()
                        ))?
                        .into_parts()
                        .0,
                ));
            }
            let schema = crate::catalog::view::materialized_view_schema_with_control(
                columns,
                view.materialized_column_types,
                view.materialized_column_collations,
                &control,
            )?;
            let schema =
                RowSchema::with_relation_qualifier_with_control(&schema, qualifier, &control)?;
            return self.alias_relation_schema(&schema, relation, aliases);
        }
        let (mut key, memory) = control.copy_text(name)?.into_parts();
        key.make_ascii_lowercase();
        let key = control.finish(key, memory)?;
        if !self.visiting_views.insert_with_control(&key, &control)? {
            if let (super::super::RecursiveViewBinding::DeclaredColumns, Some(columns)) =
                (&self.recursive_view, view.output_columns)
            {
                let schema = RowSchema::with_column_metadata_with_control(
                    Some(qualifier),
                    columns.iter().map(|column| (column.as_str(), None, None)),
                    &control,
                )?;
                return self.alias_relation_schema(&schema, relation, aliases);
            }
            return Err(SQLError::Internal(
                control
                    .format(format_args!(
                        "view `{name}` has a recursive schema dependency"
                    ))?
                    .into_parts()
                    .0,
            ));
        }
        let result = (|| {
            self.record_stored_query_dependencies(view.query)?;
            // Stored definitions retain their original set-returning expression placement.
            let schema = {
                let _stored = SetPlacementScope::stored_definition();
                self.bind_query(routines, view.query, params, outer)?
            };
            let schema = rename_schema_with_control(
                &schema,
                view.output_columns.unwrap_or_default(),
                Some(qualifier),
                &control,
            )?;
            self.alias_relation_schema(&schema, relation, aliases)
        })();
        self.visiting_views.remove(&key);
        result
    }
}

#[cfg(test)]
mod tests;
