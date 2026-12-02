//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed OUT parameters shared by range functions and record-valued SELECT targets.

use crate::ColumnType;

pub(crate) struct FixedRecordOutput {
    pub names: &'static [&'static str],
    pub types: &'static [ColumnType],
}

pub(crate) fn fixed_record_output(name: &str) -> Option<FixedRecordOutput> {
    use ColumnType::{BigInteger, Boolean, Json, JsonB, Oid, Text};
    let (names, types): (&[&str], &[ColumnType]) = match name {
        "pg_get_wait_events" => {
            const {
                (
                    &crate::catalog::wait_events::NAMES,
                    &crate::catalog::wait_events::TYPES,
                )
            }
        }
        "pg_lock_status" => (
            crate::catalog::lock_status::NAMES,
            crate::catalog::lock_status::TYPES,
        ),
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
        "json_each" => const { (&["key", "value"], &[Text, Json]) },
        "jsonb_each" => const { (&["key", "value"], &[Text, JsonB]) },
        "json_each_text" | "jsonb_each_text" => const { (&["key", "value"], &[Text, Text]) },
        _ => return None,
    };
    Some(FixedRecordOutput { names, types })
}
