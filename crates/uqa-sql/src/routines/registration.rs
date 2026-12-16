//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Routine replacement compatibility, security attributes, and ALTER definition analysis.

use super::{lifecycle::require_routine_ownership, routine_kind, routine_local_name};
use crate::catalog::roles::identity::RoleSubject;
use crate::catalog::roles::{RoleDefinitions, RoleMembershipCatalog};
use crate::{
    ast::{AlterRoutineStmt, CreateFunction, RoutineSupport},
    catalog::roles::role_inherits,
    type_resolution::canonical_routine_type_name,
    SQLError,
};

pub trait RoutineSupportAuthority {
    fn current_user_is_superuser(&self) -> bool;
}
pub(super) fn validate_routine_support_identity(support: &RoutineSupport) -> Result<(), SQLError> {
    crate::catalog::work::inline(validate_routine_support_identity_with_work(
        support,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
}

pub(super) async fn validate_routine_support_identity_with_work(
    support: &RoutineSupport,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut (impl crate::catalog::work::Work + Send),
) -> Result<(), SQLError> {
    if let RoutineSupport::Unresolved(support) = support {
        let message = crate::catalog::work::text_parts(
            work,
            &["function ", support, "(internal) does not exist"],
            control,
        )
        .await?;
        return Err(SQLError::admit_routine_message("42883", message, control)?);
    }
    if let RoutineSupport::Builtin(oid) = support {
        if !crate::catalog::builtin_routines::bootstrap_routine_by_oid(i64::from(*oid))
            .is_some_and(super::support_signature)
        {
            return Err(SQLError::Internal(
                "invalid stored planner support identity".into(),
            ));
        }
    }
    Ok(())
}

pub fn validate_routine_support(
    authority: &dyn RoutineSupportAuthority,
    support: &RoutineSupport,
) -> Result<(), SQLError> {
    validate_routine_support_identity(support)?;
    if !authority.current_user_is_superuser() {
        return Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: "must be superuser to specify a support function".into(),
        });
    }
    Ok(())
}

pub fn validate_routine_security_attributes(
    def: &CreateFunction,
    current_user_is_superuser: bool,
) -> Result<(), SQLError> {
    if current_user_is_superuser {
        return Ok(());
    }
    // compute_function_attributes validates SUPPORT before CreateFunction checks LEAKPROOF.
    if def.support.is_some() {
        return Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: "must be superuser to specify a support function".into(),
        });
    }
    if def.language == crate::catalog::languages::RoutineLanguage::C {
        return Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: format!("permission denied for language {}", def.language),
        });
    }
    if def.security.leakproof {
        return Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: "only superuser can define a leakproof function".into(),
        });
    }
    Ok(())
}

pub fn prepare_routine_replacement(
    existing: &CreateFunction,
    def: &mut CreateFunction,
    current_user: &(impl RoleSubject + ?Sized),
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
    signature: &str,
) -> Result<(), SQLError> {
    if !def.or_replace {
        // `ProcedureCreate` names the existing routine by its unqualified name.
        let kind = routine_kind(def);
        return Err(SQLError::Routine {
            sqlstate: "42723".into(),
            message: format!(
                "{kind} \"{}\" already exists with same argument types",
                routine_local_name(&existing.name)?
            ),
        });
    }
    // `ProcedureCreate` names the routine it would replace as a function, by its unqualified name.
    require_routine_ownership(
        "function",
        &routine_local_name(&existing.name)?,
        role_inherits(
            roles,
            memberships,
            current_user,
            &crate::routines::security::bound_routine_owner(existing)?,
        ),
    )?;
    if existing.is_procedure != def.is_procedure {
        return Err(SQLError::Routine {
            sqlstate: "42809".into(),
            message: "cannot change routine kind".into(),
        });
    }
    validate_replacement_result(existing, def, signature)?;
    validate_replacement_defaults(existing, def, signature)?;
    // CREATE OR REPLACE changes the definition but not object ownership or privileges.
    def.object_id = Some(existing.object_id.ok_or_else(|| {
        SQLError::Internal(format!(
            "existing routine `{}` has no catalog object identity",
            existing.name,
        ))
    })?);
    def.catalog_oid = existing.catalog_oid;
    def.owner = existing.owner;
    def.execute_acl.clone_from(&existing.execute_acl);
    Ok(())
}

/// Existing default expressions keep their result type, as `ProcedureCreate` compares `exprType` after assignment coercion. Additional defaults may precede the existing suffix; type modifiers are not type identities.
fn validate_replacement_defaults(
    existing: &CreateFunction,
    replacement: &CreateFunction,
    signature: &str,
) -> Result<(), SQLError> {
    let defaults = |definition: &CreateFunction| {
        definition
            .params
            .iter()
            .filter(|parameter| parameter.default.is_some())
            .map(|parameter| {
                parameter.default_type.as_ref().map_or(
                    crate::ast::ExpressionPseudoType::Unknown as i64,
                    |ty| match ty {
                        crate::ast::RoutineDefaultType::Concrete(ty) => {
                            crate::catalog::type_metadata::pg_type_oid(ty)
                        }
                        crate::ast::RoutineDefaultType::Polymorphic(name) => {
                            crate::catalog::type_metadata::routine_type_oid(name)
                        }
                    },
                )
            })
            .collect::<Vec<_>>()
    };
    let existing_defaults = defaults(existing);
    let replacement_defaults = defaults(replacement);
    let message = if replacement_defaults.len() < existing_defaults.len() {
        "cannot remove parameter defaults from existing function"
    } else if !existing_defaults
        .iter()
        .rev()
        .zip(replacement_defaults.iter().rev())
        .all(|(existing, replacement)| existing == replacement)
    {
        "cannot change data type of existing parameter default value"
    } else {
        return Ok(());
    };
    Err(SQLError::Diagnostic {
        sqlstate: "42P13".into(),
        message: message.into(),
        detail: None,
        hint: Some(format!(
            "Use DROP {} {signature} first.",
            if existing.is_procedure {
                "PROCEDURE"
            } else {
                "FUNCTION"
            }
        )),
    })
}

/// Apply the actions of `ALTER FUNCTION` to the routine `AlterFunction` found and whose ownership it checked, in its order: the actions in written order, which a procedure may not use for its function-only attributes and none may repeat; LEAKPROOF, which needs a superuser; COST; ROWS, positive and only for a set-returning routine; the SUPPORT function; and PARALLEL. The SET actions are left for the caller to apply last.
pub fn alter_routine_attributes(
    existing: &CreateFunction,
    stmt: &AlterRoutineStmt,
    current_user_is_superuser: bool,
    authority: &dyn RoutineSupportAuthority,
) -> Result<CreateFunction, SQLError> {
    super::attributes::check_attribute_clauses(&stmt.attribute_clauses, existing.is_procedure)?;
    let mut def = existing.clone();
    if let Some(volatility) = stmt.volatility {
        def.volatility = volatility;
    }
    if let Some(strict) = stmt.strict {
        def.strict = strict;
    }
    if let Some(security_definer) = stmt.security_definer {
        def.security.security_definer = security_definer;
    }
    if let Some(leakproof) = stmt.leakproof {
        if leakproof && !current_user_is_superuser {
            return Err(SQLError::Routine {
                sqlstate: "42501".into(),
                message: "only superuser can define a leakproof function".into(),
            });
        }
        def.security.leakproof = leakproof;
    }
    if let Some(cost) = stmt.cost {
        super::attributes::validate_cost(Some(cost))?;
        def.cost = Some(cost);
    }
    if let Some(rows) = stmt.rows {
        super::attributes::validate_rows(Some(rows))?;
        super::attributes::validate_rows_applicability(Some(rows), existing.returns_set())?;
        def.rows = Some(rows);
    }
    if let Some(support) = &stmt.support {
        let support = RoutineSupport::from(support.clone());
        validate_routine_support(authority, &support)?;
        def.support = Some(support);
    }
    super::attributes::validate_parallel(&stmt.attribute_clauses)?;
    if let Some(parallel) = stmt.parallel {
        def.parallel = parallel;
    }
    def.config_actions.clone_from(&stmt.config_actions);
    Ok(def)
}

fn validate_replacement_result(
    existing: &CreateFunction,
    replacement: &CreateFunction,
    signature: &str,
) -> Result<(), SQLError> {
    let existing_type = canonical_routine_type_name(super::declaration::result_type_name(existing));
    let replacement_type =
        canonical_routine_type_name(super::declaration::result_type_name(replacement));
    let same_type =
        existing_type == replacement_type && existing.returns_set() == replacement.returns_set();
    let same_record = existing_type != "record"
        || record_output_shape(existing) == record_output_shape(replacement);
    if same_type && same_record {
        return Ok(());
    }
    Err(SQLError::Diagnostic {
        sqlstate: "42P13".into(),
        message: if existing.is_procedure && !same_type {
            "cannot change whether a procedure has output parameters"
        } else {
            "cannot change return type of existing function"
        }
        .into(),
        detail: same_type.then(|| "Row type defined by OUT parameters is different.".into()),
        hint: Some(format!(
            "Use DROP {} {signature} first.",
            if existing.is_procedure {
                "PROCEDURE"
            } else {
                "FUNCTION"
            }
        )),
    })
}

// PostgreSQL compares the output tuple descriptor for record results, not the
// spelling or parameter mode. A function with fewer than two output parameters
// has no such descriptor; procedures keep even their single output column.
fn record_output_shape(definition: &CreateFunction) -> Vec<(String, String)> {
    let outputs = definition.output_params();
    if !definition.is_procedure && outputs.clone().nth(1).is_none() {
        return Vec::new();
    }
    outputs
        .enumerate()
        .map(|(index, parameter)| {
            (
                if parameter.name.is_empty() {
                    format!("column{}", index + 1)
                } else {
                    parameter.name.clone()
                },
                canonical_routine_type_name(&parameter.type_name),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
