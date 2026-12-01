//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::roles::RoleDefinition;
use crate::catalog::roles::RoleDefinitions;
use crate::catalog::type_metadata::{builtin_type_name, pg_type_name, pg_type_oid};
use std::collections::BTreeMap;

fn definition() -> StoredRange {
    StoredRange {
        object_id: [1; 16],
        oid: 36_745,
        array_oid: 36_742,
        array_name: "_r".into(),
        identity: RelationIdentity::new("public", "r"),
        owner: RoleIdentity::BOOTSTRAP,
        subtype: ColumnType::Integer,
        subtype_operator_class: 1_978,
        collation_oid: 0,
        canonical_oid: None,
        subtype_difference_oid: None,
        constructor_oids: None,
        cast_oid: None,
        multirange: StoredMultirange {
            object_id: [2; 16],
            oid: 36_743,
            array_oid: 36_744,
            array_name: "_r_multirange".into(),
            identity: RelationIdentity::new("public", "r_multirange"),
        },
        usage_acl: None,
    }
}

#[test]
fn captured_range_constructor_must_match_its_owning_type_and_signature() {
    use super::constructors::RangeConstructorOwners;
    use crate::{
        ast::{FunctionBody, FunctionReturns, Statement},
        catalog::type_definitions::TypeDefinitions,
    };
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };

    let mut range = definition();
    range.constructor_oids = Some([40_001, 40_002, 40_003, 40_004, 40_005]);
    range.cast_oid = Some(40_006);
    let ranges = TypeDefinitions::try_from_iter([("public.r".into(), range)]).unwrap();
    let Statement::CreateFunction(routine) = crate::compile(
        "CREATE FUNCTION other.renamed(integer, integer) RETURNS integer LANGUAGE sql AS 'SELECT 1'",
    ).unwrap().remove(0) else { panic!("expected a routine") };
    let mut routine = *routine;
    routine.catalog_oid = Some(40_001);
    routine.language = "internal".into();
    routine.body = FunctionBody::Source("range_constructor2".into());
    routine.returns = FunctionReturns::Scalar {
        type_name: "range#36745".into(),
    };
    for param in &mut routine.params {
        param.type_name = ColumnType::Integer.catalog_name();
    }
    let memory = MemoryBudget::new(16 << 10);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let mut owners = RangeConstructorOwners::from_ranges(&ranges, &control).unwrap();
    let constructor = owners.take(&routine).unwrap();
    crate::catalog::work::inline(constructor.validate(&routine, &control, &mut ())).unwrap();
    drop(constructor);
    assert!(owners.take(&routine).is_none());
    let missing = loop {
        match owners.finish_step() {
            Ok(false) => {}
            Ok(true) => panic!("expected a missing cast function"),
            Err(error) => break error,
        }
    };
    assert!(matches!(missing, crate::SQLError::Internal(message) if message.contains("40004")));
    drop(owners);
    for field in ["symbol", "argument", "mode"] {
        let mut changed = routine.clone();
        match field {
            "symbol" => changed.body = FunctionBody::Source("range_constructor3".into()),
            "argument" => changed.params[0].type_name = ColumnType::Text.catalog_name(),
            "mode" => changed.params[0].mode = crate::ast::FunctionParamMode::Out,
            _ => unreachable!(),
        }
        let mut owners = RangeConstructorOwners::from_ranges(&ranges, &control).unwrap();
        assert!(
            crate::catalog::work::inline(owners.take(&changed).unwrap().validate(
                &changed,
                &control,
                &mut ()
            ))
            .is_err(),
            "{field}"
        );
    }
    let mut owners = RangeConstructorOwners::from_ranges(&ranges, &control).unwrap();
    let mut unrelated = routine.clone();
    unrelated.returns = FunctionReturns::Scalar {
        type_name: "range#36746".into(),
    };
    assert!(owners.take(&unrelated).is_none());
    assert!(owners.take(&routine).is_some());
    drop(owners);
    let mut replaced = routine;
    replaced.language = "sql".into();
    let mut owners = RangeConstructorOwners::from_ranges(&ranges, &control).unwrap();
    assert!(owners.take(&replaced).is_none());
    drop(owners);
    assert_eq!(memory.used(), 0);
}

#[test]
fn restore_yields_while_reading_a_range_constructor_endpoint_type() {
    use crate::catalog::{
        range_type::constructors::RangeConstructorOwners, type_definitions::TypeDefinitions,
        work::CatalogSteps,
    };
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken,
    };

    let memory = MemoryBudget::new(64 << 10);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let windows = |dimensions| {
        let mut range = definition();
        range.constructor_oids = Some([40_001, 40_002, 40_003, 40_004, 40_005]);
        for _ in 0..dimensions {
            range.subtype = ColumnType::Array(Box::new(range.subtype));
        }
        let ranges = TypeDefinitions::try_from_iter([("public.r".into(), range)]).unwrap();
        let mut read = CatalogSteps::read(&control, |mut work| async move {
            RangeConstructorOwners::from_ranges_with_work(&ranges, &control, &mut work).await
        })
        .unwrap();
        let mut windows = 1;
        while read.advance_window(&control, 1).unwrap().is_none() {
            windows += 1;
        }
        windows
    };
    let scalar = windows(0);
    assert!(windows(32) >= scalar + 32);
    assert_eq!(memory.used(), 0);
}

#[test]
fn declared_range_type_names_preserve_identity_across_independent_namespaces() {
    let mut range = definition();
    let original = range.reference();
    let multi = range.multirange_reference();
    range.identity = RelationIdentity::new("moved", "renamed_range");
    range.multirange.identity = RelationIdentity::new("another", "renamed_multi");
    let restored: StoredRange =
        serde_json::from_str(&serde_json::to_string(&range).unwrap()).unwrap();
    assert_eq!(restored.reference(), original);
    assert_eq!(restored.multirange_reference(), multi);
    for (ty, name, oid) in [
        (restored.column_type(), "renamed_range", range.oid),
        (
            restored.multirange_type(),
            "renamed_multi",
            range.multirange.oid,
        ),
    ] {
        assert_eq!(builtin_type_name(&ty), None);
        assert_eq!(pg_type_name(&ty), name);
        assert_eq!(pg_type_oid(&ty), i64::from(oid));
        assert_eq!(
            pg_type_name(&ColumnType::Array(Box::new(ty))),
            format!("_{name}")
        );
    }
    assert_eq!(restored.reference().schema, "moved");
    assert_eq!(restored.multirange_reference().schema, "another");
    assert_eq!(restored.descriptor().endpoint, ColumnType::Integer);
    assert_eq!(restored.canonical_oid, None);
}

#[test]
fn range_registry_rejects_aliasing_names_oids_and_retired_role_incarnations() {
    let roles =
        RoleDefinitions::try_from_iter([("uqa".into(), RoleDefinition::bootstrap())]).unwrap();
    let range = definition();
    validate_range_registry(
        &BTreeMap::from([("public.r".into(), range.clone())]),
        &roles,
    )
    .unwrap();
    for corruption in 0..17 {
        let mut changed = range.clone();
        match corruption {
            0 => changed.object_id = [0; 16],
            1 => changed.multirange.object_id = changed.object_id,
            2 => changed.array_oid = changed.oid,
            3 => changed.multirange.oid = changed.array_oid,
            4 => changed.multirange.array_oid = changed.multirange.oid,
            5 => changed.multirange.array_oid = 0,
            6 => changed.array_name = changed.identity.name.clone(),
            7 => changed.multirange.identity = changed.identity.clone(),
            8 => changed.multirange.array_name = changed.array_name.clone(),
            9 => changed.identity.name = "wrong_key".into(),
            10 => changed.owner.oid += 1,
            11 => {
                changed.subtype = ColumnType::Array(Box::new(ColumnType::Named("missing".into())));
            }
            12 => changed.subtype_operator_class = 0,
            13 => changed.canonical_oid = Some(0),
            14 => changed.cast_oid = Some(40_010),
            15 => {
                changed.constructor_oids = Some([40_001, 40_002, 40_003, 40_004, 40_005]);
                changed.cast_oid = Some(0);
            }
            _ => changed.constructor_oids = Some([40_001; 5]),
        }
        assert!(
            validate_range_registry(&BTreeMap::from([("public.r".into(), changed)]), &roles)
                .is_err(),
            "corruption {corruption}"
        );
    }
    for oid in range.type_oids() {
        let mut other = range.clone();
        other.object_id = [3; 16];
        other.multirange.object_id = [4; 16];
        other.identity.schema = "other".into();
        other.multirange.identity.schema = "other".into();
        other.oid = oid;
        other.array_oid = 40_001;
        other.multirange.oid = 40_002;
        other.multirange.array_oid = 40_003;
        assert!(validate_range_registry(
            &BTreeMap::from([
                ("public.r".into(), range.clone()),
                ("other.r".into(), other)
            ]),
            &roles
        )
        .is_err());
    }
}

#[test]
fn range_subtypes_preserve_each_domain_and_array_identity_without_recursive_work() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let domain = |oid, array_oid, base| ColumnType::Domain {
                schema: "public".into(),
                name: "d".into(),
                oid,
                array_oid,
                collation_oid: None,
                base: Box::new(base),
            };
            for (leaf, valid, oid) in [
                (ColumnType::Integer, true, Some(1007)),
                (ColumnType::Named("unresolved".into()), false, None),
                (ColumnType::Void, false, Some(0)),
                (
                    domain(70_000, Some(70_001), ColumnType::Integer),
                    true,
                    Some(70_001),
                ),
                (
                    domain(70_000, None, ColumnType::Integer),
                    true,
                    Some(crate::catalog::type_metadata::pg_domain_array_oid(
                        70_000, None,
                    )),
                ),
                (
                    domain(0, Some(70_001), ColumnType::Integer),
                    false,
                    Some(70_001),
                ),
                (domain(70_000, Some(0), ColumnType::Integer), false, Some(0)),
                (
                    domain(
                        70_000,
                        Some(70_001),
                        domain(0, Some(70_003), ColumnType::Integer),
                    ),
                    false,
                    Some(70_001),
                ),
                (
                    domain(70_000, Some(70_001), ColumnType::Named("unresolved".into())),
                    false,
                    Some(70_001),
                ),
            ] {
                let mut ty = leaf;
                for _ in 0..10_000 {
                    ty = ColumnType::Array(Box::new(ty));
                }
                let allocations = allocation_counter::measure(|| {
                    assert_eq!(resolved_subtype(&ty), valid);
                    if let Some(oid) = oid {
                        assert_eq!(pg_type_oid(&ty), oid);
                    }
                });
                assert_eq!(allocations.count_total, 0);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
