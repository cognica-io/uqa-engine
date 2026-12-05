//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Trigger condition and rule pseudo-relation validation over SQL metadata.

use crate::{
    ast::{
        ColumnType, CreateTrigger, Expr, FromClause, OnConflictAction, RuleEvent, SelectStmt,
        Statement, TableHierarchy, TriggerEvent, TriggerTiming, TriggerTransitionRelation,
    },
    plpgsql::{ResolvedVariable, VariableResolver},
    semantics::rules::action_binding::{
        first_rule_row_reference_in_expr, first_rule_row_reference_in_select, RuleSourceCatalog,
    },
    SQLError,
};
use uqa_core::Value;

/// A selected trigger handler shares this result and language contract across definition, catalog projection and native restoration.
pub fn validate_trigger_function(function: &crate::ast::CreateFunction) -> Result<(), SQLError> {
    crate::catalog::work::inline(validate_trigger_function_with_work(
        function,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
}

pub(crate) async fn validate_trigger_function_with_work(
    function: &crate::ast::CreateFunction,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut (impl crate::catalog::work::Work + Send),
) -> Result<(), SQLError> {
    if !crate::routines::declaration::routine_returns_trigger_with_work(function, control, work)
        .await?
    {
        let message = crate::catalog::work::text_parts(
            work,
            &["function ", &function.name, " must return type trigger"],
            control,
        )
        .await?;
        return Err(SQLError::admit_routine_message("42P17", message, control)?);
    }
    if function.language != "plpgsql" {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "only LANGUAGE plpgsql trigger functions are executable".into(),
        });
    }
    Ok(())
}

pub struct TriggerConditionTypeResolver<'a> {
    pub columns: &'a [crate::ast::ColumnDef],
}

pub struct RuleRowTypeResolver<'a> {
    pub columns: &'a [crate::ast::ColumnDef],
    pub event: RuleEvent,
    condition: bool,
    referenced_rows: (bool, bool),
}

pub struct RuleConditionNameResolver<'a> {
    pub columns: &'a [crate::ast::ColumnDef],
    pub event: RuleEvent,
}

impl VariableResolver for RuleConditionNameResolver<'_> {
    fn resolve_name(&mut self, _name: &str) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }

    fn resolve_qualified(
        &mut self,
        _qualifier: &str,
        _column: &str,
    ) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }

    fn resolve_param(&mut self, _index: usize) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }

    fn rewrite_name(&mut self, name: &str) -> Result<Option<Expr>, SQLError> {
        if !self.columns.iter().any(|column| column.name == name) {
            if name.eq_ignore_ascii_case("old") || name.eq_ignore_ascii_case("new") {
                return Ok(None);
            }
            return Err(SQLError::UnknownColumn(name.to_string()));
        }
        let qualifier = match self.event {
            RuleEvent::Insert => "new",
            RuleEvent::Delete => "old",
            RuleEvent::Update => return Err(SQLError::AmbiguousColumn(name.to_string())),
            RuleEvent::Select => return Ok(None),
        };
        Ok(Some(Expr::qualified_column(qualifier, name)))
    }
}

pub(crate) fn unavailable_rule_row(event: RuleEvent, qualifier: &str) -> bool {
    match qualifier {
        "old" => matches!(event, RuleEvent::Insert | RuleEvent::Select),
        "new" => matches!(event, RuleEvent::Delete | RuleEvent::Select),
        _ => false,
    }
}

impl<'a> RuleRowTypeResolver<'a> {
    pub fn for_condition(columns: &'a [crate::ast::ColumnDef], event: RuleEvent) -> Self {
        Self {
            columns,
            event,
            condition: true,
            referenced_rows: (false, false),
        }
    }

    pub fn for_action(columns: &'a [crate::ast::ColumnDef], event: RuleEvent) -> Self {
        Self {
            condition: false,
            ..Self::for_condition(columns, event)
        }
    }

    pub fn validate_event_references(&self) -> Result<(), SQLError> {
        let (old, new) = self.referenced_rows;
        for (referenced, qualifier) in [(old, "old"), (new, "new")] {
            if referenced && unavailable_rule_row(self.event, qualifier) {
                return Err(SQLError::Routine {
                    sqlstate: "42P17".into(),
                    message: format!(
                        "ON {} rule cannot use {}",
                        rule_event_name(self.event),
                        qualifier.to_ascii_uppercase()
                    ),
                });
            }
        }
        Ok(())
    }

    fn validate_row_qualifier(&mut self, qualifier: &str) -> Result<bool, SQLError> {
        if !matches!(qualifier, "old" | "new") {
            return Ok(false);
        }
        if self.condition && unavailable_rule_row(self.event, qualifier) {
            return Err(
                crate::semantics::rules::action_binding::invalid_rule_relation_reference(qualifier),
            );
        }
        self.referenced_rows.0 |= qualifier == "old";
        self.referenced_rows.1 |= qualifier == "new";
        Ok(true)
    }

    fn record_definition(
        &mut self,
        qualifier: &str,
        column: &str,
    ) -> Result<Option<&crate::ast::ColumnDef>, SQLError> {
        if !self.validate_row_qualifier(qualifier)? {
            return Ok(None);
        }
        let definition = self
            .columns
            .iter()
            .find(|definition| definition.name == column)
            .ok_or_else(|| SQLError::unknown_qualified_column(qualifier, column))?;
        Ok(Some(definition))
    }
}

impl VariableResolver for RuleRowTypeResolver<'_> {
    fn resolve_name(&mut self, name: &str) -> Result<Option<ResolvedVariable>, SQLError> {
        if self.condition && unavailable_rule_row(self.event, name) {
            return Err(SQLError::UnknownColumn(name.into()));
        }
        Ok(self
            .validate_row_qualifier(name)?
            .then(|| ResolvedVariable::untyped(Value::Record(Vec::new().into()))))
    }

    fn resolve_qualified(
        &mut self,
        qualifier: &str,
        column: &str,
    ) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(self
            .record_definition(qualifier, column)?
            .map(|definition| ResolvedVariable {
                collation_oid: definition.collation_oid,
                value: Value::Null,
                declared_type: Some(definition.ty.catalog_name()),
            }))
    }

    fn resolve_param(&mut self, _index: usize) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }

    fn rewrite_qualified_whole_row(&mut self, qualifier: &str) -> Result<Option<Expr>, SQLError> {
        Ok(self
            .validate_row_qualifier(qualifier)?
            .then(|| Expr::Literal(Value::Record(Vec::new().into()))))
    }
}

const fn rule_event_name(event: RuleEvent) -> &'static str {
    match event {
        RuleEvent::Select => "SELECT",
        RuleEvent::Insert => "INSERT",
        RuleEvent::Update => "UPDATE",
        RuleEvent::Delete => "DELETE",
    }
}

impl VariableResolver for TriggerConditionTypeResolver<'_> {
    fn resolve_name(&mut self, _name: &str) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }

    fn resolve_qualified(
        &mut self,
        qualifier: &str,
        column: &str,
    ) -> Result<Option<ResolvedVariable>, SQLError> {
        if !qualifier.eq_ignore_ascii_case("old") && !qualifier.eq_ignore_ascii_case("new") {
            return Ok(None);
        }
        Ok(self
            .columns
            .iter()
            .find(|definition| definition.name == column)
            .map(|definition| ResolvedVariable {
                collation_oid: definition.collation_oid,
                value: Value::Null,
                declared_type: Some(definition.ty.catalog_name()),
            }))
    }

    fn resolve_param(&mut self, _index: usize) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }
}

pub fn is_boolean_type(ty: &ColumnType) -> bool {
    match ty {
        ColumnType::Boolean => true,
        ColumnType::Domain { base, .. } => is_boolean_type(base),
        _ => false,
    }
}

pub fn rule_action_has_returning(action: &Statement) -> bool {
    match action {
        Statement::Insert(statement) => !statement.returning.is_empty(),
        Statement::Update(statement) => !statement.returning.is_empty(),
        Statement::Delete(statement) => !statement.returning.is_empty(),
        _ => false,
    }
}

fn same_rule_returning_type_with_different_modifier(
    actual: &ColumnType,
    expected: &ColumnType,
) -> bool {
    match (actual, expected) {
        (ColumnType::Varchar(_), ColumnType::Varchar(_))
        | (ColumnType::Character(_), ColumnType::Character(_))
        | (ColumnType::Numeric { .. }, ColumnType::Numeric { .. })
        | (ColumnType::Vector(_), ColumnType::Vector(_))
        | (ColumnType::Tensor(_), ColumnType::Tensor(_)) => true,
        (ColumnType::Array(actual), ColumnType::Array(expected)) => {
            same_rule_returning_type_with_different_modifier(actual, expected)
        }
        _ => false,
    }
}

pub fn validate_rule_returning_shape(
    schema: &crate::RowSchema,
    columns: &[(String, ColumnType)],
) -> Result<(), SQLError> {
    if schema.len() < columns.len() {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: "RETURNING list has too few entries".into(),
        });
    }
    if schema.len() > columns.len() {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: "RETURNING list has too many entries".into(),
        });
    }
    for (position, (column, expected)) in columns.iter().enumerate() {
        let Some(actual) = schema.column_type(position) else {
            // PostgreSQL resolves an unknown literal against the event row's
            // declared type when the rule target list is installed.
            continue;
        };
        if actual == expected {
            continue;
        }
        let difference = if same_rule_returning_type_with_different_modifier(actual, expected) {
            "size"
        } else {
            "type"
        };
        return Err(SQLError::Diagnostic {
            sqlstate: "42P17".into(),
            message: format!(
                "RETURNING list's entry {} has different {difference} from column \"{column}\"",
                position + 1
            ),
            detail: Some(format!(
                "RETURNING list entry has type {}, but column has type {}.",
                actual.sql_name(),
                expected.sql_name()
            )),
            hint: None,
        });
    }
    Ok(())
}

/// Reject the references `PostgreSQL` reports while it analyzes a trigger WHEN condition: subqueries, unqualified columns and names that are not columns of OLD or NEW.
pub fn validate_trigger_condition_names(
    columns: &[crate::ast::ColumnDef],
    condition: &Expr,
) -> Result<(), SQLError> {
    if condition.any_node(&|node| {
        matches!(
            node,
            Expr::ScalarSubquery(_)
                | Expr::Exists { .. }
                | Expr::InSubquery { .. }
                | Expr::QuantifiedSubquery { .. }
        )
    }) {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "cannot use subquery in trigger WHEN condition".into(),
        });
    }
    if condition.any_node(&|node| matches!(node, Expr::Column(_))) {
        return Err(SQLError::Routine {
            sqlstate: "42P01".into(),
            message: "trigger WHEN condition must qualify row columns with OLD or NEW".into(),
        });
    }
    let invalid_qualified_reference = std::cell::RefCell::new(None);
    let _ = condition.any_node(&|node| {
        let Expr::QualifiedColumn { qualifier, column } = node else {
            return false;
        };
        if !qualifier.eq_ignore_ascii_case("old") && !qualifier.eq_ignore_ascii_case("new") {
            *invalid_qualified_reference.borrow_mut() = Some(format!("{qualifier}.{column}"));
            return true;
        }
        if !columns.iter().any(|definition| definition.name == *column) {
            *invalid_qualified_reference.borrow_mut() = Some(column.to_string());
            return true;
        }
        false
    });
    if let Some(reference) = invalid_qualified_reference.into_inner() {
        return Err(SQLError::UnknownColumn(reference));
    }
    Ok(())
}

/// Reject the OLD and NEW references a trigger cannot supply, which `PostgreSQL` checks after it has analyzed the whole WHEN condition.
pub fn validate_trigger_condition_rows(
    definition: &CreateTrigger,
    columns: &[crate::ast::ColumnDef],
    condition: &Expr,
) -> Result<(), SQLError> {
    let references_old = condition.any_node(&|node| {
        matches!(node, Expr::QualifiedColumn { qualifier, .. } if qualifier.eq_ignore_ascii_case("old"))
    });
    let references_new = condition.any_node(&|node| {
        matches!(node, Expr::QualifiedColumn { qualifier, .. } if qualifier.eq_ignore_ascii_case("new"))
    });
    if !definition.row && (references_old || references_new) {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: "statement trigger's WHEN condition cannot reference column values".into(),
        });
    }
    if references_old && definition.events.contains(&TriggerEvent::Insert) {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: "INSERT trigger's WHEN condition cannot reference OLD values".into(),
        });
    }
    if references_new && definition.events.contains(&TriggerEvent::Delete) {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: "DELETE trigger's WHEN condition cannot reference NEW values".into(),
        });
    }
    if definition.timing == TriggerTiming::Before && references_new {
        let generated = columns
            .iter()
            .filter(|column| column.generated.is_some())
            .map(|column| column.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if condition.any_node(&|node| {
            matches!(
                node,
                Expr::QualifiedColumn { qualifier, column }
                    if qualifier.eq_ignore_ascii_case("new")
                        && generated.contains(column.as_str())
            )
        }) {
            return Err(SQLError::Routine {
                sqlstate: "42P17".into(),
                message: "BEFORE trigger's WHEN condition cannot reference NEW generated columns"
                    .into(),
            });
        }
    }
    Ok(())
}

pub fn first_invalid_rule_condition_qualifier(condition: &Expr) -> Option<String> {
    let invalid = std::cell::RefCell::new(None);
    let _ = condition.any_node(&|node| {
        let Expr::QualifiedColumn { qualifier, .. } = node else {
            return false;
        };
        if qualifier.eq_ignore_ascii_case("old") || qualifier.eq_ignore_ascii_case("new") {
            return false;
        }
        *invalid.borrow_mut() = Some(qualifier.clone());
        true
    });
    invalid.into_inner()
}

fn invalid_rule_cte_reference(qualifier: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "0A000".into(),
        message: format!(
            "cannot refer to {} within WITH query",
            qualifier.to_ascii_uppercase()
        ),
    }
}

fn invalid_rule_set_operation_reference() -> SQLError {
    SQLError::Routine {
        sqlstate: "42P10".into(),
        message:
            "UNION/INTERSECT/EXCEPT member statement cannot refer to other relations of same query level"
                .into(),
    }
}

pub(super) use crate::semantics::rules::action_binding::invalid_rule_relation_reference;

fn ambiguous_rule_pseudo_relation(qualifier: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42P09".into(),
        message: format!("table reference \"{qualifier}\" is ambiguous"),
    }
}

fn duplicate_rule_pseudo_relation(qualifier: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42712".into(),
        message: format!("table name \"{qualifier}\" specified more than once"),
    }
}

fn rule_pseudo_relation_name(name: &str) -> Option<String> {
    (name.eq_ignore_ascii_case("old") || name.eq_ignore_ascii_case("new"))
        .then(|| name.to_ascii_lowercase())
}

fn first_rule_pseudo_relation_in_from(from: &FromClause) -> Option<String> {
    match from {
        crate::ast::FromClause::RetainedRows(_) => None,
        FromClause::Table {
            name,
            qualifier,
            alias,
            ..
        } => alias
            .as_deref()
            .and_then(rule_pseudo_relation_name)
            .or_else(|| rule_pseudo_relation_name(qualifier))
            .or_else(|| rule_pseudo_relation_name(name))
            .or_else(|| {
                name.rsplit_once('.')
                    .and_then(|(_, local)| rule_pseudo_relation_name(local.trim_matches('"')))
            }),
        FromClause::Join {
            left, right, alias, ..
        } => alias
            .as_deref()
            .and_then(rule_pseudo_relation_name)
            .or_else(|| first_rule_pseudo_relation_in_from(left))
            .or_else(|| first_rule_pseudo_relation_in_from(right)),
        FromClause::Values { alias, .. } | FromClause::Subquery { alias, .. } => {
            alias.as_deref().and_then(rule_pseudo_relation_name)
        }
        FromClause::Function {
            output_name, alias, ..
        } => rule_pseudo_relation_name(alias.as_deref().unwrap_or(output_name)),
        FromClause::FunctionGroup {
            functions, alias, ..
        } => alias
            .as_deref()
            .and_then(rule_pseudo_relation_name)
            .or_else(|| {
                functions
                    .iter()
                    .find_map(|function| rule_pseudo_relation_name(&function.output_name))
            }),
    }
}

fn validate_rule_action_select_namespace(select: &SelectStmt) -> Result<(), SQLError> {
    let duplicate = select
        .with
        .iter()
        .find_map(|cte| rule_pseudo_relation_name(&cte.name))
        .or_else(|| {
            select
                .from
                .as_ref()
                .and_then(first_rule_pseudo_relation_in_from)
        });
    if let Some(qualifier) = duplicate {
        return Err(duplicate_rule_pseudo_relation(&qualifier));
    }
    Ok(())
}

fn validate_rule_action_namespace(
    catalog: &dyn RuleSourceCatalog,
    action: &Statement,
) -> Result<(), SQLError> {
    let (ctes, source) = match action {
        Statement::Select(select) => return validate_rule_action_select_namespace(select),
        Statement::Insert(insert) => (insert.with.as_slice(), insert.select_source.as_deref()),
        Statement::Update(update) => {
            if let Some(qualifier) = update
                .from
                .as_ref()
                .and_then(first_rule_pseudo_relation_in_from)
            {
                return Err(duplicate_rule_pseudo_relation(&qualifier));
            }
            if let Some(qualifier) = rule_pseudo_relation_name(&update.target_qualifier) {
                if crate::semantics::rules::action_binding::action_target_qualifier_referenced(
                    catalog, action, &qualifier,
                ) {
                    return Err(ambiguous_rule_pseudo_relation(&qualifier));
                }
            }
            (update.with.as_slice(), None)
        }
        Statement::Delete(delete) => {
            if let Some(qualifier) = delete
                .using
                .as_ref()
                .and_then(first_rule_pseudo_relation_in_from)
            {
                return Err(duplicate_rule_pseudo_relation(&qualifier));
            }
            if let Some(qualifier) = rule_pseudo_relation_name(&delete.target_qualifier) {
                if crate::semantics::rules::action_binding::action_target_qualifier_referenced(
                    catalog, action, &qualifier,
                ) {
                    return Err(ambiguous_rule_pseudo_relation(&qualifier));
                }
            }
            (delete.with.as_slice(), None)
        }
        _ => return Ok(()),
    };
    if let Some(qualifier) = ctes
        .iter()
        .find_map(|cte| rule_pseudo_relation_name(&cte.name))
    {
        return Err(duplicate_rule_pseudo_relation(&qualifier));
    }
    if let Some(select) = source {
        validate_rule_action_select_namespace(select)?;
    }
    Ok(())
}

fn validate_rule_ctes(
    catalog: &dyn RuleSourceCatalog,
    ctes: &[crate::ast::CTE],
) -> Result<(), SQLError> {
    for cte in ctes {
        let statement = cte.body.clone().into_statement();
        if let Some(qualifier) =
            crate::semantics::rules::action_binding::first_rule_row_reference_in_statement(
                catalog, &statement,
            )?
        {
            return Err(invalid_rule_cte_reference(&qualifier));
        }
        validate_rule_action_reference_scopes(catalog, &statement)?;
    }
    Ok(())
}

fn validate_rule_select_scopes(
    catalog: &dyn RuleSourceCatalog,
    select: &SelectStmt,
) -> Result<(), SQLError> {
    validate_rule_ctes(catalog, &select.with)?;
    if let Some(set_op) = &select.set_op {
        let member_references_rule_row = set_op
            .left
            .as_deref()
            .and_then(|left| first_rule_row_reference_in_select(catalog, left))
            .or_else(|| first_rule_row_reference_in_select(catalog, &set_op.right));
        if member_references_rule_row.is_some() {
            return Err(invalid_rule_set_operation_reference());
        }
        if let Some(left) = set_op.left.as_deref() {
            validate_rule_select_scopes(catalog, left)?;
        }
        validate_rule_select_scopes(catalog, &set_op.right)?;
        for order in &set_op.combined_order_by {
            validate_rule_expr_scopes(catalog, &order.expr)?;
        }
        if let Some(limit) = &set_op.combined_limit {
            validate_rule_expr_scopes(catalog, limit)?;
        }
        if let Some(offset) = &set_op.combined_offset {
            validate_rule_expr_scopes(catalog, offset)?;
        }
    }
    for projection in &select.projections {
        validate_rule_expr_scopes(catalog, &projection.expr)?;
    }
    for expr in select.values.iter().flatten() {
        validate_rule_expr_scopes(catalog, expr)?;
    }
    if let Some(from) = &select.from {
        validate_rule_from_scopes(catalog, from)?;
    }
    for expr in select
        .r#where
        .iter()
        .chain(select.group_by.iter())
        .chain(select.grouping_sets.iter().flatten())
        .chain(select.having.iter())
        .chain(select.order_by.iter().map(|order| &order.expr))
        .chain(select.limit.iter())
        .chain(select.offset.iter())
        .chain(select.distinct_on.iter())
    {
        validate_rule_expr_scopes(catalog, expr)?;
    }
    Ok(())
}

fn validate_rule_from_scopes(
    catalog: &dyn RuleSourceCatalog,
    from: &FromClause,
) -> Result<(), SQLError> {
    match from {
        crate::ast::FromClause::RetainedRows(_) => {}
        FromClause::Table { .. } => {}
        FromClause::Join {
            left, right, on, ..
        } => {
            validate_rule_from_scopes(catalog, left)?;
            validate_rule_from_scopes(catalog, right)?;
            if let Some(on) = on {
                validate_rule_expr_scopes(catalog, on)?;
            }
        }
        FromClause::Values { rows, .. } => {
            for expr in rows.iter().flatten() {
                validate_rule_expr_scopes(catalog, expr)?;
            }
        }
        FromClause::Function { args, .. } => {
            for expr in args {
                validate_rule_expr_scopes(catalog, expr)?;
            }
        }
        FromClause::FunctionGroup { functions, .. } => {
            for expr in functions.iter().flat_map(|function| &function.args) {
                validate_rule_expr_scopes(catalog, expr)?;
            }
        }
        FromClause::Subquery { body, .. } => validate_rule_select_scopes(catalog, body)?,
    }
    Ok(())
}

fn validate_rule_expr_scopes(catalog: &dyn RuleSourceCatalog, expr: &Expr) -> Result<(), SQLError> {
    match expr {
        Expr::Func {
            args,
            order_by,
            filter,
            ..
        } => {
            for expr in args {
                validate_rule_expr_scopes(catalog, expr)?;
            }
            for order in order_by {
                validate_rule_expr_scopes(catalog, &order.expr)?;
            }
            if let Some(filter) = filter {
                validate_rule_expr_scopes(catalog, filter)?;
            }
        }
        Expr::Array(items)
        | Expr::Row(items)
        | Expr::CompositeRow { items, .. }
        | Expr::And(items)
        | Expr::Or(items) => {
            for expr in items {
                validate_rule_expr_scopes(catalog, expr)?;
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            validate_rule_expr_scopes(catalog, lhs)?;
            validate_rule_expr_scopes(catalog, rhs)?;
        }
        Expr::UnaryMinus(expr)
        | Expr::Not(expr)
        | Expr::IsNull { expr, .. }
        | Expr::Cast { expr, .. } => validate_rule_expr_scopes(catalog, expr)?,
        Expr::Between { expr, low, high } => {
            validate_rule_expr_scopes(catalog, expr)?;
            validate_rule_expr_scopes(catalog, low)?;
            validate_rule_expr_scopes(catalog, high)?;
        }
        Expr::InList { expr, list, .. } => {
            validate_rule_expr_scopes(catalog, expr)?;
            for item in list {
                validate_rule_expr_scopes(catalog, item)?;
            }
        }
        Expr::WindowCall {
            args, spec, filter, ..
        } => {
            for expr in args
                .iter()
                .chain(filter.iter().map(AsRef::as_ref))
                .chain(spec.partition_by.iter())
            {
                validate_rule_expr_scopes(catalog, expr)?;
            }
            for order in &spec.order_by {
                validate_rule_expr_scopes(catalog, &order.expr)?;
            }
        }
        Expr::Case {
            base,
            when,
            else_branch,
        } => {
            if let Some(base) = base {
                validate_rule_expr_scopes(catalog, base)?;
            }
            for (condition, result) in when {
                validate_rule_expr_scopes(catalog, condition)?;
                validate_rule_expr_scopes(catalog, result)?;
            }
            if let Some(else_branch) = else_branch {
                validate_rule_expr_scopes(catalog, else_branch)?;
            }
        }
        Expr::ScalarSubquery(body) | Expr::Exists { body, .. } => {
            validate_rule_select_scopes(catalog, body)?;
        }
        Expr::InSubquery { expr, body, .. } | Expr::QuantifiedSubquery { expr, body, .. } => {
            validate_rule_expr_scopes(catalog, expr)?;
            validate_rule_select_scopes(catalog, body)?;
        }
        Expr::Default
        | Expr::Literal(_)
        | Expr::TypedLiteral { .. }
        | Expr::RetainedLiteral(_)
        | Expr::Star
        | Expr::QualifiedStar(_)
        | Expr::Column(_)
        | Expr::QualifiedColumn { .. }
        | Expr::InternalColumn(_)
        | Expr::Param(_) => {}
    }
    Ok(())
}

pub fn validate_rule_action_reference_scopes(
    catalog: &dyn RuleSourceCatalog,
    action: &Statement,
) -> Result<(), SQLError> {
    validate_rule_action_namespace(catalog, action)?;
    match action {
        Statement::Select(select) => validate_rule_select_scopes(catalog, select),
        Statement::Insert(insert) => {
            validate_rule_ctes(catalog, &insert.with)?;
            for expr in insert
                .columns
                .iter()
                .flat_map(crate::ast::AssignmentTarget::expressions)
                .chain(insert.rows.iter().flatten())
            {
                validate_rule_expr_scopes(catalog, expr)?;
            }
            if let Some(select) = &insert.select_source {
                validate_rule_select_scopes(catalog, select)?;
            }
            if let Some(conflict) = &insert.on_conflict {
                for expression in &conflict.expressions {
                    validate_rule_expr_scopes(catalog, expression)?;
                }
                if let Some(predicate) = conflict.predicate.as_deref() {
                    validate_rule_expr_scopes(catalog, predicate)?;
                }
                if let OnConflictAction::Update {
                    assignments,
                    r#where,
                } = &conflict.action
                {
                    let reference = assignments
                        .iter()
                        .flat_map(|(target, value)| {
                            target.expressions().chain(std::iter::once(value))
                        })
                        .find_map(|expr| {
                            let mut shadowed = std::collections::BTreeSet::new();
                            shadowed.insert(insert.target_qualifier.to_ascii_lowercase());
                            first_rule_row_reference_in_expr(expr, &shadowed)
                        })
                        .or_else(|| {
                            r#where.as_ref().and_then(|expr| {
                                let mut shadowed = std::collections::BTreeSet::new();
                                shadowed.insert(insert.target_qualifier.to_ascii_lowercase());
                                first_rule_row_reference_in_expr(expr, &shadowed)
                            })
                        });
                    if let Some(qualifier) = reference {
                        return Err(invalid_rule_relation_reference(&qualifier));
                    }
                    for expr in assignments.iter().flat_map(|(target, value)| {
                        target.expressions().chain(std::iter::once(value))
                    }) {
                        validate_rule_expr_scopes(catalog, expr)?;
                    }
                    if let Some(r#where) = r#where {
                        validate_rule_expr_scopes(catalog, r#where)?;
                    }
                }
            }
            for projection in &insert.returning {
                validate_rule_expr_scopes(catalog, &projection.expr)?;
            }
            Ok(())
        }
        Statement::Update(update) => {
            validate_rule_ctes(catalog, &update.with)?;
            if let Some(from) = &update.from {
                validate_rule_from_scopes(catalog, from)?;
            }
            for expr in update
                .assignments
                .iter()
                .flat_map(|(target, value)| target.expressions().chain(std::iter::once(value)))
                .chain(update.r#where.iter())
                .chain(update.returning.iter().map(|projection| &projection.expr))
            {
                validate_rule_expr_scopes(catalog, expr)?;
            }
            Ok(())
        }
        Statement::Delete(delete) => {
            validate_rule_ctes(catalog, &delete.with)?;
            if let Some(using) = &delete.using {
                validate_rule_from_scopes(catalog, using)?;
            }
            for expr in delete
                .r#where
                .iter()
                .chain(delete.returning.iter().map(|projection| &projection.expr))
            {
                validate_rule_expr_scopes(catalog, expr)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn validate_trigger_transition_relation(
    definition: &CreateTrigger,
    hierarchy: &TableHierarchy,
    transition: &TriggerTransitionRelation,
) -> Result<(), SQLError> {
    if !transition.is_table {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "ROW variable naming in the REFERENCING clause is not supported".into(),
        });
    }
    if definition.row && !hierarchy.parents.is_empty() {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: if hierarchy.partition_bound.is_some() {
                "ROW triggers with transition tables are not supported on partitions".into()
            } else {
                "ROW triggers with transition tables are not supported on inheritance children"
                    .into()
            },
        });
    }
    if definition.timing != TriggerTiming::After {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: "transition table name can only be specified for an AFTER trigger".into(),
        });
    }
    if definition.events.contains(&TriggerEvent::Truncate) {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "TRUNCATE triggers with transition tables are not supported".into(),
        });
    }
    let mutation_events = definition
        .events
        .iter()
        .filter(|event| {
            matches!(
                event,
                TriggerEvent::Insert | TriggerEvent::Update | TriggerEvent::Delete
            )
        })
        .count();
    if mutation_events != 1 {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "transition tables cannot be specified for triggers with more than one event"
                .into(),
        });
    }
    if !definition.update_columns.is_empty() {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "transition tables cannot be specified for triggers with column lists".into(),
        });
    }
    let valid_event = definition.events.iter().any(|event| {
        if transition.is_new {
            matches!(event, TriggerEvent::Insert | TriggerEvent::Update)
        } else {
            matches!(event, TriggerEvent::Delete | TriggerEvent::Update)
        }
    });
    if !valid_event {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: format!(
                "{} TABLE can only be specified for {} trigger",
                if transition.is_new { "NEW" } else { "OLD" },
                if transition.is_new {
                    "an INSERT or UPDATE"
                } else {
                    "a DELETE or UPDATE"
                }
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
