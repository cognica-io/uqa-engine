//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::EventAnalysisContext;
use crate::catalog::resolution::RelationKind;
use crate::{
    ast::{ColumnType, CreateRule, Expr, RuleEvent, Statement},
    catalog::{
        events::{
            validation::{
                rule_action_has_returning, validate_rule_action_reference_scopes,
                validate_rule_returning_shape, RuleConditionNameResolver, RuleRowTypeResolver,
            },
            RuleConditionBinding, RuleDependencies,
        },
        resolution::{RelationLookupMode, RelationResolution},
        view::StoredViewKind,
    },
    plpgsql::bind_expr,
    semantics::{
        rules::action_binding::rule_action_has_set_operation,
        sets::placement_scope::SetPlacementScope,
    },
    SQLError,
};
use uqa_core::RelationIdentity;

mod columns;
#[cfg(test)]
mod tests;

fn rule_condition_has_subquery(condition: &Expr) -> bool {
    condition.any_node(&|node| {
        matches!(
            node,
            Expr::ScalarSubquery(_)
                | Expr::ArraySubquery(_)
                | Expr::Exists { .. }
                | Expr::InSubquery { .. }
                | Expr::QuantifiedSubquery { .. }
        )
    })
}

fn validate_rule_action_contract(definition: &CreateRule) -> Result<(), SQLError> {
    if definition.condition.is_some()
        && definition.actions.iter().any(rule_action_has_set_operation)
    {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "conditional UNION/INTERSECT/EXCEPT statements are not implemented".into(),
        });
    }
    let returning_actions = definition
        .actions
        .iter()
        .filter(|action| rule_action_has_returning(action))
        .count();
    if returning_actions > 1 {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "cannot have multiple RETURNING lists in a rule".into(),
        });
    }
    if returning_actions != 0 && definition.condition.is_some() {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "RETURNING lists are not supported in conditional rules".into(),
        });
    }
    if returning_actions != 0 && !definition.instead {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "RETURNING lists are not supported in non-INSTEAD rules".into(),
        });
    }
    Ok(())
}

impl EventAnalysisContext<'_> {
    fn resolve_rule_event_relation_kind(
        &self,
        name: &str,
        lookup_mode: RelationLookupMode,
    ) -> Result<(RelationIdentity, RelationKind), SQLError> {
        let resolution = match lookup_mode {
            RelationLookupMode::Dynamic => self.relations.resolve_visible_relation_kind(name)?,
            RelationLookupMode::Bound => self.relations.resolve_bound_relation_kind(name)?,
        };
        if let RelationResolution::Found(canonical, RelationKind::ForeignTable) = &resolution {
            let relation = RelationIdentity::from_legacy_name(canonical).map_err(|error| {
                SQLError::Internal(format!(
                    "decode resolved rule relation `{canonical}`: {error}"
                ))
            })?;
            return Err(SQLError::Routine {
                sqlstate: "42809".into(),
                message: format!("\"{}\" is a foreign table", relation.name),
            });
        }
        self.event_relation_from_resolution(name, resolution)
    }

    fn resolve_visible_rule_action_relation(
        &self,
        name: &str,
    ) -> Result<RelationIdentity, SQLError> {
        let Some((canonical, kind)) = self
            .relations
            .resolve_visible_relation_kind(name)?
            .into_found()
        else {
            return Err(SQLError::UnknownTable(name.to_string()));
        };
        if !matches!(
            kind,
            RelationKind::Table | RelationKind::View | RelationKind::MaterializedView
        ) {
            return Err(SQLError::UnknownTable(name.to_string()));
        }
        RelationIdentity::from_legacy_name(&canonical).map_err(|error| {
            SQLError::Internal(format!(
                "decode resolved rule action relation `{canonical}`: {error}"
            ))
        })
    }

    pub fn resolve_rule_relation(&self, name: &str) -> Result<RelationIdentity, SQLError> {
        let RelationResolution::Found(canonical, kind) =
            self.relations.resolve_bound_relation_kind(name)?
        else {
            return Err(SQLError::UnknownTable(name.to_string()));
        };
        if !matches!(
            kind,
            RelationKind::Table | RelationKind::View | RelationKind::MaterializedView
        ) {
            return Err(SQLError::UnknownTable(name.to_string()));
        }
        RelationIdentity::from_legacy_name(&canonical).map_err(|error| {
            SQLError::Internal(format!("decode bound rule relation `{canonical}`: {error}"))
        })
    }

    pub fn resolve_rule_relation_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<RelationIdentity>, SQLError> {
        let resolution = self
            .relations
            .resolve_bound_relation_kind_with_control(name, control)?;
        let RelationResolution::Found(
            canonical,
            RelationKind::Table | RelationKind::View | RelationKind::MaterializedView,
        ) = &*resolution
        else {
            return Err(SQLError::UnknownTable(
                control.copy_text(name)?.into_parts().0,
            ));
        };
        let reference = RelationIdentity::try_borrowed_reference(canonical).map_err(|error| {
            match control.format(format_args!(
                "decode bound rule relation `{canonical}`: {error}"
            )) {
                Ok(message) => SQLError::Internal(message.into_parts().0),
                Err(error) => error.into(),
            }
        })?;
        Ok(reference.identity_with_control(uqa_core::RelationName::decoded("public"), control)?)
    }

    pub fn rule_relation_columns(&self, name: &str) -> Result<Vec<(String, ColumnType)>, SQLError> {
        Ok(self
            .rule_relation_definitions(name)?
            .into_iter()
            .map(|column| (column.name, column.ty))
            .collect())
    }

    pub fn rule_relation_definitions(
        &self,
        name: &str,
    ) -> Result<Vec<crate::ast::ColumnDef>, SQLError> {
        if let Some(columns) = self
            .returning
            .catalog
            .try_describe_table_row_type(name)
            .map_err(|error| SQLError::Internal(format!("read rule columns: {error}")))?
        {
            return Ok(columns);
        }
        let relation = RelationIdentity::from_legacy_name(name).map_err(|error| {
            SQLError::Internal(format!("decode rule relation `{name}`: {error}"))
        })?;
        let view = self
            .catalog
            .view(&relation)
            .ok_or_else(|| SQLError::UnknownTable(name.to_string()))?;
        let schema = self.catalog.stored_view_schema(&view)?;
        Ok(schema
            .columns()
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let mut column = crate::ast::ColumnDef::nullable(
                    schema.public_name(index).unwrap_or(name),
                    schema
                        .column_type(index)
                        .cloned()
                        .unwrap_or(ColumnType::Text),
                );
                column.collation_oid = schema.column_collation(index);
                column
            })
            .collect())
    }

    fn validate_select_rule_contract(
        definition: &CreateRule,
        is_view: bool,
    ) -> Result<(), SQLError> {
        if definition.event != RuleEvent::Select && definition.name == "_RETURN" {
            let relation =
                RelationIdentity::from_legacy_name(&definition.table).map_err(|error| {
                    SQLError::Internal(format!(
                        "decode rule relation `{}`: {error}",
                        definition.table
                    ))
                })?;
            return Err(SQLError::Routine {
                sqlstate: "42P17".into(),
                message: format!(
                    "non-view rule for \"{}\" must not be named \"_RETURN\"",
                    relation.name
                ),
            });
        }
        if definition.event == RuleEvent::Select {
            if !is_view {
                return Err(SQLError::Routine {
                    sqlstate: "42809".into(),
                    message: format!(
                        "relation \"{}\" cannot have ON SELECT rules",
                        definition.table
                    ),
                });
            }
            if definition.name != "_RETURN"
                || !definition.instead
                || definition.condition.is_some()
                || !matches!(definition.actions.as_slice(), [Statement::Select(_)])
            {
                return Err(SQLError::Routine {
                    sqlstate: "42P17".into(),
                    message: "view rule must be named \"_RETURN\", unconditional, INSTEAD, and have one SELECT action".into(),
                });
            }
        }
        Ok(())
    }

    /// A new rule's WHERE condition is analyzed as a WHERE clause, which admits no set-returning call. A condition stored by an earlier release keeps loading; evaluating a set-returning call in it reports the executor's diagnostic.
    fn reject_rule_condition_sets(
        &self,
        condition: &crate::ScalarExpr,
        schema: &crate::RowSchema,
        lookup_mode: RelationLookupMode,
    ) -> Result<(), SQLError> {
        if lookup_mode != RelationLookupMode::Bound
            && crate::semantics::sets::validation::expression_may_return_set(
                self.routines,
                self.routines,
                condition,
                schema,
                &[],
            )?
        {
            crate::semantics::sets::placement::SetPlacement::Where.admit(true)?;
        }
        Ok(())
    }

    fn validate_rule_condition(
        &self,
        condition: &mut Expr,
        columns: &[crate::ast::ColumnDef],
        target: (&str, RuleEvent, RelationKind),
        stored_plan: Option<&crate::plan::ExpressionPlan>,
        stored_binding: Option<&RuleConditionBinding>,
        lookup_mode: RelationLookupMode,
    ) -> Result<(crate::plan::ExpressionPlan, RuleConditionBinding), SQLError> {
        let (table, event, kind) = target;
        if lookup_mode == RelationLookupMode::Dynamic {
            let predicate = crate::catalog::events::EventPredicate::Rule(event);
            let input = predicate.input(self, table, columns, kind)?;
            let mut lowered =
                crate::plan::ExpressionPlan::lower_with(condition.clone(), &|name: &str| {
                    self.routines.has_registered_aggregate_function(name)
                });
            let ty = predicate.analyze(self, &mut lowered, &input)?;
            if !rule_condition_has_subquery(condition) {
                crate::schema::constraints::require_boolean(
                    self.routines,
                    condition,
                    ty.as_ref(),
                    "WHERE",
                )?;
            }
        }
        if !rule_condition_has_subquery(condition)
            && condition.any_node(&|node| matches!(node, Expr::Column(_)))
        {
            *condition = bind_expr(condition, &mut RuleConditionNameResolver { columns, event })?;
        }
        let (mut plan, binding, reused) = if let Some((plan, binding)) =
            stored_plan.zip(stored_binding)
        {
            let mut plan = plan.clone();
            let binding = binding.reallocate_plan_relations(&mut plan);
            (plan, binding, true)
        } else {
            let plan = crate::plan::ExpressionPlan::lower_with(condition.clone(), &|name: &str| {
                self.routines.has_registered_aggregate_function(name)
            });
            let column_names = columns
                .iter()
                .map(|column| column.name.clone())
                .collect::<Vec<_>>();
            (
                plan,
                RuleConditionBinding::for_event(&column_names, event),
                false,
            )
        };
        if !reused {
            for subquery in &mut plan.subqueries {
                self.bind_rule_condition_subquery_relations(subquery)?;
            }
        }
        let schema = binding.row_schema(columns);
        let ty = self.stored_routines.bind_rule_condition_with_origin(
            &mut plan,
            &schema,
            event,
            super::call_origin(lookup_mode),
        )?;
        self.reject_rule_condition_sets(&plan.scalar, &schema, lookup_mode)?;
        // A new or restored condition records each call's input collation; a rule catalog stored before conditions recorded them migrates once.
        self.stored_routines
            .assign_input_collations(&mut plan, &schema)?;
        if ty.is_some() {
            crate::schema::constraints::require_boolean(
                self.routines,
                condition,
                ty.as_ref(),
                "WHERE",
            )?;
        }
        crate::catalog::regrole_dependencies::reject_stored_regrole_constants_with(
            self.regroles,
            condition,
            None,
        )?;
        Ok((plan, binding))
    }

    fn bind_rule_condition_subquery_relations(
        &self,
        subquery: &mut crate::plan::QueryPlan,
    ) -> Result<(), SQLError> {
        let namespace = self.namespaces.stored_query_namespace();
        crate::binding::stored_relations::bind_stored_query_relations(
            &crate::binding::stored_relations::StoredQueryBindingContext {
                relations: self.relations,
                lookup_mode: RelationLookupMode::Dynamic,
                sequences: self.sequences,
                temporary_schema: &namespace.temporary_schema,
                transition_relations: &namespace.transition_relations,
            },
            subquery,
            "CREATE RULE",
            false,
            false,
        )?;
        Ok(())
    }

    fn canonicalize_rule_action_target(
        &self,
        action: &mut Statement,
        lookup_mode: RelationLookupMode,
    ) -> Result<(), SQLError> {
        let (target, target_relation_bound) = match action {
            Statement::Insert(statement) => {
                (&mut statement.table, &mut statement.target_relation_bound)
            }
            Statement::Update(statement) => {
                (&mut statement.table, &mut statement.target_relation_bound)
            }
            Statement::Delete(statement) => {
                (&mut statement.table, &mut statement.target_relation_bound)
            }
            _ => return Ok(()),
        };
        let relation = if lookup_mode == RelationLookupMode::Bound || *target_relation_bound {
            self.resolve_rule_relation(target)?
        } else {
            self.resolve_visible_rule_action_relation(target)?
        };
        *target_relation_bound = true;
        *target = relation.qualified_name();
        Ok(())
    }

    pub fn rule_action_target_columns(
        &self,
        action: &Statement,
    ) -> Result<std::collections::BTreeSet<String>, SQLError> {
        crate::semantics::rules::action_binding::rule_action_target_columns(self.sources, action)
    }

    fn rule_action_target_row_type(
        &self,
        action: &Statement,
    ) -> Result<Vec<(String, ColumnType)>, SQLError> {
        crate::semantics::rules::action_binding::rule_action_target_row_type(self.sources, action)
    }

    fn validate_rule_action_definition(
        &self,
        action: &mut Statement,
        event_columns: &[crate::ast::ColumnDef],
        event: RuleEvent,
        kind: RelationKind,
        lookup_mode: RelationLookupMode,
    ) -> Result<RuleDependencies, SQLError> {
        self.canonicalize_rule_action_target(action, lookup_mode)?;
        let mut dependencies =
            crate::binding::stored_relations::bind_rule_action_relation_dependencies(
                self.relations,
                action,
                lookup_mode,
            )?;
        let event_row_type = event_columns
            .iter()
            .map(|column| (column.name.clone(), column.ty.clone()))
            .collect::<Vec<_>>();
        let action_row_type = self.rule_action_target_row_type(action)?;
        let action_columns: std::collections::BTreeSet<String> = action_row_type
            .iter()
            .map(|(column, _)| column.clone())
            .collect();
        if lookup_mode == RelationLookupMode::Dynamic {
            *action = crate::semantics::rules::action_binding::expand_rule_action_row_stars(
                self.sources,
                action,
                &action_columns,
                &event_row_type,
                event,
            )?;
            *action = crate::semantics::rules::action_binding::expand_rule_action_returning_stars(
                action,
                &action_row_type,
            );
        }
        dependencies.columns.extend(
            crate::binding::stored_columns::bind_rule_action_column_dependencies(
                self.columns,
                action,
            )?,
        );
        validate_rule_action_reference_scopes(self.sources, action)?;
        let mut row_resolver =
            RuleRowTypeResolver::for_action(event_columns, event).on_relation(kind);
        let bound = crate::semantics::rules::action_binding::bind_rule_action(
            self.sources,
            action,
            &action_columns,
            &mut row_resolver,
        )?;
        let mut stored_plan = crate::plan::UnifiedPlan::lower_with(bound, &|name: &str| {
            self.routines.has_registered_aggregate_function(name)
        });
        crate::catalog::regrole_dependencies::reject_stored_plan_regrole_constants_with(
            self.regroles,
            &mut stored_plan,
        )?;
        let (bound_routines, schema) = self.stored_routines.bind_rule_action(&stored_plan)?;
        row_resolver.validate_event_references()?;
        if let Some(routine_plan) = &bound_routines.query {
            crate::catalog::events::dependencies::collect_query_routine_dependencies(
                routine_plan,
                &mut dependencies,
            );
        }
        super::call_origin(lookup_mode).bind_statement_sites(action, &bound_routines.sites)?;
        if let Some(schema) = schema {
            validate_rule_returning_shape(&schema, &event_row_type)?;
        }
        Ok(dependencies)
    }

    fn bind_rule_condition_object_dependencies(
        &self,
        condition: &mut Expr,
        plan: &crate::plan::ExpressionPlan,
        lookup_mode: RelationLookupMode,
        dependencies: &mut RuleDependencies,
    ) -> Result<(), SQLError> {
        let lowered = crate::plan::ExpressionPlan::lower_with(condition.clone(), &|name: &str| {
            self.routines.has_registered_aggregate_function(name)
        });
        let sites = crate::binding::syntax_sites::expression_syntax_sites(&lowered, plan)?;
        super::call_origin(lookup_mode).bind_expression_sites(condition, &sites)?;
        crate::catalog::events::dependencies::collect_expression_routine_dependencies(
            plan,
            dependencies,
        );
        for subquery in &plan.subqueries {
            crate::catalog::events::dependencies::collect_query_relation_dependencies(
                subquery,
                dependencies,
                &std::collections::BTreeSet::new(),
            )?;
        }
        Ok(())
    }

    pub fn validate_rule_definition(
        &self,
        definition: &mut CreateRule,
        lookup_mode: RelationLookupMode,
        stored_condition_plan: Option<&crate::plan::ExpressionPlan>,
        stored_condition_binding: Option<&RuleConditionBinding>,
    ) -> Result<
        (
            RelationIdentity,
            Option<crate::plan::ExpressionPlan>,
            Option<RuleConditionBinding>,
            RuleDependencies,
        ),
        SQLError,
    > {
        // A stored rule is analyzed as it was created; its set-returning calls are not placed again.
        let _stored =
            (lookup_mode == RelationLookupMode::Bound).then(SetPlacementScope::stored_definition);
        let (relation, kind) =
            self.resolve_rule_event_relation_kind(&definition.table, lookup_mode)?;
        definition.table = relation.qualified_name();
        if lookup_mode == RelationLookupMode::Dynamic {
            self.ensure_event_relation_owner(&relation, None)?;
        }
        let stored_view_kind = self.catalog.view_kind(&relation);
        if stored_view_kind == Some(StoredViewKind::Materialized) {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "rules on materialized views are not supported".into(),
            });
        }
        let is_view = stored_view_kind == Some(StoredViewKind::View);
        Self::validate_select_rule_contract(definition, is_view)?;
        let columns = self.rule_relation_definitions(&definition.table)?;
        let mut dependencies = RuleDependencies::default();
        let (condition_plan, condition_binding) = if let Some(condition) = &mut definition.condition
        {
            let condition_dependencies =
                crate::binding::stored_relations::bind_rule_condition_relation_dependencies(
                    self.relations,
                    condition,
                    lookup_mode,
                )?;
            dependencies
                .relations
                .extend(condition_dependencies.relations);
            dependencies.columns.extend(
                crate::binding::stored_columns::bind_rule_condition_column_dependencies(
                    self.columns,
                    condition,
                )?,
            );
            let (plan, binding) = self.validate_rule_condition(
                condition,
                &columns,
                (&definition.table, definition.event, kind),
                stored_condition_plan,
                stored_condition_binding,
                lookup_mode,
            )?;
            self.bind_rule_condition_object_dependencies(
                condition,
                &plan,
                lookup_mode,
                &mut dependencies,
            )?;
            dependencies.columns.extend(
                crate::semantics::rules::action_binding::rule_expr_row_columns(condition)
                    .into_iter()
                    .filter(|column| {
                        !kind.has_system_columns()
                            || crate::schema::columns::SystemAttribute::row_attribute(column)
                                .is_none()
                    })
                    .map(|column| crate::catalog::events::RuleColumnDependency {
                        relation: relation.clone(),
                        column,
                    }),
            );
            (Some(plan), Some(binding))
        } else {
            (None, None)
        };
        validate_rule_action_contract(definition)?;
        for action in &mut definition.actions {
            let action_dependencies = self.validate_rule_action_definition(
                action,
                &columns,
                definition.event,
                kind,
                lookup_mode,
            )?;
            dependencies.relations.extend(action_dependencies.relations);
            dependencies.columns.extend(action_dependencies.columns);
            dependencies.routines.extend(action_dependencies.routines);
            let action_columns = self.rule_action_target_columns(action)?;
            dependencies.columns.extend(
                crate::semantics::rules::action_binding::rule_statement_row_columns(
                    self.sources,
                    action,
                    &action_columns,
                )?
                .into_iter()
                .filter(|column| {
                    !kind.has_system_columns()
                        || crate::schema::columns::SystemAttribute::row_attribute(column).is_none()
                })
                .map(|column| crate::catalog::events::RuleColumnDependency {
                    relation: relation.clone(),
                    column,
                }),
            );
        }
        Ok((relation, condition_plan, condition_binding, dependencies))
    }
}
