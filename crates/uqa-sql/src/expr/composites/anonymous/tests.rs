//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{catalog::type_metadata::record_field_type, ColumnType};
use uqa_core::CancellationToken;

#[test]
fn descriptor_identity_uses_names_types_modifiers_collations_and_order() {
    let memory = MemoryBudget::new(64 * 1024);
    let registry = AnonymousRecordTypes::new(&memory);
    let control = ProductionControl::uncontrolled();
    let int = record_field_type(Some(&ColumnType::Integer), None);
    let text = record_field_type(Some(&ColumnType::Text), None);
    let row = [(None, int), (None, text)];
    assert_eq!(registry.assign(row.into_iter(), &control).unwrap(), 0);
    let used = memory.used();
    let named = [(Some("f1"), int), (Some("f2"), text)];
    assert_eq!(registry.assign(named.into_iter(), &control).unwrap(), 0);
    assert_eq!(memory.used(), used);
    let modified = RecordFieldType {
        type_modifier: 12,
        ..text
    };
    let collated = RecordFieldType {
        collation_oid: Some(950),
        ..text
    };
    for (i, different) in [
        [(Some("id"), int), (None, text)],
        [(Some("f01"), int), (None, text)],
        [(Some("f+1"), int), (None, text)],
        [(None, text), (None, int)],
        [(None, int), (None, modified)],
        [(None, int), (None, collated)],
        [(None, int), (None, int)],
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            registry.assign(different.into_iter(), &control).unwrap(),
            i32::try_from(i + 1).unwrap()
        );
    }
    let fresh = AnonymousRecordTypes::new(&memory);
    assert_eq!(
        fresh
            .assign([(Some("id"), int)].into_iter(), &control)
            .unwrap(),
        0
    );
    drop((registry, fresh));
    assert_eq!(memory.used(), 0);
}

#[test]
fn failed_or_concurrent_registration_never_consumes_an_extra_modifier() {
    let budget = MemoryBudget::new(4096);
    let registry = AnonymousRecordTypes::new(&budget);
    let token = CancellationToken::new();
    let invoked = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &invoked);
    let field = record_field_type(Some(&ColumnType::Integer), None);
    let blocker = budget.reserve(budget.limit()).unwrap();
    assert_eq!(
        registry
            .assign([(None, field)].into_iter(), &control)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    drop(blocker);
    invoked.cancel();
    assert_eq!(
        registry
            .assign([(None, field)].into_iter(), &control)
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
    assert_eq!(budget.used(), 0);
    let control = ProductionControl::uncontrolled();
    std::thread::scope(|scope| {
        let workers = (0..4)
            .map(|_| scope.spawn(|| registry.assign([(None, field)].into_iter(), &control)))
            .collect::<Vec<_>>();
        for worker in workers {
            assert_eq!(worker.join().unwrap().unwrap(), 0);
        }
    });
    assert_eq!(registry.assign([].into_iter(), &control).unwrap(), 1);
}
