//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::window_tests::{assert_retirement, read_windowed, WINDOWS};
use crate::{
    ast::{ColumnDef, ForeignKey, TableCheck, TableHierarchy, TableKeyConstraint},
    catalog::{
        image::{self, DefinitionImageReader},
        relation_attributes::DroppedAttribute,
        row_security::TableRowSecurity,
        table_definition::TableDefinition,
        table_metadata::TableMetadata,
    },
    SQLError,
};
use uqa_core::{image_io::ImageDecoder, memory::MemoryBudget, CancellationToken};

fn bytes(mut reader: DefinitionImageReader<'_>) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 127];
    loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    bytes
}

fn verify<T>(
    expected: &[u8],
    create: impl Fn(&MemoryBudget, &CancellationToken) -> Result<ImageDecoder<T, SQLError>, SQLError>,
    output: impl Fn(&T, &MemoryBudget, &CancellationToken) -> Vec<u8>,
) {
    for (width, steps) in WINDOWS {
        let memory = MemoryBudget::new(16 << 20);
        let token = CancellationToken::new();
        let restored = read_windowed(create(&memory, &token).unwrap(), expected, width, steps);
        token.cancel();
        assert_eq!(
            output(&restored, &memory, &CancellationToken::new()),
            expected
        );
        drop(restored);
        assert_eq!(memory.used(), 0);
    }
    assert_retirement(expected, create);
}

#[test]
fn table_definition_input_resumes_original_columns_checks_and_hierarchy() {
    let crate::Statement::CreateTable(table) = crate::compile("CREATE TABLE saved(id integer DEFAULT 17, body text DEFAULT '한글', CHECK (id > 0)) INHERITS(parent)").unwrap().remove(0) else { panic!("table"); };
    let memory = MemoryBudget::new(16 << 20);
    let token = CancellationToken::new();
    let columns = bytes(image::columns_image_reader(&table.columns, &memory, &token).unwrap());
    let checks = bytes(image::table_checks_image_reader(&table.checks, &memory, &token).unwrap());
    let hierarchy =
        bytes(image::table_hierarchy_image_reader(&table.hierarchy, &memory, &token).unwrap());
    drop(table);
    verify(
        &columns,
        TableDefinition::<Vec<ColumnDef>>::image_input,
        |value, memory, token| bytes(image::columns_image_reader(value, memory, token).unwrap()),
    );
    verify(
        &checks,
        TableDefinition::<Vec<TableCheck>>::image_input,
        |value, memory, token| {
            bytes(image::table_checks_image_reader(value, memory, token).unwrap())
        },
    );
    verify(
        &hierarchy,
        TableDefinition::<TableHierarchy>::image_input,
        |value, memory, token| {
            bytes(image::table_hierarchy_image_reader(value, memory, token).unwrap())
        },
    );
}

fn policy_image_fixture() -> TableRowSecurity {
    use crate::ast::RowCommand;
    use crate::catalog::row_security::{
        PolicyRange, PolicyRoles, StoredPolicyPredicate, StoredRowPolicy,
    };
    use uqa_core::catalog_role::RoleIdentity;

    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../node_tree/tests/query_scope/range_sources.json"
    ))
    .unwrap();
    let range = |name: &str| {
        let relation = &fixture["relations"][name];
        PolicyRange {
            name: name.into(),
            relation_oid: serde_json::from_value(relation["oid"].clone()).unwrap(),
            columns: relation["attributes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|attribute| {
                    (!attribute["dropped"].as_bool().unwrap())
                        .then(|| attribute["name"].as_str().unwrap().to_owned())
                })
                .collect(),
        }
    };
    let predicate = |index: usize| {
        let case = &fixture["cases"][index];
        Some(Box::new(StoredPolicyPredicate {
            expression: crate::plpgsql::compile_expression_text(
                case["expression"].as_str().unwrap(),
            )
            .unwrap(),
            catalog_node: case["node"].as_str().unwrap().into(),
            owner: range("entries"),
            dependencies: case["relation_dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| {
                    crate::catalog::dependencies::ObjectAddress::column(
                        range(entry[0].as_str().unwrap()).relation_oid,
                        i32::try_from(entry[1].as_i64().unwrap()).unwrap(),
                    )
                })
                .collect(),
            sources: vec![range("permitted_ids")],
        }))
    };
    let system_attributes = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .position(|case| {
            case["relation_dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry[1].as_i64().unwrap() < 0)
        })
        .unwrap();
    let policies = vec![
        StoredRowPolicy {
            oid: 18_000,
            name: "visible".into(),
            command: None,
            permissive: true,
            roles: PolicyRoles::Public,
            using: predicate(0),
            with_check: None,
        },
        StoredRowPolicy {
            oid: 18_001,
            name: "editable".into(),
            command: Some(RowCommand::Update),
            permissive: false,
            roles: PolicyRoles::Roles(vec![RoleIdentity::BOOTSTRAP]),
            using: predicate(1),
            with_check: predicate(2),
        },
        StoredRowPolicy {
            oid: 18_002,
            name: "system_attributes".into(),
            command: Some(RowCommand::Select),
            permissive: true,
            roles: PolicyRoles::Public,
            using: predicate(system_attributes),
            with_check: None,
        },
    ];
    TableRowSecurity {
        enabled: true,
        forced: true,
        policies,
    }
}

#[test]
fn policy_images_restore_command_scope_roles_and_nested_predicates_across_windows() {
    let security = policy_image_fixture();
    let memory = MemoryBudget::new(16 << 20);
    let token = CancellationToken::new();
    let encoded =
        bytes(image::table_row_security_image_reader(&security, &memory, &token).unwrap());
    let restored =
        TableDefinition::<TableRowSecurity>::read_image(&mut encoded.as_slice(), &memory, &token)
            .unwrap();
    assert_eq!(
        serde_json::to_value(&*restored).unwrap(),
        serde_json::to_value(&security).unwrap()
    );
    drop(restored);
    assert_eq!(memory.used(), 0);
    verify(
        &encoded,
        TableDefinition::<TableRowSecurity>::image_input,
        |value, memory, token| {
            bytes(image::table_row_security_image_reader(value, memory, token).unwrap())
        },
    );
}

#[test]
fn table_metadata_input_resumes_keys_foreign_keys_and_dropped_slots() {
    let crate::Statement::CreateTable(table) = crate::compile("CREATE TABLE saved(id integer PRIMARY KEY, parent integer, FOREIGN KEY(parent) REFERENCES original(id))").unwrap().remove(0) else { panic!("table"); };
    let dropped = vec![DroppedAttribute {
        number: 2,
        type_length: -1,
        type_modifier: -1,
        dimensions: 1,
        by_value: false,
        alignment: "i".into(),
        storage: "x".into(),
        collation: 100,
        identity: "d".into(),
        is_local: false,
        inheritance_count: 3,
    }];
    let memory = MemoryBudget::new(16 << 20);
    let token = CancellationToken::new();
    let keys =
        bytes(image::table_keys_image_reader(&table.key_constraints, &memory, &token).unwrap());
    let foreign =
        bytes(image::foreign_keys_image_reader(&table.foreign_keys, &memory, &token).unwrap());
    let dropped = bytes(image::dropped_attributes_image_reader(&dropped, &memory, &token).unwrap());
    drop(table);
    verify(
        &keys,
        TableMetadata::<Vec<TableKeyConstraint>>::image_input,
        |value, memory, token| bytes(image::table_keys_image_reader(value, memory, token).unwrap()),
    );
    verify(
        &foreign,
        TableMetadata::<Vec<ForeignKey>>::image_input,
        |value, memory, token| {
            bytes(image::foreign_keys_image_reader(value, memory, token).unwrap())
        },
    );
    verify(
        &dropped,
        TableMetadata::<Vec<DroppedAttribute>>::image_input,
        |value, memory, token| {
            bytes(image::dropped_attributes_image_reader(value, memory, token).unwrap())
        },
    );
}
