//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{next_command, open_database, Client, Engine, Path, SQLParam, Value};
use std::io::{self, Read};

const DATA: &[u8] = b"28\n";
const VIEW: &str = "SELECT command,bytes_processed,tuples_processed FROM pg_catalog.pg_stat_progress_copy WHERE pid=$1::int";

struct PeerInput<'a> {
    chunk: &'a [u8],
    database: &'a Path,
}

impl Read for PeerInput<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if !self.chunk.is_empty() {
            return self.chunk.read(output);
        }
        std::fs::write(self.database.with_extension("copy_waiting"), [])?;
        match next_command().as_deref() {
            Some("finish_copy") => Ok(0),
            _ => Err(io::Error::other("COPY input disconnected")),
        }
    }
}

pub(super) fn copy_in_peer(peer: &Engine, database: &Path) {
    let source = PeerInput {
        chunk: DATA,
        database,
    };
    let result = peer.copy_from("COPY incoming FROM STDIN", source);
    match result {
        Ok(rows) => assert_eq!(rows, 1),
        Err(error) => assert_eq!(error.sqlstate(), Some("58030")),
    }
    std::fs::write(database.with_extension("copy_completed"), []).unwrap();
}

#[rstest::rstest]
#[case::sqlite_native(1, false)]
#[case::sqlite_kv(2, false)]
#[case::encrypted_sqlite(1, true)]
fn copy_counters_follow_the_live_process_and_retire_on_exit(
    #[case] provider: usize,
    #[case] encrypted: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("progress.db");
    let observer = open_database(provider, &database, encrypted);
    observer.sql("CREATE ROLE reporter LOGIN; CREATE TABLE incoming (id int); GRANT INSERT ON incoming TO reporter", &[]).unwrap();
    let other = open_database(
        provider,
        &directory.path().join("independent.db"),
        encrypted,
    );
    for completion in ["fail_copy", "crash", "finish_copy"] {
        let mut client = Client::start(provider, &database, encrypted);
        let pid_file = database.with_extension("ready");
        client.wait_for(&pid_file);
        let pid = std::fs::read_to_string(&pid_file).unwrap().parse().unwrap();
        std::fs::remove_file(pid_file).unwrap();
        let params = [SQLParam::Scalar(Value::Int(pid))];
        client.command("copy");
        let waiting = database.with_extension("copy_waiting");
        client.wait_for(&waiting);
        std::fs::remove_file(waiting).unwrap();
        let result = observer.sql(VIEW, &params).unwrap();
        assert_eq!(result.rows.len(), 1);
        let row = &result.rows[0];
        assert_eq!(row["command"], Value::Str("COPY FROM".into()));
        assert_eq!(row["bytes_processed"], Value::Int(DATA.len() as i64));
        assert_eq!(row["tuples_processed"], Value::Int(1));
        assert!(other.sql(VIEW, &params).unwrap().rows.is_empty());
        if completion == "crash" {
            client.0.kill().unwrap();
            client.0.wait().unwrap();
        } else {
            client.command(completion);
            let completed = database.with_extension("copy_completed");
            client.wait_for(&completed);
            std::fs::remove_file(completed).unwrap();
            client.command("exit");
            assert!(client.0.wait().unwrap().success());
        }
        assert!(observer.sql(VIEW, &params).unwrap().rows.is_empty());
        let count = observer
            .sql("SELECT count(*) AS n FROM incoming", &[])
            .unwrap();
        assert_eq!(
            count.rows[0]["n"],
            Value::Int(i64::from(completion == "finish_copy"))
        );
    }
}
