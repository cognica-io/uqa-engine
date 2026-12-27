//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed OUT parameters shared by range functions and record-valued SELECT targets.

use crate::ast::FunctionBinding;
pub(crate) use crate::schema::FixedRecordOutput;
use crate::ColumnType;
pub(crate) fn fixed_record_for_call(
    name: &str,
    binding: Option<&FunctionBinding>,
) -> Option<FixedRecordOutput> {
    use crate::catalog::builtin_routines::UnnestFunction;
    if UnnestFunction::for_call(name, binding) == Some(UnnestFunction::Lexemes) {
        return Some(FixedRecordOutput {
            names: &UnnestFunction::LEXEME_COLUMNS,
            types: UnnestFunction::lexeme_types(),
        });
    }
    if let Some(function) = crate::catalog::builtin_routines::JSONFunction::table(name, binding) {
        return (function.columns().len() > 1).then(|| FixedRecordOutput {
            names: &function.entry.argument_names[function.entry.argument_types.len()..],
            types: function.columns(),
        });
    }
    if let Some(report) = crate::catalog::extensions::ModelReport::for_call(name, binding) {
        let (names, types) = report.columns();
        return Some(FixedRecordOutput { names, types });
    }
    if let Some(operation) = crate::catalog::record_function::CatalogRecord::for_call(name, binding)
    {
        return Some(FixedRecordOutput {
            names: operation.output_names(),
            types: operation.output_types(),
        });
    }
    let name = match binding {
        Some(binding) if binding.builtin => binding.name.as_ref(),
        Some(_) => return None,
        None => name,
    };
    fixed_record_output(crate::semantics::normalized_builtin_dispatch_name(name))
}

fn fixed_record_output(name: &str) -> Option<FixedRecordOutput> {
    use ColumnType::{BigInteger, Boolean, Oid, Text};
    let (names, types): (&[&str], &[ColumnType]) = match name {
        "ts_token_type" => {
            const {
                (
                    crate::catalog::text_search::TOKEN_COLUMNS,
                    &[ColumnType::Integer, Text, Text],
                )
            }
        }
        "pg_get_sequence_data" => const { (&["last_value", "is_called"], &[BigInteger, Boolean]) },
        "pg_sequence_parameters" => {
            const {
                (
                    &[
                        "start_value",
                        "minimum_value",
                        "maximum_value",
                        "increment",
                        "cycle_option",
                        "cache_size",
                        "data_type",
                    ],
                    &[
                        BigInteger, BigInteger, BigInteger, BigInteger, Boolean, BigInteger, Oid,
                    ],
                )
            }
        }
        "aclexplode" => {
            const {
                (
                    &["grantor", "grantee", "privilege_type", "is_grantable"],
                    &[Oid, Oid, Text, Boolean],
                )
            }
        }
        _ => return None,
    };
    Some(FixedRecordOutput { names, types })
}
