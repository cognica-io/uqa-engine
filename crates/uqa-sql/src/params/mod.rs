//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind parameters for `Engine::sql(query, params)`.

pub use uqa_sql_types::params::*;
mod record;
pub use record::create_record_parameter_with_control;
mod range;
pub use range::{
    create_multirange_parameter_with_control, create_range_parameter_with_control,
    RangeParameterBounds,
};
mod array;
mod input;
pub use array::create_array_parameter_with_control;
pub use input::create_typed_parameter_with_control;
mod binding;
pub use binding::{
    bind_declared_parameter_types, bind_parameter_type_with_control, bind_parameter_types,
};
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ColumnType;
    use uqa_core::Value;

    #[test]
    fn deferred_parameter_keeps_scalar_carriers_compact_and_errors_lazy() {
        assert!(size_of::<SQLParam>() <= size_of::<(Value, ColumnType, usize)>());
        let error = crate::plpgsql::runtime_diagnostics::unassigned_record("r");
        let parameter = SQLParam::DeferredError {
            ty: ColumnType::SmallInteger,
            error: Box::new((&error).into()),
        };
        assert_eq!(parameter.scalar_value(), None);
        assert_eq!(
            parameter.declared_scalar_type(),
            Some(&ColumnType::SmallInteger)
        );
        let observed = parameter.to_value().unwrap_err();
        assert_eq!(observed.sqlstate(), error.sqlstate());
        assert_eq!(observed.to_string(), error.to_string());
        assert_eq!(observed.detail(), error.detail());
        assert_eq!(observed.hint(), error.hint());
    }
}

#[cfg(test)]
mod packed {
    mod tests;
}
#[cfg(test)]
mod tensor_tests;
