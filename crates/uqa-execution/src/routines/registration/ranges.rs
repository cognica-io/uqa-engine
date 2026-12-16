//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Generated internal constructor routines share the normal catalog, overloads, OID allocation and dependencies.

use super::{register, BoundRoutine, RoutineBody, RoutineRegistrationContext};
use uqa_sql::catalog::languages::RoutineLanguage;
use uqa_sql::{
    ast::{
        CreateFunction, FunctionBody, FunctionParallel, FunctionParam, FunctionReturns,
        FunctionVolatility, RoutineAttributeClauses, RoutineSecurityAttributes,
    },
    catalog::range_type::{
        constructors::{RangeConstructorOIDs, RangeConstructorTypes, RANGE_CONSTRUCTORS},
        StoredRange,
    },
    SQLError,
};

pub(crate) fn register_range_constructors(
    context: &RoutineRegistrationContext<'_>,
    definition: &StoredRange,
) -> Result<RangeConstructorOIDs, SQLError> {
    let types = RangeConstructorTypes::for_range(
        definition,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    let multirange_constructor = uqa_core::RelationIdentity::new(
        &definition.identity.schema,
        &definition.multirange.identity.name,
    );
    let mut identities = RangeConstructorOIDs::default();
    for (index, constructor) in RANGE_CONSTRUCTORS.iter().enumerate() {
        let identity = if constructor.multirange {
            &multirange_constructor
        } else {
            &definition.identity
        };
        let params = constructor
            .arguments
            .iter()
            .map(|&argument| FunctionParam {
                name: String::new(),
                type_name: types.argument(argument).to_owned(),
                type_reference: None,
                written_type: None,
                mode: argument.mode(),
                default: None,
                default_type: None,
            })
            .collect();
        let routine = CreateFunction {
            object_id: None,
            catalog_revision: None,
            catalog_oid: None,
            name: identity.qualified_name(),
            or_replace: false,
            is_procedure: false,
            params,
            returns: FunctionReturns::Scalar {
                type_name: types.result(constructor).to_owned(),
            },
            return_type_reference: None,
            return_written_type: None,
            language: RoutineLanguage::Internal,
            body: FunctionBody::Source(constructor.symbol.into()),
            body_origin: None,
            sql_body_form: None,
            creation_search_path: Vec::new(),
            volatility: FunctionVolatility::Immutable,
            strict: constructor.multirange,
            owner: Some(uqa_core::catalog_role::RoleIdentity::BOOTSTRAP),
            security: RoutineSecurityAttributes::default(),
            parallel: FunctionParallel::Safe,
            support: None,
            cost: Some(1.0),
            rows: None,
            config: Vec::new(),
            config_actions: Vec::new(),
            attribute_clauses: RoutineAttributeClauses::default(),
            transform_type_oids: Vec::new(),
            execute_acl: None,
        };
        let published = register(
            context,
            routine,
            Some(BoundRoutine {
                body: RoutineBody::Source,
                validated: None,
                changed: false,
            }),
        )?;
        identities[index] = published
            .def
            .catalog_oid
            .ok_or_else(|| SQLError::Internal("generated constructor has no catalog OID".into()))?;
    }
    Ok(identities)
}
