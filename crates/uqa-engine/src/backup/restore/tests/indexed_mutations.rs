//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn indexed_mutations_match_full_and_incremental_images(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE item(id text PRIMARY KEY, body text);
                    INSERT INTO item VALUES ('a','old'),('b','old'),('c','unchanged'),('d','deleted')", &[]).unwrap();
        },
        |db| {
            let duplicate = db
                .sql_batch_for_binding(&[("INSERT INTO item VALUES ('a','duplicate')", &[])])
                .unwrap_err();
            assert_eq!(duplicate.sqlstate(), Some("23505"));
            db.sql("INSERT INTO item VALUES ('e','new');
                    UPDATE item SET body=(SELECT 'scalar') WHERE id='a' AND EXISTS (SELECT 1);
                    UPDATE item AS i SET body=v.b FROM (VALUES ('b','joined'),('b','joined'),(NULL,'skip')) AS v(k,b) WHERE i.id=v.k;
                    DELETE FROM item AS i USING (VALUES ('d'),('absent')) AS v(k) WHERE v.k=i.id AND (SELECT TRUE);
                    DELETE FROM item WHERE id='c' AND EXISTS (SELECT 1 WHERE FALSE)", &[]).unwrap();
            let aborted = db
                .sql_batch_for_binding(&[
                    ("DELETE FROM item WHERE id='c'", &[]),
                    ("ALTER TABLE item RENAME COLUMN body TO abandoned", &[]),
                    ("SELECT 1/0", &[]),
                ])
                .unwrap_err();
            assert_eq!(aborted.sqlstate(), Some("22012"));
        },
        |db| {
            db.sql(
                "SELECT id, body FROM item WHERE id=ANY(ARRAY['a','b','c','d','e']) ORDER BY id",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    assert_eq!(before.len(), 4);
    assert_eq!(after.len(), 4);
    for (row, (id, body)) in after.iter().zip([
        ("a", "scalar"),
        ("b", "joined"),
        ("c", "unchanged"),
        ("e", "new"),
    ]) {
        assert_eq!(row["id"], Value::Str(id.into()));
        assert_eq!(row["body"], Value::Str(body.into()));
    }
}
