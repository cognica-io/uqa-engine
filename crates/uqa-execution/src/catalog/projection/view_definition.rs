//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog-aware reconstruction of durable view queries.

use std::collections::BTreeMap;

use uqa_core::Value;
use uqa_sql::catalog::VirtualRelation;
use uqa_sql::ir::ScalarExpr;
use uqa_sql::plan::QueryPlan;
use uqa_sql::schema::SchemaExpression;
use uqa_sql::{expr::quote_ident, SQLError};

use crate::catalog::{context::CatalogContext, view::StoredView};
use crate::catalog::{
    CatalogReadView, RelationLookupMode, RelationNameResolution, RelationResolution,
};
use uqa_core::RelationIdentity;

mod expressions;
mod fields;
mod query;
mod references;
mod rename;
mod routine_body;
mod scan_targets;
mod statements;
mod subscripts;
mod types;
mod windows;
pub use references::query_references;
pub use rename::{rename_view_column_query, view_query_references_column};
pub use routine_body::RoutineNamespace;
mod sources;

pub fn pg_get_viewdef_value(
    context: &CatalogContext<'_>,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    if !(1..=2).contains(&arguments.len()) {
        return Err(SQLError::BadArity {
            name: "pg_get_viewdef".into(),
            expected: "1 or 2".into(),
            actual: arguments.len(),
        });
    }
    if arguments.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    let (pretty, wrap) = match arguments.get(1) {
        None => (false, 0),
        Some(Value::Bool(pretty)) => (*pretty, 0),
        Some(Value::Int(wrap)) => (true, *wrap),
        Some(_) => {
            return Err(SQLError::TypeMismatch(
                "invalid pg_get_viewdef option".into(),
            ))
        }
    };
    let catalog = context.catalog_read_view();
    let resolution = context.session_execution_view().relation_name_resolution();
    let output = super::CatalogOutput(*context);
    let system_definition = |relation: VirtualRelation| {
        relation
            .record_function_view()
            .map_or(Ok(Value::Null), |view| {
                query_definition(
                    Some(&output),
                    &catalog,
                    &resolution,
                    &view.query(),
                    None,
                    pretty,
                    wrap,
                )
                .map(Value::Str)
            })
    };
    let view = match &arguments[0] {
        Value::Int(oid) => {
            if let Some(&relation) = VirtualRelation::ALL
                .iter()
                .find(|relation| relation.oid() == *oid)
            {
                return system_definition(relation);
            }
            super::events::view_by_oid(&catalog, *oid)
        }
        Value::Str(name) | Value::FixedChar(name) => {
            let reference = view_name_reference(name)?;
            if let Some(relation) = catalog.virtual_relation_resolved(&resolution, &reference)? {
                return system_definition(relation);
            }
            let canonical = match catalog.relation_kind_resolution(&resolution, &reference)? {
                RelationResolution::Found(canonical, _) => canonical,
                RelationResolution::MissingSchema(schema) => {
                    return Err(SQLError::Routine {
                        sqlstate: "3F000".into(),
                        message: format!("schema \"{schema}\" does not exist"),
                    })
                }
                RelationResolution::MissingRelation => {
                    return Err(SQLError::UnknownTable(name.clone()))
                }
            };
            let mut bound = resolution.clone();
            bound.set_lookup_mode(RelationLookupMode::Bound);
            catalog.view_resolved(&bound, &canonical)?
        }
        _ => {
            return Err(SQLError::TypeMismatch(
                "pg_get_viewdef requires text or oid".into(),
            ))
        }
    };
    view.map_or(Ok(Value::Null), |view| {
        view_definition(Some(&output), &catalog, &resolution, view, pretty, wrap).map(Value::Str)
    })
}

fn view_name_reference(name: &str) -> Result<String, SQLError> {
    let names = uqa_sql::parse_regobject_name(name).ok_or_else(|| SQLError::Routine {
        sqlstate: "42602".into(),
        message: "invalid name syntax".into(),
    })?;
    let names = match names.as_slice() {
        [_, _] | [_] => names.as_slice(),
        [database, schema, relation] if database == "uqa" => {
            return Ok(format!("{}.{}", quote_ident(schema), quote_ident(relation)));
        }
        [_, _, _] => {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: format!("cross-database references are not implemented: {name}"),
            });
        }
        _ => {
            return Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: format!("improper qualified name (too many dotted names): {name}"),
            });
        }
    };
    Ok(names
        .iter()
        .map(|name| quote_ident(name))
        .collect::<Vec<_>>()
        .join("."))
}

pub fn view_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    view: &StoredView,
    pretty: bool,
    wrap: i64,
) -> Result<String, SQLError> {
    query_definition(
        output,
        catalog,
        resolution,
        &view.query,
        view.output_columns.as_deref(),
        pretty,
        wrap,
    )
}

pub(super) fn query_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    query: &QueryPlan,
    columns: Option<&[String]>,
    pretty: bool,
    wrap: i64,
) -> Result<String, SQLError> {
    let mut dynamic = resolution.clone();
    dynamic.set_lookup_mode(RelationLookupMode::Dynamic);
    let mut bound = resolution.clone();
    bound.set_lookup_mode(RelationLookupMode::Bound);
    let deparser = Deparser {
        output,
        catalog,
        dynamic,
        bound,
        pretty,
        wrap,
        standalone: false,
        indent: true,
        routine: None,
        scan_schema: None,
        aliases: std::cell::OnceCell::new(),
    };
    let mut rendered = deparser.query(
        query,
        &Scope {
            column_names_visible: true,
            ..Scope::default()
        },
        columns,
    )?;
    rendered.push(';');
    Ok(rendered)
}

struct Deparser<'a> {
    /// A bound plan exposes collation changes as typed slot relabels. Stored
    /// SQL instead prints the original COLLATE clause from its definition.
    scan_schema: Option<&'a crate::RowSchema>,
    output: Option<&'a dyn uqa_sql::expr::EngineHook>,
    catalog: &'a CatalogReadView,
    dynamic: RelationNameResolution,
    bound: RelationNameResolution,
    pretty: bool,
    wrap: i64,
    /// A standalone expression, as `pg_get_expr` and `pg_get_indexdef` print, rather than a clause of a query.
    standalone: bool,
    /// `PRETTYFLAG_INDENT`: clauses start new lines and nested queries indent. Only `RETURN` bodies print without it.
    indent: bool,
    /// The routine whose SQL-standard body is printed, whose parameters print by name.
    routine: Option<RoutineNamespace>,
    /// The output of `regtype`, `regproc`, `regprocedure` and `regnamespace` constants, built when the first one is printed.
    aliases: std::cell::OnceCell<crate::catalog::projection::regtypes::AliasConstantOutput>,
}

#[derive(Clone)]
struct Column {
    name: String,
    /// A disambiguated alias affects SQL output only. Binding, privileges
    /// and rename tracking use the name stored in the source.
    rendered_name: Option<String>,
    qualifier: String,
    rendered_qualifier: String,
    merged: Option<String>,
    /// A reference to a folded one-row input renders the producer's expression.
    result_expression: Option<String>,
    /// Named composite type of the range. A join keeps its field origins
    /// in base but has its own anonymous row type.
    range_relation: Option<String>,
    inherits_name: bool,
    merged_expression: Option<ScalarExpr>,
    /// The relation column this column reads, by relation name and column name, whatever alias names it.
    base: Option<(String, String)>,
    /// A join input's own copy of a `USING` column, which qualified references reach but `*` does not.
    hidden: bool,
}

#[derive(Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is a separate field of ruleutils.c's deparse context"
)]
struct Scope {
    /// Executable scalar input slots at this query level. Nested scopes own their own numbering.
    initializers: usize,
    columns: Vec<Column>,
    outer: Vec<Column>,
    ctes: BTreeMap<String, Vec<String>>,
    windows: Vec<windows::RenderedWindow>,
    indent: usize,
    nested: bool,
    qualify: bool,
    /// This query level or one enclosing it has a range table, so a routine parameter prints qualified by the routine's name.
    range_table: bool,
    /// `colNamesVisible`: the output column names of this query level matter, so every column that is not a plain column reference prints its name.
    column_names_visible: bool,
    /// The query is an `INSERT`'s source, whose output literals `transformInsertStmt` leaves `unknown` for the target columns to coerce, so they print without a type.
    unknown_outputs: bool,
}

impl Scope {
    /// The join condition binds against its inputs before the join alias
    /// and its output column list replace them at the enclosing level.
    fn join_inputs(&self, columns: Vec<Column>) -> Self {
        Self {
            columns,
            outer: self.outer.clone(),
            ctes: self.ctes.clone(),
            windows: self.windows.clone(),
            ..*self
        }
    }

    /// The scope of a subquery nested in this one, whose output column names do not matter.
    fn child(&self) -> Self {
        Self {
            outer: self.columns.iter().chain(&self.outer).cloned().collect(),
            ctes: self.ctes.clone(),
            indent: self.indent + 8,
            nested: true,
            range_table: self.range_table,
            ..Self::default()
        }
    }

    /// The scope of a subquery whose output column names matter: a `WITH` query or a subquery in `FROM`.
    fn named_child(&self) -> Self {
        Self {
            column_names_visible: true,
            ..self.child()
        }
    }

    /// Whether a relation of this query level or an enclosing one has this alias.
    fn has_relation(&self, qualifier: &str) -> bool {
        self.columns
            .iter()
            .chain(&self.outer)
            .any(|column| column.qualifier == qualifier)
    }

    /// Whether a column reference names a column of this query level or an enclosing one.
    fn resolves(&self, qualifier: Option<&str>, name: &str) -> bool {
        self.lookup(qualifier, name).is_some()
    }

    fn lookup(&self, qualifier: Option<&str>, name: &str) -> Option<&Column> {
        self.columns.iter().chain(&self.outer).find(|column| {
            column.name == name && qualifier.is_none_or(|qualifier| column.qualifier == qualifier)
        })
    }

    fn whole_row(&self, expression: &ScalarExpr) -> Option<&Column> {
        match expression {
            ScalarExpr::Column(name) if !self.resolves(None, name) => self
                .columns
                .iter()
                .chain(&self.outer)
                .find(|column| column.qualifier == name.as_str()),
            _ => None,
        }
    }

    fn column(&self, qualifier: Option<&str>, name: &str) -> String {
        let matches = |column: &&Column| {
            column.name == name && qualifier.is_none_or(|qualifier| column.qualifier == qualifier)
        };
        if let Some(column) = self.columns.iter().find(matches) {
            if qualifier.is_none() {
                if let Some(merged) = &column.merged {
                    return merged.clone();
                }
            }
            return render_column(column, self.qualify);
        }
        if let Some(column) = self.outer.iter().find(matches) {
            return render_column(column, true);
        }
        qualifier.map_or_else(
            || quote_ident(name),
            |qualifier| format!("{}.{}", quote_ident(qualifier), quote_ident(name)),
        )
    }
}

impl Column {
    fn inherited_relation(&self) -> Option<&str> {
        self.base
            .as_ref()
            .filter(|_| self.inherits_name)
            .map(|(table, _)| table.as_str())
    }

    fn output_name(&self) -> &str {
        self.rendered_name.as_deref().unwrap_or(&self.name)
    }
}

fn render_column(column: &Column, qualified: bool) -> String {
    if let Some(expression) = &column.result_expression {
        return expression.clone();
    }
    if qualified && !column.rendered_qualifier.is_empty() {
        format!(
            "{}.{}",
            quote_ident(&column.rendered_qualifier),
            quote_ident(column.output_name())
        )
    } else {
        quote_ident(column.output_name())
    }
}

fn query_columns(query: &QueryPlan) -> Vec<String> {
    uqa_sql::semantics::query_plan_output_columns(query).unwrap_or_default()
}

/// Reconstruct a stored catalog expression with the same literal casts, precedence, and routine visibility as a view definition.
pub fn stored_expression_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    expression: &uqa_sql::ast::Expr,
    pretty: bool,
) -> Result<String, SQLError> {
    let mut dynamic = resolution.clone();
    dynamic.set_lookup_mode(RelationLookupMode::Dynamic);
    let mut bound = resolution.clone();
    bound.set_lookup_mode(RelationLookupMode::Bound);
    let deparser = Deparser {
        output,
        catalog,
        dynamic,
        bound,
        pretty,
        wrap: 0,
        standalone: true,
        indent: true,
        routine: None,
        scan_schema: None,
        aliases: std::cell::OnceCell::new(),
    };
    let expression = uqa_sql::plan::ExpressionPlan::lower(expression.clone());
    deparser.expression(
        &expression.scalar,
        &Scope::default(),
        &expression.subqueries,
    )
}

/// A domain constraint expression, whose value placeholder prints as `VALUE`.
pub fn stored_domain_expression_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    expression: &uqa_sql::ast::Expr,
    pretty: bool,
) -> Result<String, SQLError> {
    let mut dynamic = resolution.clone();
    dynamic.set_lookup_mode(RelationLookupMode::Dynamic);
    let mut bound = resolution.clone();
    bound.set_lookup_mode(RelationLookupMode::Bound);
    let deparser = Deparser {
        output,
        catalog,
        dynamic,
        bound,
        pretty,
        wrap: 0,
        standalone: true,
        indent: true,
        routine: None,
        scan_schema: None,
        aliases: std::cell::OnceCell::new(),
    };
    let scope = Scope {
        columns: vec![Column {
            name: "value".into(),
            rendered_name: None,
            qualifier: String::new(),
            rendered_qualifier: String::new(),
            merged: Some("VALUE".into()),
            result_expression: None,
            range_relation: None,
            inherits_name: false,
            merged_expression: None,
            base: None,
            hidden: false,
        }],
        ..Scope::default()
    };
    let expression = uqa_sql::plan::ExpressionPlan::lower(expression.clone());
    deparser.expression(&expression.scalar, &scope, &expression.subqueries)
}

/// A routine's SQL-standard body as `print_function_sqlbody` prints it: a `RETURN` body's expression without indentation, or each statement of a `BEGIN ATOMIC` body at indentation level one, with the routine's parameters named.
pub fn routine_body_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    def: &uqa_sql::ast::CreateFunction,
    form: uqa_sql::ast::SQLBodyForm,
    statements: &[uqa_sql::ast::Statement],
) -> Result<String, SQLError> {
    let mut dynamic = resolution.clone();
    dynamic.set_lookup_mode(RelationLookupMode::Dynamic);
    let mut bound = resolution.clone();
    bound.set_lookup_mode(RelationLookupMode::Bound);
    let atomic = form == uqa_sql::ast::SQLBodyForm::Atomic;
    let deparser = Deparser {
        output,
        catalog,
        dynamic,
        bound,
        pretty: false,
        wrap: 0,
        standalone: false,
        indent: atomic,
        routine: Some(RoutineNamespace::new(def)?),
        scan_schema: None,
        aliases: std::cell::OnceCell::new(),
    };
    // The body's queries sit below the routine's namespace, so their column references always carry a relation name.
    let scope = Scope {
        indent: usize::from(atomic),
        nested: true,
        ..Scope::default()
    };
    if !atomic {
        let [uqa_sql::ast::Statement::Select(select)] = statements else {
            return Err(SQLError::Internal(format!(
                "RETURN body of `{}` is not one SELECT",
                def.name
            )));
        };
        let [projection] = select.projections.as_slice() else {
            return Err(SQLError::Internal(format!(
                "RETURN body of `{}` selects more than one value",
                def.name
            )));
        };
        let expression = uqa_sql::plan::ExpressionPlan::lower(projection.expr.clone());
        return Ok(format!(
            "RETURN {}",
            deparser.expression(&expression.scalar, &scope, &expression.subqueries)?
        ));
    }
    let mut body = String::from("BEGIN ATOMIC\n");
    for statement in statements {
        let mut statement = statement.clone();
        uqa_sql::routines::merge_columns::render_stored_merge_target_columns(
            &routine_body::StoredMergeColumns {
                catalog,
                resolution: &deparser.bound,
            },
            &mut statement,
        )?;
        let plan = uqa_sql::plan::UnifiedPlan::lower(statement);
        body.push_str(&deparser.statement(&plan, &scope)?);
        body.push_str(";\n");
    }
    body.push_str("END");
    Ok(body)
}

/// A resolved table with its separate SQL range name.
pub(crate) struct ScanSource<'a> {
    pub schema: &'a crate::RowSchema,
    pub block: &'a uqa_sql::plan::QueryBlockPlan,
    pub canonical: &'a str,
    pub qualifier: &'a str,
    pub definition: &'a crate::catalog::CatalogTableSnapshot,
}

/// The scan condition and sort keys share a range namespace, including
/// the alias and verbose qualification of the underlying relation.
pub(crate) struct ScanExpressions<'a> {
    deparser: Deparser<'a>,
    scope: Scope,
}
impl<'a> ScanExpressions<'a> {
    fn deparser(
        output: &'a dyn uqa_sql::expr::EngineHook,
        catalog: &'a CatalogReadView,
        resolution: &RelationNameResolution,
    ) -> Deparser<'a> {
        // An executable scan can still have subqueries in the statement's lookup mode. Only stored definitions always have canonical source names.
        Deparser {
            bound: resolution.clone(),
            ..indented_deparser(Some(output), catalog, resolution, false)
        }
    }

    pub(crate) fn joined(
        output: &'a dyn uqa_sql::expr::EngineHook,
        catalog: &'a CatalogReadView,
        resolution: &RelationNameResolution,
        schema: &'a uqa_sql::RowSchema,
        source: &uqa_sql::plan::SourcePlan,
    ) -> Result<Self, SQLError> {
        let mut deparser = Self::deparser(output, catalog, resolution);
        deparser.scan_schema = Some(schema);
        let mut scope = Scope {
            qualify: true,
            range_table: true,
            ..Scope::default()
        };
        scope.columns = deparser.source_columns(source, &scope)?;
        Ok(Self { deparser, scope })
    }

    /// Within a scan, only references to another input (the parameters
    /// of a nested loop) keep their range name in non-verbose output.
    fn scan_scope(&self, qualifier: &str, verbose: bool) -> Scope {
        let (columns, outer) = self
            .scope
            .columns
            .iter()
            .cloned()
            .partition(|column| column.qualifier == qualifier);
        Scope {
            columns,
            outer,
            qualify: verbose,
            range_table: true,
            ..Scope::default()
        }
    }

    pub(crate) fn local_predicate(
        &self,
        block: &uqa_sql::plan::QueryBlockPlan,
        qualifier: &str,
        term: &ScalarExpr,
        verbose: bool,
        probe: bool,
    ) -> Result<String, SQLError> {
        let scope = self.scan_scope(qualifier, verbose);
        if probe {
            if let ScalarExpr::Binary { op, lhs, rhs } = term {
                if op.uncollated() == uqa_sql::ast::BinaryOp::Equal && lhs.is_literal() {
                    return self
                        .deparser
                        .binary(*op, rhs, lhs, &scope, &block.subqueries);
                }
            }
        }
        self.deparser.expression(term, &scope, &block.subqueries)
    }

    pub(crate) fn joined_column(&self, qualifier: &str, name: &str) -> String {
        self.scope.column(Some(qualifier), name)
    }

    pub(crate) fn join_condition(
        &self,
        op: uqa_sql::ast::BinaryOp,
        first: &ScalarExpr,
        second: &ScalarExpr,
        unqualified: Option<&str>,
    ) -> Result<String, SQLError> {
        let scan = unqualified.map(|name| self.scan_scope(name, false));
        self.deparser
            .binary(op, first, second, scan.as_ref().unwrap_or(&self.scope), &[])
    }

    pub(crate) fn result_output(
        output: &'a dyn uqa_sql::expr::EngineHook,
        catalog: &'a CatalogReadView,
        resolution: &RelationNameResolution,
        block: &uqa_sql::plan::QueryBlockPlan,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Vec<String>>, SQLError> {
        let mut expressions = Self {
            deparser: Self::deparser(output, catalog, resolution),
            scope: Scope::default(),
        };
        if let Some(source) = &block.from {
            let (input, aliases) = source
                .result_input()
                .ok_or_else(|| SQLError::Internal("Result has a physical source".into()))?;
            let qualifier = source.visible_qualifier().unwrap_or_default();
            let names = uqa_sql::semantics::projection_columns(&input.projections);
            let mut columns = sources::source_scope_columns(
                None,
                names,
                (qualifier.into(), qualifier.into()),
                aliases,
            );
            for (column, projection) in columns.iter_mut().zip(&input.projections) {
                control.check()?;
                column.result_expression = Some(expressions.target(input, &projection.expr)?);
            }
            expressions.scope.columns = columns;
        }
        let mut rendered = uqa_core::memory::ProductionVec::new(*control);
        for projection in &block.projections {
            control.check()?;
            if matches!(
                projection.expr,
                ScalarExpr::Star | ScalarExpr::QualifiedStar(_)
            ) {
                for target in
                    statements::expand_stars(std::slice::from_ref(projection), &expressions.scope)
                {
                    rendered.push_produced(
                        control.copy_text(&expressions.target(block, &target.expr)?)?,
                    )?;
                }
            } else {
                rendered.push_produced(
                    control.copy_text(&expressions.target(block, &projection.expr)?)?,
                )?;
            }
        }
        Ok(rendered.finish()?)
    }

    pub(crate) fn new(
        output: &'a dyn uqa_sql::expr::EngineHook,
        catalog: &'a CatalogReadView,
        resolution: &RelationNameResolution,
        source: ScanSource<'a>,
        verbose: bool,
    ) -> Self {
        let mut deparser = Self::deparser(output, catalog, resolution);
        deparser.scan_schema = Some(source.schema);
        let (bound_columns, aliases) = match &source.block.from {
            Some(uqa_sql::plan::SourcePlan::Table {
                bound_columns,
                scan_column_aliases,
                ..
            }) => (bound_columns.as_ref(), scan_column_aliases.as_slice()),
            _ => (None, &[][..]),
        };
        let names = bound_columns.cloned().unwrap_or_else(|| {
            source
                .definition
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect()
        });
        let mut columns = sources::source_scope_columns(
            Some(source.canonical.to_owned()),
            names,
            (source.qualifier.to_owned(), source.qualifier.to_owned()),
            &[],
        );
        // Input references use the bound name. Only their SQL rendering sees
        // the range alias, even if it names a different physical attribute.
        for (column, alias) in columns.iter_mut().zip(aliases) {
            column.rendered_name = Some(alias.clone());
        }
        let scope = Scope {
            columns,
            qualify: verbose,
            range_table: true,
            ..Scope::default()
        };
        Self { deparser, scope }
    }

    /// An exact coercion of a range variable retains the original input
    /// slot. A change of type or type modifier still needs a projection.
    pub(crate) fn target_expression<'e>(&self, expression: &'e ScalarExpr) -> &'e ScalarExpr {
        let Some(schema) = self.deparser.scan_schema else {
            return expression;
        };
        let expression = expression.uncollated();
        let mut base = expression;
        while let ScalarExpr::Cast { expr, .. } = base {
            base = expr.uncollated();
        }
        if std::ptr::eq(base, expression) {
            return expression;
        }
        let Some(source) = crate::order_expression_position(schema, base)
            .and_then(|index| schema.column_type(index))
        else {
            return expression;
        };
        let mut current = expression;
        while let ScalarExpr::Cast { expr, ty, .. } = current {
            if self.deparser.resolved_type(ty).as_ref() != Some(source) {
                return expression;
            }
            current = expr.uncollated();
        }
        base
    }

    /// A standalone range prints bare targets. A statement with initialization
    /// plans keeps each source's range visible in verbose target lists.
    pub(crate) fn into_targets(mut self, qualify: bool) -> Self {
        self.scope.qualify &= qualify;
        self
    }

    pub(crate) fn target(
        &self,
        statement: &uqa_sql::plan::QueryBlockPlan,
        expression: &ScalarExpr,
    ) -> Result<String, SQLError> {
        if let Some(column) = self.scope.whole_row(expression) {
            return Ok(format!("{}.*", quote_ident(&column.rendered_qualifier)));
        }
        self.deparser
            .expression(expression, &self.scope, &statement.subqueries)
    }

    pub(crate) fn input_columns<'s>(
        &'s self,
        fields: Option<&'s [String]>,
    ) -> impl Iterator<Item = String> + 's {
        let heap = fields.is_none().then_some(&self.scope.columns);
        fields
            .into_iter()
            .flatten()
            .map(|name| self.scope.column(None, name))
            .chain(
                heap.into_iter()
                    .flatten()
                    .map(|column| render_column(column, false)),
            )
    }

    pub(crate) fn initialize_scalars(&mut self, count: usize) {
        self.scope.initializers = count;
    }

    pub(crate) fn condition(
        &self,
        statement: &uqa_sql::plan::QueryBlockPlan,
    ) -> Result<Option<String>, SQLError> {
        statement
            .r#where
            .as_ref()
            .map(|condition| {
                self.deparser
                    .expression(condition, &self.scope, &statement.subqueries)
            })
            .transpose()
    }
}

/// A trigger's `WHEN` condition as `pg_get_triggerdef` prints it: `get_rule_expr` over the trigger relation's `old` and `new` entries at the standard indentation, with constants spelled through the catalog.
pub fn trigger_condition_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    condition: &uqa_sql::ast::Expr,
    pretty: bool,
) -> Result<String, SQLError> {
    let expression = uqa_sql::plan::ExpressionPlan::lower(condition.clone());
    indented_deparser(output, catalog, resolution, pretty).expression(
        &expression.scalar,
        &Scope::default(),
        &expression.subqueries,
    )
}

/// A rewrite rule as `make_ruledef` prints it, which always indents: the event and the relation, which `relation` names as the caller qualified it, the condition over the rule's `old` and `new` entries, and each action as `get_query_def` prints it, followed by a semicolon.
pub fn rule_definition(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    definition: &uqa_sql::ast::CreateRule,
    relation: &str,
    pretty: bool,
) -> Result<String, SQLError> {
    let deparser = indented_deparser(output, catalog, resolution, pretty);
    let event = definition.event.sql_name();
    let mut rendered = format!(
        "CREATE RULE {} AS\n    ON {event} TO {relation}",
        quote_ident(&definition.name)
    );
    if let Some(condition) = &definition.condition {
        let expression = uqa_sql::plan::ExpressionPlan::lower(condition.clone());
        rendered.push_str("\n   WHERE ");
        append_context_text(
            &mut rendered,
            &deparser.expression(
                &expression.scalar,
                &Scope::default(),
                &expression.subqueries,
            )?,
        );
    }
    rendered.push_str(" DO ");
    if definition.instead {
        rendered.push_str("INSTEAD ");
    }
    // The actions' range tables hold the rule's `old` and `new` entries, so their column references always carry a relation name.
    let scope = Scope {
        nested: true,
        column_names_visible: true,
        ..Scope::default()
    };
    let action = |statement: &uqa_sql::ast::Statement| {
        deparser.statement(
            &uqa_sql::plan::UnifiedPlan::lower(statement.clone()),
            &scope,
        )
    };
    match definition.actions.as_slice() {
        [] => rendered.push_str("NOTHING;"),
        [statement] => {
            append_context_text(&mut rendered, &action(statement)?);
            rendered.push(';');
        }
        statements => {
            rendered.push('(');
            for statement in statements {
                append_context_text(&mut rendered, &action(statement)?);
                rendered.push_str(";\n");
            }
            rendered.push_str(");");
        }
    }
    Ok(rendered)
}

/// Append deparsed text that may start with `appendContextKeyword`'s line break, which first removes the spaces the buffer ends with.
fn append_context_text(rendered: &mut String, text: &str) {
    if text.starts_with('\n') {
        rendered.truncate(rendered.trim_end_matches(' ').len());
    }
    rendered.push_str(text);
}

/// The deparser of trigger conditions and rewrite rules, which `ruleutils.c` prints with `PRETTYFLAG_INDENT` whether or not the caller asked for pretty output.
fn indented_deparser<'a>(
    output: Option<&'a dyn uqa_sql::expr::EngineHook>,
    catalog: &'a CatalogReadView,
    resolution: &RelationNameResolution,
    pretty: bool,
) -> Deparser<'a> {
    let mut dynamic = resolution.clone();
    dynamic.set_lookup_mode(RelationLookupMode::Dynamic);
    let mut bound = resolution.clone();
    bound.set_lookup_mode(RelationLookupMode::Bound);
    Deparser {
        output,
        catalog,
        dynamic,
        bound,
        pretty,
        wrap: 0,
        standalone: false,
        indent: true,
        routine: None,
        scan_schema: None,
        aliases: std::cell::OnceCell::new(),
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static EXPRESSION_OUTPUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A stored catalog expression as `pg_get_expr` prints it without pretty-printing.
pub fn stored_expression_text(
    output: Option<&dyn uqa_sql::expr::EngineHook>,
    catalog: &CatalogReadView,
    resolution: &RelationNameResolution,
    expression: &uqa_sql::ast::Expr,
) -> Result<String, SQLError> {
    #[cfg(test)]
    EXPRESSION_OUTPUTS.set(EXPRESSION_OUTPUTS.get() + 1);
    stored_expression_definition(output, catalog, resolution, expression, false)
}

/// Whether a stored expression prints as a function call, which needs no parentheses of its own where `PostgreSQL` prints an expression in an index or partition key (`looks_like_function`).
pub fn stored_expression_prints_as_call(expression: &uqa_sql::ast::Expr) -> bool {
    matches!(
        expression,
        uqa_sql::ast::Expr::Func { binding, args, .. }
            if expressions::prints_as_call(binding.as_ref(), args.len())
    )
}
