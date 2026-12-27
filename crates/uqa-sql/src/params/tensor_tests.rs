//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::dense_value_type;
use crate::SQLError;
use uqa_core::{memory::ProductionControl, Value};
#[test]
fn only_unmodified_dense_types_take_their_width_from_a_nonempty_value() {
    use crate::ColumnType::{Tensor, Vector};
    let row = Value::List(vec![Value::Float(1.0), Value::Float(-2.0)]);
    let empty = Value::List(vec![]);
    assert_eq!(dense_value_type(&Vector(0), &row).unwrap(), Some(Vector(2)));
    assert!(dense_value_type(&Vector(3), &row).unwrap().is_none());
    assert!(dense_value_type(&Vector(0), &empty).is_err());
    assert!(dense_value_type(&Tensor(0), &empty).is_err());
    assert!(dense_value_type(&Tensor(3), &empty).unwrap().is_none());
    assert!(dense_value_type(&Tensor(0), &Value::Null)
        .unwrap()
        .is_none());
    let rows = Value::List(vec![row, Value::List(vec![Value::Float(3.0)])]);
    let target = dense_value_type(&Tensor(0), &rows).unwrap().unwrap();
    assert_eq!(target, Tensor(2));
    let control = ProductionControl::uncontrolled();
    let result = crate::assignment::conversion::convert_value_to_column_type_with_control(
        control.copy_value(&rows).unwrap(),
        &target,
        &control,
    );
    assert!(matches!(
        result,
        Err(SQLError::VectorDimMismatch {
            expected: 2,
            actual: 1
        })
    ));
}
