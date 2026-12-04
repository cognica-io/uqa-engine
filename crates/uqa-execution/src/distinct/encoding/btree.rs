//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected native input keys reuse exact SQL framing and borrowed array traversal.

use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};
use uqa_sql::{
    catalog::index::operator_classes::BoundBTreeOperatorClass,
    expr::{with_btree_input, BTreeInput, SQLValueCatalog},
    SQLError,
};

/// Exact keys under the class's binary text equality. SQL owns input interpretation and the record descriptor supplies each field's collation.
pub fn btree_input_binary_key_with_catalog_and_control(
    binding: BoundBTreeOperatorClass<'_>,
    value: &Value,
    catalog: Option<&dyn SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, SQLError> {
    btree_input_key_with_collation_and_control(
        binding,
        value,
        uqa_sql::catalog::collations::C_COLLATION_OID,
        catalog,
        control,
    )
}

pub(crate) fn btree_input_key_with_collation_and_control(
    binding: BoundBTreeOperatorClass<'_>,
    value: &Value,
    collation: u32,
    catalog: Option<&dyn SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, SQLError> {
    let collation = uqa_sql::catalog::collations::comparison_collation(
        Some(binding.declared_type()),
        binding.comparison_collation(collation),
    );
    with_btree_input(binding, value, catalog, control, |input| match input {
        BTreeInput::Value(value, ty) => super::canonical_collated_row_key(
            std::iter::once((Some(value), Some(ty), collation)),
            catalog,
            control,
        ),
        BTreeInput::RecordImage(value) => {
            super::record_image_key_with_catalog_and_control(value, catalog, control)
        }
        BTreeInput::Array(array) => {
            let mut output = super::CatalogKeyOutput {
                values: ProductionVec::new(*control),
                enums: catalog,
                sql_hash: true,
            };
            let result = (|| {
                super::encode_len(1, &mut output)?;
                super::encode_array_with_control(array, collation, &mut output, control)
            })();
            result.map_err(super::sql_error)?;
            Ok(output.values.finish()?)
        }
    })
}

#[cfg(test)]
mod tests;
