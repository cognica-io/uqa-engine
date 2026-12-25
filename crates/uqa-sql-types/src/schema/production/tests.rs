//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn adding_virtual_names_reuses_a_unique_layout_and_preserves_shared_namespaces() {
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(1 << 20);
    let control = ProductionControl::new(&budget, &token, &token);
    let range = "a.b";
    let declared = "c.d";
    let schema = RowSchema::with_column_metadata_with_control(
        Some(range),
        [(declared, Some(&ColumnType::Text), None)],
        &control,
    )
    .unwrap();
    let layout = schema.columns().as_ptr();
    let integer = ColumnType::Integer;
    let boolean = ColumnType::Boolean;
    let text = ColumnType::Text;
    let fields = [
        (Some(range), declared, Some(&integer)),
        (None, declared, Some(&integer)),
        (Some("a"), "b.c.d", Some(&boolean)),
        (Some("a"), "b.c.d", Some(&text)),
    ];
    let original = schema
        .add_virtual_columns_with_control(fields, &control)
        .unwrap();
    assert_eq!(layout, original.columns().as_ptr());
    assert_eq!(original.column_type(0), Some(&ColumnType::Text));
    assert_eq!(original.physical_width(), 1);
    {
        let mut names = original.typed_virtual_identities();
        let (identity, ty) = names.next().unwrap();
        assert_eq!(
            (identity.qualifier(), identity.column()),
            (Some("a"), "b.c.d")
        );
        assert_eq!(ty, Some(&ColumnType::Boolean));
        assert!(names.next().is_none());
    }

    let retained = budget.used();
    let addition = [(None, "next", Some(&integer))];
    let expanded = original
        .clone()
        .add_virtual_columns_with_control(addition, &control)
        .unwrap();
    assert!(!original.has_unqualified_column("next"));
    assert!(expanded.has_unqualified_column("next"));
    assert!(expanded.has_qualified_column("a", "b.c.d"));
    assert_eq!(expanded.columns(), original.columns());
    assert_eq!(expanded.physical_width(), original.physical_width());
    drop(expanded);
    assert_eq!(budget.used(), retained);
    drop(original);
    assert_eq!(budget.used(), 0);
}

#[test]
fn constructing_empty_schema_indexes_does_not_allocate() {
    use crate::schema::SchemaMap;
    use uqa_core::memory::OwnedMap;

    let budget = MemoryBudget::new(16 << 10);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let build = |ordered| -> Result<SchemaMap<usize, usize>, SQLError> {
        if ordered {
            crate::catalog::work::inline(SchemaMap::from_ordered(
                OwnedMap::new(),
                &control,
                &mut (),
            ))
        } else {
            SchemaMap::from_produced([], &control)
        }
    };
    // Exclude ahash's one-time initialization of its process-wide random seed.
    std::hint::black_box(ahash::RandomState::default());
    let allocations = [false, true].map(|ordered| {
        let measured = allocation_counter::measure(|| {
            let map = build(ordered).unwrap();
            assert!(map.is_empty());
            assert_eq!(map.get(&1), None);
            assert!(map.clone().iter().next().is_none());
        });
        assert_eq!(budget.used(), 0);
        for token in [&original, &invoking] {
            token.cancel();
            assert_eq!(build(ordered).unwrap_err().sqlstate(), Some("57014"));
            token.reset();
        }
        (measured.count_total, measured.bytes_total)
    });
    assert_eq!(allocations, [(0, 0); 2]);
}

#[test]
fn internal_columns_after_anonymous_slots_retain_their_types_and_collations() {
    let budget = MemoryBudget::new(16 << 10);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let relation = crate::ast::InternalRelationId::allocate();
    let columns = [
        (Some(&ColumnType::Integer), None),
        (Some(&ColumnType::Text), Some(951)),
    ];
    let schema =
        RowSchema::with_trailing_internal_columns_with_control(64, relation, columns, &control)
            .unwrap();
    assert_eq!(schema.physical_width(), 66);
    for (index, (ty, _)) in columns.into_iter().enumerate() {
        let column = relation.column(index);
        assert_eq!(schema.internal_slot(column), Some(64 + index));
        assert_eq!(schema.internal_type(column), ty);
    }
    assert_eq!(schema.internal_collation(relation.column(0)), Some(0));
    assert_eq!(schema.internal_collation(relation.column(1)), Some(951));
    drop(schema);
    assert!(RowSchema::with_trailing_internal_columns_with_control(
        usize::MAX,
        relation,
        columns,
        &control
    )
    .is_err());
    assert_eq!(budget.used(), 0);
}

#[test]
fn admitted_layout_matches_names_ambiguity_selected_types_and_collations() {
    let columns = [
        ("same", Some(ColumnType::Integer), None),
        ("same", Some(ColumnType::Text), Some(951)),
        ("quoted.column", None, None),
    ];
    let expected = RowSchema::with_column_metadata(
        Some("q.dot"),
        columns
            .iter()
            .map(|(name, ty, oid)| (name.to_string(), ty.clone(), *oid)),
    );
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let schema = RowSchema::with_column_metadata_with_control(
        Some("q.dot"),
        columns
            .iter()
            .map(|(name, ty, oid)| (*name, ty.as_ref(), *oid)),
        &control,
    )
    .unwrap();
    assert_eq!(schema, expected);
    assert_eq!(schema.column_slot("quoted.column"), Some(2));
    assert_eq!(schema.qualified_slot("q.dot", "quoted.column"), Some(2));
    assert!(schema.column_is_ambiguous("same"));
    assert!(schema.qualified_column_is_ambiguous("q.dot", "same"));
    assert_eq!(schema.column_collation(1), Some(951));
    let held = budget.used();
    assert!(held > 0);
    let allocation = allocation_counter::measure(|| {
        let clone = schema.clone();
        assert!(schema.shares_index(&clone));
        assert_eq!(budget.used(), held);
        assert_eq!(clone.qualified_slot("q.dot", "quoted.column"), Some(2));
    });
    assert_eq!(allocation.count_total, 0);
    let clone = schema.clone();
    drop(schema);
    assert_eq!(budget.used(), held);
    drop(clone);
    assert_eq!(budget.used(), 0);
}

#[test]
fn parameter_layout_preserves_internal_aliases_and_empty_relation_namespace() {
    let relation = InternalRelationId::allocate();
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    for columns in [
        vec![],
        vec![
            ("value", Some(ColumnType::Text)),
            ("", Some(ColumnType::Integer)),
        ],
    ] {
        let names = columns
            .iter()
            .map(|(name, _)| name.to_string())
            .collect::<Vec<_>>();
        let types = columns.iter().map(|(_, ty)| ty.clone()).collect::<Vec<_>>();
        let visible = RowSchema::with_qualified_types("routine", names, types.clone());
        let marked = RowSchema::with_internal_relation_types(relation, types);
        let expected = RowSchema::with_trailing_internal_aliases(&visible, &marked);
        let schema = RowSchema::with_parameter_metadata_with_control(
            "routine",
            relation,
            columns.iter().map(|(name, ty)| (*name, ty.as_ref())),
            &control,
        )
        .unwrap();
        assert_eq!(schema, expected);
        assert!(schema.has_qualifier("routine"));
        for position in 0..columns.len() {
            assert_eq!(
                schema.internal_slot(relation.column(position)),
                Some(position)
            );
        }
        drop(schema);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn admitted_constructor_transfers_column_names_and_releases_each_failure_prefix() {
    let column = "wide".repeat(16 * 1024);
    let token = CancellationToken::new();
    token.check().unwrap();
    for limit in [0, 64, 512, 2048, 8192] {
        let parent = MemoryBudget::new(limit + 17);
        let sibling = parent.reserve(17).unwrap();
        let budget = parent.child(limit);
        let control = ProductionControl::new(&budget, &token, &token);
        let measured = allocation_counter::measure(|| {
            let error = RowSchema::with_column_metadata_with_control(
                None,
                [("small", None, None), (column.as_str(), None, None)],
                &control,
            )
            .unwrap_err();
            assert_eq!(error.sqlstate(), Some("53200"));
        });
        assert!(measured.bytes_total < 16 * 1024, "{limit}: {measured:?}");
        assert_eq!(budget.used(), 0);
        assert_eq!(parent.used(), 17);
        drop(sibling);
    }
    let budget = MemoryBudget::new(1 << 20);
    let control = ProductionControl::new(&budget, &token, &token);
    let mut names = ProductionVec::new(control);
    names
        .push_produced(control.copy_text("constant").unwrap())
        .unwrap();
    let names = names.finish().unwrap();
    let text_pointer = names[0].as_ptr();
    let schema = RowSchema::new_with_control(names, &control).unwrap();
    assert_eq!(schema.columns()[0].as_ptr(), text_pointer);
    assert_eq!(schema, RowSchema::new(vec!["constant".into()]));
    drop(schema);
    assert_eq!(budget.used(), 0);
}

#[test]
fn both_cancellation_scopes_precede_schema_allocation_and_keep_retained_input() {
    let budget = MemoryBudget::new(1 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    control.check().unwrap();
    let sibling = budget.reserve(23).unwrap();
    for token in [&original, &invoking] {
        token.cancel();
        // Initialize the token's platform cancellation bookkeeping outside the measured producer.
        assert!(control.check().is_err());
        let measured = allocation_counter::measure(|| {
            assert_eq!(
                RowSchema::with_column_metadata_with_control(
                    None,
                    [("value", None, None)],
                    &control
                )
                .unwrap_err()
                .sqlstate(),
                Some("57014")
            );
        });
        assert_eq!(measured.count_total, 0);
        assert_eq!(budget.used(), 23);
        token.reset();
    }
    drop(sibling);
    assert_eq!(budget.used(), 0);
}

#[test]
fn trailing_identity_lookup_shares_complete_layouts_and_admits_new_slots() {
    let relation = InternalRelationId::allocate();
    let types = vec![Some(ColumnType::Text)];
    let trailing = RowSchema::with_internal_relation_types(relation, types.clone());
    let visible = RowSchema::with_qualified_types("routine", vec!["value".into()], types);
    let named = RowSchema::with_trailing_internal_aliases(&visible, &trailing);
    let budget = MemoryBudget::new(0);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let apply = |row: &RowSchema, outer: &RowSchema| {
        RowSchema::with_trailing_internal_aliases_with_control(row, outer, &control)
    };
    assert!(apply(&visible, &visible).unwrap().shares_index(&visible));
    assert!(apply(&named, &trailing).unwrap().shares_index(&named));
    assert_eq!(
        apply(&visible, &trailing).unwrap_err().sqlstate(),
        Some("53200")
    );
    token.cancel();
    assert_eq!(
        apply(&named, &trailing).unwrap_err().sqlstate(),
        Some("57014")
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn join_system_names_and_conflicts_change_only_the_binding_namespace() {
    use crate::schema::columns::SystemAttribute;
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(1 << 20);
    let control = ProductionControl::new(&budget, &token, &token);
    let attribute = SystemAttribute::TupleLocation;
    let name = attribute.name();
    let ty = attribute.column_type();
    {
        let input = |alias: &str| {
            RowSchema::with_column_metadata_with_control(
                Some(alias),
                [(alias, Some(&ColumnType::Integer), None)],
                &control,
            )
            .unwrap()
            .add_virtual_columns_with_control(
                [(None, name, Some(ty)), (Some(alias), name, Some(ty))],
                &control,
            )
            .unwrap()
        };
        let left = input("a");
        let right = input("b");
        let join = || {
            RowSchema::join_with_control(&left, &right, std::iter::empty::<String>(), &control)
                .unwrap()
        };
        for expose in [true, false] {
            let fresh = join();
            let layout = fresh.columns().as_ptr();
            let result = fresh
                .into_join_namespace_with_control(&left, &right, expose, &control)
                .unwrap();
            assert_eq!(result.columns().as_ptr(), layout);
            assert_eq!(result.column_is_ambiguous(name), expose);
            for alias in ["a", "b"] {
                assert!(result.has_qualified_column(alias, name));
            }
            let shared = join();
            let isolated = shared
                .clone()
                .into_join_namespace_with_control(&left, &right, expose, &control)
                .unwrap();
            assert_eq!(result, isolated);
            assert_eq!(shared, join());
        }
        let visible = left.columns().as_ptr();
        let layout = left
            .add_conflicting_virtual_columns_with_control(
                [("a", Some(ty)), ("new_field", Some(ty))],
                &control,
            )
            .unwrap();
        assert_eq!(layout.columns().as_ptr(), visible);
        assert!(layout.column_is_ambiguous("a"));
        assert!(!layout.column_is_ambiguous("new_field"));
        assert!(layout.has_unqualified_column("new_field"));
        let bytes = budget.used();
        token.cancel();
        assert!(matches!(
            layout
                .clone()
                .add_conflicting_virtual_columns_with_control([("a", Some(ty))], &control),
            Err(crate::SQLError::Cancelled(_))
        ));
        assert_eq!(budget.used(), bytes);
    }
    assert_eq!(budget.used(), 0);
}

#[test]
fn composing_outer_metadata_preserves_local_visibility_and_binding_precedence() {
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(1 << 20);
    let control = ProductionControl::new(&budget, &token, &token);
    {
        let build = |alias: &str, name: &str, ty: &ColumnType| {
            RowSchema::with_column_metadata_with_control(
                Some(alias),
                [("common", Some(ty), None), (name, Some(ty), None)],
                &control,
            )
            .unwrap()
        };
        let input = build("inner", "hidden", &ColumnType::Integer);
        let local =
            RowSchema::with_wildcard_hidden_positions_with_control(&input, [1], &control).unwrap();
        for alias in ["outer", "inner"] {
            let outer = build(alias, "additional", &ColumnType::Text);
            let retained = budget.used();
            let result =
                RowSchema::with_outer_schema_with_control(&local, &outer, &control).unwrap();
            assert_eq!(result, RowSchema::with_outer_schema(&local, &outer));
            assert!(result.wildcard_position_visible(0));
            assert!(!result.wildcard_position_visible(1));
            assert_eq!(result.qualified_slot("inner", "common"), Some(0));
            assert_eq!(
                result.qualified_slot("outer", "common"),
                (alias == "outer").then_some(local.physical_width())
            );
            assert_eq!(
                result.physical_width(),
                local.physical_width() + outer.physical_width()
            );
            {
                let enclosing = build("enclosing", "remote", &ColumnType::Text);
                let nested =
                    RowSchema::with_outer_schema_with_control(&result, &enclosing, &control)
                        .unwrap();
                assert_eq!(nested, RowSchema::with_outer_schema(&result, &enclosing));
                for slot in 0..nested.physical_width() {
                    assert_eq!(nested.slot_is_local(slot), slot < local.physical_width());
                }
            }
            drop(result);
            assert_eq!(budget.used(), retained);
        }
    }
    assert_eq!(budget.used(), 0);
}
