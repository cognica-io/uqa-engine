//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 search path and temporary namespace inquiries.

use super::BuiltinRoutineCatalogEntry;

pub(crate) const CURRENT_SCHEMA: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 1402,
    name: "current_schema",
    kind: "f",
    strict: true,
    volatility: "s",
    parallel: "u",
    leakproof: false,
    return_type: 19,
    argument_types: &[],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "current_schema",
};

pub(crate) const CURRENT_SCHEMAS: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 1403,
    name: "current_schemas",
    return_type: crate::catalog::type_metadata::NAME_ARRAY_OID,
    argument_types: &[16],
    source: "current_schemas",
    ..CURRENT_SCHEMA
};

catalog_routines! {
    @CurrentSchema CURRENT_SCHEMA,
    @CurrentSchemas CURRENT_SCHEMAS,
    @TemporarySchema
    BuiltinRoutineCatalogEntry {
        oid: 2854,
        name: "pg_my_temp_schema",
        kind: "f",
        strict: true,
        volatility: "s",
        parallel: "r",
        leakproof: false,
        return_type: 26,
        argument_types: &[],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_my_temp_schema",
    },
    @OtherTemporarySchema
    BuiltinRoutineCatalogEntry {
        oid: 2855,
        name: "pg_is_other_temp_schema",
        kind: "f",
        strict: true,
        volatility: "s",
        parallel: "s",
        leakproof: false,
        return_type: 16,
        argument_types: &[26],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_is_other_temp_schema",
    },
}

impl super::CatalogScalar {
    /// Materialize an inquiry only after strictness has been applied. A NULL argument must not request a path from the session.
    pub fn search_path_value(
        self,
        arguments: &[uqa_core::Value],
        fetch: impl FnOnce(bool) -> Result<Vec<String>, crate::SQLError>,
    ) -> Result<uqa_core::Value, crate::SQLError> {
        use crate::SQLError;
        use uqa_core::{ArrayValue, Value};

        match (self, arguments) {
            (Self::CurrentSchema, []) => Ok(fetch(false)?
                .into_iter()
                .next()
                .map_or(Value::Null, Value::Str)),
            (Self::CurrentSchemas, [Value::Null]) => Ok(Value::Null),
            (Self::CurrentSchemas, [Value::Bool(implicit)]) => {
                let names = fetch(*implicit)?.into_iter().map(Value::Str).collect();
                ArrayValue::try_new(names)
                    .map(Value::Array)
                    .ok_or_else(|| SQLError::TypeMismatch("invalid current_schemas result".into()))
            }
            (Self::CurrentSchema, _) => Err(SQLError::TypeMismatch(
                "current_schema takes no arguments".into(),
            )),
            (Self::CurrentSchemas, _) => Err(SQLError::TypeMismatch(
                "current_schemas takes one boolean argument".into(),
            )),
            _ => Err(SQLError::Internal("expected a search path inquiry".into())),
        }
    }
}
