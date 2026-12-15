//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Domain type and constraint declarations.

use pg_query::protobuf::{AlterDomainStmt, ConstrType, Constraint, CreateDomainStmt, DropBehavior};

use super::{
    compile_expr, extract_string, render_relation_component, types::compile_pg_type_reference,
    NodeEnum, Result, SQLError,
};
use crate::ast::{AlterDomain, AlterDomainAction, CreateDomain, DomainCheck, DomainNotNull};

pub(super) fn compile_create_domain(statement: &CreateDomainStmt) -> Result<CreateDomain> {
    let name = qualified_name(&statement.domainname)?;
    let base = compile_pg_type_reference(
        statement
            .type_name
            .as_ref()
            .ok_or_else(|| SQLError::Internal("domain declaration has no base type".into()))?,
        &name,
    )?;
    let collation = statement
        .coll_clause
        .as_ref()
        .map(|clause| qualified_name(&clause.collname))
        .transpose()?;
    let mut definition = CreateDomain {
        name,
        base,
        collation,
        collation_oid: None,
        default: None,
        not_null: None,
        checks: Vec::new(),
    };
    let mut nullability = None;
    for node in &statement.constraints {
        let Some(NodeEnum::Constraint(constraint)) = node.node.as_ref() else {
            return Err(SQLError::Internal(
                "domain declaration contains a malformed constraint".into(),
            ));
        };
        let name = (!constraint.conname.is_empty()).then(|| constraint.conname.clone());
        match constraint.contype() {
            ConstrType::ConstrDefault => {
                if definition.default.is_some() {
                    return Err(domain_syntax_error("multiple default values specified"));
                }
                definition.default = Some(compile_expr(constraint.raw_expr.as_ref().ok_or_else(
                    || SQLError::Internal("domain default has no expression".into()),
                )?)?);
            }
            ConstrType::ConstrNotnull | ConstrType::ConstrNull => {
                let not_null = constraint.contype() == ConstrType::ConstrNotnull;
                if nullability.is_some_and(|previous| previous != not_null) {
                    return Err(domain_syntax_error("conflicting NULL/NOT NULL constraints"));
                }
                nullability = Some(not_null);
                if not_null {
                    definition.not_null = Some(DomainNotNull {
                        name,
                        catalog_identity: None,
                    });
                }
            }
            ConstrType::ConstrCheck => {
                definition.checks.push(compile_check(constraint)?);
            }
            other => {
                return Err(SQLError::Unsupported(format!(
                    "domain constraint {other:?}"
                )))
            }
        }
    }
    Ok(definition)
}

pub(super) fn compile_alter_domain(statement: &AlterDomainStmt) -> Result<AlterDomain> {
    let action = match statement.subtype.as_str() {
        "T" => AlterDomainAction::SetDefault {
            expression: statement
                .def
                .as_ref()
                .map(|node| compile_expr(node).map(Box::new))
                .transpose()?,
        },
        "C" => {
            let Some(NodeEnum::Constraint(constraint)) =
                statement.def.as_ref().and_then(|node| node.node.as_ref())
            else {
                return Err(SQLError::Internal("ALTER DOMAIN has no constraint".into()));
            };
            match constraint.contype() {
                ConstrType::ConstrCheck => AlterDomainAction::AddCheck {
                    constraint: Box::new(compile_check(constraint)?),
                },
                ConstrType::ConstrNotnull => AlterDomainAction::AddNotNull {
                    constraint: DomainNotNull {
                        name: (!constraint.conname.is_empty()).then(|| constraint.conname.clone()),
                        catalog_identity: None,
                    },
                },
                other => {
                    return Err(SQLError::Unsupported(format!(
                        "ALTER DOMAIN constraint {other:?}"
                    )))
                }
            }
        }
        "X" => AlterDomainAction::DropConstraint {
            name: statement.name.clone(),
            if_exists: statement.missing_ok,
            cascade: statement.behavior() == DropBehavior::DropCascade,
        },
        "V" => AlterDomainAction::ValidateConstraint {
            name: statement.name.clone(),
        },
        other => {
            return Err(SQLError::Unsupported(format!(
                "ALTER DOMAIN action {other}"
            )))
        }
    };
    Ok(AlterDomain {
        name: qualified_name(&statement.type_name)?,
        action,
    })
}

fn compile_check(constraint: &Constraint) -> Result<DomainCheck> {
    Ok(DomainCheck {
        name: (!constraint.conname.is_empty()).then(|| constraint.conname.clone()),
        catalog_identity: None,
        expression: compile_expr(
            constraint
                .raw_expr
                .as_ref()
                .ok_or_else(|| SQLError::Internal("domain check has no expression".into()))?,
        )?,
        validated: !constraint.skip_validation,
    })
}

pub(super) fn qualified_name(nodes: &[pg_query::protobuf::Node]) -> Result<String> {
    let names = nodes
        .iter()
        .map(extract_string)
        .collect::<Result<Vec<_>>>()?;
    if names.is_empty() || names.len() > 2 {
        return Err(domain_syntax_error("improper qualified name"));
    }
    Ok(names
        .iter()
        .map(|name| render_relation_component(name))
        .collect::<Vec<_>>()
        .join("."))
}

fn domain_syntax_error(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "42601".into(),
        message: message.into(),
    }
}
