//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Initial privileges describe individual object and column ACLs even when their installation is removed.

use super::*;

fn initial_acls(db: &Engine) -> Vec<ResultRow> {
    execute(db, "SELECT pg_describe_object(classoid,objoid,objsubid) AS item,initprivs::text AS grants FROM pg_init_privs WHERE privtype='e' ORDER BY item")
}

fn privileges_package() -> DatabaseStartup {
    with_scripts(
        include_str!("extension/acl_probe--one.sql"),
        include_str!("extension/acl_probe--one--two.sql"),
    )
}

const INSTALL_PRIVILEGES: &str = r#"CREATE EXTENSION "Pack.test" VERSION 'Z'"#;

#[test]
fn initial_grants_track_role_and_member_identities() {
    let db = privileges_package().in_memory().unwrap();
    execute(&db, "CREATE ROLE guest");
    execute(&db, INSTALL_PRIVILEGES);
    let initial = initial_acls(&db);
    assert_eq!(initial.len(), 5, "{initial:?}");
    let Value::Str(owner) = &execute(&db, "SELECT current_user AS owner_name")[0]["owner_name"]
    else {
        panic!("missing installer")
    };
    for (row, (item, acl)) in initial.iter().zip([
        (
            "column label of table protected",
            format!("{{guest=a/{owner}}}"),
        ),
        (
            "function protected_count()",
            format!("{{{owner}=X/{owner}}}"),
        ),
        (
            "sequence serial_num",
            format!("{{{owner}=rwU/{owner},guest=U/{owner}}}"),
        ),
        (
            "table protected",
            format!("{{{owner}=arwdDxtm/{owner},=r/{owner}}}"),
        ),
        (
            "type mood",
            format!("{{=U/{owner},{owner}=U/{owner},guest=U/{owner}}}"),
        ),
    ]) {
        assert_eq!(row["item"], Value::Str(item.into()));
        assert_eq!(row["grants"], Value::Str(acl));
    }
    execute(&db, "REVOKE SELECT ON protected FROM PUBLIC");
    assert_eq!(initial_acls(&db), initial);
    execute(&db, "ALTER ROLE guest RENAME TO renamed");
    let renamed = initial_acls(&db);
    assert_eq!(
        renamed[0]["grants"],
        Value::Str(format!("{{renamed=a/{owner}}}"))
    );
    let refs="SELECT objid,objsubid FROM pg_shdepend WHERE refclassid='pg_authid'::regclass AND refobjid=(SELECT oid FROM pg_roles WHERE rolname='renamed') AND deptype='i'";
    assert_eq!(execute(&db, refs).len(), 3);
    execute(&db, "REVOKE INSERT(label) ON protected FROM renamed");
    execute(&db, "REVOKE USAGE ON TYPE mood FROM renamed");
    execute(&db, "REVOKE USAGE ON serial_num FROM renamed");
    assert_eq!(initial_acls(&db), renamed);
    fails(&db, "DROP ROLE renamed", "2BP01");
    execute(&db, "DROP OWNED BY renamed");
    assert_eq!(initial_acls(&db).len(), 4);
    assert!(execute(&db, refs).is_empty());
    execute(&db, "DROP ROLE renamed");
    execute(&db, UNINSTALL);
    assert!(initial_acls(&db).is_empty());
}

#[rstest::rstest]
fn installation_privileges_match_each_backup_cut(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(Change::Install, Change::Update, Change::Remove)] change: Change,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, privileges_package());
            execute(&db, "CREATE ROLE guest");
            if !matches!(change, Change::Install) {
                execute(&db, INSTALL_PRIVILEGES);
            }
            (db, ())
        },
        |db| match change {
            Change::Install => {
                execute(db, INSTALL_PRIVILEGES);
            }
            Change::Update => {
                execute(db, "CREATE TABLE spare(id int)");
                execute(db, "GRANT UPDATE ON spare TO PUBLIC");
                execute(db, r#"ALTER EXTENSION "Pack.test" ADD TABLE spare"#);
                execute(db, r#"ALTER EXTENSION "Pack.test" DROP TABLE protected"#);
                execute(db, "ALTER ROLE guest RENAME TO renamed");
            }
            Change::Remove => {
                execute(db, UNINSTALL);
            }
        },
        |db, _| initial_acls(db),
    );
    assert_eq!(
        before.len(),
        if matches!(change, Change::Install) {
            0
        } else {
            5
        }
    );
    match change {
        Change::Install => assert_eq!(after.len(), 5),
        Change::Update => {
            assert_eq!(after.len(), 4, "{after:?}");
            assert!(after
                .iter()
                .any(|row| row["item"] == Value::Str("table spare".into())));
            assert!(!after
                .iter()
                .any(|row| row["item"] == Value::Str("table protected".into())));
        }
        Change::Remove => assert!(after.is_empty()),
    }
}

#[rstest::rstest]
fn updates_record_targeted_grants_even_if_live_rights_are_unchanged(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(Change::Install, Change::Update, Change::Remove)] change: Change,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, privileges_package());
            execute(&db, "CREATE ROLE guest");
            execute(&db, "CREATE TABLE spare(id int)");
            execute(&db, INSTALL_PRIVILEGES);
            let initial = initial_acls(&db);
            execute(&db, "REVOKE SELECT ON protected FROM PUBLIC");
            execute(&db, "GRANT UPDATE ON protected TO guest");
            execute(&db, "REVOKE USAGE ON serial_num FROM guest");
            assert_eq!(initial_acls(&db), initial);
            if !matches!(change, Change::Install) {
                execute(&db, r#"ALTER EXTENSION "Pack.test" UPDATE"#);
                execute(&db, "ALTER TABLE protected DROP COLUMN label");
                assert_eq!(initial_acls(&db).len(), 5);
            }
            if matches!(change, Change::Remove) {
                execute(&db, UNINSTALL);
            }
            (db, ())
        },
        |db| match change {
            Change::Install => {
                execute(db, r#"ALTER EXTENSION "Pack.test" UPDATE"#);
            }
            Change::Update => {
                execute(db, UNINSTALL);
            }
            Change::Remove => {
                execute(db, "DROP TABLE spare");
            }
        },
        |db, _| initial_acls(db),
    );
    match change {
        Change::Install => {
            assert_eq!(before.len(), 5);
            assert_eq!(after.len(), 6, "{after:?}");
            assert_eq!(after[2], before[2]);
            assert_eq!(after[3]["item"], Value::Str("table protected".into()));
            let Value::Str(rights) = &after[3]["grants"] else {
                panic!("missing privileges")
            };
            assert!(rights.contains(",guest=w/"), "{rights}");
            assert!(!rights.contains(",=r/"), "{rights}");
            assert_eq!(after[4]["item"], Value::Str("table spare".into()));
        }
        Change::Update => {
            assert_eq!(before.len(), 5);
            assert_eq!(after.len(), 1);
            assert_eq!(after[0]["item"], Value::Str("table spare".into()));
        }
        Change::Remove => {
            assert_eq!(before.len(), 1);
            assert!(after.is_empty());
        }
    }
}
