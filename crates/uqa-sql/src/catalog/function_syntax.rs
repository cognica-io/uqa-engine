//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in routine declarations used to recognize special SQL call syntax in parser output and stored catalog expressions.

use crate::{
    ast::FunctionCallSyntax,
    catalog::builtin_routines::{UnicodeFunction, UnicodeOperation},
};

fn unicode_syntax(function: UnicodeFunction) -> Option<FunctionCallSyntax> {
    match function.operation {
        UnicodeOperation::Normalize => Some(FunctionCallSyntax::Normalize),
        UnicodeOperation::IsNormalized => Some(FunctionCallSyntax::IsNormalized),
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub struct SyntaxRoutine {
    pub oid: i64,
    pub name: &'static str,
    pub argument_types: &'static [i64],
    pub result_type: i64,
    pub volatility: &'static str,
    pub source: &'static str,
    syntax: FunctionCallSyntax,
}

const fn extract(
    oid: i64,
    argument_types: &'static [i64],
    volatility: &'static str,
    source: &'static str,
) -> SyntaxRoutine {
    SyntaxRoutine {
        oid,
        name: "extract",
        argument_types,
        result_type: 1700,
        volatility,
        source,
        syntax: FunctionCallSyntax::Extract,
    }
}

pub const ROUTINES: [SyntaxRoutine; 6] = [
    extract(6199, &[25, 1082], "i", "extract_date"),
    extract(6200, &[25, 1083], "i", "extract_time"),
    extract(6201, &[25, 1266], "i", "extract_timetz"),
    extract(6202, &[25, 1114], "i", "extract_timestamp"),
    extract(6203, &[25, 1184], "s", "extract_timestamptz"),
    extract(6204, &[25, 1186], "i", "extract_interval"),
];

pub(crate) fn parsed_call(name: &str) -> Option<FunctionCallSyntax> {
    if let Some(function) = UnicodeFunction::lookup(name) {
        return unicode_syntax(function);
    }
    let local = name.strip_prefix("pg_catalog.")?;
    ROUTINES
        .iter()
        .find(|routine| routine.name == local)
        .map(|routine| routine.syntax)
}

pub(crate) fn stored_call(oid: i64) -> Option<FunctionCallSyntax> {
    if let Some(function) = UnicodeFunction::by_oid(oid) {
        return unicode_syntax(function);
    }
    ROUTINES
        .iter()
        .find(|routine| routine.oid == oid)
        .map(|routine| routine.syntax)
}
