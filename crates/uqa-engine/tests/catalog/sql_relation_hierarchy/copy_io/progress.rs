//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{copy_engine, copy_to_string, exec, Engine, Value};
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use uqa_sql::{ResultRow, SQLParam};

#[path = "progress/input_modes.rs"]
mod input_modes;

const VIEW: &str = "SELECT * FROM pg_catalog.pg_stat_progress_copy WHERE pid=$1::int";
const RAW: &str = "SELECT * FROM pg_catalog.pg_stat_get_progress_info('cOpY') WHERE pid=$1::int";

#[rstest::rstest]
#[case::memory(0)]
#[case::native_sqlite(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn catalog_signature_and_query_copy_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("progress.db"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../../../tests/parity/pg18/copy_progress.expected.json"),
    );
    let query = "COPY (SELECT command,type,relid::text,bytes_processed,tuples_processed FROM pg_catalog.pg_stat_progress_copy WHERE pid=pg_backend_pid()) TO STDOUT";
    assert_eq!(copy_to_string(&db, query), "COPY TO\tPIPE\t0\t0\t0\n");
    exec(&db, "SET track_activities = off");
    assert_eq!(copy_to_string(&db, query), "");
}

#[rstest::rstest]
#[case::memory(0)]
#[case::native_sqlite(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn before_trigger_observes_copy_progress_in_its_own_session(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("progress.db"));
    exec(&db, "CREATE TEMP TABLE current_copy(n integer, seen bigint);
        CREATE FUNCTION pg_temp.read_copy_progress() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            PERFORM pg_catalog.pg_stat_clear_snapshot();
            NEW.seen := (SELECT p.tuples_processed FROM pg_catalog.pg_stat_progress_copy AS p
                         WHERE p.pid=pg_catalog.pg_backend_pid()
                           AND p.relid='current_copy'::regclass AND p.command='COPY FROM' AND p.type='PIPE');
            IF NEW.n=0 THEN RETURN NULL; END IF;
            RETURN NEW;
        END
        $$;
        CREATE TRIGGER read_progress BEFORE INSERT ON current_copy FOR EACH ROW EXECUTE FUNCTION pg_temp.read_copy_progress();");
    assert_eq!(
        db.copy_from("COPY current_copy(n) FROM STDIN", &b"3\n0\n14\n"[..])
            .unwrap(),
        2
    );
    assert!(rows(&db, VIEW, db.backend_process_id()).is_empty());
    assert_eq!(
        copy_to_string(
            &db,
            "COPY (SELECT n,seen FROM current_copy ORDER BY n) TO STDOUT"
        ),
        "3\t0\n14\t1\n"
    );
}

fn rows(db: &Engine, sql: &str, pid: i32) -> Vec<ResultRow> {
    db.sql(sql, &[SQLParam::Scalar(Value::Int(i64::from(pid)))])
        .unwrap()
        .rows
}

fn report(db: &Engine, pid: i32) -> ResultRow {
    let mut result = rows(db, VIEW, pid);
    assert_eq!(result.len(), 1);
    result.remove(0)
}

#[rstest::rstest]
#[case::native_sqlite(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn ordinary_input_counts_flushed_batches(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("batches.db"));
    exec(&db, "CREATE TABLE copied(v text)");
    let peer = db.new_session().unwrap();
    let pid = peer.backend_process_id();
    let (reading, ready) = mpsc::channel();
    let (feed, chunks) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        peer.copy_from(
            "COPY copied FROM STDIN WITH (FORMAT CSV)",
            Input { reading, chunks },
        )
    });
    ready.recv_timeout(crate::waits::COMPLETION).unwrap();
    let mut bytes = 0;
    let mut send = |data: &[u8], completed: i64| {
        for chunk in data.chunks(4096) {
            feed.send(chunk.to_vec()).unwrap();
            ready.recv_timeout(crate::waits::COMPLETION).unwrap();
        }
        bytes += i64::try_from(data.len()).unwrap();
        let active = report(&db, pid);
        assert_eq!(active["bytes_processed"], Value::Int(bytes));
        assert_eq!(active["tuples_processed"], Value::Int(completed));
    };
    send(b"3\n0\n14\n", 0);
    send(&b"v\n".repeat(996), 0);
    send(b"v\n", 1000);
    // CSV quotes and embedded newlines occupy space in the input record. Its terminating newline does not.
    let quoted = format!("\"{}\nx\"\n", "a".repeat(65_530));
    send(quoted.as_bytes(), 1000);
    send(b"z\n", 1002);
    send(b"end\n", 1002);
    feed.send(Vec::new()).unwrap();
    assert_eq!(worker.join().unwrap().unwrap(), 1003);
    assert!(rows(&db, VIEW, pid).is_empty());
    assert_eq!(
        db.sql("SELECT count(*) AS n FROM copied", &[])
            .unwrap()
            .rows[0]["n"],
        Value::Int(1003)
    );
}

struct Input {
    reading: Sender<()>,
    chunks: Receiver<Vec<u8>>,
}

impl Read for Input {
    fn read(&mut self, mut output: &mut [u8]) -> io::Result<usize> {
        self.reading.send(()).map_err(io::Error::other)?;
        let bytes = self
            .chunks
            .recv_timeout(crate::waits::COMPLETION)
            .map_err(io::Error::other)?;
        output.write_all(&bytes)?;
        Ok(bytes.len())
    }
}

struct Output {
    bytes: Vec<u8>,
    observed_first_row: bool,
    at_record: Sender<usize>,
    resume: Receiver<io::Result<()>>,
}

impl Output {
    fn observe(&self) -> io::Result<()> {
        self.at_record
            .send(self.bytes.len())
            .map_err(io::Error::other)?;
        self.resume
            .recv_timeout(crate::waits::COMPLETION)
            .map_err(io::Error::other)?
    }
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !self.observed_first_row
            && self
                .bytes
                .strip_suffix(b"\n")
                .is_some_and(|records| records.contains(&b'\n'))
        {
            self.observe()?;
            self.observed_first_row = true;
        }
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.observe()
    }
}

#[rstest::rstest]
#[case::native_sqlite(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn output_counts_complete_records_until_success_or_failed_delivery(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("output.db"));
    exec(
        &db,
        "CREATE TABLE exported(n integer); INSERT INTO exported VALUES (31),(42)",
    );
    for (statement, named_table) in [
        ("COPY exported TO STDOUT WITH (FORMAT CSV, HEADER)", true),
        (
            "COPY (DELETE FROM exported RETURNING n) TO STDOUT WITH (FORMAT CSV, HEADER)",
            false,
        ),
    ] {
        let peer = db.new_session().unwrap();
        let pid = peer.backend_process_id();
        let relid = if named_table {
            db.sql("SELECT 'exported'::regclass::oid AS id", &[])
                .unwrap()
                .rows[0]["id"]
                .clone()
        } else {
            Value::Int(0)
        };
        let (at_record, reported) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut sink = Output {
                bytes: Vec::new(),
                observed_first_row: false,
                at_record,
                resume,
            };
            let result = peer.copy_to(statement, &mut sink);
            (result, sink.bytes)
        });
        for completed in [1, 2] {
            let bytes = reported.recv_timeout(crate::waits::COMPLETION).unwrap();
            let row = report(&db, pid);
            assert_eq!(row["command"], Value::Str("COPY TO".into()));
            assert_eq!(row["type"], Value::Str("PIPE".into()));
            assert_eq!(row["relid"], relid);
            assert_eq!(
                row["bytes_processed"],
                Value::Int(i64::try_from(bytes).unwrap())
            );
            assert_eq!(row["tuples_processed"], Value::Int(completed));
            let result = if completed == 2 && !named_table {
                Err(io::Error::other("destination disconnected"))
            } else {
                Ok(())
            };
            release.send(result).unwrap();
        }
        let (result, bytes) = worker.join().unwrap();
        assert!(
            bytes == b"n\n31\n42\n" || bytes == b"n\n42\n31\n",
            "{bytes:?}"
        );
        if named_table {
            assert_eq!(result.unwrap(), 2);
        } else {
            assert_eq!(result.unwrap_err().sqlstate(), Some("58030"));
        }
        assert!(rows(&db, VIEW, pid).is_empty());
    }
    assert_eq!(
        copy_to_string(&db, "COPY (SELECT n FROM exported ORDER BY n) TO STDOUT"),
        "31\n42\n"
    );
}

#[rstest::rstest]
#[case::native_sqlite(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn input_counters_follow_accepted_rows_privileges_and_the_statistics_snapshot(
    #[case] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let observer = copy_engine(provider, &directory.path().join("progress.db"));
    exec(
        &observer,
        "CREATE ROLE monitor; CREATE ROLE reader; GRANT pg_read_all_stats TO monitor;
        CREATE TABLE copied(n integer);
        CREATE FUNCTION positive() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.n<=0 THEN RETURN NULL; END IF; RETURN NEW; END $$;
        CREATE TRIGGER positive BEFORE INSERT ON copied FOR EACH ROW EXECUTE FUNCTION positive()",
    );
    let peer = observer.new_session().unwrap();
    let pid = peer.backend_process_id();
    let relid = observer
        .sql("SELECT 'copied'::regclass::oid AS id", &[])
        .unwrap()
        .rows[0]["id"]
        .clone();
    exec(&observer, "BEGIN");
    assert!(rows(&observer, VIEW, pid).is_empty());
    let (reading, ready) = mpsc::channel();
    let (feed, chunks) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        peer.copy_from("COPY copied FROM STDIN", Input { reading, chunks })
    });

    ready.recv_timeout(crate::waits::COMPLETION).unwrap();
    assert!(rows(&observer, RAW, pid).is_empty());
    exec(&observer, "SELECT pg_stat_clear_snapshot()");
    let initial = report(&observer, pid);
    assert_eq!(initial["relid"], relid);
    assert_eq!(initial["type"], Value::Str("PIPE".into()));
    assert_eq!(initial["command"], Value::Str("COPY FROM".into()));
    for name in [
        "bytes_processed",
        "bytes_total",
        "tuples_processed",
        "tuples_excluded",
        "tuples_skipped",
    ] {
        assert_eq!(initial[name], Value::Int(0), "{name}");
    }
    let data = b"3\n0\n14\n";
    feed.send(data.to_vec()).unwrap();
    ready.recv_timeout(crate::waits::COMPLETION).unwrap();
    assert_eq!(report(&observer, pid), initial);
    exec(&observer, "SELECT pg_stat_clear_snapshot()");
    let active = report(&observer, pid);
    assert_eq!(active["bytes_processed"], Value::Int(data.len() as i64));
    assert_eq!(active["tuples_processed"], Value::Int(2));
    let raw = &rows(&observer, RAW, pid)[0];
    assert_eq!(raw["relid"], relid);
    assert_eq!(raw["param1"], active["bytes_processed"]);
    assert_eq!(raw["param3"], active["tuples_processed"]);
    assert_eq!(raw["param5"], Value::Int(1));
    assert_eq!(raw["param6"], Value::Int(3));
    exec(&observer, "SET ROLE reader");
    let masked = report(&observer, pid);
    for name in ["pid", "datid", "datname"] {
        assert_eq!(masked[name], active[name]);
    }
    for (name, value) in &masked {
        if !["pid", "datid", "datname"].contains(&name.as_str()) {
            assert_eq!(value, &Value::Null, "{name}");
        }
    }
    for (name, value) in &rows(&observer, RAW, pid)[0] {
        if name != "pid" && name != "datid" {
            assert_eq!(value, &Value::Null, "{name}");
        }
    }
    exec(&observer, "RESET ROLE; SET ROLE monitor");
    assert_eq!(report(&observer, pid), active);
    feed.send(Vec::new()).unwrap();
    assert_eq!(worker.join().unwrap().unwrap(), 2);
    assert_eq!(report(&observer, pid), active);
    exec(&observer, "SELECT pg_stat_clear_snapshot()");
    assert!(rows(&observer, RAW, pid).is_empty());
    exec(&observer, "COMMIT; RESET ROLE");
    assert_eq!(
        copy_to_string(
            &observer,
            "COPY (SELECT n FROM copied ORDER BY n) TO STDOUT"
        ),
        "3\n14\n"
    );
}
