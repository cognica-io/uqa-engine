//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap and installed extension privileges keyed by catalog address.

use super::super::{
    helpers::{
        acl::{bound_acl_array, object_acl_array},
        rows::{int_value, row, str_value},
    },
    relation_catalog::table_acl_catalog_value,
};
use crate::catalog::CatalogReadView;
use uqa_sql::{
    catalog::{
        dependencies::{NAMESPACE_CLASS, PROCEDURE_CLASS, RELATION_CLASS},
        oids::schema_oid,
        security::BoundSchemaSecurity,
        SystemRelation,
    },
    ResultRow, SQLError,
};

pub(in crate::catalog::projection) fn rows(
    catalog: &CatalogReadView,
) -> Result<Vec<ResultRow>, SQLError> {
    let roles = &catalog.snapshot().definitions.roles;
    let mut out = Vec::new();
    for (name, security) in [
        (
            "pg_catalog",
            BoundSchemaSecurity::builtin("pg_catalog").expect("pg_catalog bootstrap security"),
        ),
        ("public", BoundSchemaSecurity::bootstrap("public")),
    ] {
        let Some(acl) = security.acl.as_ref() else {
            continue;
        };
        out.push(row([
            ("objoid", int_value(schema_oid(name))),
            ("classoid", int_value(i64::from(NAMESPACE_CLASS))),
            ("objsubid", int_value(0)),
            ("privtype", str_value("i")),
            (
                "initprivs",
                bound_acl_array(roles, acl, "pg_init_privs.initprivs")?,
            ),
        ]));
    }
    let mut relations: Vec<SystemRelation> = SystemRelation::all()
        .filter(|relation| relation.namespace() == "pg_catalog")
        .collect();
    relations.sort_by_key(|relation| relation.oid());
    for relation in relations {
        let security = relation
            .bootstrap_security()
            .resolve(roles)
            .map_err(SQLError::Internal)?;
        out.push(row([
            ("objoid", int_value(relation.oid())),
            ("classoid", int_value(i64::from(RELATION_CLASS))),
            ("objsubid", int_value(0)),
            ("privtype", str_value("i")),
            (
                "initprivs",
                table_acl_catalog_value(&security.role_owner, security.acl.as_ref())?,
            ),
        ]));
    }
    for routine in uqa_sql::catalog::record_function::CatalogRecord::ALL {
        if let Some(acl) = routine.bootstrap_execute_acl() {
            out.push(row([
                ("objoid", int_value(i64::from(routine.identity().oid))),
                ("classoid", int_value(i64::from(PROCEDURE_CLASS))),
                ("objsubid", int_value(0)),
                ("privtype", str_value("i")),
                (
                    "initprivs",
                    object_acl_array(
                        roles,
                        acl,
                        uqa_sql::catalog::security::rights::Privilege::Execute,
                        "pg_init_privs.initprivs",
                    )?,
                ),
            ]));
        }
    }
    for (&object, grant) in catalog.snapshot().definitions.initial_privileges.iter() {
        out.push(row([
            ("objoid", int_value(i64::from(object.object_id))),
            ("classoid", int_value(i64::from(object.class_id))),
            ("objsubid", int_value(i64::from(object.sub_id))),
            ("privtype", str_value("e")),
            (
                "initprivs",
                bound_acl_array(roles, &grant.acl, "pg_init_privs.initprivs")?,
            ),
        ]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::projection::helpers::rows::catalog_array;
    use crate::catalog::test_support::empty_catalog;
    use uqa_core::Value;
    use uqa_sql::catalog::roles::{RoleDefinition, RoleDefinitions};

    #[test]
    fn pg_init_privs_reports_bootstrap_namespace_and_pg_catalog_acls() {
        let mut bootstrap = RoleDefinition::bootstrap();
        let mut roles = RoleDefinitions::initial_catalog();
        roles.remove(&bootstrap.name).unwrap();
        bootstrap.name = "owner_role".into();
        roles.insert(bootstrap.name.clone(), bootstrap).unwrap();
        let mut snapshot = empty_catalog().snapshot().clone();
        snapshot.definitions.roles = uqa_core::memory::RetainedValue::new(roles);
        let catalog = CatalogReadView::new(snapshot);
        let projected = rows(&catalog).unwrap();
        let find = |classoid: i64, objoid: i64| {
            projected
                .iter()
                .find(|row| {
                    row["classoid"] == Value::Int(classoid) && row["objoid"] == Value::Int(objoid)
                })
                .expect("expected pg_init_privs entry")
        };
        assert_eq!(
            find(2615, 11)["initprivs"],
            catalog_array(
                vec![
                    str_value("owner_role=UC/owner_role"),
                    str_value("=U/owner_role"),
                ],
                "expected"
            )
            .unwrap()
        );
        assert_eq!(
            find(2615, 2200)["initprivs"],
            catalog_array(
                vec![
                    str_value("pg_database_owner=UC/pg_database_owner"),
                    str_value("=U/pg_database_owner"),
                ],
                "expected"
            )
            .unwrap()
        );
        assert_eq!(
            find(1259, 2619)["initprivs"],
            catalog_array(
                vec![str_value("owner_role=arwdDxtm/owner_role")],
                "expected"
            )
            .unwrap()
        );
        assert_eq!(
            find(1259, 12104)["initprivs"],
            catalog_array(
                vec![
                    str_value("owner_role=arwdDxtm/owner_role"),
                    str_value("=rw/owner_role"),
                ],
                "expected"
            )
            .unwrap()
        );
        assert_eq!(
            find(1259, 2600)["initprivs"],
            catalog_array(
                vec![
                    str_value("owner_role=arwdDxtm/owner_role"),
                    str_value("=r/owner_role"),
                ],
                "expected"
            )
            .unwrap()
        );
        assert!(projected
            .iter()
            .all(|row| row["privtype"] == Value::Str("i".into())));
    }
}
