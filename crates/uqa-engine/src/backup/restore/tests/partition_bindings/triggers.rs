//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};

fn setup(engine: &Engine) {
    engine
        .sql(
            "CREATE TABLE ledger(k integer, delta integer) PARTITION BY RANGE(k);
         CREATE TABLE ledger_left PARTITION OF ledger FOR VALUES FROM (0) TO (10);
         CREATE TABLE ledger_right PARTITION OF ledger FOR VALUES FROM (10) TO (20);
         INSERT INTO ledger VALUES (1, 0), (14, 0);
         CREATE FUNCTION shift_key() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN NEW.k := NEW.k + NEW.delta; RETURN NEW; END $$;
         CREATE TRIGGER shift BEFORE INSERT ON ledger FOR EACH ROW EXECUTE FUNCTION shift_key()",
            &[],
        )
        .unwrap();
}

fn move_trigger_to_partition(engine: &Engine) {
    engine.sql(
        "DROP TRIGGER shift ON ledger;
         CREATE TRIGGER shift BEFORE INSERT ON ledger_left FOR EACH ROW EXECUTE FUNCTION shift_key()",
        &[],
    ).unwrap();
}

fn observe(engine: &Engine) -> [(String, String); 4] {
    [
        "INSERT INTO ledger VALUES (8, 4)",
        "MERGE INTO ledger USING (VALUES (8, 4)) s(k, d) ON false
         WHEN NOT MATCHED THEN INSERT VALUES (s.k, s.d)",
        "UPDATE ledger SET k=8, delta=4 WHERE k=14",
        "MERGE INTO ledger USING (VALUES (14, 8, 4)) s(old_k, k, d) ON ledger.k=s.old_k
         WHEN MATCHED THEN UPDATE SET k=s.k, delta=s.d",
    ]
    .map(|write| {
        let error = engine.sql(write, &[]).unwrap_err();
        (
            error.sqlstate().unwrap().to_owned(),
            error.detail().unwrap().to_owned(),
        )
    })
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restore_preserves_which_relation_declared_the_trigger(#[case] provider: Provider) {
    let (parent, leaf) =
        compare_full_and_incremental_restores(provider, setup, move_trigger_to_partition, observe);
    for (state, detail) in parent {
        assert_eq!(state, "0A000");
        assert_eq!(
            detail,
            r#"Before executing trigger "shift", the row was to be in partition "public.ledger_left"."#
        );
    }
    for (state, detail) in &leaf {
        assert_eq!(state, "23514");
        assert_eq!(detail, "Failing row contains (12, 4).");
    }
    if !matches!(provider, Provider::Memory) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        {
            let engine = provider.open(&path);
            setup(&engine);
            move_trigger_to_partition(&engine);
        }
        assert_eq!(observe(&provider.open(&path)), leaf);
    }
}
