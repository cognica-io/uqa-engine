//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{copy_engine, copy_to_string, exec};
use std::io::{self, Read};

/// An open stream supplies two complete records. A reader that waits for EOF sees the I/O error.
struct OpenInput(&'static [u8]);

impl Read for OpenInput {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            return Err(io::Error::other("COPY is still waiting for input"));
        }
        self.0.read(output)
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::native_sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn copy_processes_complete_records_before_eof_and_retires_one_statement(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = copy_engine(provider, &directory.path().join("stream.db"));
    exec(&engine, "CREATE TABLE copied (n integer); CREATE TABLE fired (event text);
        CREATE FUNCTION report_insert() RETURNS trigger LANGUAGE plpgsql AS $$
          BEGIN INSERT INTO fired VALUES (TG_LEVEL); RETURN NULL; END $$;
        CREATE TRIGGER once_per_copy AFTER INSERT ON copied FOR EACH STATEMENT EXECUTE FUNCTION report_insert();
        CREATE RULE ordinary_insert AS ON INSERT TO copied DO ALSO INSERT INTO fired VALUES ('RULE')");

    let statement = "COPY copied FROM STDIN";
    let invalid = engine
        .copy_from(statement, OpenInput(b"7\ninvalid\n"))
        .unwrap_err();
    assert_eq!(invalid.sqlstate(), Some("22P02"), "{invalid}");
    let interrupted = engine
        .copy_from(statement, OpenInput(b"7\n8\n"))
        .unwrap_err();
    assert_eq!(interrupted.sqlstate(), Some("58030"), "{interrupted}");
    assert_eq!(copy_to_string(&engine, "COPY copied TO STDOUT"), "");
    assert_eq!(copy_to_string(&engine, "COPY fired TO STDOUT"), "");

    assert_eq!(
        engine.copy_from(statement, b"3\n4\n".as_slice()).unwrap(),
        2
    );
    assert_eq!(engine.copy_from(statement, b"".as_slice()).unwrap(), 0);
    assert_eq!(
        copy_to_string(&engine, "COPY (SELECT n FROM copied ORDER BY n) TO STDOUT"),
        "3\n4\n"
    );
    assert_eq!(
        copy_to_string(&engine, "COPY fired TO STDOUT"),
        "STATEMENT\nSTATEMENT\n"
    );
    exec(&engine, "INSERT INTO copied VALUES (5)");
    assert_eq!(
        copy_to_string(
            &engine,
            "COPY (SELECT event FROM fired ORDER BY event) TO STDOUT"
        ),
        "RULE\nSTATEMENT\nSTATEMENT\nSTATEMENT\n"
    );
}
