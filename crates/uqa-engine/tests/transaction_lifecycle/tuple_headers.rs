//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::pg18_oracle;

#[rstest::rstest]
#[case::lock_and_write(include_str!("../../../../tests/parity/pg18/row_lock_writer_header.expected.json"))]
#[case::version_attributes(include_str!("../../../../tests/parity/pg18/tuple_version_system_attributes.expected.json"))]
#[case::surviving_commands(include_str!("../../../../tests/parity/pg18/surviving_version_commands.expected.json"))]
#[case::outgoing_commands(include_str!("../../../../tests/parity/pg18/ordered_outgoing_command_images.expected.json"))]
fn physical_headers_match_postgresql(
    #[case] transcript: &str,
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    pg18_oracle::verify(&engine, transcript);
}

#[test]
fn returned_sql_commands_preserve_redb_headers_after_process_loss() {
    use std::{path::Path, process::Command};
    use uqa_core::Value;

    const CHILD_DATABASE: &str = "UQA_TEST_REDB_TUPLE_COMMAND_DATABASE";
    const GROUPED: &str = "UQA_TEST_REDB_GROUPED_RETIREMENTS";
    let open_redb = |path: &Path| crate::open_test_provider(3, path);
    if let Some(path) = std::env::var_os(CHILD_DATABASE) {
        let engine = open_redb(Path::new(&path));
        engine.sql("BEGIN", &[]).unwrap();
        let grouped = std::env::var_os(GROUPED).is_some();
        let sql = if grouped {
            "UPDATE t SET n=60/(n-12)"
        } else {
            "UPDATE t SET n=n+1 RETURNING old.xmax AS writer, 1/(new.n-12) AS result"
        };
        let result = engine.sql(sql, &[]);
        match result {
            Ok(result) => {
                if !grouped {
                    assert!(matches!(result.rows[0]["writer"], Value::Int(xid) if xid > 0));
                }
                eprintln!("completed tuple command");
            }
            Err(error) => {
                assert_eq!(error.sqlstate(), Some("22012"));
                eprintln!("failed tuple command");
            }
        }
        // Leave the outer transaction open and skip all Rust and redb destructors.
        std::process::exit(0);
    }

    let test = concat!(
        module_path!(),
        "::returned_sql_commands_preserve_redb_headers_after_process_loss"
    );
    let (_, test) = test.split_once("::").unwrap();
    for (rows, retired, grouped, outcome) in [
        (&[10][..], 1, false, "completed tuple command"),
        (&[11][..], 1, false, "failed tuple command"),
        (&[10, 11][..], 2, true, "completed tuple command"),
        (&[10, 11, 12, 13][..], 2, true, "failed tuple command"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rows.redb");
        let engine = open_redb(&path);
        engine.sql("CREATE TABLE t(n integer)", &[]).unwrap();
        let values = rows
            .iter()
            .map(|n| format!("({n})"))
            .collect::<Vec<_>>()
            .join(",");
        engine
            .sql(&format!("INSERT INTO t VALUES {values}"), &[])
            .unwrap();
        drop(engine);

        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", test, "--nocapture"])
            .env(CHILD_DATABASE, &path)
            .env_remove(GROUPED);
        if grouped {
            child.env(GROUPED, "1");
        }
        let child = child.output().unwrap();
        let diagnostic = String::from_utf8_lossy(&child.stderr);
        assert!(
            child.status.success() && diagnostic.lines().any(|line| line == outcome),
            "{diagnostic}"
        );
        let reopened = open_redb(&path);
        let stored = reopened
            .sql("SELECT n,xmax FROM t ORDER BY n", &[])
            .unwrap()
            .rows;
        assert_eq!(stored.len(), rows.len());
        for (index, (row, &original)) in stored.iter().zip(rows).enumerate() {
            assert_eq!(row["n"], Value::Int(original));
            let marked = matches!(row["xmax"], Value::Int(xid) if xid > 0);
            assert_eq!(marked, index < retired, "{row:?}");
        }
    }
}
