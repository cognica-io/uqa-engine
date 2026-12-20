//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed OUT parameters shared by range functions and record-valued SELECT targets.

use crate::ast::FunctionBinding;
use crate::schema::{RecordDescriptor, RecordFieldMetadata, RecordFields, RecordMetadata};
use crate::{ColumnType, SQLError};
use uqa_core::memory::{ProductionControl, ProductionVec};

#[derive(Clone, Copy)]
pub(crate) struct FixedRecordOutput {
    pub names: &'static [&'static str],
    pub types: &'static [ColumnType],
}

impl FixedRecordOutput {
    pub(crate) fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        use crate::catalog::builtin_routines::UnnestFunction;
        if UnnestFunction::for_call(name, binding) == Some(UnnestFunction::Lexemes) {
            return Some(Self {
                names: &UnnestFunction::LEXEME_COLUMNS,
                types: UnnestFunction::lexeme_types(),
            });
        }
        if let Some(function) = crate::catalog::builtin_routines::JSONFunction::table(name, binding)
        {
            return (function.columns().len() > 1).then(|| Self {
                names: &function.entry.argument_names[function.entry.argument_types.len()..],
                types: function.columns(),
            });
        }
        if let Some(report) = crate::catalog::extensions::ModelReport::for_call(name, binding) {
            let (names, types) = report.columns();
            return Some(Self { names, types });
        }
        if let Some(operation) =
            crate::catalog::record_function::CatalogRecord::for_call(name, binding)
        {
            return Some(Self {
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

    pub(crate) fn metadata(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<RecordMetadata, SQLError> {
        let types = RecordFields::from_types_with_control(self.types.iter().map(Some), control)?;
        let mut names = ProductionVec::new(*control);
        let mut fields = ProductionVec::new(*control);
        for (&name, ty) in self.names.iter().zip(self.types) {
            names.push_produced(control.copy_text(name)?)?;
            fields.push_copy(RecordFieldMetadata {
                collation_oid: u32::try_from(crate::catalog::type_metadata::pg_type_collation_oid(
                    ty,
                ))
                .expect("field collation identity"),
                sql_unknown: false,
            })?;
        }
        let descriptor = RecordDescriptor::from_parts_with_control(
            types.clone(),
            Some(names.finish()?),
            fields.finish()?,
            control,
        )?;
        Ok(RecordMetadata {
            types: Some(types),
            descriptor: Some(descriptor),
        })
    }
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
