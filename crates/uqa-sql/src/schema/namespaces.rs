//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Namespace declaration rules independent of catalog storage.

pub mod creation;
pub mod removal;

pub fn validate_schema_name(name: &str) -> Result<(), String> {
    validate_stored_schema_name(name)?;
    if crate::catalog::is_virtual_system_schema(name) {
        return Err(format!("schema name `{name}` is reserved"));
    }
    Ok(())
}

/// Existing namespaces may persist owner and ACL overrides even when new declarations cannot use their names.
pub fn validate_stored_schema_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        Err(format!("invalid schema name `{name}`"))
    } else {
        Ok(())
    }
}

/// `PostgreSQL`'s `CheckSetNamespace` restricts the schemas an existing object can leave or enter.
pub fn check_set_namespace(
    source: &str,
    target: &str,
    source_is_temporary: bool,
    temporary_schema: &str,
) -> Result<(), crate::SQLError> {
    let temporary = |schema: &str| {
        schema == temporary_schema
            || crate::catalog::temporary_namespace::is_temporary_schema_name(schema)
    };
    if source_is_temporary || temporary(source) || temporary(target) {
        return Err(crate::SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "cannot move objects into or out of temporary schemas".into(),
        });
    }
    if source == crate::catalog::temporary_namespace::TOAST_SCHEMA
        || target == crate::catalog::temporary_namespace::TOAST_SCHEMA
    {
        return Err(crate::SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "cannot move objects into or out of TOAST schema".into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_system_namespace_security_is_valid_without_permitting_reserved_creation() {
        for name in ["pg_catalog", "information_schema", "ag_catalog"] {
            validate_stored_schema_name(name).unwrap();
            assert!(validate_schema_name(name).unwrap_err().contains("reserved"));
        }
        for validate in [validate_schema_name, validate_stored_schema_name] {
            assert!(validate("").unwrap_err().contains("invalid"));
            validate("application").unwrap();
        }
    }
}
