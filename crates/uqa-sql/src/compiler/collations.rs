//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve collation declarations and their source or destination names for catalog binding.

use super::{
    extract_strings,
    relations::option_element,
    routines::compile_role_specification,
    tree::{definition_option, name_list_node, option_name_parts},
    Result, SQLError,
};
use crate::ast::{AlterCollationAction, CollationOption, CollationStmt};
use pg_query::protobuf::{AlterOwnerStmt, DefineStmt, DropBehavior, DropStmt, Node};

pub(super) fn create(stmt: &DefineStmt) -> Result<CollationStmt> {
    let options = stmt
        .definition
        .iter()
        .map(|node| {
            let option = option_element(node)?;
            if option.defname == "from" {
                if let Some(name) = option_name_parts(option)? {
                    return Ok(CollationOption::From(name));
                }
            }
            Ok(CollationOption::Attribute(definition_option(option)?))
        })
        .collect::<Result<_>>()?;
    Ok(CollationStmt::Create {
        name: extract_strings(&stmt.defnames)?,
        options,
        if_not_exists: stmt.if_not_exists,
    })
}

pub(super) fn alter(object: Option<&Node>, action: AlterCollationAction) -> Result<CollationStmt> {
    let node = object.ok_or_else(|| SQLError::Internal("ALTER COLLATION has no name".into()))?;
    Ok(CollationStmt::Alter {
        name: name_list_node(node)?,
        action,
    })
}

pub(super) fn owner(stmt: &AlterOwnerStmt) -> Result<CollationStmt> {
    let owner = stmt
        .newowner
        .as_ref()
        .ok_or_else(|| SQLError::Internal("ALTER COLLATION OWNER TO has no owner".into()))?;
    alter(
        stmt.object.as_deref(),
        AlterCollationAction::OwnerTo(compile_role_specification(
            owner,
            "ALTER COLLATION OWNER TO",
        )?),
    )
}

pub(super) fn drop_objects(stmt: &DropStmt) -> Result<CollationStmt> {
    Ok(CollationStmt::Drop {
        names: stmt
            .objects
            .iter()
            .map(name_list_node)
            .collect::<Result<_>>()?,
        if_exists: stmt.missing_ok,
        cascade: stmt.behavior() == DropBehavior::DropCascade,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ast::{DefinitionOption, DefinitionOptionValue, RoleSpecification},
        plan::{CommandPlan, UnifiedPlan},
    };

    #[test]
    fn collation_declarations_preserve_quoted_names_source_attributes_and_role_keywords() {
        let sql = r#"CREATE COLLATION IF NOT EXISTS "S"."A.B" FROM pg_catalog."C";
            CREATE COLLATION cmp (provider=icu, locale='und-u-ks-level2', deterministic=false);
            ALTER COLLATION "S"."A.B" OWNER TO CURRENT_USER;
            ALTER COLLATION "S"."A.B" RENAME TO "X.Y";
            ALTER COLLATION "S"."X.Y" SET SCHEMA public;
            ALTER COLLATION public."X.Y" REFRESH VERSION;
            DROP COLLATION IF EXISTS public."X.Y", cmp CASCADE;"#;
        let decls = crate::compile(sql)
            .unwrap()
            .into_iter()
            .map(|statement| {
                let UnifiedPlan::Command(command) = UnifiedPlan::lower(statement) else {
                    panic!("expected DDL")
                };
                let CommandPlan::Collation(declaration) = *command else {
                    panic!("expected collation")
                };
                declaration
            })
            .collect::<Vec<_>>();
        let name = vec!["S".to_owned(), "A.B".to_owned()];
        assert_eq!(
            decls,
            vec![
                CollationStmt::Create {
                    name: name.clone(),
                    options: vec![CollationOption::From(vec!["pg_catalog".into(), "C".into()])],
                    if_not_exists: true
                },
                CollationStmt::Create {
                    name: vec!["cmp".into()],
                    options: [
                        ("provider", "icu"),
                        ("locale", "und-u-ks-level2"),
                        ("deterministic", "false")
                    ]
                    .map(
                        |(name, value)| CollationOption::Attribute(DefinitionOption {
                            name: name.into(),
                            value: Some(DefinitionOptionValue::String(value.into()))
                        })
                    )
                    .into(),
                    if_not_exists: false
                },
                CollationStmt::Alter {
                    name: name.clone(),
                    action: AlterCollationAction::OwnerTo(RoleSpecification::CurrentUser)
                },
                CollationStmt::Alter {
                    name,
                    action: AlterCollationAction::RenameTo("X.Y".into())
                },
                CollationStmt::Alter {
                    name: vec!["S".into(), "X.Y".into()],
                    action: AlterCollationAction::SetSchema("public".into())
                },
                CollationStmt::Alter {
                    name: vec!["public".into(), "X.Y".into()],
                    action: AlterCollationAction::RefreshVersion
                },
                CollationStmt::Drop {
                    names: vec![vec!["public".into(), "X.Y".into()], vec!["cmp".into()]],
                    if_exists: true,
                    cascade: true
                },
            ]
        );
    }
}
