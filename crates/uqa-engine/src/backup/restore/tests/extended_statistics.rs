//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_source_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::Value;
use uqa_execution::catalog::comments::{CommentAddress, CommentPublication};
use uqa_sql::catalog::dependencies::{ObjectAddress, STATISTIC_EXT_CLASS};

fn assert_session_comment(db: &Engine) {
    let rows=db.sql("SELECT oid FROM pg_statistic_ext WHERE stxname='session_keys' AND stxnamespace=pg_my_temp_schema()",&[]).unwrap().rows;
    let Value::Int(oid) = rows[0]["oid"] else {
        panic!("missing statistics OID")
    };
    let address = CommentAddress::from(ObjectAddress::whole(
        STATISTIC_EXT_CLASS,
        u32::try_from(oid).unwrap(),
    ));
    let comments = db.comments();
    assert_eq!(
        comments.get(&address).map(String::as_str),
        Some("temporary statistics")
    );
    assert!(comments.is_temporary(&address));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn statistics_keys_keep_attribute_numbers_and_routine_identities(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        db.sql("SELECT s.oid,s.stxname::text AS name,s.stxowner,s.stxkeys::text,s.stxkind::text,
                s.stxstattarget,pg_get_statisticsobjdef(s.oid) AS definition,pg_get_statisticsobjdef_columns(s.oid),
                pg_get_statisticsobjdef_expressions(s.oid),obj_description(s.oid,'pg_statistic_ext') AS description,
                pg_statistics_obj_is_visible(s.oid) AS visible
                FROM pg_statistic_ext s WHERE s.stxnamespace <> pg_my_temp_schema() ORDER BY s.stxname",&[]).unwrap().rows
    };
    let (before, after) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE ROLE stats_reader;
                CREATE TABLE records(id integer, a integer, b integer, description text);
                CREATE STATISTICS kept ON id, b FROM records;
                CREATE STATISTICS changing ON a,lower(description),(a+b) FROM records;
                COMMENT ON STATISTICS changing IS 'before';
                CREATE STATISTICS removed ON id,a FROM records;",
                &[],
            )
            .unwrap();
            if matches!(provider, Provider::Memory) {
                return db;
            }
            let expected = observe(&db);
            drop(db);
            let reopened = provider.open(path);
            assert_eq!(observe(&reopened), expected);
            reopened
        },
        |db| {
            let original = observe(db);
            db.sql(
                "BEGIN; ALTER STATISTICS changing SET STATISTICS 0; DROP STATISTICS kept; ROLLBACK",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), original);
            db.sql(
                "ALTER TABLE records RENAME COLUMN a TO amount;
                ALTER STATISTICS changing RENAME TO renamed;
                ALTER STATISTICS renamed SET STATISTICS 20;
                COMMENT ON STATISTICS renamed IS 'after';
                ALTER STATISTICS renamed OWNER TO stats_reader;
                DROP STATISTICS removed;
                CREATE STATISTICS added (dependencies) ON b, amount FROM records;
                CREATE TEMP TABLE scratch(i integer);
                CREATE STATISTICS pg_temp.session_keys ON b, amount FROM records;
                COMMENT ON STATISTICS pg_temp.session_keys IS 'temporary statistics'",
                &[],
            )
            .unwrap();
            assert_session_comment(db);
        },
        observe,
    );
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[1], after[1]);
    assert_eq!(after[0]["name"], Value::Str("added".into()));
    assert_eq!(after[2]["name"], Value::Str("renamed".into()));
    assert_eq!(before[0]["oid"], after[2]["oid"]);
    assert_ne!(before[0]["stxowner"], after[2]["stxowner"]);
    assert_eq!(after[2]["description"], Value::Str("after".into()));
    assert_eq!(after[2]["stxstattarget"], Value::Int(20));
    assert_eq!(after[2]["definition"],Value::Str("CREATE STATISTICS public.renamed ON amount, lower(description), (amount + b) FROM records".into()));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn statistics_follow_materialized_and_foreign_attributes(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        db.sql("SELECT s.oid, s.stxrelid, pg_get_statisticsobjdef(s.oid) AS definition,
                a.attname::text AS label, a.attnum, has_column_privilege('observer', s.stxrelid, a.attnum, 'SELECT') AS readable
                FROM pg_statistic_ext s JOIN pg_attribute a ON a.attrelid=s.stxrelid
                WHERE a.attnum>0 ORDER BY s.stxname,a.attnum",&[]).unwrap().rows
    };
    let rename = "ALTER FOREIGN TABLE remote_rows RENAME COLUMN b TO beta;
                ALTER MATERIALIZED VIEW snapshot_rows RENAME COLUMN b TO beta";
    let (initial, changed) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE ROLE observer;
                CREATE FOREIGN DATA WRAPPER sample_fdw;
                CREATE SERVER sample_server FOREIGN DATA WRAPPER sample_fdw;
                CREATE FOREIGN TABLE remote_rows(a int,b int) SERVER sample_server;
                CREATE TABLE local_rows(a int,b int);
                INSERT INTO local_rows VALUES (2,3);
                CREATE MATERIALIZED VIEW snapshot_rows AS SELECT * FROM local_rows;
                GRANT SELECT(b) ON remote_rows, snapshot_rows TO observer;
                CREATE STATISTICS foreign_stats ON a,(b+1) FROM remote_rows;
                CREATE STATISTICS materialized_stats ON a,(b+1) FROM snapshot_rows",
                &[],
            )
            .unwrap();
            db
        },
        |db| {
            let before = observe(db);
            db.sql("BEGIN", &[]).unwrap();
            db.sql(rename, &[]).unwrap();
            let expected = observe(db);
            db.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(observe(db), before);
            db.sql(rename, &[]).unwrap();
            assert_eq!(observe(db), expected);
        },
        observe,
    );
    assert_eq!(initial.len(), 4);
    assert_eq!(changed.len(), initial.len());
    for (before, after) in initial.iter().zip(&changed) {
        for field in ["oid", "stxrelid", "attnum", "readable"] {
            assert_eq!(before[field], after[field]);
        }
        let renamed = before["label"] == Value::Str("b".into());
        assert_eq!(
            after["label"],
            Value::Str(if renamed { "beta" } else { "a" }.into())
        );
        assert_eq!(after["readable"], Value::Bool(renamed));
        let Value::Str(ddl) = &after["definition"] else {
            panic!("missing object definition")
        };
        assert!(ddl.contains("(beta + 1)"), "{ddl}");
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn retained_samples_survive_reopen_and_incremental_restore(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        let data=db.sql(
            "SELECT stxname::text AS name, stxdinherit, stxdndistinct, stxddependencies, stxdmcv, stxdexpr
             FROM pg_statistic_ext JOIN pg_statistic_ext_data ON oid=stxoid
             WHERE stxnamespace <> pg_my_temp_schema() ORDER BY 1,2",&[]).unwrap().rows;
        let projected=db.sql(
            "SELECT statistics_name,attnames,exprs,kinds,n_distinct::text,dependencies::text,
                    most_common_vals,most_common_val_nulls,most_common_freqs,most_common_base_freqs
             FROM pg_stats_ext WHERE schemaname='public' AND statistics_schemaname='public' ORDER BY 1",&[]).unwrap().rows;
        let expressions=db.sql(
            "SELECT statistics_name,expr,avg_width,n_distinct,most_common_vals,most_common_freqs,correlation
             FROM pg_stats_ext_exprs WHERE schemaname='public' AND statistics_schemaname='public' ORDER BY 1,2",&[]).unwrap().rows;
        (data, projected, expressions)
    };
    let (before, after) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE TABLE facts(a integer,b integer,tag text);
             CREATE STATISTICS frozen ON a,b FROM facts;
             CREATE STATISTICS changing ON a,lower(tag),(a+b) FROM facts;
             CREATE STATISTICS removed ON (a+b) FROM facts;
             CREATE TEMP TABLE temp_marker(i integer);
             CREATE STATISTICS pg_temp.private_sample ON tag,b FROM facts;
             INSERT INTO facts VALUES(1,2,'A'),(1,2,'a'),(2,3,'B'),(NULL,3,NULL);
             ANALYZE facts;
             ALTER STATISTICS frozen SET STATISTICS 0",
                &[],
            )
            .unwrap();
            let private_rows = |db: &Engine| {
                db.sql("SELECT s.oid FROM pg_statistic_ext s JOIN pg_statistic_ext_data d ON s.oid=d.stxoid WHERE s.stxname='private_sample'", &[]).unwrap().rows.len()
            };
            assert_eq!(private_rows(&db), 1);
            if matches!(provider, Provider::Memory) {
                return db;
            }
            let collected = observe(&db);
            drop(db);
            let db = provider.open(path);
            assert_eq!(private_rows(&db), 0);
            assert_eq!(observe(&db), collected);
            db
        },
        |db| {
            let original = observe(db);
            db.sql("BEGIN; DELETE FROM facts WHERE b=2; ANALYZE facts", &[])
                .unwrap();
            assert_ne!(observe(db), original);
            db.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(observe(db), original);
            db.sql(
                "DROP STATISTICS removed;
             DELETE FROM facts WHERE a IS NULL;
             INSERT INTO facts VALUES(4,4,'c'),(5,6,'d');
             CREATE STATISTICS added ON (a*b) FROM facts;
             ANALYZE facts",
                &[],
            )
            .unwrap();
        },
        observe,
    );
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 3);
    assert_eq!(before.0[0]["name"], Value::Str("changing".into()));
    assert_eq!(after.0[0]["name"], Value::Str("added".into()));
    assert_eq!(before.0[2]["name"], Value::Str("removed".into()));
    assert_ne!(before.0[0]["stxdndistinct"], after.0[1]["stxdndistinct"]);
    assert_ne!(before.0[0]["stxdexpr"], after.0[1]["stxdexpr"]);
    assert_eq!(before.0[1]["name"], Value::Str("frozen".into()));
    assert_eq!(before.0[1], after.0[2]);
    assert_eq!(before.1.len(), 3);
    assert_eq!(after.2.len(), 3);
}
