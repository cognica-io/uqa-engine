//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Coordinates for a physical hash bucket. The full SQL restriction must
//! always recheck the rows returned for a bucket, including singleton hits.

use super::PreparedIndex;
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{catalog::index::operator_classes::HashSupport, expr::SQLValueCatalog, SQLError};

impl PreparedIndex {
    pub(super) fn hash_support(
        &self,
        catalog: Option<&dyn SQLValueCatalog>,
    ) -> Result<HashSupport, SQLError> {
        let class = self
            .definition
            .column_order
            .first()
            .and_then(|key| key.operator_class_oid)
            .ok_or_else(|| SQLError::Internal("missing hash operator class".into()))?;
        HashSupport::select(class, &self.name, catalog)
    }

    pub(super) fn bucket(
        &self,
        support: HashSupport,
        value: &Value,
        collation: Option<u32>,
        catalog: Option<&dyn SQLValueCatalog>,
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        control.check()?;
        let code = if let Some(oid) = support.procedure {
            let catalog = catalog
                .ok_or_else(|| SQLError::Internal("missing hash procedure catalog".into()))?;
            uqa_sql::catalog::index::operator_classes::hash_with_procedure(
                oid, value, catalog, control,
            )?
        } else {
            let ty = self
                .definition
                .key_types
                .first()
                .ok_or_else(|| SQLError::Internal("missing hash key type".into()))?;
            let input = uqa_sql::catalog::collations::InputCollation::new(
                collation.unwrap_or(uqa_sql::catalog::collations::DEFAULT_COLLATION_OID as u32),
                catalog,
            );
            if let Some(code) = uqa_sql::expr::hash_index_value(ty, value, input, control)? {
                return Ok(Value::Int(i64::from(code)));
            }
            let key = crate::distinct::canonical_collated_row_key(
                std::iter::once((Some(value), Some(ty), collation)),
                catalog,
                control,
            )?;
            uqa_sql::expr::hash_index_bytes(&key, control)?
        };
        Ok(Value::Int(i64::from(code)))
    }
}
