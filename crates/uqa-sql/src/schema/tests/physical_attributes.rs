//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{ColumnType, RowSchema};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
#[test]
fn set_result_slots_own_declared_record_fields_until_the_last_schema_is_released() {
    use crate::semantics::sets::SetFunctionCall;

    let relation = crate::ast::InternalRelationId::allocate();
    let call = SetFunctionCall {
        placeholder: relation.column(1),
        name: "pg_catalog.pg_get_wait_events".into(),
        binding: None,
        args: Vec::new(),
        level: 0,
    };
    let input = RowSchema::with_qualified_types(
        "q",
        vec!["existing".into()],
        vec![Some(ColumnType::Integer)],
    );
    let column = relation.column(7);
    let build = |control: &ProductionControl<'_>| {
        RowSchema::append_internal_set_results_with_control(
            &input,
            [(column, &call, Some(&ColumnType::Record))],
            control,
        )
    };
    let memory = MemoryBudget::new(1 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let schema = build(&control).unwrap();
    assert_eq!(schema.columns(), input.columns());
    assert_eq!(schema.internal_slot(column), Some(1));
    assert_eq!(schema.internal_slot(call.placeholder), None);
    assert_eq!(
        schema.projection_input(&crate::ScalarExpr::InternalColumn(column)),
        Some(crate::schema::ProjectedSlot::BoundInput {
            physical: Some(1),
            collation: Some(0)
        })
    );
    let entry = schema
        .physical_record_metadata(1)
        .unwrap()
        .descriptor
        .as_ref()
        .unwrap()
        .clone();
    assert_eq!(entry.position("description"), Some(2));
    assert_eq!(entry.types[2], Some(ColumnType::Text));
    assert_eq!(entry.fields[2].collation_oid, 100);
    drop(schema);
    assert!(memory.used() > 0);
    drop(entry);
    assert_eq!(memory.used(), 0);

    let small = MemoryBudget::new(64);
    assert_eq!(
        build(&ProductionControl::new(&small, &original, &invoking))
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    assert_eq!(small.used(), 0);
    invoking.cancel();
    assert_eq!(build(&control).unwrap_err().sqlstate(), Some("57014"));
    assert_eq!(memory.used(), 0);
}
