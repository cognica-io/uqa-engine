//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::roles::RoleDefinition;
use crate::catalog::roles::RoleDefinitions;

fn roles() -> RoleDefinitions {
    RoleDefinitions::try_from_iter([("uqa".into(), RoleDefinition::bootstrap())]).unwrap()
}

fn custom() -> ForeignWrapperDefinition {
    ForeignWrapperDefinition {
        name: "custom".into(),
        identity: ForeignWrapperReference {
            oid: 16_384,
            object_id: [1; 16],
        },
        usage_acl: None,
        owner: RoleIdentity::BOOTSTRAP,
        handler: ForeignWrapperHandler::None,
        validator: None,
        options: vec![("z".into(), "first".into()), ("a".into(), "second".into())],
    }
}

#[test]
fn native_implementations_and_ordered_options_have_durable_identities() {
    let mut wrappers = native_wrappers();
    wrappers.insert("custom".into(), custom()).unwrap();
    validate_wrappers(&wrappers, &roles()).unwrap();
    let serialized = serde_json::to_string(&wrappers).unwrap();
    assert_eq!(
        serde_json::from_str::<ForeignWrappers>(&serialized).unwrap(),
        wrappers
    );
    for native in [
        NativeForeignWrapper::Memory,
        NativeForeignWrapper::DuckDB,
        NativeForeignWrapper::Arrow,
    ] {
        let wrapper = bound_wrapper(&wrappers, native.name(), native.reference()).unwrap();
        assert_eq!(wrapper.handler, ForeignWrapperHandler::Native(native));
    }
    assert_eq!(wrappers["custom"].options[0].0, "z");
}

#[test]
fn a_recreated_name_never_retargets_a_stored_wrapper_reference() {
    let original = custom();
    let mut replacement = original.clone();
    replacement.identity.object_id = [2; 16];
    let wrappers = ForeignWrappers::try_from_iter([("custom".into(), replacement)]).unwrap();
    assert!(bound_wrapper(&wrappers, "custom", original.identity).is_err());
    assert!(bound_wrapper(&wrappers, "missing", original.identity).is_err());
}

#[test]
fn restoration_rejects_aliases_invalid_options_and_replaced_owners() {
    let original = custom();
    let mut variants = Vec::new();
    let mut bad = original.clone();
    bad.identity.oid = 1;
    variants.push(bad);
    let mut bad = original.clone();
    bad.identity.object_id = [0; 16];
    variants.push(bad);
    let mut bad = original.clone();
    bad.owner.object_id = [7; 16];
    variants.push(bad);
    let mut bad = original.clone();
    bad.options.push(("a".into(), "duplicate".into()));
    variants.push(bad);
    let mut bad = original.clone();
    bad.options.push(("a=b".into(), "ambiguous".into()));
    variants.push(bad);
    for bad in variants {
        assert!(validate_wrappers(
            &ForeignWrappers::try_from_iter([("custom".into(), bad)]).unwrap(),
            &roles()
        )
        .is_err());
    }
    let mut alias = original.clone();
    alias.name = "alias".into();
    assert!(validate_wrappers(
        &ForeignWrappers::try_from_iter([("custom".into(), original), ("alias".into(), alias)])
            .unwrap(),
        &roles()
    )
    .is_err());
    let mut native = native_wrappers();
    native
        .edit("memory_fdw", |wrapper| {
            wrapper.identity.object_id[0] ^= 1;
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert!(validate_wrappers(&native, &roles()).is_err());
}

pub(super) fn callback_fixture() -> (ForeignWrapperDefinition, crate::routines::SQLRoutine) {
    let crate::ast::Statement::CreateFunction(mut definition) = crate::compile(
        "CREATE FUNCTION callback(text[],oid) RETURNS integer LANGUAGE SQL RETURN 1",
    )
    .unwrap()
    .remove(0) else {
        panic!("function");
    };
    definition.object_id = Some([5; 16]);
    definition.catalog_oid = Some(20_000);
    let binding = crate::ast::FunctionBinding {
        name: definition.name.as_str().into(),
        object_id: definition.object_id,
        builtin_oid: None,
        argument_types: crate::routines::routine_signature_types(&definition),
        builtin: false,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    let routine =
        crate::routines::SQLUserFunction::new(*definition, crate::routines::RoutineBody::Source)
            .shared();
    let mut wrapper = custom();
    wrapper.validator = Some(ForeignWrapperFunction {
        oid: 20_000,
        binding,
    });
    (wrapper, routine)
}

#[test]
fn missing_functions_are_retained_but_live_oid_conflicts_are_corruption() {
    let (wrapper, routine) = callback_fixture();
    let routines = crate::routines::registry::RoutineRegistry::try_from_iter([(
        routine.def.name.clone(),
        vec![routine],
    )])
    .unwrap();
    let mut wrappers = ForeignWrappers::try_from_iter([("custom".into(), wrapper)]).unwrap();
    validate_functions(&wrappers, &routines).unwrap();
    let memory = uqa_core::memory::MemoryBudget::new(0);
    let original = uqa_core::CancellationToken::new();
    let invoking = uqa_core::CancellationToken::new();
    let control = uqa_core::memory::ProductionControl::new(&memory, &original, &invoking);
    let exhausted = validate_functions_with_control(&wrappers, &routines, &control).unwrap_err();
    assert_eq!(exhausted.sqlstate(), Some("53200"));
    validate_functions_with_control(
        &wrappers,
        &crate::routines::registry::RoutineRegistry::new(),
        &control,
    )
    .unwrap();
    invoking.cancel();
    let cancelled = validate_functions_with_control(&wrappers, &routines, &control).unwrap_err();
    assert_eq!(cancelled.sqlstate(), Some("57014"));
    assert_eq!(memory.used(), 0);
    validate_functions(
        &wrappers,
        &crate::routines::registry::RoutineRegistry::new(),
    )
    .unwrap();
    wrappers
        .edit("custom", |wrapper| {
            wrapper.validator.as_mut().unwrap().oid += 1;
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert!(validate_functions(&wrappers, &routines).is_err());
    wrappers
        .edit("custom", |wrapper| {
            wrapper.handler = ForeignWrapperHandler::Function(wrapper.validator.take().unwrap());
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert!(validate_functions(&wrappers, &routines).is_err());
}
