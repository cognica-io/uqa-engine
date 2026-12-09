//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::Value;
use uqa_engine::Engine;
use uqa_sql::{ResultRow, SQLError, SQLParam};

const OBSERVATION: &str =
    "SELECT datname=current_database() AS current_database, relid=$2::regclass AS target,
            phase,sample_blks_total,sample_blks_scanned,ext_stats_total,ext_stats_computed,
            child_tables_total,child_tables_done,current_child_table_relid,delay_time
     FROM pg_catalog.pg_stat_progress_analyze WHERE pid=$1::integer";

fn observations(db: &Engine, pid: i32, table: &str) -> Result<Vec<ResultRow>, SQLError> {
    let params = [
        SQLParam::Scalar(Value::Int(i64::from(pid))),
        SQLParam::Scalar(Value::Str(table.into())),
    ];
    db.sql(OBSERVATION, &params).map(|result| result.rows)
}

#[derive(Clone, Copy, Debug)]
enum Hierarchy {
    Partitioned,
    Nested,
    Inherited,
}

impl Hierarchy {
    fn create(self, db: &Engine) {
        let ddl = match self {
            Self::Partitioned => {
                "CREATE TABLE parent(id integer) PARTITION BY RANGE(id);
                CREATE TABLE child PARTITION OF parent FOR VALUES FROM (0) TO (10);
                INSERT INTO parent VALUES (1),(2)"
            }
            Self::Nested => {
                "CREATE TABLE parent(id integer) PARTITION BY RANGE(id);
                 CREATE TABLE branch PARTITION OF parent FOR VALUES FROM (0) TO (10)
                   PARTITION BY RANGE(id);
                 CREATE TABLE child PARTITION OF branch FOR VALUES FROM (0) TO (5);
                 CREATE TABLE sibling PARTITION OF branch FOR VALUES FROM (5) TO (10);
                 INSERT INTO parent VALUES (1),(6)"
            }
            Self::Inherited => {
                "CREATE TABLE parent(id integer);
                CREATE TABLE child() INHERITS(parent);
                INSERT INTO parent VALUES (1); INSERT INTO child VALUES (2)"
            }
        };
        db.sql(ddl, &[]).unwrap();
    }
}

#[derive(Clone, Copy, Debug)]
enum Wait {
    Parent,
    Child,
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn analyze_reports_progress_at_the_relation_wait(
    #[case] provider: usize,
    #[values(Hierarchy::Partitioned, Hierarchy::Nested, Hierarchy::Inherited)] hierarchy: Hierarchy,
    #[values(Wait::Parent, Wait::Child)] wait: Wait,
    #[values(false, true)] cancel: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("analyze"));
    hierarchy.create(&db);
    // Collect the fixture's statistics before taking the blocker. A due automatic ANALYZE
    // could otherwise take the parent lock first and become the foreground worker's blocker.
    db.sql("ANALYZE parent", &[]).unwrap();
    let blocker = db.new_session().unwrap();
    let worker = db.new_session().unwrap();
    let limited = db.new_session().unwrap();
    limited.sql("SET ROLE pg_read_all_data", &[]).unwrap();
    let locked = match wait {
        Wait::Parent => "parent",
        Wait::Child => "child",
    };
    blocker
        .sql(
            &format!("BEGIN; LOCK TABLE ONLY {locked} IN ACCESS EXCLUSIVE MODE"),
            &[],
        )
        .unwrap();
    let pid = worker.backend_process_id();
    let token = worker.cancellation_token();
    limited
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    assert!(observations(&limited, pid, "parent").unwrap().is_empty());
    let handle = std::thread::spawn(move || worker.sql("ANALYZE ONLY parent(id)", &[]));
    let blocked = crate::waits::blocked_by(&db, pid, blocker.backend_process_id(), || {
        handle.is_finished()
    });
    let owner = observations(&db, pid, "parent");
    let cached_idle = observations(&limited, pid, "parent");
    limited.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    let reader = observations(&limited, pid, "parent");
    if cancel {
        token.cancel();
    } else {
        blocker.sql("ROLLBACK", &[]).unwrap();
    }
    let completed = handle.join().unwrap();
    if cancel {
        blocker.sql("ROLLBACK", &[]).unwrap();
    }
    assert!(blocked, "ANALYZE did not wait for {locked}");
    if cancel {
        assert_eq!(completed.unwrap_err().sqlstate(), Some("57014"));
    } else {
        completed.unwrap();
    }
    assert!(observations(&db, pid, "parent").unwrap().is_empty());
    let owner = owner.unwrap();
    let reader = reader.unwrap();
    assert!(cached_idle.unwrap().is_empty());
    assert_eq!(observations(&limited, pid, "parent").unwrap(), reader);
    limited.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    assert!(observations(&limited, pid, "parent").unwrap().is_empty());
    limited.sql("COMMIT", &[]).unwrap();
    if matches!(wait, Wait::Parent) {
        assert!(owner.is_empty());
        assert!(reader.is_empty());
        return;
    }
    assert_eq!((owner.len(), reader.len()), (1, 1));
    let (owner, reader) = (&owner[0], &reader[0]);
    assert_eq!(owner["current_database"], Value::Bool(true));
    assert_eq!(reader["current_database"], Value::Bool(true));
    assert_eq!(owner["target"], Value::Bool(true));
    assert_eq!(
        owner["phase"],
        Value::Str("acquiring inherited sample rows".into())
    );
    let blocks = match hierarchy {
        Hierarchy::Partitioned | Hierarchy::Nested => 0,
        Hierarchy::Inherited => 1,
    };
    assert_eq!(owner["sample_blks_total"], Value::Int(blocks));
    assert_eq!(owner["sample_blks_scanned"], Value::Int(blocks));
    for field in [
        "ext_stats_total",
        "ext_stats_computed",
        "child_tables_total",
        "child_tables_done",
        "current_child_table_relid",
    ] {
        assert_eq!(owner[field], Value::Int(0), "{field}");
    }
    assert_eq!(owner["delay_time"], Value::Float(0.0));
    for field in owner
        .keys()
        .filter(|field| field.as_str() != "current_database")
    {
        assert_eq!(reader[field], Value::Null, "{field}");
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn analyze_view_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("analysis"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../../tests/parity/pg18/analyze_progress.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partial_index_statistics_use_the_local_sample(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("expression-statistics"));
    let run = |statement: &str| db.sql(statement, &[]).unwrap().rows;
    let count = |name: &str| {
        run(&format!(
            "SELECT count(*) AS n FROM pg_catalog.pg_statistic WHERE starelid='{name}'::regclass"
        ))[0]["n"]
            .clone()
    };
    let bounds = |name: &str| {
        run(&format!("SELECT histogram_bounds::text AS bounds FROM pg_catalog.pg_stats WHERE tablename='{name}'"))[0]["bounds"].clone()
    };
    let estimate = |name: &str| {
        run(&format!(
            "SELECT reltuples::bigint AS n FROM pg_catalog.pg_class WHERE oid='{name}'::regclass"
        ))[0]["n"]
            .clone()
    };
    run("BEGIN; CREATE TABLE measured(id integer, enabled boolean);
         INSERT INTO measured VALUES (1,true),(2,false),(3,true),(4,true),(5,NULL);
         CREATE FUNCTION measured_key(i integer) RETURNS integer LANGUAGE plpgsql IMMUTABLE STRICT AS $$
         DECLARE current_phase text;
         BEGIN
           PERFORM pg_catalog.pg_stat_clear_snapshot();
           SELECT phase INTO current_phase FROM pg_catalog.pg_stat_progress_analyze WHERE pid=pg_backend_pid();
           IF i < 0 AND current_phase = 'computing statistics' THEN
             RAISE EXCEPTION 'invalid index sample' USING ERRCODE='22012';
           END IF;
           RAISE NOTICE 'row % phase %',i,coalesce(current_phase,'idle');
           RETURN i*2;
         END $$;
         CREATE INDEX measured_idx ON measured (id, measured_key(id)) INCLUDE (enabled) WHERE enabled");
    let notices: Vec<_> = db
        .take_sql_notices()
        .into_iter()
        .map(|notice| notice.message)
        .collect();
    assert_eq!(
        notices,
        ["row 1 phase idle", "row 3 phase idle", "row 4 phase idle"]
    );
    assert_eq!(estimate("measured_idx"), Value::Int(3));
    assert_eq!(count("measured_idx"), Value::Int(0));
    run("ANALYZE measured(id)");
    assert_eq!(count("measured_idx"), Value::Int(0));
    assert_eq!(estimate("measured_idx"), Value::Int(3));
    assert!(db.take_sql_notices().is_empty());
    run("ANALYZE measured");
    let notices: Vec<_> = db
        .take_sql_notices()
        .into_iter()
        .map(|notice| notice.message)
        .collect();
    assert_eq!(
        notices,
        [
            "row 1 phase computing statistics",
            "row 3 phase computing statistics",
            "row 4 phase computing statistics"
        ]
    );
    let record = run("SELECT staattnum AS n, stainherit AS inherited, stawidth AS width, stadistinct::integer AS distinctness
                      FROM pg_catalog.pg_statistic WHERE starelid='measured_idx'::regclass");
    assert_eq!(record.len(), 1);
    assert_eq!(record[0]["n"], Value::Int(2));
    assert_eq!(record[0]["inherited"], Value::Bool(false));
    assert_eq!(record[0]["width"], Value::Int(4));
    assert_eq!(record[0]["distinctness"], Value::Int(-1));
    assert_eq!(estimate("measured_idx"), Value::Int(3));
    assert_eq!(bounds("measured_idx"), Value::Str("{2,6,8}".into()));
    run("ALTER TABLE measured_idx RENAME COLUMN measured_key TO distance");
    let stat_name = run("SELECT attname FROM pg_catalog.pg_stats WHERE tablename='measured_idx'");
    assert_eq!(stat_name[0]["attname"], Value::Str("distance".into()));
    assert_eq!(bounds("measured_idx"), Value::Str("{2,6,8}".into()));
    run("ALTER INDEX measured_idx RENAME TO renamed_idx; UPDATE measured SET id=6 WHERE id=4; ANALYZE measured(id)");
    assert_eq!(bounds("renamed_idx"), Value::Str("{2,6,8}".into()));
    run("ANALYZE measured");
    assert_eq!(bounds("renamed_idx"), Value::Str("{2,6,12}".into()));
    run("SAVEPOINT failed_sample; UPDATE measured SET id=-1 WHERE id=1");
    let error = db.sql("ANALYZE measured", &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("22012"), "{error}");
    run("ROLLBACK TO failed_sample");
    assert_eq!(bounds("renamed_idx"), Value::Str("{2,6,12}".into()));
    run("DELETE FROM measured; ANALYZE measured");
    assert_eq!(estimate("renamed_idx"), Value::Int(0));
    assert_eq!(bounds("renamed_idx"), Value::Str("{2,6,12}".into()));
    run("SAVEPOINT retained; DROP INDEX renamed_idx; CREATE INDEX renamed_idx ON measured ((id+1)) WHERE enabled");
    assert_eq!(count("renamed_idx"), Value::Int(0));
    run("ROLLBACK TO retained");
    assert_eq!(bounds("renamed_idx"), Value::Str("{2,6,12}".into()));
    run("ROLLBACK");
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn index_statistics_follow_index_select_privilege(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("index-visibility"));
    let run = |sql: &str| db.sql(sql, &[]).unwrap().rows;
    run("BEGIN; CREATE ROLE analyzed_idx_owner; CREATE ROLE analyzed_idx_reader;
         CREATE TABLE certify_idx(n integer); ALTER TABLE certify_idx OWNER TO analyzed_idx_owner;
         INSERT INTO certify_idx VALUES (1),(3),(9); CREATE INDEX certify_expr_ix ON certify_idx(n, (n*2));
         GRANT SELECT ON certify_idx TO analyzed_idx_reader; ANALYZE certify_idx");
    let visible = || {
        run("SELECT count(*) AS n FROM pg_catalog.pg_stats WHERE tablename='certify_expr_ix'")[0]
            ["n"]
            .clone()
    };
    run("SET LOCAL ROLE analyzed_idx_owner");
    assert_eq!(visible(), Value::Int(1));
    run("SET LOCAL ROLE analyzed_idx_reader");
    assert_eq!(visible(), Value::Int(0));
    run("SAVEPOINT denied_rename");
    let error = db
        .sql(
            "ALTER TABLE public.certify_expr_ix RENAME COLUMN expr TO amount",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42501"), "{error}");
    run("ROLLBACK TO denied_rename");
    run("RESET ROLE; GRANT pg_read_all_data TO analyzed_idx_reader; SET LOCAL ROLE analyzed_idx_reader");
    assert_eq!(visible(), Value::Int(1));
    run(
        "RESET ROLE; CREATE SCHEMA shadow; CREATE TABLE shadow.certify_expr_ix(expr integer);
         SET LOCAL search_path TO shadow, public;
         ALTER TABLE certify_expr_ix RENAME COLUMN expr TO local_value;
         ALTER TABLE public.certify_expr_ix RENAME COLUMN expr TO indexed_value",
    );
    assert_eq!(
        run("SELECT attname FROM pg_stats WHERE schemaname='public' AND tablename='certify_expr_ix'")[0]["attname"],
        Value::Str("indexed_value".into())
    );
    assert_eq!(
        run("SELECT attname FROM pg_attribute WHERE attrelid='certify_expr_ix'::regclass AND attnum=1")[0]["attname"],
        Value::Str("local_value".into())
    );
    run("ROLLBACK");
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partial_index_statistics_count_plain_and_expression_keys(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("index-estimates"));
    let run = |sql: &str| db.sql(sql, &[]).unwrap().rows;
    run("BEGIN; CREATE TABLE measured(n integer, enabled boolean);
         INSERT INTO measured VALUES (1,true),(2,false),(3,true),(4,true);
         CREATE INDEX expr_sample ON measured ((n*2)) WHERE enabled;
         CREATE INDEX column_sample ON measured(n) WHERE enabled;
         CREATE INDEX all_rows ON measured(n)");
    let estimates = || {
        run("SELECT reltuples::bigint AS n FROM pg_class WHERE oid IN
        ('expr_sample'::regclass,'column_sample'::regclass,'all_rows'::regclass) ORDER BY relname")
        .into_iter()
        .map(|row| row["n"].clone())
        .collect::<Vec<_>>()
    };
    assert_eq!(estimates(), [4, 3, 3].map(Value::Int));
    run("UPDATE measured SET enabled=false WHERE n=3; ANALYZE measured(n)");
    assert_eq!(estimates(), [4, 2, 2].map(Value::Int));
    assert_eq!(
        run("SELECT count(*) AS count FROM pg_statistic WHERE starelid='expr_sample'::regclass")[0]
            ["count"],
        Value::Int(0)
    );
    run("ROLLBACK");
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partition_index_attribute_names_change_atomically(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(
        provider,
        &directory.path().join("partition-index-attributes"),
    );
    let run = |statement: &str| db.sql(statement, &[]).unwrap().rows;
    run(
        "CREATE TABLE ind_name_parent (id integer,p integer) PARTITION BY RANGE(id);
         CREATE TABLE ind_name_a PARTITION OF ind_name_parent FOR VALUES FROM (0) TO (10);
         CREATE TABLE ind_name_b PARTITION OF ind_name_parent FOR VALUES FROM (10) TO (20);
         CREATE INDEX ind_root ON ind_name_parent (id, abs(p)) INCLUDE (p);
         ALTER TABLE ind_root RENAME COLUMN abs TO amount",
    );
    let expressions = || {
        run("SELECT a.attname FROM pg_class c JOIN pg_attribute a ON c.oid=a.attrelid
             WHERE c.relname IN ('ind_root','ind_name_a_id_abs_p_idx','ind_name_b_id_abs_p_idx') AND a.attnum=2 ORDER BY c.relname")
            .into_iter().map(|row| row["attname"].clone()).collect::<Vec<_>>()
    };
    let names = |values: [&str; 3]| values.map(|name| Value::Str(name.into()));
    assert_eq!(expressions(), names(["amount", "amount", "amount"]));
    for (statement, code) in [
        (
            "ALTER TABLE ONLY ind_root RENAME COLUMN id TO renamed",
            "42P16",
        ),
        ("ALTER TABLE ind_root RENAME COLUMN amount TO p", "42701"),
        (
            "ALTER TABLE ind_root RENAME COLUMN absent TO renamed",
            "42703",
        ),
    ] {
        let error = db.sql(statement, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some(code), "{error}");
    }
    run("BEGIN; ALTER TABLE ind_name_a_id_abs_p_idx RENAME COLUMN amount TO localname");
    assert_eq!(expressions(), names(["localname", "amount", "amount"]));
    run("ROLLBACK");
    assert_eq!(expressions(), names(["amount", "amount", "amount"]));
    run("ALTER TABLE ind_name_b_id_abs_p_idx RENAME COLUMN amount TO localname");
    let error = db
        .sql("ALTER TABLE ind_root RENAME COLUMN amount TO nextname", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42703"), "{error}");
    assert_eq!(expressions(), names(["amount", "localname", "amount"]));
}
