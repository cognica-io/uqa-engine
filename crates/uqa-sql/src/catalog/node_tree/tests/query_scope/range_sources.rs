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
use crate::catalog::dependencies::ObjectAddress;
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
    relation_dependencies: Vec<(String, i32)>,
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

impl crate::catalog::node_tree::ExpressionDependencyCatalog for Fixture {
    fn dependency_type(&self, oid: u32) -> Result<Option<ColumnType>, SQLError> {
        let relation = self
            .relations
            .iter()
            .find(|(_, relation)| relation.r#type == oid);
        relation
            .map(|(name, _)| {
                self.range_relation(name)
                    .map(|relation| ColumnType::Composite(relation.row_type))
            })
            .transpose()
    }

    fn oid_alias_target_exists(&self, target: ObjectAddress) -> Result<bool, SQLError> {
        Ok(self.relations.values().any(|relation| {
            ObjectAddress::whole(crate::catalog::dependencies::RELATION_CLASS, relation.oid)
                == target
        }))
    }
}

impl ExpressionRelations for Fixture {
    fn range_relation(&self, name: &str) -> Result<StoredRangeRelation, SQLError> {
        let identity =
            uqa_core::RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        let relation = self
            .relations
            .get(&identity.name)
            .filter(|_| identity.schema == "public")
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
                schema: identity.schema,
                name: identity.name,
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

fn owner_columns(fixture: &Fixture) -> (Vec<ColumnDef>, ColumnType) {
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
    (columns, ColumnType::Composite(outer.row_type))
}

fn check(fixture: &Fixture, cases: &[Case]) {
    let routines = Routines(super::super::routine_calls::Calls::rows(&fixture.routines));
    let (columns, row) = owner_columns(fixture);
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
            let predicate = match crate::catalog::row_security::StoredPolicyPredicate::bind(
                query.projections.into_iter().next().unwrap().expr,
                &uqa_core::RelationIdentity::new("public", "entries"),
                &context,
                fixture,
            ) {
                Ok(predicate) => predicate,
                Err(error) => {
                    mismatches.push(format!("{}: {error}", case.expression));
                    continue;
                }
            };
            for range in std::iter::once(&predicate.owner).chain(&predicate.sources) {
                let relation = fixture.range_relation(&range.name).unwrap();
                assert_eq!(range.relation_oid, relation.descriptor.relation_oid);
                assert_eq!(
                    range.columns.len(),
                    usize::try_from(relation.descriptor.physical_width()).unwrap()
                );
                for attribute in &relation.descriptor.attributes {
                    assert_eq!(
                        range.columns[usize::try_from(attribute.number - 1).unwrap()].as_ref(),
                        Some(&attribute.name)
                    );
                }
                for dropped in &relation.descriptor.dropped {
                    assert_eq!(
                        range.columns[usize::try_from(dropped.number - 1).unwrap()],
                        None
                    );
                }
            }
            let mut actual: Vec<_> = predicate
                .dependencies
                .iter()
                .copied()
                .filter(|address| address.class_id == crate::catalog::dependencies::RELATION_CLASS)
                .collect();
            let mut expected: Vec<_> = case
                .relation_dependencies
                .iter()
                .map(|(name, number)| ObjectAddress::column(fixture.relations[name].oid, *number))
                .collect();
            actual.sort_unstable();
            expected.sort_unstable();
            assert_eq!(actual, expected, "{}", case.expression);
            let node = predicate.catalog_node;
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

#[test]
fn stored_policy_ranges_keep_their_selected_objects_and_aliased_slots_after_rename() {
    use crate::catalog::{
        node_tree::deparse::ExpressionNames, row_security::StoredPolicyPredicate,
        stored_ast::visit_expression_sources,
    };
    use uqa_core::memory::{MemoryBudget, ProductionControl};
    use uqa_core::{CancellationToken, RelationIdentity};

    let mut fixture: Fixture = serde_json::from_str(include_str!("joins.json")).unwrap();
    let (columns, row) = owner_columns(&fixture);
    let schema = ColumnTypeSchema::with_relation(&columns, "entries", &row).unwrap();
    let routines = Routines(super::super::routine_calls::Calls::rows(&fixture.routines));
    let context = ExpressionContext {
        schema: &schema,
        domain_value: None,
        types: None,
        routines: &routines,
    };
    let expression = crate::plpgsql::compile_expression_text(
        "EXISTS (SELECT key FROM left_ids AS l(key) JOIN right_ids AS r(key) USING (key) WHERE key = entries.id)"
    ).unwrap();
    let predicate = StoredPolicyPredicate::bind(
        expression,
        &RelationIdentity::new("public", "entries"),
        &context,
        &fixture,
    )
    .unwrap();
    let original_node = predicate.node().unwrap();

    // Reuse the old relation name for another object after both join keys are renamed.
    fixture.relations = fixture.renamed.take().unwrap().relations;
    let replacement = fixture.relations.remove("standalone_values").unwrap();
    fixture.relations.insert("left_ids".into(), replacement);

    let memory = MemoryBudget::new(4 << 20);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&memory, &cancellation, &cancellation);
    check_renamed_policy_owner(&fixture, &predicate.owner, &control);
    let (mut expression, lease) = predicate
        .execution_expression(
            |oid| ExpressionNames::range_relation(&fixture, i64::from(oid)),
            &control,
        )
        .unwrap()
        .into_parts();
    let mut sources = Vec::new();
    visit_expression_sources(&mut expression, &control, &mut |source| {
        if let crate::ast::FromClause::Table {
            name,
            qualifier,
            alias,
            bound_columns,
            column_aliases,
            ..
        } = source
        {
            sources.push((
                name.clone(),
                qualifier.clone(),
                alias.clone(),
                bound_columns.clone().unwrap(),
                column_aliases.clone(),
            ));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        sources,
        [
            (
                "public.lookup_ids".into(),
                "left_ids".into(),
                Some("l".into()),
                vec!["tenant_key".into(), "caption".into()],
                vec!["key".into(), "x".into()]
            ),
            (
                "public.right_ids".into(),
                "right_ids".into(),
                Some("r".into()),
                vec!["partner_key".into(), "y".into()],
                vec!["key".into(), "y".into()]
            ),
        ]
    );
    assert_eq!(predicate.node().unwrap(), original_node);
    drop((expression, lease));
    assert_eq!(memory.used(), 0);
    cancellation.cancel();
    assert!(predicate
        .execution_expression(|_| panic!("cancelled before catalog lookup"), &control)
        .is_err());
}

fn check_renamed_policy_owner(
    fixture: &Fixture,
    range: &crate::catalog::row_security::PolicyRange,
    control: &uqa_core::memory::ProductionControl<'_>,
) {
    use crate::catalog::node_tree::deparse::ExpressionNames;
    use uqa_core::RelationIdentity;
    // A new column takes the old spelling. Its physical number is different.
    let mut owner =
        ExpressionNames::range_relation(fixture, i64::from(range.relation_oid)).unwrap();
    owner.identity = RelationIdentity::new("public", "renamed_entries");
    owner.columns = vec![(1, "value".into()), (2, "id".into())];
    let mut live_columns = vec![
        ColumnDef::nullable("value", ColumnType::Integer),
        ColumnDef::nullable("id", ColumnType::Text),
    ];
    for (position, column) in live_columns.iter_mut().enumerate() {
        column.attribute_number = Some(i16::try_from(position + 1).unwrap());
    }
    let live = RowSchema::with_column_definitions(Some(&owner.identity.name), &live_columns);
    let old = range
        .bind_row(&owner, control)
        .unwrap()
        .unwrap()
        .row_schema(&live, control)
        .unwrap();
    assert_eq!(
        old.qualified_position("entries", "id")
            .and_then(|at| old.physical_slot(at)),
        Some(0)
    );
    assert_eq!(old.column_type(0), Some(&ColumnType::Integer));
}
