//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{oids, AGEBaseType, ColumnType, ProductionControl};
use crate::{
    ast::base::{base_type, literal_base},
    catalog::type_metadata::pg_type_collation_oid,
    schema::composites::type_is_collatable,
};

fn user_domain(name: &str, base: &ColumnType) -> ColumnType {
    let schema = "app";
    ColumnType::domain_with_control(
        schema,
        name,
        oids::qualified_type_oid(schema, name, false),
        None,
        None,
        base,
        &ProductionControl::uncontrolled(),
    )
    .unwrap()
    .into_uncontrolled()
    .unwrap()
}

#[test]
fn graph_types_keep_their_input_and_collation_in_domains_and_arrays() {
    for kind in AGEBaseType::ALL {
        let ty = kind.column_type();
        let wrapped = user_domain("wrapped", &ty);
        assert_eq!(base_type(&wrapped), &ty);
        assert_eq!(literal_base(&wrapped), &ty);
        assert_eq!(AGEBaseType::from_column(&ty), Some(kind));
        assert_eq!(AGEBaseType::from_column(&wrapped), None);
        for input in [ty, wrapped] {
            assert!(!type_is_collatable(&input));
            assert_eq!(pg_type_collation_oid(&input), 0);
            let array = ColumnType::Array(Box::new(input));
            assert_eq!(literal_base(&array), &array);
            assert!(!type_is_collatable(&array));
            assert_eq!(pg_type_collation_oid(&array), 0);
        }
    }
}

#[test]
fn user_domains_with_graph_type_names_follow_their_declared_inputs() {
    for kind in AGEBaseType::ALL {
        let domain = user_domain(kind.name(), &ColumnType::Text);
        assert_eq!(AGEBaseType::from_column(&domain), None);
        assert_eq!(base_type(&domain), &ColumnType::Text);
        assert_eq!(literal_base(&domain), &ColumnType::Text);
        assert!(type_is_collatable(&domain));
        assert_eq!(
            pg_type_collation_oid(&domain),
            pg_type_collation_oid(&ColumnType::Text)
        );
    }
}

#[test]
fn literal_input_preserves_the_precision_of_a_domain_base() {
    let ty = ColumnType::TimestampPrecision(3);
    let domain = user_domain("recorded_at", &ty);
    assert_eq!(base_type(&domain), &ColumnType::Timestamp);
    assert_eq!(literal_base(&domain), &ty);
}

#[test]
fn fixed_domains_supply_the_same_literal_modifiers_and_collations_as_the_catalog() {
    use super::information_schema::{CHARACTER_DATA, TIME_STAMP, YES_OR_NO};
    use crate::catalog::type_metadata::{pg_type_modifier, C_COLLATION_OID, DEFAULT_COLLATION_OID};
    let timestamp = TIME_STAMP.project();
    assert_eq!(
        literal_base(&timestamp),
        &ColumnType::TimestampTzPrecision(2)
    );
    assert_eq!(pg_type_modifier(literal_base(&timestamp)), 2);
    let flag = YES_OR_NO.project();
    assert_eq!(literal_base(&flag), &ColumnType::Varchar(Some(3)));
    assert_eq!(pg_type_modifier(literal_base(&flag)), 7);
    for declaration in [&CHARACTER_DATA, &YES_OR_NO] {
        let system = declaration.project();
        let shadow = user_domain(declaration.name, literal_base(&system));
        for (ty, expected) in [
            (system, i64::from(C_COLLATION_OID)),
            (shadow, DEFAULT_COLLATION_OID),
        ] {
            assert_eq!(pg_type_collation_oid(&ty), expected);
            let array = ColumnType::Array(Box::new(ty));
            assert_eq!(pg_type_collation_oid(&array), expected);
        }
    }
}
