//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{open_database, Client, Engine, Path, SQLParam, Value};
use std::{fs, io};
use uqa_storage::file_io::{test_support::during_next_database_transfer, FileOperation};

pub(super) fn read_in_peer(peer: &Engine, database: &Path) {
    let path = database.to_owned();
    let (report, receipt) = std::sync::mpsc::channel();
    let result = during_next_database_transfer(
        database,
        FileOperation::Read,
        move |physical, offset, length| {
            // Report a stalled observer outside the native VFS callback.
            let response = (|| -> io::Result<()> {
                let submitting = path.with_extension("submitting");
                fs::write(
                    &submitting,
                    serde_json::to_vec(&(physical, offset, length))?,
                )?;
                fs::rename(submitting, path.with_extension("submitted"))?;
                let resume = path.with_extension("resume");
                let deadline = std::time::Instant::now() + crate::waits::COMPLETION;
                loop {
                    match fs::remove_file(&resume) {
                        Ok(()) => return Ok(()),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "observer did not release the submitted read",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            })();
            let _ = report.send(response);
        },
        || {
            peer.sql(
                "SELECT sum(octet_length(payload)) AS n FROM request_input",
                &[],
            )
        },
    );
    assert!(matches!(result.unwrap().rows[0]["n"], Value::Int(bytes) if bytes > 0));
    receipt
        .try_recv()
        .expect("SQL scan issued a physical read for its database")
        .unwrap();
    fs::write(database.with_extension("completed"), []).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(1, false)]
#[case::sqlite_kv(2, false)]
#[case::encrypted_sqlite(1, true)]
fn active_io_reports_a_separate_process_and_retires_its_file_handle(
    #[case] provider: usize,
    #[case] encrypted: bool,
) {
    let storage = tempfile::tempdir().unwrap();
    let directory = storage.path().canonicalize().unwrap();
    let path = directory.join("active.db");
    let observer = open_database(provider, &path, encrypted);
    observer.sql("CREATE ROLE reporter LOGIN; CREATE TABLE request_input(id integer, payload text); GRANT SELECT ON request_input TO reporter; INSERT INTO request_input SELECT i, repeat(i::text, 2048) FROM generate_series(1,128) AS s(i)", &[]).unwrap();
    let other = open_database(provider, &directory.join("other.db"), encrypted);
    observer.sql("BEGIN", &[]).unwrap();
    let view = "SELECT * FROM pg_catalog.pg_aios WHERE pid=$1::integer";
    let function = "SELECT * FROM pg_catalog.pg_get_aios() WHERE pid=$1::integer";
    let mut first = None;
    for crash in [false, true] {
        let mut client = Client::start(provider, &path, encrypted);
        let ready = path.with_extension("ready");
        client.wait_for(&ready);
        let pid: i64 = fs::read_to_string(&ready).unwrap().parse().unwrap();
        fs::remove_file(ready).unwrap();
        let param = [SQLParam::Scalar(Value::Int(pid))];
        assert!(observer.sql(view, &param).unwrap().rows.is_empty());
        client.command("read");
        let submitted = path.with_extension("submitted");
        client.wait_for(&submitted);
        let (physical, offset, length): (std::path::PathBuf, i64, i64) =
            serde_json::from_slice(&fs::read(&submitted).unwrap()).unwrap();
        fs::remove_file(submitted).unwrap();
        let observed = observer.sql(view, &param).unwrap().rows;
        assert_eq!(observed, observer.sql(function, &param).unwrap().rows);
        let [row] = observed.as_slice() else {
            panic!("expected a single remote read: {observed:?}")
        };
        assert_eq!(row["pid"], Value::Int(pid));
        assert_eq!(row["state"], Value::Str("SUBMITTED".into()));
        assert_eq!(row["operation"], Value::Str("readv".into()));
        assert_eq!(row["off"], Value::Int(offset));
        assert_eq!(row["length"], Value::Int(length));
        assert_eq!(row["raw_result"], Value::Null);
        assert_eq!(
            row["target_desc"],
            Value::Str(format!("file \"{}\"", physical.display()))
        );
        assert!(other.sql(view, &param).unwrap().rows.is_empty());
        let (Value::Int(id), Value::Int(generation)) = (&row["io_id"], &row["io_generation"])
        else {
            panic!("{row:?}")
        };
        if let Some((previous_id, previous_generation)) = first {
            assert!(previous_id != *id || previous_generation != *generation);
        }
        first = Some((*id, *generation));
        if crash {
            client.0.kill().unwrap();
            assert!(!client.0.wait().unwrap().success());
        } else {
            fs::write(path.with_extension("resume"), []).unwrap();
            client.wait_for(&path.with_extension("completed"));
            assert!(observer.sql(view, &param).unwrap().rows.is_empty());
            client.command("exit");
            assert!(client.0.wait().unwrap().success());
        }
        assert!(observer.sql(view, &param).unwrap().rows.is_empty());
    }
    observer.sql("COMMIT", &[]).unwrap();
}
