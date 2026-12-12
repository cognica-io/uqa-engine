//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publication catalogs use the same resolved relation, column and filter identities as writes.

use super::super::{
    expression_nodes,
    helpers::rows::{bool_value, catalog_array, catalog_int2vector, int_value, row, str_value},
    CatalogRequest, VirtualRelation,
};
use crate::catalog::{
    context::CatalogContext,
    publications::membership::{effective, Membership},
    CatalogReadView, CatalogTableSnapshot,
};
use uqa_core::{RelationIdentity, Value};
use uqa_sql::{
    catalog::{
        node_tree::Field, publications::StoredPublication, relation_attributes::column_number,
    },
    ResultRow, SQLError,
};

pub(in crate::catalog::projection) fn rows(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    request: &CatalogRequest,
    relation: VirtualRelation,
) -> Result<Option<Vec<ResultRow>>, SQLError> {
    Ok(Some(match relation {
        VirtualRelation::PgPublication => definitions(catalog),
        VirtualRelation::PgPublicationRel => relations(context, catalog, request)?,
        VirtualRelation::PgPublicationNamespace => namespaces(catalog),
        VirtualRelation::PgPublicationTables => tables(context, catalog, request)?,
        _ => return Ok(None),
    }))
}

fn definitions(catalog: &CatalogReadView) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .publications
        .iter()
        .map(|(name, p)| {
            row([
                ("oid", int_value(i64::from(p.oid.get()))),
                ("pubname", str_value(name)),
                ("pubowner", int_value(p.owner.oid)),
                ("puballtables", bool_value(p.all_tables)),
                (
                    "pubinsert",
                    bool_value(p.actions.contains(uqa_sql::ast::TriggerEvent::Insert)),
                ),
                (
                    "pubupdate",
                    bool_value(p.actions.contains(uqa_sql::ast::TriggerEvent::Update)),
                ),
                (
                    "pubdelete",
                    bool_value(p.actions.contains(uqa_sql::ast::TriggerEvent::Delete)),
                ),
                (
                    "pubtruncate",
                    bool_value(p.actions.contains(uqa_sql::ast::TriggerEvent::Truncate)),
                ),
                ("pubviaroot", bool_value(p.via_root)),
                (
                    "pubgencols",
                    str_value(if p.stored_generated { "s" } else { "n" }),
                ),
            ])
        })
        .collect()
}

fn namespaces(catalog: &CatalogReadView) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .publications
        .values()
        .flat_map(|p| {
            p.schemas.iter().map(|m| {
                row([
                    ("oid", int_value(i64::from(m.oid.get()))),
                    ("pnpubid", int_value(i64::from(p.oid.get()))),
                    ("pnnspid", int_value(i64::from(m.namespace.get()))),
                ])
            })
        })
        .collect()
}

fn attributes(numbers: &[i16]) -> Result<Value, SQLError> {
    if numbers.is_empty() {
        return Ok(Value::Null);
    }
    catalog_int2vector(
        numbers.iter().map(|&n| int_value(i64::from(n))).collect(),
        "pg_publication_rel.prattrs",
    )
}

fn relations(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    request: &CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for p in catalog.snapshot().definitions.publications.values() {
        for t in &p.tables {
            let oid = i64::from(t.relation.get());
            let qual = if let Some(expr) = t.filter.as_ref().filter(|_| request.includes("prqual"))
            {
                let name = super::relation_identity_for_oid(catalog, oid)?.ok_or_else(|| {
                    SQLError::Internal(format!("cache lookup failed for relation {oid}"))
                })?;
                let table = catalog
                    .snapshot()
                    .tables
                    .get(&name)
                    .ok_or_else(|| SQLError::UnknownTable(name.qualified_name()))?;
                str_value(
                    expression_nodes::table_predicate(context, catalog, &name, table, expr)?
                        .to_string(),
                )
            } else {
                Value::Null
            };
            rows.push(row([
                ("oid", int_value(i64::from(t.oid.get()))),
                ("prpubid", int_value(i64::from(p.oid.get()))),
                ("prrelid", int_value(oid)),
                ("prqual", qual),
                ("prattrs", attributes(&t.columns)?),
            ]));
        }
    }
    Ok(rows)
}

struct PublishedRelation<'a> {
    name: &'a RelationIdentity,
    table: &'a CatalogTableSnapshot,
    selection: Membership<'a>,
}

impl PublishedRelation<'_> {
    fn columns<T>(&self, mut emit: impl FnMut(i16, &str) -> T) -> Result<Vec<T>, SQLError> {
        let mut cols = Vec::new();
        for (pos, c) in self.table.columns.iter().enumerate() {
            let number = column_number(c, pos)?;
            if self.selection.publishes_column(c, number) {
                cols.push(emit(number, &c.name));
            }
        }
        Ok(cols)
    }

    fn predicate(
        &self,
        context: &CatalogContext<'_>,
        catalog: &CatalogReadView,
    ) -> Result<Option<Field>, SQLError> {
        self.selection
            .declared
            .and_then(|t| t.filter.as_ref())
            .map(|f| {
                expression_nodes::table_predicate(context, catalog, self.name, self.table, f)
                    .map(Field::from)
            })
            .transpose()
    }
}

fn visit_tables(
    catalog: &CatalogReadView,
    definition: &StoredPublication,
    mut emit: impl FnMut(PublishedRelation<'_>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    for (name, table) in catalog.snapshot().tables.iter() {
        if let Some(selection) = effective(catalog, name, table, definition)? {
            emit(PublishedRelation {
                name,
                table,
                selection,
            })?;
        }
    }
    Ok(())
}

fn tables(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    request: &CatalogRequest,
) -> Result<Vec<ResultRow>, SQLError> {
    let mut rows = Vec::new();
    for (name, definition) in catalog.snapshot().definitions.publications.iter() {
        visit_tables(catalog, definition, |relation| {
            let names = if request.includes("attnames") {
                relation.columns(|_, n| str_value(n))?
            } else {
                Vec::new()
            };
            let filter = if request.includes("rowfilter") {
                relation
                    .predicate(context, catalog)?
                    .map(|node| {
                        expression_nodes::render(context, &relation.table.columns, &node, false)
                            .map(str_value)
                    })
                    .transpose()?
            } else {
                None
            };
            rows.push(row([
                ("pubname", str_value(name)),
                ("schemaname", str_value(&relation.name.schema)),
                ("tablename", str_value(&relation.name.name)),
                (
                    "attnames",
                    if names.is_empty() {
                        Value::Null
                    } else {
                        catalog_array(names, "pg_publication_tables.attnames")?
                    },
                ),
                ("rowfilter", filter.unwrap_or(Value::Null)),
            ]));
            Ok(())
        })?;
    }
    Ok(rows)
}

/// A variadic call preserves repeated publications. When any publication selects
/// a partition root, omit its descendants across the combined result.
pub fn publication_table_rows(
    context: &CatalogContext<'_>,
    arguments: &[(Option<String>, Value)],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    use crate::catalog::publications::{
        membership::{ancestors, direct},
        missing,
    };
    use uqa_core::memory::ProductionVec;
    let catalog = context.catalog_read_view();
    let mut selected = ProductionVec::new(*control);
    let mut append = |value: &Value| -> Result<(), SQLError> {
        control.check()?;
        let name = match value {
            Value::Str(n) => n.as_ref(),
            Value::Null => {
                return Err(SQLError::Routine {
                    sqlstate: "22004".into(),
                    message: "null array element not allowed in this context".into(),
                })
            }
            _ => {
                return Err(SQLError::TypeMismatch(
                    "publication name must be text".into(),
                ))
            }
        };
        let row = catalog
            .snapshot()
            .definitions
            .publications
            .get(name)
            .ok_or_else(|| missing(name))?;
        selected.push_copy(row)?;
        Ok(())
    };
    for (_, value) in arguments {
        if let Value::Array(array) = value {
            let mut elements = array.elements_with_control(control)?;
            while let Some(element) = elements.next_element()? {
                append(element)?;
            }
        } else {
            append(value)?;
        }
    }
    let selected = selected.finish()?;
    let mut rows = ProductionVec::new(*control);
    for definition in selected.iter() {
        visit_tables(&catalog, definition, |relation| {
            control.check()?;
            if relation.table.hierarchy.is_partition() {
                for parent in ancestors(&catalog, relation.name)? {
                    let root = catalog
                        .snapshot()
                        .tables
                        .get(&parent)
                        .ok_or_else(|| SQLError::UnknownTable(parent.qualified_name()))?;
                    for other in selected.iter().filter(|p| p.via_root) {
                        control.check()?;
                        if direct(&catalog, &parent, root, other)?.is_some() {
                            return Ok(());
                        }
                    }
                }
            }
            let numbers = relation.columns(|n, _| n)?;
            let predicate = relation
                .predicate(context, &catalog)?
                .map_or(Value::Null, |node| str_value(node.to_string()));
            let mut values = ProductionVec::new(*control);
            for value in [
                int_value(i64::from(definition.oid.get())),
                int_value(i64::from(relation.table.catalog_oids.relation)),
                attributes(&numbers)?,
                predicate,
            ] {
                values.push_produced(control.copy_value(&value)?)?;
            }
            rows.push_produced(values.finish()?)?;
            Ok(())
        })?;
    }
    let (rows, lease) = rows.finish()?.into_parts();
    Ok(crate::SQLRowStream::new(rows.into_iter().map(
        move |values| {
            let _lease = &lease;
            Ok(crate::PhysicalRow::from_values(values))
        },
    )))
}

pub(crate) fn relation_publishable(
    context: &CatalogContext<'_>,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    match arguments {
        [Value::Null] => Ok(Value::Null),
        [Value::Int(oid)] => {
            let catalog = context.catalog_read_view();
            let Some(name) = super::relation_identity_for_oid(&catalog, *oid)? else {
                return Ok(Value::Null);
            };
            Ok(Value::Bool(
                catalog.snapshot().tables.get(&name).is_some_and(|table| {
                    i64::from(table.catalog_oids.relation) == *oid
                        && crate::catalog::publications::membership::publishable(table)
                }),
            ))
        }
        _ => Err(SQLError::TypeMismatch(
            "publication lookup requires a relation OID".into(),
        )),
    }
}
