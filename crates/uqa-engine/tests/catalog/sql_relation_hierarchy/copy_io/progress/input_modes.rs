//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{copy_engine, exec, mpsc, report, Input, Value};

struct InputCase {
    setup: &'static str,
    statement: &'static str,
    data: &'static [u8],
    processed: i64,
    query: &'static str,
    values: &'static [i64],
}

#[rstest::rstest]
fn a_stored_default_and_view_keep_the_selected_nextval_overload(
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("overloads.db"));
    exec(&db, "CREATE SCHEMA copy_shadow;
        CREATE FUNCTION copy_shadow.nextval(text) RETURNS text LANGUAGE SQL IMMUTABLE AS $$ SELECT upper($1) $$;
        SET search_path TO copy_shadow, pg_catalog, public;
        CREATE SEQUENCE ticks;
        CREATE TABLE base(id bigint DEFAULT pg_catalog.nextval('ticks'::regclass), label text DEFAULT nextval('no such sequence'::text));
        CREATE VIEW labels AS SELECT nextval('not an object'::text) AS label;
        ALTER FUNCTION nextval(text) RENAME TO tag;
        INSERT INTO base DEFAULT VALUES");
    assert_eq!(
        db.copy_from("COPY base(id) FROM STDIN", &b"8\n"[..])
            .unwrap(),
        1
    );
    assert_eq!(
        super::copy_to_string(
            &db,
            "COPY (SELECT id,label FROM base ORDER BY id) TO STDOUT"
        ),
        "1\tNO SUCH SEQUENCE\n8\tNO SUCH SEQUENCE\n"
    );
    assert_eq!(
        super::copy_to_string(&db, "COPY (SELECT label FROM labels) TO STDOUT"),
        "NOT AN OBJECT\n"
    );
    let dependency = db.sql("SELECT EXISTS (SELECT FROM pg_depend AS d JOIN pg_rewrite AS r ON r.oid=d.objid WHERE r.ev_class='labels'::regclass AND d.refclassid='pg_proc'::regclass AND d.refobjid='tag(text)'::regprocedure) AS present", &[]).unwrap();
    assert_eq!(dependency.rows[0]["present"], Value::Bool(true));
}

#[rstest::rstest]
fn conversion_and_unique_checks_follow_the_actual_insert_order(
    #[values(0, 1, 2, 3)] provider: usize,
    #[values(false, true)] immediate: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("checks.db"));
    exec(&db, "CREATE TABLE checked(v integer UNIQUE)");
    if immediate {
        exec(&db, "CREATE FUNCTION forward_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
            CREATE TRIGGER forward_row BEFORE INSERT ON checked FOR EACH ROW EXECUTE FUNCTION forward_row()");
    }
    let error = db
        .copy_from("COPY checked FROM STDIN", &b"1\n1\ninvalid\n"[..])
        .unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(if immediate { "23505" } else { "22P02" })
    );
    assert_eq!(
        db.sql("SELECT count(*) AS n FROM checked", &[])
            .unwrap()
            .rows[0]["n"],
        Value::Int(0)
    );
}

#[rstest::rstest]
#[case::identity(InputCase {
    setup: "CREATE TABLE items(n int, g bigint GENERATED ALWAYS AS IDENTITY)",
    statement: "COPY items(n) FROM STDIN",
    data: b"1\n2\n3\n",
    processed: 0,
    query: "SELECT g AS value FROM items ORDER BY n",
    values: &[1, 2, 3],
})]
#[case::serial(InputCase {
    setup: "CREATE TABLE items(n int, g bigserial)",
    statement: "COPY items(n) FROM STDIN",
    data: b"1\n2\n3\n",
    processed: 0,
    query: "SELECT g AS value FROM items ORDER BY n",
    values: &[1, 2, 3],
})]
#[case::nextval(InputCase {
    setup: "CREATE SEQUENCE ticks;
        CREATE TABLE items(n int, g bigint DEFAULT (pg_catalog.nextval('ticks'::regclass)+5))",
    statement: "COPY items(n) FROM STDIN",
    data: b"1\n2\n3\n",
    processed: 0,
    query: "SELECT g AS value FROM items ORDER BY n",
    values: &[6, 7, 8],
})]
#[case::volatile(InputCase {
    setup: "CREATE TABLE items(n int, g bigint);
        CREATE FUNCTION copy_routines.nextval(text) RETURNS bigint VOLATILE LANGUAGE SQL AS $$ SELECT count(*) FROM items $$;
        ALTER TABLE items ALTER g SET DEFAULT copy_routines.nextval('ignored'::text)",
    statement: "COPY items(n) FROM STDIN",
    data: b"1\n2\n3\n",
    processed: 3,
    query: "SELECT g AS value FROM items ORDER BY n",
    values: &[0, 1, 2],
})]
#[case::supplied(InputCase {
    setup: "CREATE TABLE items(n int, g bigint DEFAULT random()::bigint)",
    statement: "COPY items FROM STDIN",
    data: b"1\t20\n2\t30\n",
    processed: 0,
    query: "SELECT g AS value FROM items ORDER BY n",
    values: &[20, 30],
})]
#[case::disabled(InputCase {
    setup: "CREATE TABLE items(n int);
        CREATE FUNCTION copy_routines.suppress() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$;
        CREATE TRIGGER suppress BEFORE INSERT ON items FOR EACH ROW EXECUTE FUNCTION copy_routines.suppress();
        ALTER TABLE items DISABLE TRIGGER suppress",
    statement: "COPY items FROM STDIN",
    data: b"1\n2\n3\n",
    processed: 3,
    query: "SELECT n AS value FROM items ORDER BY n",
    values: &[1, 2, 3],
})]
#[case::partition(InputCase {
    setup: "CREATE TABLE items(n int, seen bigint) PARTITION BY LIST(n);
        CREATE TABLE normal PARTITION OF items FOR VALUES IN (1);
        CREATE TABLE immediate PARTITION OF items FOR VALUES IN (2);
        CREATE FUNCTION copy_routines.count_existing() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.seen := (SELECT count(*) FROM items); RETURN NEW; END $$;
        CREATE TRIGGER count_existing BEFORE INSERT ON immediate FOR EACH ROW EXECUTE FUNCTION copy_routines.count_existing()",
    statement: "COPY items(n) FROM STDIN",
    data: b"1\n1\n2\n1\n",
    processed: 3,
    query: "SELECT seen AS value FROM items WHERE n=2",
    values: &[2],
})]
#[case::partition_after(InputCase {
    setup: "CREATE TABLE items(n int) PARTITION BY LIST(n);
        CREATE TABLE first_leaf PARTITION OF items FOR VALUES IN (1);
        CREATE TABLE second_leaf PARTITION OF items FOR VALUES IN (2);
        CREATE TABLE seen(id bigint GENERATED ALWAYS AS IDENTITY, n int);
        CREATE FUNCTION copy_routines.note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO seen(n) VALUES (NEW.n); RETURN NULL; END $$;
        CREATE TRIGGER note AFTER INSERT ON items FOR EACH ROW EXECUTE FUNCTION copy_routines.note()",
    statement: "COPY items FROM STDIN",
    data: b"2\n1\n2\n1\n",
    processed: 0,
    query: "SELECT n AS value FROM seen ORDER BY id",
    values: &[2, 2, 1, 1],
})]
#[case::transition(InputCase {
    setup: "CREATE TABLE items(n int) PARTITION BY LIST(n);
        CREATE TABLE sole PARTITION OF items FOR VALUES IN (1);
        CREATE FUNCTION copy_routines.complete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$;
        CREATE TRIGGER complete AFTER INSERT ON items REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION copy_routines.complete()",
    statement: "COPY items FROM STDIN",
    data: b"1\n1\n",
    processed: 2,
    query: "SELECT n AS value FROM items",
    values: &[1, 1],
})]
fn default_trigger_and_partition_insertion_order(
    #[case] case: InputCase,
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("input.db"));
    exec(&db, "CREATE SCHEMA copy_routines");
    exec(&db, case.setup);
    let affected = if provider == 0 {
        db.copy_from(case.statement, case.data).unwrap()
    } else {
        let writer = db.new_session().unwrap();
        let pid = writer.backend_process_id();
        let (reading, ready) = mpsc::channel();
        let (feed, chunks) = mpsc::channel();
        let worker =
            std::thread::spawn(move || writer.copy_from(case.statement, Input { reading, chunks }));
        ready.recv_timeout(crate::waits::COMPLETION).unwrap();
        feed.send(case.data.to_vec()).unwrap();
        ready.recv_timeout(crate::waits::COMPLETION).unwrap();
        let active = report(&db, pid);
        feed.send(Vec::new()).unwrap();
        let affected = worker.join().unwrap().unwrap();
        assert_eq!(active["tuples_processed"], Value::Int(case.processed));
        affected
    };
    assert_eq!(
        affected,
        u64::try_from(case.data.iter().filter(|&&byte| byte == b'\n').count()).unwrap()
    );
    let values: Vec<_> = db
        .sql(case.query, &[])
        .unwrap()
        .rows
        .into_iter()
        .map(|row| row["value"].clone())
        .collect();
    assert_eq!(
        values,
        case.values
            .iter()
            .copied()
            .map(Value::Int)
            .collect::<Vec<_>>()
    );
}
