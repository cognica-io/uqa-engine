//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::type_resolution::equality_operand_type_with_control;
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn unary_and_inline_equality_types_need_no_heap_allowance() {
    let budget = MemoryBudget::new(0);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    for ty in [ColumnType::Integer, ColumnType::Real, ColumnType::Interval] {
        assert_eq!(
            *unary_minus_result_type_with_control(&ty, &control).unwrap(),
            ty
        );
    }
    assert_eq!(
        *equality_operand_type_with_control(
            &ColumnType::Text,
            &ColumnType::Varchar(Some(12)),
            &control
        )
        .unwrap(),
        ColumnType::Text
    );
    assert_eq!(
        *binary_result_type_with_control(
            BinaryOp::Equal,
            Some(&ColumnType::Vector(3)),
            Some(&ColumnType::Vector(3)),
            &control
        )
        .unwrap()
        .unwrap(),
        ColumnType::Boolean
    );
    assert_eq!(budget.used(), 0);
    assert_eq!(budget.peak(), 0);
}

#[test]
fn embedding_comparisons_share_operand_and_result_types() {
    let budget = MemoryBudget::new(0);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    for ty in [ColumnType::Vector(3), ColumnType::Tensor(4)] {
        for op in [
            BinaryOp::Equal,
            BinaryOp::NotEqual,
            BinaryOp::Less,
            BinaryOp::LessEqual,
            BinaryOp::Greater,
            BinaryOp::GreaterEqual,
        ] {
            for (left, right) in [(Some(&ty), None), (None, Some(&ty)), (Some(&ty), Some(&ty))] {
                let selected =
                    binary_operator_types_with_control(op, left, right, &control).unwrap();
                assert_eq!((&selected[0], &selected[1]), (&ty, &ty));
                let result = binary_result_type_with_control(op, left, right, &control)
                    .unwrap()
                    .unwrap();
                assert_eq!(selected[2], ColumnType::Boolean);
                assert_eq!(selected[2], *result);
            }
            let error = binary_operator_types_with_control(
                op,
                Some(&ty),
                Some(&ColumnType::Json),
                &control,
            )
            .unwrap_err();
            assert_eq!(error.sqlstate(), Some("42883"));
        }
    }
    assert_eq!(budget.peak(), 0);
}

#[test]
fn declared_range_comparisons_select_the_catalog_operator_for_their_type_identity() {
    use crate::ast::{RangeAlignment, RangeTypeReference};

    let reference = |name: &str, oid| RangeTypeReference {
        schema: "app".into(),
        name: name.into(),
        oid,
        array_oid: oid + 1,
        alignment: RangeAlignment::Integer,
    };
    let control = ProductionControl::uncontrolled();
    for (ty, other, less_oid) in [
        (
            ColumnType::DeclaredRange(reference("span", 40_001)),
            ColumnType::DeclaredRange(reference("other_span", 40_003)),
            3884,
        ),
        (
            ColumnType::DeclaredMultirange(reference("spans", 40_005)),
            ColumnType::DeclaredMultirange(reference("other_spans", 40_007)),
            2862,
        ),
    ] {
        for (left, right) in [(Some(&ty), None), (None, Some(&ty)), (Some(&ty), Some(&ty))] {
            let selected =
                binary_operator_types_with_control(BinaryOp::Less, left, right, &control).unwrap();
            assert_eq!(
                (&selected[0], &selected[1], &selected[2]),
                (&ty, &ty, &ColumnType::Boolean)
            );
            let entry = binary_operator_catalog_entry(BinaryOp::Less, [&selected[0], &selected[1]])
                .unwrap();
            assert_eq!(entry.oid, less_oid);
        }
        let error =
            binary_operator_types_with_control(BinaryOp::Less, Some(&ty), Some(&other), &control)
                .unwrap_err();
        assert_eq!(error.sqlstate(), Some("42883"));
        let error = binary_operator_catalog_entry(BinaryOp::Less, [&ty, &other]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42883"));
    }
}

#[test]
fn equality_array_type_retains_declared_modifiers_and_owns_one_result_copy() {
    let left = ColumnType::Array(Box::new(ColumnType::Varchar(Some(12))));
    let right = ColumnType::Array(Box::new(ColumnType::Varchar(Some(48))));
    let budget = MemoryBudget::new(4096);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let ty = equality_operand_type_with_control(&left, &right, &control).unwrap();
    assert_eq!(*ty, left);
    assert_eq!(ty.reserved_bytes(), size_of::<ColumnType>());
    assert_eq!(budget.used(), ty.reserved_bytes());
    drop(ty);
    assert_eq!(budget.used(), 0);
}

#[test]
fn type_result_errors_preserve_resource_identity_and_both_cancellation_sources() {
    let budget = MemoryBudget::new(0);
    let cancellation = CancellationToken::new();
    let control = ProductionControl::new(&budget, &cancellation, &cancellation);
    let array = ColumnType::Array(Box::new(ColumnType::Integer));
    assert_eq!(
        equality_operand_type_with_control(&array, &array, &control)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    assert_eq!(
        binary_result_type_with_control(BinaryOp::Equal, Some(&array), Some(&array), &control)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    for cancel_original in [true, false] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let control = ProductionControl::new(&budget, &original, &invoking);
        assert_eq!(
            unary_minus_result_type_with_control(&ColumnType::Integer, &control)
                .unwrap_err()
                .sqlstate(),
            Some("57014")
        );
        assert_eq!(
            equality_operand_type_with_control(
                &ColumnType::Integer,
                &ColumnType::Integer,
                &control
            )
            .unwrap_err()
            .sqlstate(),
            Some("57014")
        );
        assert_eq!(
            binary_result_type_with_control(BinaryOp::Equal, Some(&array), Some(&array), &control)
                .unwrap_err()
                .sqlstate(),
            Some("57014")
        );
    }
    assert_eq!(budget.used(), 0);
}
