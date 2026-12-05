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
    cases: Vec<Case>,
    aggregates: Vec<Case>,
    routines: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Case {
    expression: String,
    node: String,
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
            let node = context
                .expression_with_relations(
                    &query.projections[0].expr,
                    Some(&ColumnType::Boolean),
                    fixture,
                )
                .unwrap_or_else(|error| panic!("{}: {error}", case.expression));
            // PostgreSQL prints Datum bytes using the host's C char signedness.
            let expected = crate::catalog::node_tree::parse(&case.node).unwrap();
            assert_eq!(
                node.to_string(),
                expected.to_string(),
                "{}",
                case.expression
            );
        }
    }
}
