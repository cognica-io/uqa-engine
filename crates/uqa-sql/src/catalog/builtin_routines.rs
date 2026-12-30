//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 built-in routine metadata exposed through the virtual catalogs.

// Keep the executor operation next to the procedure declaration. All rows
// still participate in the common name and OID indexes, including overloads.
macro_rules! catalog_routines {
    ($($( @ $operation:ident )? $entry:expr),* $(,)?) => {
        pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[$($entry),*];
        pub(super) const OPERATIONS: &[(i64, super::CatalogScalar)] = &[
            $($( (($entry).oid,super::CatalogScalar::$operation), )?)*
        ];
    };
}

mod projections;
pub use projections::CatalogScalar;
mod comments;
mod identities;
mod input_collation;
pub(crate) use identities::{
    bootstrap_candidates, fixed_procedure_dispatch, lookup_catalog_name, named_routine_oid,
    named_routine_oid_with_control, operation_for_call, with_catalog_name,
};
pub use identities::{
    builtin_routine_identities, builtin_routine_identity, declaration_oid, BuiltinRoutineIdentity,
};
pub(crate) use input_collation::{binds_input_collation, stored_input_collation};

use crate::catalog::{
    access_methods::{AccessMethod, AccessMethodKind, ACCESS_METHODS},
    json_path::{JSONExtractPathFunction, JSON_PATH_FUNCTIONS},
    languages::{C_LANGUAGE, INTERNAL_LANGUAGE, SQL_LANGUAGE},
    record_function::CatalogRecord,
    security::privilege_inquiries::ObjectPrivilegeFunction::{LargeObject, Parameter},
};

#[derive(Debug, Clone, Copy)]
pub struct BuiltinRoutineCatalogEntry {
    pub oid: i64,
    pub name: &'static str,
    pub kind: &'static str,
    pub strict: bool,
    pub volatility: &'static str,
    pub parallel: &'static str,
    pub leakproof: bool,
    pub return_type: i64,
    pub argument_types: &'static [i64],
    pub argument_names: &'static [&'static str],
    pub default_arguments: usize,
    pub argument_defaults: Option<&'static str>,
    pub source: &'static str,
}

/// Host source handlers have ordinary immutable catalog routine identities; their internal result is an FDW dispatch table.
pub fn native_foreign_handlers() -> impl Iterator<Item = BuiltinRoutineCatalogEntry> {
    crate::catalog::foreign_wrapper::NativeForeignWrapper::ALL
        .into_iter()
        .map(|native| BuiltinRoutineCatalogEntry {
            oid: native.handler_oid(),
            name: native.handler_name(),
            kind: "f",
            strict: false,
            volatility: "v",
            parallel: "u",
            leakproof: false,
            return_type: 3115,
            argument_types: &[],
            argument_names: &[],
            default_arguments: 0,
            argument_defaults: None,
            source: native.handler_name(),
        })
}

impl BuiltinRoutineCatalogEntry {
    pub(crate) fn type_output_for_call(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> Option<&'static crate::ColumnType> {
        operation_for_call(
            name,
            binding,
            |oid| bootstrap_routine_by_oid(oid)?.output_type(),
            |name| {
                lookup_catalog_name(name, |local| {
                    bootstrap_routines_named(local)
                        .iter()
                        .find_map(|entry| entry.output_type())
                })
            },
        )
    }

    /// The output function is a property of the input type in `pg_type`.
    pub(crate) fn output_type(self) -> Option<&'static crate::ColumnType> {
        let [argument] = self.argument_types else {
            return None;
        };
        if self.return_type != crate::ast::ExpressionPseudoType::CString as i64 {
            return None;
        }
        let ty = super::type_metadata::builtin_scalar_type(u32::try_from(*argument).ok()?)?;
        (super::type_metadata::pg_type_routine_oids(ty).output == self.oid).then_some(ty)
    }

    const fn aggregate(self) -> Option<&'static super::aggregates::signatures::Procedure> {
        if matches!(self.kind.as_bytes(), b"a") {
            super::aggregates::signatures::by_oid(self.oid)
        } else {
            None
        }
    }

    const fn age_implementation(self) -> Option<age::Implementation> {
        match AGEFunction::by_oid(self.oid) {
            Some(function) => Some(function.implementation()),
            None => match AGECallback::by_oid(self.oid) {
                Some(callback) => Some(age::Implementation::C(callback.name())),
                None => None,
            },
        }
    }

    pub const fn library(self) -> Option<&'static str> {
        match self.age_implementation() {
            Some(age::Implementation::C(_)) => Some("$libdir/age"),
            Some(age::Implementation::SQL(_)) => None,
            None => self.bootstrap_library(),
        }
    }

    const fn bootstrap_library(self) -> Option<&'static str> {
        match self.oid {
            13_232 | 13_233 => Some("$libdir/dict_snowball"),
            oid => conversions::library(oid),
        }
    }

    pub const fn language(self) -> i64 {
        match self.age_implementation() {
            Some(age::Implementation::C(_)) => return C_LANGUAGE as i64,
            Some(age::Implementation::SQL(_)) => return SQL_LANGUAGE as i64,
            None if self.bootstrap_library().is_some() => return C_LANGUAGE as i64,
            None => {}
        }
        if matches!(ValueOutput::by_oid(self.oid), Some(ValueOutput::Quote(_)))
            && matches!(self.argument_types, [oid] if *oid == crate::ast::ExpressionPseudoType::AnyElement as i64)
        {
            return SQL_LANGUAGE as i64;
        }
        if matches!(
            self.oid,
            1215 | 1348 | 1384 | 1810 | 1811 | 1993 | 2003 | 2004 | 2074 | 3935 | 3936
        ) || self.declared_sql_body().is_some()
        {
            SQL_LANGUAGE as i64
        } else {
            INTERNAL_LANGUAGE as i64
        }
    }

    const fn declared_sql_body(self) -> Option<&'static str> {
        match operator_support::sql_body(self.oid) {
            Some(body) => Some(body),
            None => scalar_signatures::sql_body(self.oid),
        }
    }

    pub fn sql_body(self) -> Option<String> {
        let (function_oid, parameter_type, collation_oid) = match self.oid {
            1215 => return Some(comments::BODY_1215.into()),
            1348 => return Some(comments::BODY_1348.into()),
            1993 => return Some(comments::BODY_1993.into()),
            1384 => return Some(temporal::DATE_PART_DATE_SQL_BODY.into()),
            2074 => return Some(substrings::SIMILAR_SUBSTRING_SQL_BODY.into()),
            1810 => (720, 17, 0),
            1811 => (1374, 25, 100),
            3935 => return Some(sleep_bodies::PG_SLEEP_FOR_SQL_BODY.into()),
            3936 => return Some(sleep_bodies::PG_SLEEP_UNTIL_SQL_BODY.into()),
            _ => return self.declared_sql_body().map(str::to_owned),
        };
        let mut body = String::from(BIT_LENGTH_SQL_BODY_PREFIX);
        body.push_str(&function_oid.to_string());
        body.push_str(BIT_LENGTH_SQL_BODY_AFTER_FUNCTION);
        body.push_str(&collation_oid.to_string());
        body.push_str(BIT_LENGTH_SQL_BODY_AFTER_INPUT_COLLATION);
        body.push_str(&parameter_type.to_string());
        body.push_str(BIT_LENGTH_SQL_BODY_AFTER_PARAMETER_TYPE);
        body.push_str(&collation_oid.to_string());
        body.push_str(BIT_LENGTH_SQL_BODY_SUFFIX);
        Some(body)
    }

    pub(crate) const fn has_variadic_any(self) -> bool {
        matches!(self.argument_types.last(), Some(&oid) if oid == crate::ast::ExpressionPseudoType::Any as i64)
            && (self.oid == AGEFunction::Map.oid()
                || NullCount::by_oid(self.oid).is_some()
                || TextOutputFunction::by_oid(self.oid).is_some()
                || matches!(ValueOutput::by_oid(self.oid), Some(ValueOutput::JSON(_))))
    }

    pub const fn variadic_type(self) -> i64 {
        if let Some(aggregate) = self.aggregate() {
            return aggregate.variadic_type;
        }
        if let Some(record) = CatalogRecord::by_oid(self.oid) {
            return record.variadic_type();
        }
        if JSONExtractPathFunction::by_oid(self.oid).is_some() {
            return super::operators::OperandType::Text as i64;
        }
        if self.has_variadic_any() {
            return crate::ast::ExpressionPseudoType::Any as i64;
        }
        if self.oid == operator_support::JSONB_DELETE_ARRAY.oid {
            return super::operators::OperandType::Text as i64;
        }
        match ranges::variadic_type(self.oid) {
            Some(oid) => oid,
            None => 0,
        }
    }

    pub const fn all_argument_types(self) -> Option<&'static [i64]> {
        if let Some(function) = JSONFunction::by_oid(self.oid) {
            return function.all_types;
        }
        if let Some(observation) = CatalogRecord::by_oid(self.oid) {
            return Some(observation.all_types());
        }
        if let Some(aggregate) = self.aggregate() {
            return aggregate.all_argument_types;
        }
        if self.variadic_type() != 0 {
            return Some(self.argument_types);
        }
        match self.oid {
            oid if oid == UnnestFunction::Lexemes.entry().oid => Some(&[
                super::operators::OperandType::TSVector as i64,
                super::operators::OperandType::Text as i64,
                super::type_metadata::SMALL_INTEGER_ARRAY_OID,
                super::operators::OperandType::TextArray as i64,
            ]),
            3078 => Some(&[26, 20, 20, 20, 20, 16, 20, 26]),
            6427 => Some(&[2205, 20, 16]),
            1689 => Some(&[1034, 26, 26, 25, 16]),
            _ => None,
        }
    }

    pub const fn argument_modes(self) -> Option<&'static [&'static str]> {
        if let Some(function) = JSONFunction::by_oid(self.oid) {
            return function.modes();
        }
        if let Some(observation) = CatalogRecord::by_oid(self.oid) {
            return Some(observation.modes());
        }
        if let Some(aggregate) = self.aggregate() {
            return aggregate.argument_modes;
        }
        if self.variadic_type() != 0 {
            return Some(if self.argument_types.len() == 1 {
                &["v"]
            } else {
                &["i", "v"]
            });
        }
        match self.oid {
            oid if oid == UnnestFunction::Lexemes.entry().oid => Some(&["i", "o", "o", "o"]),
            3078 => Some(&["i", "o", "o", "o", "o", "o", "o", "o"]),
            6427 => Some(&["i", "o", "o"]),
            1689 => Some(&["i", "o", "o", "o", "o"]),
            _ => None,
        }
    }

    pub const fn returns_set(self) -> bool {
        if let Some(function) = JSONFunction::by_oid(self.oid) {
            return function.returns_set();
        }
        if let Some(record) = CatalogRecord::by_oid(self.oid) {
            return record.returns_set();
        }
        UnnestFunction::by_oid(self.oid).is_some()
            || series::support(self.oid).is_some()
            || matches!(self.oid, 3035 | 1689)
            || regular_expressions::estimated_rows(self.oid).is_some()
    }

    pub const fn support_oid(self) -> i64 {
        if let Some(oid) = series::support(self.oid) {
            return oid;
        }
        match self.oid {
            79 | 1254 | 1658 => 1364,
            378 => 6378,
            379 => 6379,
            850 | 858 | 1631 | 2005 => 1023,
            927..=930 => 1173,
            1238 | 1240 | 1656 => 1024,
            1633 | 1635 | 1660 => 1025,
            3696 => 6242,
            3858 => 6345,
            3860 => 6346,
            oid if oid == UnnestFunction::Array.entry().oid => 3996,
            3100 => 6233,
            3101 => 6234,
            3102 => 6235,
            3103 => 6306,
            3104 => 6307,
            3105 => 6308,
            super::type_metadata::ARRAY_SUBSCRIPT_HANDLER => 6380,
            _ => 0,
        }
    }

    pub const fn cost(self) -> f64 {
        use crate::catalog::languages::RoutineLanguage;
        match self.age_implementation() {
            Some(age::Implementation::C(_)) => return RoutineLanguage::C.default_cost() as f64,
            Some(age::Implementation::SQL(_)) => return RoutineLanguage::SQL.default_cost() as f64,
            None => {}
        }
        use CatalogScalar as Op;
        if let Some(observation) = CatalogRecord::by_oid(self.oid) {
            return observation.cost();
        }
        match CatalogScalar::by_oid(self.oid) {
            Some(
                Op::ObjectDescription | Op::SharedObjectDescription | Op::CollationActualVersion,
            ) => 100.0,
            Some(
                Op::OperatorVisible
                | Op::OperatorClassVisible
                | Op::OperatorFamilyVisible
                | Op::StatisticsVisible
                | Op::AnyColumnPrivilege,
            ) => 10.0,
            _ if self.oid == operator_support::MATCH_TEXT_TEXT.oid
                || self.oid == operator_support::MATCH_TEXT_QUERY.oid =>
            {
                100.0
            }
            _ if LargeObject.has_overload(self.oid) => 10.0,
            _ => 1.0,
        }
    }

    pub const fn estimated_rows(self) -> f64 {
        if let Some(observation) = CatalogRecord::by_oid(self.oid) {
            observation.rows()
        } else if let Some(function) = JSONFunction::by_oid(self.oid) {
            function.estimated_rows()
        } else if let Some(rows) = regular_expressions::estimated_rows(self.oid) {
            rows
        } else if series::support(self.oid).is_some() {
            1000.0
        } else if matches!(
            UnnestFunction::by_oid(self.oid),
            Some(UnnestFunction::Array | UnnestFunction::Multirange)
        ) {
            100.0
        } else if self.returns_set() {
            10.0
        } else {
            0.0
        }
    }
}

macro_rules! range_routine {
    ($oid:literal, $name:literal, $strict:literal, $return_type:literal, [$($argument_type:literal),*], $source:expr) => {
        BuiltinRoutineCatalogEntry {
            oid: $oid,
            name: $name,
            kind: "f",
            strict: $strict,
            volatility: "i",
            parallel: "s",
            leakproof: false,
            return_type: $return_type,
            argument_types: &[$($argument_type),*],
            argument_names: &[],
            default_arguments: 0,
            argument_defaults: None,
            source: $source,
        }
    };
}

const BIT_LENGTH_SQL_BODY_PREFIX: &str = concat!(
    "{QUERY :commandType 1 :querySource 0 :canSetTag true :utilityStmt <> ",
    ":resultRelation 0 :hasAggs false :hasWindowFuncs false :hasTargetSRFs false ",
    ":hasSubLinks false :hasDistinctOn false :hasRecursive false :hasModifyingCTE false ",
    ":hasForUpdate false :hasRowSecurity false :hasGroupRTE false :isReturn true :cteList <> ",
    ":rtable <> :rteperminfos <> :jointree {FROMEXPR :fromlist <> :quals <>} ",
    ":mergeActionList <> :mergeTargetRelation 0 :mergeJoinCondition <> ",
    ":targetList ({TARGETENTRY :expr {OPEXPR :opno 514 :opfuncid 141 :opresulttype 23 ",
    ":opretset false :opcollid 0 :inputcollid 0 :args ({FUNCEXPR :funcid "
);
const BIT_LENGTH_SQL_BODY_AFTER_FUNCTION: &str = concat!(
    " :funcresulttype 23 :funcretset false :funcvariadic false :funcformat 0 ",
    ":funccollid 0 :inputcollid "
);
const BIT_LENGTH_SQL_BODY_AFTER_INPUT_COLLATION: &str =
    " :args ({PARAM :paramkind 0 :paramid 1 :paramtype ";
const BIT_LENGTH_SQL_BODY_AFTER_PARAMETER_TYPE: &str = " :paramtypmod -1 :paramcollid ";
const BIT_LENGTH_SQL_BODY_SUFFIX: &str = concat!(
    " :location -1}) :location -1} {CONST :consttype 23 :consttypmod -1 :constcollid 0 ",
    ":constlen 4 :constbyval true :constisnull false :location -1 ",
    ":constvalue 4 [ 8 0 0 0 0 0 0 0 ]}) :location -1} :resno 1 :resname <> ",
    ":ressortgroupref 0 :resorigtbl 0 :resorigcol 0 :resjunk false}) :override 0 ",
    ":onConflict <> :returningOldAlias <> :returningNewAlias <> :returningList <> ",
    ":groupClause <> :groupDistinct false :groupingSets <> :havingQual <> :windowClause <> ",
    ":distinctClause <> :sortClause <> :limitOffset <> :limitCount <> :limitOption 0 ",
    ":rowMarks <> :setOperations <> :constraintDeps <> :withCheckOptions <> ",
    ":stmt_location -1 :stmt_len -1}"
);

macro_rules! false_constant {
    () => {"{CONST :consttype 16 :consttypmod -1 :constcollid 0 :constlen 1 :constbyval true :constisnull false :location -1 :constvalue 1 [ 0 0 0 0 0 0 0 0 ]}"};
}
const PATH_DEFAULTS:&str=concat!("({CONST :consttype 3802 :consttypmod -1 :constcollid 0 :constlen -1 :constbyval false :constisnull false :location -1 :constvalue 8 [ 32 0 0 0 0 0 0 32 ]} ",false_constant!(),")");
const FALSE_NODE: &str = concat!("(", false_constant!(), ")");
pub(super) const FALSE_PAIR: (usize, Option<&str>) = (
    2,
    Some(concat!("(", false_constant!(), " ", false_constant!(), ")")),
);
pub(super) const FALSE_TRIPLE: (usize, Option<&str>) = (
    3,
    Some(concat!(
        "(",
        false_constant!(),
        " ",
        false_constant!(),
        " ",
        false_constant!(),
        ")"
    )),
);

mod arrays;
pub(crate) use arrays::{ArrayResult, ArrayTransform, CompatibleArrayCall, SAMPLE as ARRAY_SAMPLE};
mod session;
pub(crate) use session::SessionFunction;
mod clock_and_case;
pub(crate) use clock_and_case::SessionValue;
mod conversions;
pub(crate) mod definitions;
mod enums;
mod introspection;
mod large_objects;
pub(crate) mod lsn;
pub(crate) mod namespaces;
mod notifications;
pub(crate) use notifications::backend_routines;
pub use notifications::BackendFunction;
mod numeric;
mod operator_support;
mod pattern;
mod privilege_inquiries;
mod privileges;
mod ranges;
pub(crate) use ranges::range_operation;
mod records;
mod regular_expressions;
mod scalar;
pub(crate) use scalar::{POINT, TO_TSQUERY, TO_TSVECTOR};
mod age;
mod scalar_signatures;
pub(crate) use age::{AGECallback, AGEIndexFamily};
pub use age::{AGECast, AGEFunction, AGEIndexFunction, AGELifecycleCommand, AGEOperator};
mod sequences;
pub use sequences::SequenceFunction;
pub(crate) use sequences::NEXTVAL;
mod output;
mod series;
pub use series::{SeriesFunction, UnnestFunction};
mod shells;
mod sleep_bodies;
pub(crate) mod statistics_io;
mod substrings;
mod support;
mod temporal;
pub(crate) use output::{JSONOutput, Quoting, ValueOutput};
mod null_count;
pub(crate) use null_count::NullCount;
mod text;
pub use text::TextOutputFunction;
pub(crate) mod datetime;
pub(crate) mod exact;
pub(crate) mod json;
pub use json::{JSONFunction, JSONOperation, JSONPathOperation, JSONRecordOperation};
mod text_search;
mod type_io;
mod unary;
pub(crate) use operator_support::{
    BPCHAR_HASH, BPCHAR_HASH_EXTENDED, BPCHAR_PATTERN_COMPARE, BYTEA_HASH, BYTEA_HASH_EXTENDED,
    CID_EQUAL, INT2_HASH, INT2_HASH_EXTENDED, INT4_HASH, INT4_HASH_EXTENDED, INT8_HASH,
    INT8_HASH_EXTENDED, JSONB_EXISTS, JSONB_EXISTS_ALL, JSONB_EXISTS_ANY, JSONB_HASH,
    JSONB_HASH_EXTENDED, NUMERIC_HASH, NUMERIC_HASH_EXTENDED, RECORD_IMAGE_COMPARE, TEXT_HASH,
    TEXT_HASH_EXTENDED, TEXT_PATTERN_COMPARE, TID_COMPARE, TID_EQUAL, TID_GREATER,
    TID_GREATER_EQUAL, TID_HASH, TID_HASH_EXTENDED, TID_LARGER, TID_LESS, TID_LESS_EQUAL,
    TID_NOT_EQUAL, TID_SMALLER,
};
pub(crate) use type_io::{
    BYTEA_SEND, CID_INPUT, CID_OUTPUT, CID_SEND, INT4_SEND, TID_INPUT, TID_OUTPUT, TID_SEND,
};
pub(crate) use unary::UnaryFunction;
pub(crate) mod standard;
pub(crate) use standard::StandardFunction;
mod unicode;
pub(crate) use unicode::{UnicodeFunction, UnicodeOperation};
mod windows;

const fn strict_scalar(
    oid: i64,
    name: &'static str,
    argument_types: &'static [i64],
    return_type: i64,
    volatility: &'static str,
    leakproof: bool,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid,
        name,
        kind: "f",
        strict: true,
        volatility,
        parallel: "s",
        leakproof,
        return_type,
        argument_types,
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: name,
    }
}

const fn access_method_handler(method: AccessMethod) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid: method.handler_oid.0 as i64,
        name: method.handler_name,
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "s",
        leakproof: false,
        return_type: match method.kind {
            AccessMethodKind::Table => 269,
            AccessMethodKind::Index => 325,
        },
        argument_types: &[2281],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: method.handler_name,
    }
}

const ACCESS_METHOD_HANDLERS: [BuiltinRoutineCatalogEntry; ACCESS_METHODS.len()] = {
    let mut handlers = [access_method_handler(ACCESS_METHODS[0]); ACCESS_METHODS.len()];
    let mut i = 1;
    while i < handlers.len() {
        handlers[i] = access_method_handler(ACCESS_METHODS[i]);
        i += 1;
    }
    handlers
};

const fn subscript_handler(oid: i64, name: &'static str) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid,
        name,
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: 2281,
        argument_types: &[2281],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: name,
    }
}

const fn json_path_entry(entry: JSONExtractPathFunction) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid: entry.oid,
        name: entry.name,
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: entry.result_oid,
        argument_types: entry.argument_oids,
        argument_names: &["from_json", "path_elems"],
        default_arguments: 0,
        argument_defaults: None,
        source: entry.name,
    }
}

// Each nonempty family declares its overloads in SQL. Map those declarations into the static pg_proc catalog.
macro_rules! routine_entries {
    ($family:expr, $entry:path $(, $argument:expr)*) => {{
        let family = $family;
        let mut rows = [$entry($($argument,)* family[0]); $family.len()];
        let mut index = 1;
        while index < rows.len() {
            rows[index] = $entry($($argument,)* family[index]);
            index += 1;
        }
        rows
    }};
}

pub const PG18_BUILTIN_ROUTINE_GROUPS: &[&[BuiltinRoutineCatalogEntry]] = &[
    &routine_entries!(JSON_PATH_FUNCTIONS, json_path_entry),
    support::ROUTINES,
    pattern::ROUTINES,
    regular_expressions::ROUTINES,
    null_count::ROUTINES,
    text::ROUTINES,
    output::ROUTINES,
    type_io::ROUTINES,
    lsn::ROUTINES,
    statistics_io::ROUTINES,
    &[
        CatalogRecord::AvailableExtensions.entry(),
        CatalogRecord::AvailableExtensionVersions.entry(),
        CatalogRecord::ExtensionUpdatePaths.entry(),
        CatalogRecord::PublicationTables.entry(),
        CatalogRecord::ReplicationOriginStatus.entry(),
    ],
    &ACCESS_METHOD_HANDLERS,
    operator_support::ROUTINES,
    scalar_signatures::ROUTINES,
    standard::ROUTINES,
    conversions::ROUTINES,
    text_search::ROUTINES,
    substrings::ROUTINES,
    scalar::ROUTINES,
    datetime::ROUTINES,
    exact::ROUTINES,
    json::ROUTINES,
    json::PATH_ROUTINES,
    json::RECORD_ROUTINES,
    unary::ROUTINES,
    &routine_entries!(unicode::ROUTINES, UnicodeFunction::entry),
    &routine_entries!(
        super::aggregates::signatures::PROCEDURES,
        super::aggregates::signatures::Procedure::entry
    ),
    windows::ROUTINES,
    session::ROUTINES,
    clock_and_case::ROUTINES,
    numeric::ROUTINES,
    temporal::ROUTINES,
    &routine_entries!(
        crate::catalog::function_syntax::ROUTINES,
        temporal::syntax_routine
    ),
    arrays::ROUTINES,
    enums::ROUTINES,
    introspection::ROUTINES,
    large_objects::ROUTINES,
    &routine_entries!(
        LargeObject.overloads(),
        privilege_inquiries::entry,
        LargeObject
    ),
    &routine_entries!(Parameter.overloads(), privilege_inquiries::entry, Parameter),
    definitions::ROUTINES,
    namespaces::ROUTINES,
    records::ROUTINES,
    shells::ROUTINES,
    comments::ROUTINES,
    notifications::ROUTINES,
    &routine_entries!(BackendFunction::ALL, BackendFunction::entry),
    &[super::access_methods::INDEX_BUILD_PHASE_NAME],
    privileges::ROUTINES,
    ranges::ROUTINES,
    ranges::FUNCTIONS,
    ranges::CONSTRUCTORS,
    sequences::ROUTINES,
    series::ROUTINES,
    &[
        subscript_handler(
            super::type_metadata::JSONB_SUBSCRIPT_HANDLER,
            "jsonb_subscript_handler",
        ),
        subscript_handler(
            super::type_metadata::ARRAY_SUBSCRIPT_HANDLER,
            "array_subscript_handler",
        ),
        subscript_handler(
            super::type_metadata::RAW_ARRAY_SUBSCRIPT_HANDLER,
            "raw_array_subscript_handler",
        ),
    ],
];

const fn declaration_count<T>(groups: &[&[T]]) -> usize {
    let mut count = 0;
    let mut group = 0;
    while group < groups.len() {
        count += groups[group].len();
        group += 1;
    }
    count
}

const BOOTSTRAP_ROUTINE_COUNT: usize = declaration_count(PG18_BUILTIN_ROUTINE_GROUPS);

fn bootstrap_rows() -> [&'static BuiltinRoutineCatalogEntry; BOOTSTRAP_ROUTINE_COUNT] {
    let mut rows = PG18_BUILTIN_ROUTINE_GROUPS.iter().copied().flatten();
    std::array::from_fn(|_| rows.next().expect("bootstrap routine count"))
}

/// All bootstrap overloads with the selected local catalog name, ordered by procedure OID.
pub fn bootstrap_routines_named(name: &str) -> &'static [&'static BuiltinRoutineCatalogEntry] {
    static ROUTINES: std::sync::LazyLock<[&BuiltinRoutineCatalogEntry; BOOTSTRAP_ROUTINE_COUNT]> =
        std::sync::LazyLock::new(|| {
            let mut rows = bootstrap_rows();
            rows.sort_unstable_by_key(|row| (row.name, row.oid));
            rows
        });
    let start = ROUTINES.partition_point(|row| row.name < name);
    let matches = ROUTINES[start..].partition_point(|row| row.name == name);
    &ROUTINES[start..start + matches]
}

/// Resolve a selected declaration in any built-in namespace. Only
/// unqualified lookup needs the session's search path.
pub fn selected_routine_by_oid(oid: i64) -> Option<&'static BuiltinRoutineCatalogEntry> {
    bootstrap_routine_by_oid(oid).or_else(|| AGEFunction::entry_by_oid(oid))
}

/// Read a bootstrap routine by its catalog OID.
pub fn bootstrap_routine_by_oid(oid: i64) -> Option<&'static BuiltinRoutineCatalogEntry> {
    bootstrap_entry(oid).copied()
}

fn bootstrap_entry(oid: i64) -> Option<&'static &'static BuiltinRoutineCatalogEntry> {
    static ROUTINES: std::sync::LazyLock<[&BuiltinRoutineCatalogEntry; BOOTSTRAP_ROUTINE_COUNT]> =
        std::sync::LazyLock::new(|| {
            let mut rows = bootstrap_rows();
            rows.sort_unstable_by_key(|row| row.oid);
            rows
        });
    ROUTINES
        .binary_search_by_key(&oid, |row| row.oid)
        .ok()
        .map(|index| &ROUTINES[index])
}

#[cfg(test)]
mod tests;
