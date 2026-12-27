//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared `PostgreSQL` function-candidate matching and ranking rules.

use crate::ast::{ColumnType, FunctionBinding};
use crate::SQLError;
use uqa_core::memory::ProductionControl;

use super::BuiltinFunctionOverload;

/// Candidate information used by `PostgreSQL`'s exact-match, preferred-type, and unknown-category ranking passes.
pub trait RankedFunctionMatch {
    fn argument_types(&self) -> &[String];
    fn raw_exact_matches(&self) -> usize;
    fn exact_matches(&self) -> usize;
    fn preferred_matches(&self) -> usize;

    fn is_variadic_expansion(&self) -> bool {
        false
    }
}

/// One declared parameter in a function signature used for structural matching and type scoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionParameterDescriptor {
    pub name: Option<String>,
    pub type_name: String,
    pub has_default: bool,
}

/// Structural and type-scoring result shared by built-in and catalog routine candidates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedFunctionSignature {
    pub argument_types: Vec<String>,
    pub argument_positions: Vec<usize>,
    pub raw_exact_matches: usize,
    pub exact_matches: usize,
    pub preferred_matches: usize,
}

pub(super) mod candidates;
mod signature;
pub use signature::match_function_signature;
pub(super) use signature::{match_signature_with_control, SignatureParameters};

mod type_names;
pub(crate) use type_names::canonical_routine_type_name_with_work;
pub(super) use type_names::{builtin_canonical_type_name, canonical_column_type_name_with_control};
pub use type_names::{
    canonical_column_type_name, canonical_routine_type_name, parse_enum_type_identity,
};
pub(super) use type_names::{canonical_column_type_name_with_work, declared_argument_type_names};
pub use type_names::{
    canonical_routine_type_name_from_input, canonical_routine_type_name_with_control,
    RoutineSignatureInputError,
};

#[must_use]
pub fn routine_type_accepts_implicit_cast(actual: &str, declared: &str) -> bool {
    crate::catalog::work::inline(implicit_cast_with_work(
        actual,
        declared,
        &ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary implicit casts have no resource limit or cancellation")
}

pub(super) async fn implicit_cast_with_work<W: crate::ast::ColumnTypeInputWork>(
    mut actual: &str,
    mut declared: &str,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<bool, W::Error> {
    let record = builtin_canonical_type_name(&ColumnType::Record);
    let anonymous_row = Some(actual) == record;
    loop {
        if work.same_text(actual, declared, control).await?
            || declared == "anyarray"
                && (actual.ends_with("[]") || matches!(actual, "int2vector" | "oidvector"))
        {
            return Ok(true);
        }
        let (Some(a), Some(d)) = (actual.strip_suffix("[]"), declared.strip_suffix("[]")) else {
            break;
        };
        work.position(control).await?;
        actual = a;
        declared = d;
    }
    // PostgreSQL accepts a composite (or its array) as record (or record[]).
    // In the other direction, only a single record can supply a row constructor.
    // Coercion of its fields happens once overload resolution selects the target.
    let candidate = if anonymous_row {
        Some(declared)
    } else if Some(declared) == record {
        Some(actual)
    } else {
        None
    };
    if let Some(name) = candidate {
        if let Some(identity) =
            crate::ast::UserTypeIdentity::parse_with_type_work(name, control, work).await?
        {
            return Ok(
                identity.kind == crate::ast::UserTypeKind::Composite && identity.dimensions == 0
            );
        }
    }
    Ok(super::cast_compatibility::implicit_catalog_cast(
        actual, declared,
    ))
}

#[must_use]
pub fn routine_type_category(type_name: &str) -> char {
    canonical_type_category(&canonical_routine_type_name(type_name))
}

pub(super) fn canonical_type_category(canonical: &str) -> char {
    if canonical.ends_with("[]") {
        return 'A';
    }
    match crate::ast::UserTypeIdentity::parse(canonical).map(|identity| identity.kind) {
        Some(crate::ast::UserTypeKind::Enum) => return 'E',
        Some(crate::ast::UserTypeKind::Composite) => return 'C',
        _ => {}
    }
    match canonical {
        "bool" => 'B',
        "date" | "time" | "timetz" | "timestamp" | "timestamptz" => 'D',
        "int2" | "int4" | "int8" | "float4" | "float8" | "numeric" | "oid" | "regclass"
        | "regcollation" | "regconfig" | "regdictionary" | "regnamespace" | "regoper"
        | "regoperator" | "regproc" | "regprocedure" | "regrole" | "regtype" => 'N',
        "int2vector" | "oidvector" => 'A',
        "inet" => 'I',
        "anyarray" | "record" => 'P',
        "bpchar" | "name" | "text" | "varchar" => 'S',
        "interval" => 'T',
        "bit" | "varbit" => 'V',
        "\"char\"" | "pg_node_tree" => 'Z',
        name if crate::ast::StatisticsKind::from_type_name(name).is_some() => 'Z',
        _ => 'U',
    }
}

#[must_use]
pub fn routine_type_is_preferred(type_name: &str) -> bool {
    canonical_type_is_preferred(&canonical_routine_type_name(type_name))
}

pub(super) fn canonical_type_is_preferred(type_name: &str) -> bool {
    matches!(
        type_name,
        "bool" | "float8" | "oid" | "text" | "timestamptz" | "interval" | "varbit" | "inet"
    )
}

mod ranking;
pub(crate) use builtin::match_builtin as match_builtin_with_control;
pub(crate) use candidates::{Candidates, RankingCandidates};
pub use ranking::rank_function_matches;
pub(crate) use ranking::rank_function_matches_with_control;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedBuiltinFunction {
    pub overload: BuiltinFunctionOverload,
    pub argument_types: Vec<String>,
    pub argument_positions: Vec<usize>,
    pub raw_exact_matches: usize,
    pub exact_matches: usize,
    pub preferred_matches: usize,
}

impl RankedFunctionMatch for MatchedBuiltinFunction {
    fn argument_types(&self) -> &[String] {
        &self.argument_types
    }

    fn raw_exact_matches(&self) -> usize {
        self.raw_exact_matches
    }

    fn exact_matches(&self) -> usize {
        self.exact_matches
    }

    fn preferred_matches(&self) -> usize {
        self.preferred_matches
    }
}

mod builtin;
pub use builtin::{
    builtin_binding_matches, builtin_name_matches, match_builtin_function_call,
    match_builtin_function_overload, resolve_local_builtin_overload,
};
pub(crate) use builtin::{
    builtin_binding_matches_with_control, resolve_local_builtin_call_with_control,
};
pub(super) use builtin::{
    resolve_local_builtin_overload_with_control, select_local_builtin_in_catalog,
    select_local_builtin_with_control,
};

pub(super) fn bound_function_resolution_error(binding: &FunctionBinding) -> SQLError {
    SQLError::Routine {
        sqlstate: "42883".into(),
        message: format!(
            "bound function {}({}) does not exist",
            binding.name,
            binding.argument_types.join(", ")
        ),
    }
}

pub fn function_resolution_error(
    sqlstate: &str,
    name: &str,
    argument_names: &[Option<String>],
    argument_types: &[Option<ColumnType>],
    suffix: &str,
) -> SQLError {
    let signature = super::unresolved_call_signature(name, argument_names, argument_types);
    SQLError::function_call_resolution(sqlstate, &signature, suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Candidate {
        argument_types: Vec<String>,
        raw_exact_matches: usize,
        exact_matches: usize,
        preferred_matches: usize,
    }

    impl RankedFunctionMatch for Candidate {
        fn argument_types(&self) -> &[String] {
            &self.argument_types
        }

        fn raw_exact_matches(&self) -> usize {
            self.raw_exact_matches
        }

        fn exact_matches(&self) -> usize {
            self.exact_matches
        }

        fn preferred_matches(&self) -> usize {
            self.preferred_matches
        }
    }

    fn candidate(
        argument_types: &[&str],
        raw_exact_matches: usize,
        exact_matches: usize,
        preferred_matches: usize,
    ) -> Candidate {
        Candidate {
            argument_types: argument_types
                .iter()
                .map(|argument| (*argument).into())
                .collect(),
            raw_exact_matches,
            exact_matches,
            preferred_matches,
        }
    }

    fn parameter(name: &str, type_name: &str, has_default: bool) -> FunctionParameterDescriptor {
        FunctionParameterDescriptor {
            name: Some(name.into()),
            type_name: type_name.into(),
            has_default,
        }
    }

    #[test]
    fn signature_matcher_maps_named_arguments_and_individual_defaults() {
        let parameters = [
            parameter("first", "integer", false),
            parameter("middle", "text", true),
            parameter("last", "double precision", true),
        ];
        let matched = match_function_signature(
            &parameters,
            &[None, Some("last".into())],
            &[Some(ColumnType::SmallInteger), Some(ColumnType::Integer)],
        )
        .expect("signature should accept the implicit casts and omitted default");
        assert_eq!(matched.argument_types, ["int4", "float8"]);
        assert_eq!(matched.raw_exact_matches, 0);
        assert_eq!(matched.exact_matches, 0);
        assert_eq!(matched.preferred_matches, 1);

        assert!(match_function_signature(
            &parameters,
            &[Some("last".into()), None],
            &[Some(ColumnType::DoublePrecision), Some(ColumnType::Integer)],
        )
        .is_none());
        assert!(match_function_signature(
            &parameters,
            &[None, Some("first".into())],
            &[Some(ColumnType::Integer), Some(ColumnType::Integer)],
        )
        .is_none());
        assert!(match_function_signature(&parameters, &[], &[]).is_none());
    }

    #[test]
    fn signature_matcher_reserves_required_outputs_after_defaulted_inputs() {
        let parameters = [
            parameter("input", "integer", false),
            parameter("optional", "integer", true),
            parameter("output", "integer", false),
        ];
        let matched = match_function_signature(
            &parameters,
            &[None, None],
            &[Some(ColumnType::Integer), None],
        )
        .expect("the second positional argument is the required output placeholder");
        assert_eq!(matched.argument_positions, [0, 2]);
        assert_eq!(matched.argument_types, ["int4", "int4"]);

        let full = match_function_signature(
            &parameters,
            &[None, None, None],
            &[Some(ColumnType::Integer), Some(ColumnType::Integer), None],
        )
        .expect("all declared slots remain callable positionally");
        assert_eq!(full.argument_positions, [0, 1, 2]);

        assert!(
            match_function_signature(&parameters, &[None], &[Some(ColumnType::Integer)],).is_none()
        );
    }

    #[test]
    fn signature_matcher_distinguishes_domain_and_base_exactness() {
        let domain = ColumnType::Domain {
            collation_oid: None,
            schema: "public".into(),
            name: "integer_domain".into(),
            oid: 99_999,
            array_oid: None,
            base: Box::new(ColumnType::Integer),
        };
        let domain_match = match_function_signature(
            &[parameter("value", "domain#99999", false)],
            &[None],
            &[Some(domain.clone())],
        )
        .expect("domain signature should match exactly");
        assert_eq!(domain_match.raw_exact_matches, 1);
        assert_eq!(domain_match.exact_matches, 0);

        let base_match = match_function_signature(
            &[parameter("value", "int4", false)],
            &[None],
            &[Some(domain)],
        )
        .expect("domain should match its base type");
        assert_eq!(base_match.raw_exact_matches, 0);
        assert_eq!(base_match.exact_matches, 1);
    }

    #[test]
    fn routine_type_aliases_categories_and_implicit_casts_share_one_contract() {
        assert_eq!(canonical_routine_type_name("PG_CATALOG.INTEGER"), "int4");
        assert_eq!(canonical_routine_type_name("varchar(12)[]"), "varchar[]");
        assert_eq!(
            canonical_routine_type_name("timestamp(3) with time zone"),
            "timestamptz"
        );
        assert_eq!(
            canonical_routine_type_name("time(6) without time zone[]"),
            "time[]"
        );
        assert_eq!(routine_type_category("character varying"), 'S');
        assert_eq!(routine_type_category("regclass"), 'N');
        assert_eq!(routine_type_category("regnamespace"), 'N');
        assert_eq!(routine_type_category("int2vector"), 'A');
        assert_eq!(routine_type_category("pg_node_tree"), 'Z');
        assert!(routine_type_is_preferred("double precision"));
        assert!(routine_type_accepts_implicit_cast("int4", "numeric"));
        assert!(routine_type_accepts_implicit_cast("int4", "regclass"));
        assert!(routine_type_accepts_implicit_cast("int4[]", "anyarray"));
        assert!(routine_type_accepts_implicit_cast("regclass", "oid"));
        assert!(routine_type_accepts_implicit_cast("text", "regclass"));
        assert!(!routine_type_accepts_implicit_cast("text", "bytea"));
    }

    #[test]
    fn anonymous_row_can_select_a_named_composite_but_not_an_array_or_another_user_type() {
        let parameters = [parameter("input", "composite#20001", false)];
        let found = match_function_signature(&parameters, &[None], &[Some(ColumnType::Record)])
            .expect("a record can supply a composite argument");
        assert_eq!(found.raw_exact_matches, 0);
        assert_eq!(found.exact_matches, 0);
        assert!(routine_type_accepts_implicit_cast(
            "composite#20001",
            "record"
        ));
        assert!(routine_type_accepts_implicit_cast(
            "composite#20001[]",
            "record[]"
        ));
        for rejected in ["enum#20001", "composite#20001[]", "text"] {
            assert!(!routine_type_accepts_implicit_cast("record", rejected));
        }
        assert!(!routine_type_accepts_implicit_cast(
            "record[]",
            "composite#20001[]"
        ));
        assert!(!routine_type_accepts_implicit_cast(
            "composite#20002",
            "composite#20001"
        ));
    }

    #[test]
    fn raw_domain_exact_match_precedes_base_type_ranking() {
        let domain = ColumnType::Domain {
            collation_oid: None,
            schema: "public".into(),
            name: "integer_domain".into(),
            oid: 99_999,
            array_oid: None,
            base: Box::new(ColumnType::Integer),
        };
        let mut candidates = vec![
            candidate(&["public.integer_domain"], 1, 0, 0),
            candidate(&["int4"], 0, 1, 0),
        ];
        assert!(rank_function_matches(
            &mut candidates,
            &[Some(domain.clone())]
        ));
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].argument_types, ["public.integer_domain"]);

        let mut candidates = vec![candidate(&["int4"], 0, 1, 0), candidate(&["int8"], 0, 0, 0)];
        assert!(rank_function_matches(&mut candidates, &[Some(domain)]));
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].argument_types, ["int4"]);
    }

    #[test]
    fn conflicting_unknown_category_fails_before_later_positions_rank() {
        let mut candidates = vec![
            candidate(&["int4", "float8"], 0, 0, 0),
            candidate(&["bool", "int4"], 0, 0, 0),
        ];
        assert!(!rank_function_matches(&mut candidates, &[None, None]));
        assert_eq!(candidates.len(), 2);
    }

    #[test]
    fn regclass_participates_in_numeric_unknown_category_ranking() {
        let mut candidates = vec![
            candidate(&["regclass"], 0, 0, 0),
            candidate(&["oid"], 0, 0, 0),
        ];
        assert!(rank_function_matches(&mut candidates, &[None]));
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].argument_types, ["oid"]);
    }
}
