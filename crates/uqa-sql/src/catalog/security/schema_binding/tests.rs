//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::roles::RoleDefinition;
use crate::catalog::roles::{RoleDefinitions, RoleMemberships};
use crate::catalog::security::schema::{role_has_schema_privilege, SchemaACLPrivilege};
use uqa_core::catalog_role::PredefinedRole;

fn roles() -> RoleDefinitions {
    let mut roles = RoleDefinitions::initial_catalog();
    let mut reader = RoleDefinition::bootstrap();
    reader.name = "reader".into();
    reader.oid = 20_000;
    reader.object_id = [1; 16];
    reader.attributes.clear();
    roles.insert(reader.name.clone(), reader).unwrap();
    roles
}

#[test]
fn schema_identity_projection_preserves_original_authority_and_rejects_replacements() {
    let mut roles = roles();
    let security = SchemaSecurity {
        role_owner: "uqa".into(),
        acl: Some(vec![SchemaACLEntry {
            role: "reader".into(),
            grantor: None,
            privileges: SchemaPrivileges::ALL,
            grant_options: SchemaPrivileges::default(),
        }]),
    };
    let bound = BoundSchemaSecurity::bind(&security, &roles).unwrap();
    let reader = roles["reader"].identity();
    let mut renamed = roles.get("reader").unwrap().clone();
    roles.remove("reader").unwrap();
    renamed.name = "renamed".into();
    let mut replacement = renamed.clone();
    replacement.name = "reader".into();
    replacement.oid += 1;
    replacement.object_id = [2; 16];
    roles.insert(renamed.name.clone(), renamed).unwrap();
    roles.insert(replacement.name.clone(), replacement).unwrap();
    let names = bound.resolve(&roles).unwrap();
    assert!(role_has_schema_privilege(
        &names,
        "renamed",
        SchemaACLPrivilege::Create,
        &roles,
        &RoleMemberships::new()
    ));
    assert!(!role_has_schema_privilege(
        &names,
        "reader",
        SchemaACLPrivilege::Create,
        &roles,
        &RoleMemberships::new()
    ));
    assert!(bound.depends_on(reader));
    assert!(!bound.depends_on(roles["reader"].identity()));
    assert_eq!(BoundSchemaSecurity::bind(&names, &roles).unwrap(), bound);
    roles
        .edit("renamed", |value| {
            value.object_id = [3; 16];
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert!(bound.validate(&roles).is_err());
    assert!(bound.resolve(&roles).is_err());
}

#[test]
fn public_and_ordinary_schemas_retain_their_distinct_owner_incarnations() {
    let mut roles = roles();
    let mut owner = roles.get("uqa").unwrap().clone();
    roles.remove("uqa").unwrap();
    owner.name = "renamed_owner".into();
    roles.insert(owner.name.clone(), owner).unwrap();
    let bound = BoundSchemaSecurity::bootstrap("public");
    let security = bound.resolve(&roles).unwrap();
    assert_eq!(security.role_owner, PredefinedRole::DATABASE_OWNER.name);
    assert!(role_has_schema_privilege(
        &security,
        "reader",
        SchemaACLPrivilege::Usage,
        &roles,
        &RoleMemberships::new()
    ));
    assert!(!role_has_schema_privilege(
        &security,
        "reader",
        SchemaACLPrivilege::Create,
        &roles,
        &RoleMemberships::new()
    ));
    let ordinary = BoundSchemaSecurity::bootstrap("ordinary");
    assert!(ordinary.acl.is_none());
    assert_eq!(
        ordinary.resolve(&roles).unwrap().role_owner,
        "renamed_owner"
    );
    assert_eq!(
        BoundSchemaSecurity::from_row(ordinary.row("ordinary")),
        ("ordinary".into(), ordinary.clone())
    );
    roles
        .edit("renamed_owner", |value| {
            value.object_id = [9; 16];
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert!(ordinary.validate(&roles).is_err());
    bound.validate(&roles).unwrap();
    roles.remove(PredefinedRole::DATABASE_OWNER.name).unwrap();
    assert!(bound.validate(&roles).is_err());
}

#[test]
fn initial_catalog_preserves_builtin_identities_and_public_privileges() {
    let roles = roles();
    let schemas = BoundSchemaSecurity::initial_catalog();
    assert_eq!(schemas.len(), 4);
    for name in ["public", "pg_catalog", "information_schema", "ag_catalog"] {
        let bound = &schemas[name];
        bound.validate(&roles).unwrap();
        assert_eq!(
            bound.namespace_oid(name),
            crate::catalog::oids::schema_oid(name)
        );
        let owner = if name == "public" {
            PredefinedRole::DATABASE_OWNER
        } else {
            PredefinedRole::BOOTSTRAP
        };
        assert_eq!(bound.role_owner, owner.identity);
        let security = bound.resolve(&roles).unwrap();
        assert_eq!(
            role_has_schema_privilege(
                &security,
                "reader",
                SchemaACLPrivilege::Usage,
                &roles,
                &RoleMemberships::new()
            ),
            name != "ag_catalog"
        );
        assert!(!role_has_schema_privilege(
            &security,
            "reader",
            SchemaACLPrivilege::Create,
            &roles,
            &RoleMemberships::new()
        ));
        if name != "public" {
            assert_eq!(BoundSchemaSecurity::builtin(name).as_ref(), Some(bound));
        }
    }
    assert!(BoundSchemaSecurity::builtin("user_schema").is_none());
}
