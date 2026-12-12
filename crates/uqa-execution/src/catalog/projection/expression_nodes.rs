//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Supply retained catalog identities to SQL's expression encoder and renderer.

mod routines;
#[cfg(test)]
mod tests;

use uqa_sql::{
    ast::{ColumnDef, Expr},
    catalog::node_tree::{deparse, expressions::ExpressionContext, Field, Node},
    expr::EngineValueCatalog,
    schema::ColumnTypeSchema,
    ColumnType, SQLError,
};

use crate::catalog::{context::CatalogContext, CatalogReadView};

use super::{CatalogOutput, CatalogRequest};

#[cfg(test)]
thread_local! {
    pub(crate) static EXPRESSION_ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn encode_list<'a>(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    columns: &[ColumnDef],
    expressions: impl Iterator<Item = &'a Expr>,
) -> Result<uqa_core::Value, SQLError> {
    let schema = ColumnTypeSchema::new(columns);
    let fields = expressions
        .map(|expr| {
            encode_with_schema(context, catalog, &schema, None, expr, None).map(Field::from)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if fields.is_empty() {
        uqa_core::Value::Null
    } else {
        uqa_core::Value::Str(Field::List(fields).to_string())
    })
}

pub(super) fn encode(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    columns: &[ColumnDef],
    domain: Option<&ColumnType>,
    expression: &Expr,
    expected: Option<&ColumnType>,
) -> Result<Node, SQLError> {
    encode_with_schema(
        context,
        catalog,
        &ColumnTypeSchema::new(columns),
        domain,
        expression,
        expected,
    )
}

fn encode_with_schema(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    schema: &ColumnTypeSchema<'_>,
    domain: Option<&ColumnType>,
    expression: &Expr,
    expected: Option<&ColumnType>,
) -> Result<Node, SQLError> {
    #[cfg(test)]
    EXPRESSION_ENCODINGS.set(EXPRESSION_ENCODINGS.get() + 1);
    let context = CatalogContext {
        catalog,
        ..*context
    };
    ExpressionContext {
        schema,
        domain_value: domain,
        types: Some(context.routines),
        routines: &routines::Routines(&context),
    }
    .expression_with_relations(expression, expected, &context)
}

impl uqa_sql::catalog::node_tree::ExpressionDependencyCatalog for CatalogContext<'_> {
    fn dependency_type(&self, oid: u32) -> Result<Option<ColumnType>, SQLError> {
        Ok(super::resolve_catalog_user_type_by_oid(self, oid))
    }

    fn oid_alias_target_exists(
        &self,
        target: uqa_sql::catalog::dependencies::ObjectAddress,
    ) -> Result<bool, SQLError> {
        super::regtypes::oid_alias_target_exists(self, target.class_id, i64::from(target.object_id))
    }
}

impl uqa_sql::catalog::node_tree::expressions::ExpressionRelations for CatalogContext<'_> {
    fn range_relation(
        &self,
        reference: &str,
    ) -> Result<uqa_sql::catalog::node_tree::expressions::StoredRangeRelation, SQLError> {
        use uqa_sql::catalog::{
            node_tree::expressions::StoredRangeRelation,
            resolution::{bound_relation_identity, RelationKind},
        };
        let identity = bound_relation_identity(reference)?;
        let catalog = self.catalog_read_view();
        let snapshot = catalog.snapshot();
        let (oids, kind, partitioned) = if let Some(table) = snapshot.tables.get(&identity) {
            (
                table.catalog_oids,
                RelationKind::Table,
                table.hierarchy.partition_spec.is_some(),
            )
        } else if let Some(view) = snapshot.definitions.views.get(&identity) {
            (
                view.relation_oids(),
                RelationKind::from(view.definition.kind),
                false,
            )
        } else if let Some(foreign) = snapshot.definitions.foreign_tables.get(&identity) {
            (foreign.relation_oids(), RelationKind::ForeignTable, false)
        } else {
            return Err(SQLError::UnknownTable(reference.into()));
        };
        let row_type = oids.row_type_reference(&identity).ok_or_else(|| {
            SQLError::Internal(format!("missing row type for relation {reference}"))
        })?;
        let descriptor = crate::catalog::composite_type::relations::descriptor(self, row_type.oid)?
            .ok_or_else(|| {
                SQLError::Internal(format!("missing descriptor for relation {reference}"))
            })?;
        Ok(StoredRangeRelation {
            row_type,
            descriptor,
            kind,
            partitioned,
        })
    }
}

impl CatalogContext<'_> {
    /// Bind a table-owned policy predicate to the same snapshot as its row type, ranges and routines.
    pub fn bind_policy_predicate(
        &self,
        owner: &uqa_core::RelationIdentity,
        expression: Expr,
    ) -> Result<uqa_sql::catalog::row_security::StoredPolicyPredicate, SQLError> {
        let catalog = self.catalog_read_view();
        let context = CatalogContext {
            catalog: &catalog,
            ..*self
        };
        let table = catalog
            .snapshot()
            .tables
            .get(owner)
            .ok_or_else(|| SQLError::UnknownTable(owner.qualified_name()))?;
        let row_type = table
            .catalog_oids
            .row_type_reference(owner)
            .map(ColumnType::Composite)
            .ok_or_else(|| SQLError::Internal("policy owner has no row type".into()))?;
        uqa_sql::catalog::row_security::StoredPolicyPredicate::bind(
            expression,
            owner,
            &ExpressionContext {
                schema: &ColumnTypeSchema::with_relation_attributes(
                    &table.columns,
                    &owner.name,
                    &row_type,
                    &uqa_sql::schema::columns::SystemAttribute::ROW_ATTRIBUTES,
                )?,
                domain_value: None,
                types: Some(context.routines),
                routines: &routines::Routines(&context),
            },
            &context,
        )
    }

    /// Select the current identity and numbered live attributes for a stored range-table OID.
    pub fn stored_range_by_oid(&self, oid: i64) -> Result<deparse::RangeRelation, SQLError> {
        let identity = super::regtypes::relation_identity_by_oid(self, oid)?
            .ok_or_else(|| SQLError::Internal(format!("unknown catalog relation OID {oid}")))?;
        let catalog = self.catalog_read_view();
        let mut resolution = self.session_execution_view().relation_name_resolution();
        resolution.set_lookup_mode(crate::catalog::RelationLookupMode::Dynamic);
        let columns = relation_columns(self, &catalog, &resolution, &identity)?
            .ok_or_else(|| SQLError::UnknownTable(identity.qualified_name()))?;
        Ok(deparse::RangeRelation {
            visible: catalog.relation_is_visible(&resolution, &identity)?,
            columns: uqa_sql::catalog::relation_attributes::column_names(&columns)?,
            identity,
        })
    }
}

pub(super) fn constraint_node(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    constraint: &super::helpers::constraints::ConstraintCatalogRow,
    request: &CatalogRequest,
    selected: Option<&crate::catalog::CatalogTableSnapshot>,
) -> Result<Option<Node>, SQLError> {
    let Some(expression) = constraint.expression.as_ref().filter(|_| {
        request.includes("conbin") && request.matches_name("conname", &constraint.name)
    }) else {
        return Ok(None);
    };
    let identity = uqa_core::RelationIdentity::new(&constraint.schema, &constraint.table);
    if let Some(table) = selected {
        return table_predicate(context, catalog, &identity, table, expression).map(Some);
    }
    let (columns, row_type) = constraint_scope(catalog, constraint)?;
    encode_with_schema(
        context,
        catalog,
        &ColumnTypeSchema::with_relation(columns, &constraint.table, &row_type)?,
        None,
        expression,
        Some(&ColumnType::Boolean),
    )
    .map(Some)
}

/// Encode a Boolean predicate against the actual table row type and physical attribute numbers.
pub(super) fn table_predicate(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    relation: &uqa_core::RelationIdentity,
    table: &crate::catalog::CatalogTableSnapshot,
    expression: &Expr,
) -> Result<Node, SQLError> {
    let row_type = table
        .catalog_oids
        .row_type_reference(relation)
        .map(ColumnType::Composite)
        .ok_or_else(|| SQLError::Internal("table predicate relation has no row type".into()))?;
    encode_with_schema(
        context,
        catalog,
        &ColumnTypeSchema::with_relation(&table.columns, &relation.name, &row_type)?,
        None,
        expression,
        Some(&ColumnType::Boolean),
    )
}

pub(super) fn default_node(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    columns: &[ColumnDef],
    expression: &Expr,
    target: &ColumnType,
) -> Result<Node, SQLError> {
    #[cfg(test)]
    EXPRESSION_ENCODINGS.set(EXPRESSION_ENCODINGS.get() + 1);
    let context = CatalogContext {
        catalog,
        ..*context
    };
    ExpressionContext {
        schema: &ColumnTypeSchema::new(columns),
        domain_value: None,
        types: Some(context.routines),
        routines: &routines::Routines(&context),
    }
    .assignment(expression, target)
}

pub(super) fn constraint_text(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    constraint: &super::helpers::constraints::ConstraintCatalogRow,
    pretty: bool,
) -> Result<String, SQLError> {
    let (columns, row_type) = constraint_scope(catalog, constraint)?;
    let expression = constraint
        .expression
        .as_ref()
        .ok_or_else(|| SQLError::Internal("CHECK constraint has no expression".into()))?;
    let node = encode_with_schema(
        context,
        catalog,
        &ColumnTypeSchema::with_relation(columns, &constraint.table, &row_type)?,
        None,
        expression,
        Some(&ColumnType::Boolean),
    )?;
    render_with_relation(
        &CatalogContext {
            catalog,
            ..*context
        },
        columns,
        Some(&constraint.table),
        &node.into(),
        pretty,
    )
}

pub(super) fn domain_node(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    domain: &uqa_sql::catalog::domain::StoredDomain,
    expression: &Expr,
) -> Result<Node, SQLError> {
    let value = ColumnDef::nullable("value", domain.definition.base.clone());
    encode(
        context,
        catalog,
        &[value],
        Some(&domain.definition.base),
        expression,
        Some(&ColumnType::Boolean),
    )
}

fn constraint_scope<'a>(
    catalog: &'a CatalogReadView,
    constraint: &super::helpers::constraints::ConstraintCatalogRow,
) -> Result<(&'a [ColumnDef], ColumnType), SQLError> {
    let identity = uqa_core::RelationIdentity::new(&constraint.schema, &constraint.table);
    let name = identity.qualified_name();
    let (columns, oids) = if let Some(table) = catalog.snapshot().tables.get(&identity) {
        (table.columns.as_slice(), table.catalog_oids)
    } else if let Some(table) = catalog.snapshot().definitions.foreign_tables.get(&identity) {
        (table.columns.as_slice(), table.relation_oids())
    } else {
        return Err(SQLError::UnknownTable(name));
    };
    let row_type = oids
        .row_type_reference(&identity)
        .map(ColumnType::Composite)
        .ok_or_else(|| SQLError::Internal(format!("CHECK relation `{name}` has no row type")))?;
    Ok((columns, row_type))
}

pub(super) fn relation_columns<'a>(
    context: &CatalogContext<'_>,
    catalog: &'a CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    identity: &uqa_core::RelationIdentity,
) -> Result<Option<std::borrow::Cow<'a, [ColumnDef]>>, SQLError> {
    use std::borrow::Cow;
    let name = identity.qualified_name();
    if let Some(table) = catalog.table(resolution, &name)? {
        return Ok(Some(Cow::Borrowed(&table.columns)));
    }
    if let Some(table) = catalog.snapshot().definitions.foreign_tables.get(identity) {
        return Ok(Some(Cow::Borrowed(&table.columns)));
    }
    if let Some(view) = catalog.snapshot().definitions.views.get(identity) {
        return super::helpers::views::view_columns_for(context, catalog, resolution, view)
            .map(|columns| Some(Cow::Owned(columns)));
    }
    Ok(
        crate::catalog::schema::virtual_relation_schema(catalog, resolution, &name)?.map(
            |schema| {
                Cow::Owned(
                    schema
                        .into_iter()
                        .map(|(name, ty)| ColumnDef::nullable(name, ty))
                        .collect(),
                )
            },
        ),
    )
}

pub(super) fn render(
    context: &CatalogContext<'_>,
    columns: &[ColumnDef],
    value: &Field,
    pretty: bool,
) -> Result<String, SQLError> {
    render_with_relation(context, columns, None, value, pretty)
}

pub(super) fn render_with_relation(
    context: &CatalogContext<'_>,
    columns: &[ColumnDef],
    relation: Option<&str>,
    value: &Field,
    pretty: bool,
) -> Result<String, SQLError> {
    let (_, setting) = context.session.show_parameter("IntervalStyle")?;
    let style = uqa_sql::semantics::parameters::intervalstyle::style(&setting)
        .ok_or_else(|| SQLError::Internal("invalid session IntervalStyle".into()))?;
    let _interval_style = uqa_sql::expr::IntervalStyleScope::enter(style);
    let output = CatalogOutput(*context);
    let values = EngineValueCatalog(&output);
    deparse::expression(
        value,
        &Names {
            context,
            columns,
            relation,
            values: &values,
        },
        pretty,
    )
}

struct Names<'a, 'b> {
    context: &'a CatalogContext<'b>,
    columns: &'a [ColumnDef],
    relation: Option<&'a str>,
    values: &'a dyn uqa_sql::expr::SQLValueCatalog,
}

impl deparse::ExpressionNames for Names<'_, '_> {
    fn enclosing_relation(&self) -> Option<&str> {
        self.relation
    }

    fn range_relation(&self, oid: i64) -> Result<deparse::RangeRelation, SQLError> {
        self.context.stored_range_by_oid(oid)
    }
    fn column(&self, attribute: i64) -> Result<String, SQLError> {
        uqa_sql::catalog::relation_attributes::column_by_number(self.columns, attribute)
            .map(|column| column.name.clone())
            .ok_or_else(|| SQLError::Internal(format!("invalid attnum {attribute} for relation")))
    }

    fn routine(&self, oid: i64) -> Result<Vec<String>, SQLError> {
        super::regtypes::routine_name_parts(self.context, oid)?
            .ok_or_else(|| SQLError::Internal(format!("unknown catalog routine OID {oid}")))
    }

    fn type_name(&self, oid: i64, modifier: i64) -> Result<String, SQLError> {
        match super::format_type_value(
            self.context,
            &[uqa_core::Value::Int(oid), uqa_core::Value::Int(modifier)],
        )? {
            uqa_core::Value::Str(name) => Ok(name),
            _ => Err(SQLError::Internal(format!(
                "unknown catalog type OID {oid}"
            ))),
        }
    }

    fn value_catalog(&self) -> Option<&dyn uqa_sql::expr::SQLValueCatalog> {
        Some(self.values)
    }

    fn standard_conforming_strings(&self) -> Result<bool, SQLError> {
        self.context
            .session
            .show_parameter("standard_conforming_strings")
            .map(|(_, setting)| setting == "on")
    }
}
