//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select the catalog declaration of analyzed aggregate and window kernels.

use super::BuiltinRoutineIdentity;
use crate::catalog::builtin_routines::{bootstrap_routines_named, lookup_catalog_name};
use crate::{
    ColumnType, MatchedRoutineSignature, RankedFunctionMatch, RoutineCallDescriptor,
    RoutineParameterDescriptor, SQLError,
};

pub fn select_set_call(
    name: &str,
    arguments: &[Option<ColumnType>],
    window: bool,
    identities: impl Iterator<Item = BuiltinRoutineIdentity>,
) -> Result<Option<BuiltinRoutineIdentity>, SQLError> {
    let (schema, local) =
        uqa_core::RelationIdentity::parse_reference(name).map_err(SQLError::Internal)?;
    if schema
        .as_deref()
        .is_some_and(|schema| schema != "pg_catalog")
    {
        return Ok(None);
    }
    select_candidates(
        name,
        arguments,
        window,
        identities.filter(|identity| {
            identity.name == local && set_candidate(identity, arguments.len(), window)
        }),
    )
}

/// Infer argument types only when an applicable catalog declaration has an EXECUTE ACL. Ranking still considers every applicable overload.
pub fn select_restricted_set_call<A: AsRef<[Option<ColumnType>]>>(
    name: &str,
    arity: usize,
    window: bool,
    has_acl: impl Fn(u32) -> bool,
    argument_types: impl FnOnce() -> Result<A, SQLError>,
) -> Result<Option<BuiltinRoutineIdentity>, SQLError> {
    let rows = lookup_catalog_name(name, |local| Some(bootstrap_routines_named(local)))
        .unwrap_or_default();
    let candidates = rows
        .iter()
        .map(|row| row.identity())
        .filter(|identity| set_candidate(identity, arity, window));
    if !candidates.clone().any(|routine| has_acl(routine.oid)) {
        return Ok(None);
    }
    select_candidates(name, argument_types()?.as_ref(), window, candidates)
}

fn set_candidate(identity: &BuiltinRoutineIdentity, arity: usize, window: bool) -> bool {
    identity.argument_types.len() == arity
        && (identity.kind == 'a' || (window && identity.kind == 'w'))
}

fn select_candidates(
    name: &str,
    arguments: &[Option<ColumnType>],
    window: bool,
    identities: impl Iterator<Item = BuiltinRoutineIdentity>,
) -> Result<Option<BuiltinRoutineIdentity>, SQLError> {
    let names = vec![None; arguments.len()];
    let mut candidates = Vec::new();
    for identity in identities {
        // Analysis accepts each ordinary window kernel by name and arity; its declaration includes the polymorphic pseudo-types, not the concrete input types.
        if window && identity.kind == 'w' {
            return Ok(Some(identity));
        }
        let parameters = identity
            .argument_types
            .iter()
            .map(|oid| {
                let (type_name, column_type) =
                    crate::catalog::type_metadata::routine_declared_type(*oid, |_| None)?;
                Ok(RoutineParameterDescriptor {
                    name: None,
                    type_name,
                    column_type,
                    has_default: false,
                    default_type: None,
                    variadic: false,
                })
            })
            .collect::<Result<Vec<_>, SQLError>>()?;
        let call = RoutineCallDescriptor {
            argument_names: &names,
            argument_types: arguments,
            explicit_variadic: false,
        };
        if let Some(signature) = crate::type_resolution::match_routine_candidate(&parameters, call)
            .map_err(|error| {
                SQLError::Internal(format!("analyzed aggregate signature: {error:?}"))
            })?
        {
            candidates.push(Candidate {
                identity,
                signature,
            });
        }
    }
    if candidates.is_empty() {
        return Ok(None);
    }
    if !crate::rank_function_matches(&mut candidates, arguments) || candidates.len() != 1 {
        return Err(crate::function_resolution_error(
            "42725",
            name,
            &names,
            arguments,
            "is not unique",
        ));
    }
    Ok(Some(candidates[0].identity))
}

struct Candidate {
    identity: BuiltinRoutineIdentity,
    signature: MatchedRoutineSignature,
}
impl RankedFunctionMatch for Candidate {
    fn argument_types(&self) -> &[String] {
        self.signature.argument_types()
    }
    fn raw_exact_matches(&self) -> usize {
        self.signature.raw_exact_matches
    }
    fn exact_matches(&self) -> usize {
        self.signature.exact_matches
    }
    fn preferred_matches(&self) -> usize {
        self.signature.preferred_matches
    }
}
