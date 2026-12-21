//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn attached_relation_names_follow_restored_changes(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(r#"CREATE SCHEMA shipping;
                CREATE TABLE shipping."Order.Items"(id int);
                CREATE FUNCTION inspect_row() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN RETURN NEW; END$$;
                CREATE TRIGGER check_item BEFORE INSERT ON shipping."Order.Items" FOR EACH ROW EXECUTE FUNCTION inspect_row();
                CREATE RULE filter_item AS ON DELETE TO shipping."Order.Items" DO INSTEAD NOTHING;
                CREATE POLICY keep ON shipping."Order.Items" USING (true)"#, &[]).unwrap();
        },
        |db| {
            db.sql(
                r#"ALTER TRIGGER check_item ON shipping."Order.Items" RENAME TO renamed;
                DROP RULE filter_item ON shipping."Order.Items";
                CREATE RULE filter_new AS ON DELETE TO shipping."Order.Items" DO INSTEAD NOTHING"#,
                &[],
            )
            .unwrap();
        },
        |db| {
            [
                r#"CREATE TRIGGER check_item BEFORE INSERT ON shipping."Order.Items" FOR EACH ROW EXECUTE FUNCTION inspect_row()"#,
                r#"CREATE TRIGGER renamed BEFORE INSERT ON shipping."Order.Items" FOR EACH ROW EXECUTE FUNCTION inspect_row()"#,
                r#"CREATE RULE filter_item AS ON DELETE TO shipping."Order.Items" DO INSTEAD NOTHING"#,
                r#"CREATE RULE filter_new AS ON DELETE TO shipping."Order.Items" DO INSTEAD NOTHING"#,
                r#"CREATE POLICY keep ON shipping."Order.Items" USING (true)"#,
            ].map(|sql| {
                db.sql("BEGIN", &[]).unwrap();
                let result = db.sql(sql, &[]);
                db.sql("ROLLBACK", &[]).unwrap();
                result.err().map(|error| {
                    assert_eq!(error.sqlstate(),Some("42710"));
                    assert!(error.to_string().contains("\"Order.Items\""),"{error}");
                    error.to_string()
                })
            })
        },
    );
    assert_eq!(
        initial.each_ref().map(Option::is_some),
        [true, false, true, false, true]
    );
    assert_eq!(
        changed.each_ref().map(Option::is_some),
        [false, true, false, true, true]
    );
    assert_eq!(initial[4], changed[4]);
}
