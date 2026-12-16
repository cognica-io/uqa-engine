//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator volatility borrows static declarations and retains every concrete type candidate under its production scope.

use super::{
    base_type, binary_operator_types_with_control, catalog, resolution, undefined_binary_operator,
    BinaryOp, BinaryOperatorCatalogEntry, ColumnType, FunctionVolatility, ProductionControl,
    SQLError,
};

pub fn binary_operator_volatility_with_control(
    op: BinaryOp,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<FunctionVolatility, SQLError> {
    let targets = binary_operator_types_with_control(op, left, right, control)?;
    for (source, target) in [(left, &targets[0]), (right, &targets[1])] {
        if let Some(source) = source {
            if crate::type_resolution::cast_volatility_with_control(source, target, control)?
                != FunctionVolatility::Immutable
            {
                return Ok(FunctionVolatility::Stable);
            }
        }
    }
    Ok(named_binary_operator_catalog_entry_with_control(
        op.sql(),
        [&targets[0], &targets[1]],
        control,
    )?
    .volatility())
}

pub(super) fn named_binary_operator_catalog_entry_with_control(
    name: &str,
    operands: [&ColumnType; 2],
    control: &ProductionControl<'_>,
) -> Result<BinaryOperatorCatalogEntry, SQLError> {
    control.check()?;
    for polymorphic in [false, true] {
        let shared = if polymorphic {
            let Some((_, family)) = resolution::shared_polymorphic_input(
                Some(operands[0]),
                Some(operands[1]),
                control,
            )?
            else {
                break;
            };
            Some(family)
        } else {
            None
        };
        for (candidate, left, right, result_type, oid, function_oid) in catalog::named(name) {
            control.check()?;
            let matches = if let Some(family) = shared {
                left == family && right == family
            } else {
                resolution::declared_pair(left, right, operands.map(Some)).is_some()
                    || resolution::range_operands(left, right, operands.map(Some)).is_some()
                    || (catalog_operand_matches(left, operands[0], control)?
                        && catalog_operand_matches(right, operands[1], control)?)
            };
            if matches {
                return Ok(BinaryOperatorCatalogEntry {
                    name: candidate,
                    operand_types: [left, right],
                    result_type,
                    oid,
                    function_oid,
                });
            }
        }
    }
    Err(undefined_binary_operator(
        name,
        Some(operands[0]),
        Some(operands[1]),
    ))
}

fn catalog_operand_matches(
    declared: &str,
    actual: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    use crate::catalog::type_metadata::pg_type_oid;

    let declared = resolution::catalog_type_with_control(declared, control)?;
    Ok(declared
        .as_deref()
        .is_some_and(|ty| pg_type_oid(ty) == pg_type_oid(base_type(actual))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    #[test]
    fn operator_procedure_volatility_matches_postgresql() {
        use crate::catalog::{builtin_routines::bootstrap_routine_by_oid, operators::OPERATORS};
        use sha2::{Digest, Sha256};

        let mut digest = Sha256::new();
        for op in OPERATORS {
            let procedure = bootstrap_routine_by_oid(i64::from(op.function)).unwrap();
            let volatility =
                if let Some(binary) = super::super::binary_operator_by_oid(i64::from(op.oid)) {
                    binary.volatility().catalog_code()
                } else {
                    procedure.volatility
                };
            digest.update(format!("{} {} {}\n", op.oid, procedure.oid, volatility));
        }
        assert_eq!(
            format!("{:x}", digest.finalize()),
            "b84c4fff9fbab477660e6f9d1e4a9a3d7aa6d0e5c2768d4d3614890aa9837e01"
        );
    }

    #[test]
    fn controlled_operator_volatility_releases_selection_and_cast_scratch() {
        for (left, right, expected) in [
            (
                ColumnType::Integer,
                ColumnType::Integer,
                FunctionVolatility::Immutable,
            ),
            (
                ColumnType::Date,
                ColumnType::TimestampTz,
                FunctionVolatility::Stable,
            ),
            (
                ColumnType::Array(Box::new(ColumnType::Text)),
                ColumnType::Array(Box::new(ColumnType::Text)),
                FunctionVolatility::Immutable,
            ),
        ] {
            let budget = MemoryBudget::new(1 << 18);
            let token = CancellationToken::new();
            let control = ProductionControl::new(&budget, &token, &token);
            let value = binary_operator_volatility_with_control(
                BinaryOp::Less,
                Some(&left),
                Some(&right),
                &control,
            )
            .unwrap();
            assert_eq!(value, expected);
            assert_eq!(budget.used(), 0);
        }
    }
}
