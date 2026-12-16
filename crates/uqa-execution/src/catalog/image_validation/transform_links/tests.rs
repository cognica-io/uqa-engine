//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::image_validation::tests::{snapshot, windows_until_rejected};
use uqa_core::{catalog_role::RoleIdentity, memory::RetainedValue};
use uqa_sql::{
    ast::RoutineAttributeClauses,
    catalog::transforms::Transform,
    routines::{RoutineBody, SQLUserFunction},
};

fn assert_rejected(view: &CatalogReadView, diagnostic: &str) {
    let memory = MemoryBudget::new(1 << 20);
    let error = validate_catalog(view, &memory, &CancellationToken::new()).unwrap_err();
    assert!(error.to_string().contains(diagnostic), "{error}");
    assert_eq!(memory.used(), 0);
    windows_until_rejected(view, 1, diagnostic);
}

#[test]
fn restored_transforms_require_a_defined_target_language_and_typed_support_function() {
    for (target, language, procedure, diagnostic) in [
        (28_000, 14, 28_002, "invalid target type 28000"),
        (2281, 14, 28_002, "invalid target type 2281"),
        (13_310, 14, 28_002, "invalid target type 13310"),
        (3802, 28_001, 28_002, "references missing language 28001"),
        (
            3802,
            14,
            28_002,
            "references missing support function 28002",
        ),
        (
            3802,
            14,
            1397,
            "return data type of FROM SQL function must be internal",
        ),
    ] {
        let mut source = snapshot();
        let (key, row) =
            Transform::from_durable_oids([30_000, target, language, procedure, 0]).unwrap();
        RetainedValue::make_mut(&mut source.definitions.transforms)
            .insert(key, row)
            .unwrap();
        assert_rejected(&CatalogReadView::new(source), diagnostic);
    }
}

#[test]
fn stored_routines_require_each_transform_in_their_own_language() {
    let mut source = snapshot();
    let uqa_sql::Statement::CreateFunction(mut routine) =
        uqa_sql::compile("CREATE FUNCTION f() RETURNS integer LANGUAGE sql AS 'SELECT 1'")
            .unwrap()
            .remove(0)
    else {
        panic!("routine declaration");
    };
    routine.name = "public.f".into();
    routine.object_id = Some([7; 16]);
    routine.catalog_revision = Some([8; 16]);
    routine.catalog_oid = Some(28_000);
    routine.owner = Some(RoleIdentity::BOOTSTRAP);
    routine.attribute_clauses = RoutineAttributeClauses::default();
    routine.transform_type_oids = vec![3802];
    RetainedValue::make_mut(&mut source.definitions.sql_user_functions)
        .insert(
            routine.name.clone(),
            vec![SQLUserFunction::new(*routine, RoutineBody::Source).shared()],
        )
        .unwrap();
    assert_rejected(
        &CatalogReadView::new(source),
        "missing transform for type 3802 in language sql",
    );
}

#[test]
fn restored_casts_require_declared_types_and_valid_procedures() {
    use std::num::NonZeroU32;
    use uqa_sql::{
        ast::CastContext,
        catalog::{
            casts::{CastKey, StoredCast},
            operators::OperandType,
        },
    };
    let text = OperandType::Text as u32;
    let integer = OperandType::Int4 as u32;
    let bigint = OperandType::Int8 as u32;
    let procedure = CastConversion::Function {
        oid: NonZeroU32::new(81_011).unwrap(),
        arguments: 1,
    };
    for (source, target, conversion, diagnostic) in [
        (
            81_001,
            text,
            CastConversion::InputOutput,
            "invalid type 81001",
        ),
        (
            text,
            81_002,
            CastConversion::InputOutput,
            "invalid type 81002",
        ),
        (
            text,
            integer,
            CastConversion::Binary,
            "not physically compatible",
        ),
        (
            integer,
            bigint,
            CastConversion::InputOutput,
            "conflicts with a built-in cast",
        ),
        (
            text,
            integer,
            procedure,
            "references missing procedure 81011",
        ),
    ] {
        let mut image = snapshot();
        let key = CastKey::new(source, target).unwrap();
        let row = StoredCast {
            oid: NonZeroU32::new(81_010).unwrap(),
            conversion,
            context: CastContext::Explicit,
            temporary: false,
        };
        RetainedValue::make_mut(&mut image.definitions.casts)
            .insert(key, row)
            .unwrap();
        assert_rejected(&CatalogReadView::new(image), diagnostic);
    }
}

#[test]
fn declared_casts_cannot_shadow_generated_cast_keys_or_identities() {
    use std::num::NonZeroU32;
    use uqa_sql::{
        ast::CastContext,
        catalog::{
            casts::{CastKey, StoredCast},
            operators::OperandType,
        },
    };

    let types = crate::catalog::test_support::type_names::catalog();
    let mut range = types.ranges().next().unwrap().clone();
    let generated = 82_010;
    range.constructor_oids = Some([82_001, 82_002, 82_003, 82_004, 82_005]);
    range.cast_oid = Some(generated);
    for (source, target, oid) in [
        (range.oid, range.multirange.oid, generated + 1),
        (
            OperandType::Text as u32,
            OperandType::Int4 as u32,
            generated,
        ),
    ] {
        let mut image = snapshot();
        RetainedValue::make_mut(&mut image.definitions.ranges)
            .insert("public.r".into(), range.clone())
            .unwrap();
        RetainedValue::make_mut(&mut image.definitions.casts)
            .insert(
                CastKey::new(source, target).unwrap(),
                StoredCast {
                    oid: NonZeroU32::new(oid).unwrap(),
                    conversion: CastConversion::InputOutput,
                    context: CastContext::Explicit,
                    temporary: false,
                },
            )
            .unwrap();
        assert_rejected(
            &CatalogReadView::new(image),
            "stored cast conflicts with range cast",
        );
    }
}
