//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::collections::BTreeMap;

use super::super::expressions::{
    select_routine, ExpressionContext, ExpressionRelations, ExpressionRoutines, ExpressionSchema,
    RoutineDeclaration, RoutineIdentity, StoredRangeRelation,
};
use crate::ast::{ColumnDef, CompositeTypeReference};
use crate::catalog::{resolution::RelationKind, type_metadata::builtin_scalar_type};
use crate::expr::composites::{
    CompositeAttribute, CompositeTypeDescriptor, DroppedCompositeAttribute,
};
use crate::schema::ColumnTypeSchema;
use crate::{ColumnType, RowSchema, SQLError, Statement};
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    relations: BTreeMap<String, Relation>,
    renamed: Option<Renamed>,
    cases: Vec<Case>,
    #[serde(default)]
    aggregates: Vec<Case>,
    #[serde(default)]
    routines: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Renamed {
    relations: BTreeMap<String, Relation>,
    output: Vec<[String; 2]>,
}

#[derive(Deserialize)]
struct Case {
    expression: String,
    node: String,
    sql: Option<String>,
    pretty: Option<String>,
}

#[derive(Deserialize)]
struct Relation {
    oid: u32,
    r#type: u32,
    array: u32,
    kind: String,
    attributes: Vec<Attribute>,
}

#[derive(Deserialize)]
struct Attribute {
    name: String,
    number: i16,
    r#type: u32,
    collation: u32,
    dropped: bool,
    length: i64,
    alignment: char,
}

impl ExpressionRelations for Fixture {
    fn range_relation(&self, name: &str) -> Result<StoredRangeRelation, SQLError> {
        let relation = self
            .relations
            .get(name)
            .ok_or_else(|| SQLError::UnknownTable(name.into()))?;
        let kind = RelationKind::Table;
        assert_eq!(relation.kind, kind.catalog_code(false));
        let mut descriptor = CompositeTypeDescriptor {
            relation_oid: relation.oid,
            type_oid: relation.r#type,
            attributes: Vec::new(),
            dropped: Vec::new(),
        };
        for attribute in &relation.attributes {
            if attribute.dropped {
                descriptor.dropped.push(DroppedCompositeAttribute {
                    number: attribute.number,
                    length: attribute.length,
                    alignment: u8::try_from(attribute.alignment).unwrap(),
                });
            } else {
                descriptor.attributes.push(CompositeAttribute {
                    name: attribute.name.clone(),
                    number: attribute.number,
                    ty: builtin_scalar_type(attribute.r#type).unwrap().clone(),
                    collation_oid: Some(attribute.collation),
                });
            }
        }
        Ok(StoredRangeRelation {
            row_type: CompositeTypeReference {
                schema: "public".into(),
                name: name.into(),
                relation_oid: relation.oid,
                oid: relation.r#type,
                array_oid: relation.array,
            },
            descriptor: descriptor.into(),
            kind,
            partitioned: false,
        })
    }
}

struct Routines(super::super::routine_calls::Calls);

impl crate::catalog::node_tree::deparse::ExpressionNames for Fixture {
    fn enclosing_relation(&self) -> Option<&str> {
        Some("entries")
    }

    fn column(&self, number: i64) -> Result<String, SQLError> {
        self.relations["entries"]
            .attributes
            .iter()
            .find(|attr| !attr.dropped && i64::from(attr.number) == number)
            .map(|attr| attr.name.clone())
            .ok_or_else(|| SQLError::UnknownColumn(number.to_string()))
    }

    fn range_relation(
        &self,
        oid: i64,
    ) -> Result<crate::catalog::node_tree::deparse::RangeRelation, SQLError> {
        let (name, relation) = self
            .relations
            .iter()
            .find(|(_, relation)| i64::from(relation.oid) == oid)
            .ok_or_else(|| SQLError::UnknownTable(oid.to_string()))?;
        Ok(crate::catalog::node_tree::deparse::RangeRelation {
            identity: uqa_core::RelationIdentity::new("public", name),
            visible: true,
            columns: relation
                .attributes
                .iter()
                .filter(|attr| !attr.dropped)
                .map(|attr| (attr.number, attr.name.clone()))
                .collect(),
        })
    }

    fn routine(&self, oid: i64) -> Result<Vec<String>, SQLError> {
        super::super::Routines.routine(oid)
    }

    fn type_name(&self, oid: i64, modifier: i64) -> Result<String, SQLError> {
        if let Some((name, _)) = self
            .relations
            .iter()
            .find(|(_, relation)| i64::from(relation.r#type) == oid)
        {
            return Ok(crate::expr::quote_ident(name));
        }
        super::super::Routines.type_name(oid, modifier)
    }
}

impl ExpressionRoutines for Routines {
    fn resolve(
        &self,
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
        call: crate::type_resolution::RoutineCallDescriptor<'_>,
    ) -> Result<RoutineIdentity, SQLError> {
        let parts = crate::parse_regobject_name(name).unwrap();
        if parts.len() > 1 && parts[0] != "pg_catalog" {
            return self.0.resolve(name, binding, call);
        }
        let declarations =
            crate::catalog::builtin_routines::bootstrap_routines_named(parts.last().unwrap())
                .iter()
                .map(|routine| RoutineDeclaration::builtin(routine, |_| None))
                .collect::<Result<Vec<_>, _>>()?;
        select_routine(name, &declarations, call)
    }
}

#[test]
fn stored_ranges_match_physical_attributes_permissions_and_query_levels() {
    let fixture: Fixture = serde_json::from_str(include_str!("range_sources.json")).unwrap();
    check(&fixture, &fixture.cases);
}

#[test]
fn stored_aggregate_calls_match_selected_types_arguments_order_and_query_levels() {
    let fixture: Fixture = serde_json::from_str(include_str!("range_sources.json")).unwrap();
    check(&fixture, &fixture.aggregates);
}

#[test]
fn stored_joins_match_nullable_ranges_merged_columns_and_aliases() {
    let fixture: Fixture = serde_json::from_str(include_str!("joins.json")).unwrap();
    check(&fixture, &fixture.cases);
}

#[test]
fn stored_joins_render_merged_columns_aliases_and_nested_operands() {
    use crate::catalog::node_tree::{deparse, parse};
    let mut fixture: Fixture = serde_json::from_str(include_str!("joins.json")).unwrap();
    let mut renamed = fixture.renamed.take().unwrap();
    assert_eq!(fixture.cases.len(), renamed.output.len());
    for after_rename in [false, true] {
        for (case, renamed) in fixture.cases.iter().zip(&renamed.output) {
            let node = parse(&case.node).unwrap();
            for (index, pretty) in [false, true].into_iter().enumerate() {
                let expected = if after_rename {
                    &renamed[index]
                } else if pretty {
                    case.pretty.as_ref().unwrap()
                } else {
                    case.sql.as_ref().unwrap()
                };
                assert_eq!(
                    deparse::expression(&node, &fixture, pretty).unwrap(),
                    *expected,
                    "{} (renamed = {after_rename}, pretty = {pretty})",
                    case.expression
                );
            }
        }
        if !after_rename {
            std::mem::swap(&mut fixture.relations, &mut renamed.relations);
        }
    }
}

fn check(fixture: &Fixture, cases: &[Case]) {
    let routines = Routines(super::super::routine_calls::Calls::rows(&fixture.routines));
    let outer = fixture.range_relation("entries").unwrap();
    let columns: Vec<_> = outer
        .descriptor
        .attributes
        .iter()
        .map(|a| {
            let mut column = ColumnDef::nullable(a.name.clone(), a.ty.clone());
            column.attribute_number = Some(a.number);
            column.collation_oid = a.collation_oid;
            column
        })
        .collect();
    let row = ColumnType::Composite(outer.row_type);
    let declared = ColumnTypeSchema::with_relation(&columns, "entries", &row).unwrap();
    let physical = RowSchema::with_column_definitions(Some("entries"), &columns)
        .with_relation_row_type("entries", row.clone())
        .unwrap();
    let mut mismatches = Vec::new();
    for schema in [&declared as &dyn ExpressionSchema, &physical] {
        let context = ExpressionContext {
            schema,
            domain_value: None,
            types: None,
            routines: &routines,
        };
        for case in cases {
            let Statement::Select(query) = crate::compile(&format!("SELECT {}", case.expression))
                .unwrap()
                .remove(0)
            else {
                panic!("expected a scalar SELECT");
            };
            let node = match context.expression_with_relations(
                &query.projections[0].expr,
                Some(&ColumnType::Boolean),
                fixture,
            ) {
                Ok(node) => node.to_string(),
                Err(error) => {
                    mismatches.push(format!("{}: {error}", case.expression));
                    continue;
                }
            };
            // PostgreSQL prints Datum bytes using the host's C char signedness.
            let expected = crate::catalog::node_tree::parse(&case.node)
                .unwrap()
                .to_string();
            if node != expected {
                let common = node
                    .chars()
                    .zip(expected.chars())
                    .take_while(|(a, b)| a == b)
                    .count();
                let context = |text: &str| {
                    text.chars()
                        .skip(common.saturating_sub(40))
                        .take(120)
                        .collect::<String>()
                };
                mismatches.push(format!(
                    "{}\nexpected {}\n  actual {}",
                    case.expression,
                    context(&expected),
                    context(&node)
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
