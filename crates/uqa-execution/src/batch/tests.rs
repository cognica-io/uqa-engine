//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::sync::Arc;
use uqa_sql::ColumnType;

mod constants;
mod document_ownership;
mod materialization;

#[test]
fn range_arithmetic_reads_the_row_lookup_schema() {
    let ty = ColumnType::from_sql_name("int4multirange").unwrap();
    let schema = RowSchema::with_types(
        vec!["r".into(), "s".into()],
        vec![Some(ty.clone()), Some(ty)],
    );
    let row = OwnedPhysicalRow::new(
        schema,
        PhysicalRow::from_values(vec![
            Value::Str("{[2,6)}".into()),
            Value::Str("{[4,8),[10,12)}".into()),
        ]),
    );
    let context = uqa_sql::expr::EvalContext::from_row_lookup(&row, &[]);
    for (source, expected) in [
        ("(r * s)::text", Value::Str("{[4,6)}".into())),
        ("r * r < s * s", Value::Bool(true)),
        (
            "r * r < (s * '{[10,12)}'::int4multirange)",
            Value::Bool(true),
        ),
    ] {
        let expr = uqa_sql::plpgsql::compile_expression_text(source).unwrap();
        assert_eq!(
            uqa_sql::expr::eval(&expr, &context).unwrap(),
            expected,
            "{source}"
        );
    }
}

#[test]
fn wide_null_extension_has_no_width_sized_allocation() {
    let mut row = None;
    let allocation = allocation_counter::measure(|| {
        row = Some(PhysicalRow::nulls(100_000));
    });
    assert_eq!(allocation.bytes_total, 0, "{allocation:?}");
    let row = row.unwrap();
    assert_eq!(row.value(99_999), Some(&Value::Null));
    assert_eq!(row.value(100_000), None);
    assert_eq!(
        row.clone().into_prefix(2).into_physical_values(),
        vec![Value::Null; 2]
    );
}

#[test]
#[cfg(target_pointer_width = "64")]
fn physical_row_stays_within_the_pre_lineage_footprint() {
    assert!(std::mem::size_of::<PhysicalRow>() <= 208);
}

#[test]
fn only_a_complete_positional_projection_preserves_the_tuple_header() {
    use RowProjectionValue::{InputSlot, Owned};
    let values = vec![Value::Int(1), Value::Int(2)];
    let width = values.len();
    let mut row = PhysicalRow::from_values(values).with_lock_origin(RowLockOrigin::new(
        "source",
        "public.source",
        11,
    ));
    row.tuple_slot = TupleSlot::heap(uqa_storage::DocumentMetadata::with_tuple_xmin(47), width);
    let slots = (0..width).collect::<Vec<_>>();
    for original in [
        row.clone(),
        row.clone().with_tuple_slot(&TupleSlot::minimal(width)),
    ] {
        let identity = original.project_with_values(slots.iter().copied().map(InputSlot));
        assert_eq!(identity.tuple_slot, original.tuple_slot);
        let extended = original.clone().append_values(vec![Value::Null]);
        assert_eq!(
            extended.project_slots(&slots).tuple_slot,
            original.tuple_slot
        );
        assert_eq!(extended.into_prefix(width).tuple_slot, original.tuple_slot);
        for rebuilt in [
            original.project_slots(&[0]),
            original.project_slots(&[1, 0]),
            original.project_with_values([InputSlot(0), Owned(Value::Int(2))]),
            PhysicalRow::concat(&original, &row),
            PhysicalRow::concat_left_owned(original.clone(), &row),
        ] {
            assert_eq!(rebuilt.tuple_slot, TupleSlot::Virtual);
            assert!(rebuilt.lock_origins.is_some());
        }
    }
}

#[test]
fn qualified_schema_lookup_reads_positional_values() {
    let schema = RowSchema::with_identities(
        vec!["id".into(), "id".into()],
        vec![
            ColumnIdentity::qualified("orders", "id"),
            ColumnIdentity::qualified("customer", "id"),
        ],
        vec![None, None],
    );
    let row = PhysicalRow::from_values(vec![Value::Int(1), Value::Int(2)]);
    let view = schema.view(&row);
    assert_eq!(view.qualified_column("orders", "id"), Some(&Value::Int(1)));
    assert_eq!(
        view.qualified_column("customer", "id"),
        Some(&Value::Int(2))
    );
}

#[test]
fn duplicate_qualified_identity_is_ambiguous_but_star_keeps_both_positions() {
    let schema = RowSchema::with_identities(
        vec!["id".into(), "id".into()],
        vec![
            ColumnIdentity::qualified("nested", "id"),
            ColumnIdentity::qualified("nested", "id"),
        ],
        vec![None, None],
    );
    let row = PhysicalRow::from_values(vec![Value::Int(1), Value::Int(2)]);
    let view = schema.view(&row);

    assert!(view.qualified_column_is_ambiguous("nested", "id"));
    assert_eq!(view.qualified_column("nested", "id"), None);
    assert_eq!(
        schema.qualified_star_layout("nested"),
        vec![("id".into(), 0, None), ("id".into(), 1, None)]
    );
}

#[test]
fn named_map_exact_key_precedes_qualified_metadata_suffixes() {
    let schema = RowSchema::from_named_columns(vec!["id".into(), "old.id".into(), "new.id".into()]);
    let row = PhysicalRow::from_values(vec![Value::Int(2), Value::Int(1), Value::Int(2)]);
    let view = schema.view(&row);
    assert!(!view.column_is_ambiguous("id"));
    assert_eq!(view.column("id"), Some(&Value::Int(2)));

    let relational = RowSchema::with_identities(
        vec!["id".into(), "id".into()],
        vec![
            ColumnIdentity::unqualified("id"),
            ColumnIdentity::qualified("other", "id"),
        ],
        vec![None, None],
    );
    assert!(relational.column_is_ambiguous("id"));
}

#[test]
fn typed_virtual_identities_bind_without_changing_visible_layout() {
    let input = RowSchema::with_qualified_types(
        "documents",
        vec!["title".into()],
        vec![Some(ColumnType::Text)],
    );
    let schema = RowSchema::with_typed_virtual_identities(
        &input,
        &[
            (
                ColumnIdentity::qualified("documents", "_doc_id"),
                Some(ColumnType::BigInteger),
            ),
            (
                ColumnIdentity::unqualified("_doc_id"),
                Some(ColumnType::BigInteger),
            ),
        ],
    );

    assert_eq!(schema.columns(), ["title"]);
    assert!(schema.has_unqualified_column("_doc_id"));
    assert!(schema.has_qualified_column("documents", "_doc_id"));
    assert_eq!(schema.type_of("_doc_id"), Some(&ColumnType::BigInteger));
    assert_eq!(
        schema.qualified_type("documents", "_doc_id"),
        Some(&ColumnType::BigInteger)
    );
    assert!(schema
        .qualified_star_layout("documents")
        .iter()
        .all(|(column, _, _)| column != "_doc_id"));
    assert_eq!(schema.lookup_aliases().len(), 0);
    assert_eq!(schema.typed_virtual_identities().count(), 2);
}

#[test]
fn typed_virtual_identities_preserve_existing_name_ambiguity() {
    let input = RowSchema::with_identities(
        vec!["id".into(), "id".into()],
        vec![
            ColumnIdentity::qualified("left_source", "id"),
            ColumnIdentity::qualified("right_source", "id"),
        ],
        vec![Some(ColumnType::Integer), Some(ColumnType::Integer)],
    );
    assert!(input.column_is_ambiguous("id"));

    let schema = RowSchema::with_typed_virtual_identities(
        &input,
        &[(
            ColumnIdentity::unqualified("tableoid"),
            Some(ColumnType::Oid),
        )],
    );
    assert!(schema.column_is_ambiguous("id"));
}

#[test]
fn conflicting_virtual_identities_are_hidden_but_ambiguous() {
    let base = RowSchema::with_qualified_types(
        "recursive",
        vec!["value".into()],
        vec![Some(ColumnType::Integer)],
    );
    let schema = RowSchema::with_typed_conflicting_virtual_identities(
        &base,
        &[(
            ColumnIdentity::qualified("recursive", "value"),
            Some(ColumnType::Array(Box::new(ColumnType::Record))),
        )],
    );

    assert_eq!(schema.columns(), ["value"]);
    assert!(schema.column_is_ambiguous("value"));
    assert!(schema.qualified_column_is_ambiguous("recursive", "value"));
}

#[test]
fn join_composes_fragments_without_cloning_values() {
    let left_schema = RowSchema::new(vec!["l.value".into()]);
    let right_schema = RowSchema::new(vec!["r.value".into()]);
    let output_schema = RowSchema::join(&left_schema, &right_schema, Vec::new());
    let left = PhysicalRow::from_values(vec![Value::Str("left".repeat(128))]);
    let right = PhysicalRow::from_values(vec![Value::Str("right".repeat(128))]);
    let left_fragment = Arc::clone(left.fragments[0].stored_values());
    let right_fragment = Arc::clone(right.fragments[0].stored_values());

    let joined = PhysicalRow::concat(&left, &right);

    assert_eq!(joined.fragment_count(), 2);
    assert!(Arc::ptr_eq(
        joined.fragments[0].stored_values(),
        &left_fragment
    ));
    assert!(Arc::ptr_eq(
        joined.fragments[1].stored_values(),
        &right_fragment
    ));
    let view = output_schema.view(&joined);
    assert_eq!(view.get("l.value"), left_fragment.first());
    assert_eq!(view.get("r.value"), right_fragment.first());
}

#[test]
fn lock_rows_clone_keeps_shared_fragments_and_concatenated_origins() {
    let left = PhysicalRow::from_values(vec![Value::Str("left".repeat(128))])
        .with_lock_origin(RowLockOrigin::new("accounts", "public.accounts", 1));
    let right = PhysicalRow::from_values(vec![Value::Str("right".repeat(128))])
        .with_lock_origin(RowLockOrigin::new("owners", "public.owners", 2));
    let left_fragment = Arc::clone(left.fragments[0].stored_values());
    let right_fragment = Arc::clone(right.fragments[0].stored_values());
    let joined = PhysicalRow::concat(&left, &right);
    let locked = joined.clone();

    assert_eq!(locked.fragment_count(), 2);
    assert!(Arc::ptr_eq(
        locked.fragments[0].stored_values(),
        &left_fragment
    ));
    assert!(Arc::ptr_eq(
        locked.fragments[1].stored_values(),
        &right_fragment
    ));
    assert_eq!(locked.lock_origins().len(), 2);
    assert_eq!(locked.lock_origins()[0].doc_id, 1);
    assert_eq!(locked.lock_origins()[1].doc_id, 2);
}

#[test]
fn lock_origin_metadata_is_absent_by_default_and_shared_by_clone() {
    let clean = PhysicalRow::from_values(vec![Value::Int(1)]);
    assert!(clean.lock_origins.is_none());

    let locked = clean.with_lock_origin(RowLockOrigin::new("accounts", "public.accounts", 1));
    let cloned = locked.clone();
    assert!(Arc::ptr_eq(
        locked.lock_origins.as_ref().unwrap(),
        cloned.lock_origins.as_ref().unwrap()
    ));
}

#[test]
fn rebind_lock_origin_qualifiers_keeps_storage_names() {
    let row = PhysicalRow::from_values(vec![Value::Int(1)]).with_lock_origin(RowLockOrigin::new(
        "accounts",
        "public.accounts",
        7,
    ));
    let rebound = row.rebind_lock_origin_qualifiers(Arc::<str>::from("balances"));
    assert_eq!(rebound.lock_origins()[0].qualifier.as_ref(), "balances");
    assert_eq!(
        rebound.lock_origins()[0].storage_name.as_ref(),
        "public.accounts"
    );
    assert_eq!(rebound.lock_origins()[0].doc_id, 7);
}

#[test]
fn selection_renames_by_remapping_slots() {
    let input = RowSchema::new(vec!["source".into(), "value".into()]);
    let output = RowSchema::select(&input, &[("renamed".into(), "value".into())]);
    let row = PhysicalRow::from_values(vec![Value::Int(1), Value::Int(2)]);
    assert_eq!(output.view(&row).get("renamed"), Some(&Value::Int(2)));
    assert_eq!(output.physical_width(), 2);
}

#[test]
fn shared_storage_projection_remaps_without_cloning_values() {
    let stored = Arc::new(vec![Value::Str("alpha".repeat(64)), Value::Int(7)]);
    let row = PhysicalRow::from_shared_values(Arc::clone(&stored), Arc::from([1, NULL_SLOT, 0]));
    let schema = RowSchema::new(vec!["number".into(), "missing".into(), "text".into()]);
    let view = schema.view(&row);

    assert!(Arc::ptr_eq(row.fragments[0].stored_values(), &stored));
    assert_eq!(view.get("number"), Some(&Value::Int(7)));
    assert_eq!(view.get("missing"), Some(&Value::Null));
    assert_eq!(view.get("text"), stored.first());
}

#[test]
fn lookup_aliases_share_a_slot_without_becoming_output_columns() {
    let input = RowSchema::new(vec!["id".into()]);
    let schema =
        RowSchema::with_identity_aliases(&input, &[(ColumnIdentity::qualified("orders", "id"), 0)]);
    assert!(schema.has_qualifier("orders"));
    assert!(!schema.has_qualifier("missing"));
    let row = PhysicalRow::from_values(vec![Value::Int(7)]);
    let view = schema.view(&row);

    assert_eq!(schema.columns(), ["id"]);
    assert_eq!(schema.physical_width(), 1);
    assert_eq!(view.get("orders.id"), None);
    assert_eq!(view.qualified_column("orders", "id"), Some(&Value::Int(7)));
    assert_eq!(
        view.to_result_row(),
        BTreeMap::from([("id".into(), Value::Int(7))])
    );
}

#[test]
fn canonical_projection_preserves_public_columns_and_hidden_alias_slots() {
    let input = RowSchema::new(vec!["value".into()]);
    let aliased = RowSchema::with_identity_aliases(
        &input,
        &[(ColumnIdentity::qualified("source", "value"), 0)],
    );
    let projected = RowSchema::append(&aliased, &["value".into()]);
    let source = PhysicalRow::from_values(vec![Value::Str("source".into())]);
    let source_values = Arc::clone(source.fragments[0].stored_values());
    let source = source.append_values(vec![Value::Str("projected".into())]);
    let projected_values = Arc::clone(source.fragments[1].stored_values());

    let (canonical, slots) = projected.canonical_projection();
    let row = source.project_slots(&slots);
    let view = canonical.view(&row);

    assert_eq!(canonical.columns(), ["value"]);
    assert_eq!(canonical.physical_width(), 2);
    assert_eq!(view.get("value"), Some(&Value::Str("projected".into())));
    assert_eq!(
        view.qualified_column("source", "value"),
        Some(&Value::Str("source".into()))
    );
    assert!(Arc::ptr_eq(
        row.fragments[0].stored_values(),
        &projected_values
    ));
    assert!(Arc::ptr_eq(
        row.fragments[1].stored_values(),
        &source_values
    ));
}

#[test]
fn physical_relayout_shares_fragments_and_restores_hidden_alias_slots() {
    let identity = ColumnIdentity::qualified("source", "value");
    let source_schema = RowSchema::from_physical_layout(PhysicalLayout {
        columns: vec!["value".into()],
        identities: vec![ColumnIdentity::unqualified("value")],
        types: vec![None],
        slots: vec![Some(0)],
        physical_width: 2,
        aliases: vec![(identity.clone(), Some(1), None)],
        internal: Vec::new(),
        score_sources: Vec::new(),
        wildcard_hidden: HashSet::default(),
    })
    .unwrap();
    let target_schema = RowSchema::from_physical_layout(PhysicalLayout {
        columns: vec!["value".into()],
        identities: vec![ColumnIdentity::unqualified("value")],
        types: vec![None],
        slots: vec![Some(1)],
        physical_width: 2,
        aliases: vec![(identity, Some(0), None)],
        internal: Vec::new(),
        score_sources: Vec::new(),
        wildcard_hidden: HashSet::default(),
    })
    .unwrap();
    let row = PhysicalRow::from_values(vec![
        Value::Str("projected".into()),
        Value::Str("source".into()),
    ])
    .with_lock_origin(RowLockOrigin::new("source", "public.source", 7));
    let stored = Arc::clone(row.fragments[0].stored_values());

    let relaid = source_schema
        .relayout_physical_row(row, &target_schema)
        .unwrap();
    let view = target_schema.view(&relaid);

    assert_eq!(view.get("value"), Some(&Value::Str("projected".into())));
    assert_eq!(
        view.qualified_column("source", "value"),
        Some(&Value::Str("source".into()))
    );
    assert!(Arc::ptr_eq(relaid.fragments[0].stored_values(), &stored));
    assert_eq!(relaid.lock_origins().len(), 1);
}

#[test]
fn mixed_projection_clones_neither_direct_values_nor_lock_origins() {
    let source = PhysicalRow::from_values(vec![
        Value::Str("first".repeat(64)),
        Value::Str("second".repeat(64)),
    ])
    .with_lock_origin(RowLockOrigin::new("source", "public.source", 11));
    let stored = Arc::clone(source.fragments[0].stored_values());
    let origins = Arc::clone(source.lock_origins.as_ref().unwrap());

    let projected = source.project_with_values([
        RowProjectionValue::InputSlot(1),
        RowProjectionValue::Owned(Value::Int(7)),
        RowProjectionValue::InputSlot(0),
    ]);
    let schema = RowSchema::new(vec!["second".into(), "computed".into(), "first".into()]);
    let view = schema.view(&projected);

    assert_eq!(view.get("second"), stored.get(1));
    assert_eq!(view.get("computed"), Some(&Value::Int(7)));
    assert_eq!(view.get("first"), stored.first());
    assert!(Arc::ptr_eq(projected.fragments[0].stored_values(), &stored));
    assert!(Arc::ptr_eq(projected.fragments[2].stored_values(), &stored));
    assert!(Arc::ptr_eq(
        projected.lock_origins.as_ref().unwrap(),
        &origins
    ));
}

#[test]
fn result_materialization_happens_only_at_explicit_boundary() {
    let schema = RowSchema::new(vec!["a".into(), "b".into()]);
    let batch = Batch::from_physical_rows(
        schema,
        vec![PhysicalRow::from_values(vec![Value::Int(1), Value::Int(2)])],
    );
    assert_eq!(
        batch.into_result_rows(),
        vec![BTreeMap::from([
            ("a".into(), Value::Int(1)),
            ("b".into(), Value::Int(2)),
        ])]
    );
}

#[test]
fn result_materialization_moves_uniquely_owned_values() {
    let payload = "owned payload".repeat(32);
    let payload_address = payload.as_ptr();
    let batch = Batch::from_physical_rows(
        RowSchema::new(vec!["value".into()]),
        vec![PhysicalRow::from_values(vec![Value::Str(payload)])],
    );

    let rows = batch.into_result_rows();
    let Value::Str(value) = &rows[0]["value"] else {
        panic!("materialized value must remain text");
    };
    assert_eq!(value.as_ptr(), payload_address);
}

#[test]
fn consuming_prefix_reuses_unique_fragment_and_drops_suffix() {
    let source = PhysicalRow::from_values(vec![
        Value::Str("payload".repeat(32)),
        Value::Int(7),
        Value::Int(11),
    ]);
    let storage_address = Arc::as_ptr(source.fragments[0].stored_values());

    let prefix = source.into_prefix(1);

    assert_eq!(
        Arc::as_ptr(prefix.fragments[0].stored_values()),
        storage_address
    );
    assert_eq!(prefix.fragments[0].stored_values().len(), 1);
    assert!(prefix.fragments[0].projection().is_none());
}

#[test]
fn result_materialization_moves_prefix_projected_values() {
    let payload = "sorted payload".repeat(32);
    let payload_address = payload.as_ptr();
    let source = PhysicalRow::from_values(vec![Value::Str(payload), Value::Int(7)]);
    let projected = source.project_slots(&[0]);
    drop(source);
    let batch = Batch::from_physical_rows(RowSchema::new(vec!["value".into()]), vec![projected]);

    let rows = batch.into_result_rows();
    let Value::Str(value) = &rows[0]["value"] else {
        panic!("materialized value must remain text");
    };
    assert_eq!(value.as_ptr(), payload_address);
}

#[test]
fn result_materialization_reads_shared_projection_without_changing_storage() {
    let stored = Arc::new(vec![
        Value::Str("unused".into()),
        Value::Str("selected".repeat(32)),
        Value::Int(7),
    ]);
    let row = PhysicalRow::from_shared_values(Arc::clone(&stored), Arc::from([2, 1]));
    let batch = Batch::from_physical_rows(
        RowSchema::new(vec!["number".into(), "text".into()]),
        vec![row],
    );

    assert_eq!(
        batch.into_result_rows(),
        vec![BTreeMap::from([
            ("number".into(), Value::Int(7)),
            ("text".into(), Value::Str("selected".repeat(32))),
        ])]
    );
    assert_eq!(stored[0], Value::Str("unused".into()));
}

#[test]
fn remapped_result_materialization_reads_a_shared_fragment_without_rebuilding_it() {
    let source = RowSchema::new(vec!["first".into(), "unused".into(), "last".into()]);
    let selected = RowSchema::select(
        &source,
        &[
            ("renamed_last".into(), "last".into()),
            ("renamed_first".into(), "first".into()),
        ],
    );
    let stored = Arc::new(vec![
        Value::Str("first payload".into()),
        Value::Str("unused payload".into()),
        Value::Str("last payload".into()),
    ]);
    let row = PhysicalRow::from_shared_values(Arc::clone(&stored), Arc::from([0, 1, 2]));
    let batch = Batch::from_physical_rows(selected, vec![row]);

    assert_eq!(
        batch.into_result_rows(),
        vec![BTreeMap::from([
            ("renamed_first".into(), Value::Str("first payload".into())),
            ("renamed_last".into(), Value::Str("last payload".into())),
        ])]
    );
    assert_eq!(
        stored.as_slice(),
        [
            Value::Str("first payload".into()),
            Value::Str("unused payload".into()),
            Value::Str("last payload".into()),
        ]
    );
}

#[test]
fn result_materialization_preserves_non_identity_schema_mapping() {
    let source = RowSchema::new(vec!["left".into()]);
    let source = RowSchema::append(&source, &["right".into()]);
    let selected = RowSchema::select(&source, &[("renamed".into(), "right".into())]);
    let payload = "remapped payload".repeat(32);
    let payload_address = payload.as_ptr();
    let batch = Batch::from_physical_rows(
        selected,
        vec![PhysicalRow::from_values(vec![Value::Int(1)]).append_values(vec![Value::Str(payload)])],
    );

    let rows = batch.into_result_rows();
    let Value::Str(value) = &rows[0]["renamed"] else {
        panic!("materialized value must remain text");
    };
    assert_eq!(value.as_ptr(), payload_address);
}

#[test]
fn result_materialization_clones_only_duplicate_physical_slots() {
    let source = RowSchema::new(vec!["value".into()]);
    let selected = RowSchema::select(
        &source,
        &[
            ("first".into(), "value".into()),
            ("second".into(), "value".into()),
        ],
    );
    let batch = Batch::from_physical_rows(
        selected,
        vec![PhysicalRow::from_values(vec![Value::Str("shared".into())])],
    );

    assert_eq!(
        batch.into_result_rows(),
        vec![BTreeMap::from([
            ("first".into(), Value::Str("shared".into())),
            ("second".into(), Value::Str("shared".into())),
        ])]
    );
}

#[test]
fn remapped_result_materialization_keeps_the_last_duplicate_label() {
    let source = RowSchema::new(vec!["first".into(), "unused".into(), "last".into()]);
    let selected = RowSchema::select(
        &source,
        &[
            ("value".into(), "first".into()),
            ("value".into(), "last".into()),
        ],
    );
    let batch = Batch::from_physical_rows(
        selected,
        vec![PhysicalRow::from_values(vec![
            Value::Int(1),
            Value::Int(2),
            Value::Int(3),
        ])],
    );

    assert_eq!(
        batch.into_result_rows(),
        vec![BTreeMap::from([("value".into(), Value::Int(3))])]
    );
}
