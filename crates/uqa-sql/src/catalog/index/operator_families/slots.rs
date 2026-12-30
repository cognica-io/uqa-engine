//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Index access method contracts for operator and support function slots.
//! The handler determines slot widths, signature rules and catalog dependency strength.

use super::declared::{Member, MemberTarget};
use crate::{
    ast::IndexMemberKind,
    catalog::access_methods::{
        AccessMethod, AccessMethodOID, BRIN, BTREE, GIN, GIST, HASH, SPGIST,
    },
    SQLError,
};

pub const COMPARISON: i16 = 1;
pub(crate) const HASH_STANDARD: i16 = 1;
const HASH_EXTENDED: i16 = 2;
pub(crate) const SORT_SUPPORT: i16 = 2;
const IN_RANGE: i16 = 3;
const EQUAL_IMAGE: i16 = 4;
const SKIP_SUPPORT: i16 = 6;

#[derive(Clone, Copy)]
pub struct MethodSlots {
    pub strategies: i16,
    pub functions: i16,
    pub options: i16,
    pub storage: bool,
    pub ordering: bool,
}

impl AccessMethod {
    #[must_use]
    pub fn support_slots(self) -> Option<MethodSlots> {
        let arbitrary = i16::MAX;
        let (strategies, functions, options, storage, ordering) = match self.handler_oid {
            id if id == BTREE.handler_oid => (5, SKIP_SUPPORT, 5, false, false),
            id if id == HASH.handler_oid => (1, 3, 3, false, false),
            id if id == GIN.handler_oid => (arbitrary, 7, 7, true, false),
            id if id == GIST.handler_oid => (arbitrary, 12, 10, true, true),
            id if id == SPGIST.handler_oid => (arbitrary, 7, 7, true, true),
            id if id == BRIN.handler_oid => (arbitrary, 15, 5, true, false),
            _ => return None,
        };
        Some(MethodSlots {
            strategies,
            functions,
            options,
            storage,
            ordering,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Attachment {
    MatchingClass,
    Required,
    Family,
    Declared,
}

impl Member {
    #[must_use]
    pub fn attachment(self, method: AccessMethodOID) -> Attachment {
        let number = self.slot.number;
        let function = matches!(self.target, MemberTarget::Function(_));
        match method {
            m if m == BTREE.oid || m == HASH.oid => {
                let required = if m == BTREE.oid {
                    COMPARISON
                } else {
                    HASH_STANDARD
                };
                if self.slot.left == self.slot.right && (!function || number == required) {
                    Attachment::MatchingClass
                } else {
                    Attachment::Family
                }
            }
            m if m == GIST.oid || m == GIN.oid || m == SPGIST.oid => {
                let required = if m == GIST.oid {
                    matches!(number, 1 | 2 | 5..=7)
                } else if m == GIN.oid {
                    matches!(number, 2 | 3)
                } else {
                    matches!(number, 1..=5)
                };
                if function && required {
                    Attachment::Required
                } else {
                    Attachment::Family
                }
            }
            _ => Attachment::Declared,
        }
    }

    #[must_use]
    pub fn required(self, method: AccessMethodOID) -> bool {
        self.class.is_some() || self.attachment(method) == Attachment::Required
    }
}

pub fn invalid(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "42P17".into(),
        message: message.into(),
    }
}

impl MethodSlots {
    pub fn number(self, kind: IndexMemberKind, number: i32) -> Result<i16, SQLError> {
        let (label, max) = match kind {
            IndexMemberKind::Function => ("function", self.functions),
            IndexMemberKind::Operator => ("operator", self.strategies),
        };
        i16::try_from(number)
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| {
                invalid(format!(
                    "invalid {label} number {number}, must be between 1 and {max}"
                ))
            })
    }
}

type Pair = [i64; 2];

fn parameters(
    arguments: &[i64],
    output: i64,
    count: usize,
    expected: i64,
    label: &str,
) -> Result<(), SQLError> {
    if arguments.len() != count {
        let arity = match count {
            1 => "one argument",
            2 => "two arguments",
            5 => "five arguments",
            _ => unreachable!(),
        };
        return Err(invalid(format!("{label} must have {arity}")));
    }
    result(output, expected, label)
}

fn result(output: i64, expected: i64, label: &str) -> Result<(), SQLError> {
    use crate::catalog::operators::OperandType;
    if output != expected {
        let name = if expected == OperandType::Int4 as i64 {
            "integer"
        } else if expected == OperandType::Int8 as i64 {
            "bigint"
        } else if expected == OperandType::Bool as i64 {
            "boolean"
        } else {
            "void"
        };
        return Err(invalid(format!("{label} must return {name}")));
    }
    Ok(())
}

/// Explicit associated types take precedence over inferred types and the class input.
pub fn function_types(
    method: &AccessMethod,
    number: i16,
    arguments: &[i64],
    output: i64,
    associated: Option<Pair>,
    class: Option<i64>,
) -> Result<Pair, SQLError> {
    use crate::catalog::{
        operators::OperandType as Ty,
        type_metadata::{pg_type_oid, INTERNAL_OID},
    };
    let void = pg_type_oid(&crate::ast::ColumnType::Void);
    let cross = associated.is_some_and(|[left, right]| left != right);
    let mut inferred = None;
    if method.support_slots().is_some_and(|s| s.options == number) {
        if let (Some(input), Some(pair)) = (class, associated) {
            if pair != [input; 2] {
                return Err(invalid("associated data types for operator class options parsing functions must match opclass input type"));
            }
        }
        if cross {
            return Err(invalid("left and right associated data types for operator class options parsing functions must match"));
        }
        if arguments != [INTERNAL_OID] || output != void {
            return Err(invalid("invalid operator class options parsing function"));
        }
    } else if method.oid == BTREE.oid {
        match number {
            COMPARISON => {
                parameters(
                    arguments,
                    output,
                    2,
                    Ty::Int4 as i64,
                    "ordering comparison functions",
                )?;
                inferred = Some([arguments[0], arguments[1]]);
            }
            IN_RANGE => {
                parameters(
                    arguments,
                    output,
                    5,
                    Ty::Bool as i64,
                    "ordering in_range functions",
                )?;
                inferred = Some([arguments[0], arguments[2]]);
            }
            EQUAL_IMAGE => {
                parameters(
                    arguments,
                    output,
                    1,
                    Ty::Bool as i64,
                    "ordering equal image functions",
                )?;
                if cross {
                    return Err(invalid(
                        "ordering equal image functions must not be cross-type",
                    ));
                }
            }
            SORT_SUPPORT | SKIP_SUPPORT => {
                let label = if number == SORT_SUPPORT {
                    "ordering sort support functions"
                } else {
                    "btree skip support functions"
                };
                if arguments != [INTERNAL_OID] {
                    return Err(invalid(format!("{label} must accept type \"internal\"")));
                }
                result(output, void, label)?;
                if number == SKIP_SUPPORT && cross {
                    return Err(invalid(
                        "btree skip support functions must not be cross-type",
                    ));
                }
            }
            _ => return Err(invalid("invalid ordering function number")),
        }
    } else if method.oid == HASH.oid {
        match number {
            HASH_STANDARD => parameters(arguments, output, 1, Ty::Int4 as i64, "hash function 1")?,
            HASH_EXTENDED => parameters(arguments, output, 2, Ty::Int8 as i64, "hash function 2")?,
            _ => return Err(invalid("invalid hash function number")),
        }
        inferred = Some([arguments[0]; 2]);
    }
    associated
        .or(inferred)
        .or_else(|| class.map(|ty| [ty; 2]))
        .ok_or_else(|| {
            invalid("associated data types must be specified for index support function")
        })
}
