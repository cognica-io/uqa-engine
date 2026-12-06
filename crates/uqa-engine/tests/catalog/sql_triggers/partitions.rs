//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Inherited and locally declared BEFORE INSERT triggers check their partitions at different points.

use super::exec;
use uqa_core::Value;

#[rstest::rstest]
#[case::insert("INSERT INTO ingress VALUES (8, 4)")]
#[case::merge("MERGE INTO ingress USING (VALUES (8, 4)) s(k, d) ON false WHEN NOT MATCHED THEN INSERT VALUES (s.k, s.d)")]
#[case::update("UPDATE ingress SET k=8, d=4 WHERE k=14")]
#[case::merge_update("MERGE INTO ingress USING (VALUES (14, 8, 4)) s(old_k, k, d) ON ingress.k=s.old_k WHEN MATCHED THEN UPDATE SET k=s.k, d=s.d")]
fn partition_checks_follow_the_trigger_that_returned_the_row(
    #[case] write: &str,
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    exec(
        &engine,
        "
        CREATE TABLE ingress(k integer, d integer) PARTITION BY RANGE(k);
        CREATE TABLE ingress_low PARTITION OF ingress FOR VALUES FROM (0) TO (10);
        CREATE TABLE ingress_high PARTITION OF ingress FOR VALUES FROM (10) TO (20);
        INSERT INTO ingress VALUES (14, 0);
        CREATE FUNCTION shift_ingress() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN NEW.k := NEW.k + NEW.d; RETURN NEW; END $$;
        CREATE FUNCTION restore_ingress() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN NEW.k := 8; RETURN NEW; END $$;
        CREATE TRIGGER shift_parent BEFORE INSERT ON ingress
            FOR EACH ROW EXECUTE FUNCTION shift_ingress();
        CREATE TRIGGER zz_restore BEFORE INSERT ON ingress_low
            FOR EACH ROW EXECUTE FUNCTION restore_ingress()",
    );

    let error = engine.sql(write, &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("0A000"));
    assert_eq!(error.detail(), Some("Before executing trigger \"shift_parent\", the row was to be in partition \"public.ingress_low\"."));

    exec(
        &engine,
        "
        DROP TRIGGER shift_parent ON ingress;
        DROP TRIGGER zz_restore ON ingress_low;
        CREATE TRIGGER shift_child BEFORE INSERT ON ingress_low
            FOR EACH ROW EXECUTE FUNCTION shift_ingress();
        CREATE FUNCTION keep_ingress() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RETURN NEW; END $$;
        CREATE TRIGGER zz_keep BEFORE INSERT ON ingress
            FOR EACH ROW EXECUTE FUNCTION keep_ingress();
        ALTER TABLE ingress_low ADD CONSTRAINT allowed_delta CHECK (d < 4)",
    );
    let error = engine.sql(write, &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("23514"));
    assert_eq!(
        error.to_string(),
        r#"new row for relation "ingress_low" violates check constraint "allowed_delta""#
    );

    exec(
        &engine,
        "ALTER TABLE ingress_low DROP CONSTRAINT allowed_delta",
    );
    let error = engine.sql(write, &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("23514"));
    assert_eq!(
        error.to_string(),
        "new row for relation \"ingress_low\" violates partition constraint"
    );
    assert_eq!(error.detail(), Some("Failing row contains (12, 4)."));

    exec(&engine, "CREATE TRIGGER zz_restore BEFORE INSERT ON ingress_low FOR EACH ROW EXECUTE FUNCTION restore_ingress()");
    exec(&engine, write);
    let rows = exec(&engine, "SELECT k, d FROM ingress_low").rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("k"), Some(&Value::Int(8)));
    assert_eq!(rows[0].get("d"), Some(&Value::Int(4)));
}
