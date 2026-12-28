//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native numeric input shared by regobject execution and stored-reference validation.

/// REGOPER and REGOPERATOR leave a dash available as the minus operator.
/// Their invalid OID has the same decimal representation as an unknown OID.
pub const fn zero_spelling(ty: &crate::ColumnType) -> Option<&'static str> {
    use crate::ColumnType;
    match ty {
        ColumnType::Regoper | ColumnType::Regoperator => Some("0"),
        ColumnType::Regproc
        | ColumnType::Regprocedure
        | ColumnType::Regtype
        | ColumnType::Regrole
        | ColumnType::Regnamespace
        | ColumnType::Regcollation
        | ColumnType::Regconfig
        | ColumnType::Regdictionary
        | ColumnType::Regclass => Some("-"),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum NumericRegobjectOid {
    NotNumeric,
    Valid(i64),
    InvalidSyntax,
    OutOfRange,
}

/// `parseDashOrOid` recognizes `-` and digit strings before name lookup. Digit strings retain `oidin`'s radix and uint32 range; signs and whitespace belong to the name path.
pub fn numeric_regobject_oid(input: &str) -> NumericRegobjectOid {
    super::work::inline(numeric_regobject_oid_with_work(
        input,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary OID parsing has no cancellation or allocation")
}

pub(crate) async fn numeric_regobject_oid_with_work(
    input: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut (impl super::work::Work + Send),
) -> Result<NumericRegobjectOid, crate::SQLError> {
    if input == "-" {
        return Ok(NumericRegobjectOid::Valid(0));
    }
    if input.is_empty() {
        return Ok(NumericRegobjectOid::NotNumeric);
    }
    let mut leading_zeros = 0;
    let mut offset = 0;
    for part in input.as_bytes().chunks(4096) {
        work.checkpoint().await?;
        control.check()?;
        if !part.iter().all(u8::is_ascii_digit) {
            return Ok(NumericRegobjectOid::NotNumeric);
        }
        if leading_zeros == offset {
            leading_zeros += part.iter().take_while(|byte| **byte == b'0').count();
        }
        offset += part.len();
    }
    let radix = if input.len() > 1 && input.starts_with('0') {
        8
    } else {
        10
    };
    // Without the leading zeros the standard parser reaches a value, invalid digit or u32 overflow within its fixed precision.
    let significant = &input[leading_zeros.min(input.len() - 1)..];
    Ok(match u32::from_str_radix(significant, radix) {
        Ok(oid) => NumericRegobjectOid::Valid(i64::from(oid)),
        Err(error) if matches!(error.kind(), std::num::IntErrorKind::InvalidDigit) => {
            NumericRegobjectOid::InvalidSyntax
        }
        Err(_) => NumericRegobjectOid::OutOfRange,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_regobject_numeric_inputs_preserve_postgresql_radix_and_name_boundaries() {
        // PostgreSQL 18.4 outcomes: backup_sequence_arguments_oracle.expected.txt.
        let observed = allocation_counter::measure(|| {
            for (input, expected) in [
                ("-", 0),
                ("0", 0),
                ("010", 8),
                ("4294967295", 4_294_967_295),
            ] {
                assert_eq!(
                    numeric_regobject_oid(input),
                    NumericRegobjectOid::Valid(expected)
                );
            }
            assert_eq!(
                numeric_regobject_oid("08"),
                NumericRegobjectOid::InvalidSyntax
            );
            assert_eq!(
                numeric_regobject_oid("4294967296"),
                NumericRegobjectOid::OutOfRange
            );
            for input in ["+5", " 5", "", "public.\"123\"", "public.\"-\""] {
                assert_eq!(
                    numeric_regobject_oid(input),
                    NumericRegobjectOid::NotNumeric
                );
            }
        });
        assert_eq!(observed.count_total, 0);
    }
}
