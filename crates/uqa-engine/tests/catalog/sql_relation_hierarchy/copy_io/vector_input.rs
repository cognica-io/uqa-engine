//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{copy_engine, copy_to_string, exec, Engine};

#[rstest::rstest]
#[case::memory(0)]
#[case::native_sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn vector_and_tensor_copy_preserves_typed_values_and_text(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = copy_engine(provider, &directory.path().join("vectors.db"));
    exec(
        &db,
        "CREATE TABLE source_data(id integer PRIMARY KEY, note text, v vector(3), t tensor(2));
        INSERT INTO source_data VALUES
           (1, '[1,2,3]', ARRAY[1.25,0.0,-2.0], ARRAY[ARRAY[1.0,2.0],ARRAY[0.0,0.5]]),
           (2, '[]', ARRAY[0.1,-3.125,1.0e-20], ARRAY[ARRAY[0.25,-0.5]]),
           (3, '', NULL, NULL);
        CREATE TABLE restored(id integer PRIMARY KEY, v vector(3), t tensor(2), note text)",
    );
    for format in ["csv", "text"] {
        let output = |table: &str| {
            copy_to_string(&db, &format!("COPY (SELECT t, note, v, id FROM {table} ORDER BY id) TO STDOUT WITH (FORMAT {format}, HEADER)"))
        };
        let exported = output("source_data");
        assert_eq!(
            db.copy_from(
                &format!("COPY restored(t, note, v, id) FROM STDIN WITH (FORMAT {format}, HEADER)"),
                exported.as_bytes(),
            )
            .unwrap(),
            3
        );
        assert_eq!(output("restored"), exported);
        assert_eq!(
            copy_to_string(
                &db,
                "COPY (SELECT note FROM restored ORDER BY id) TO STDOUT"
            ),
            "[1,2,3]\n[]\n\n"
        );
        exec(&db, "DELETE FROM restored");
    }
}

#[test]
fn invalid_vector_and_tensor_fields_roll_back_the_copy() {
    let engine = Engine::new();
    exec(
        &engine,
        "CREATE TABLE destination(v vector(2), t tensor(2))",
    );
    for row in [
        "[1]\t[[2,3]]",
        "[1,null]\t[[2,3]]",
        "[true,2]\t[[2,3]]",
        "[1e100,2]\t[[2,3]]",
        "[1,2]extra\t[[2,3]]",
        "[1,2]\t[[2,3],[4]]",
        "[1,2]\t[2,3]",
        "[1,2]\t[[\"2\",3]]",
    ] {
        let input = format!("[1,2]\t[[2,3]]\n{row}\n");
        assert!(engine
            .copy_from("COPY destination FROM STDIN", input.as_bytes())
            .is_err());
        assert_eq!(copy_to_string(&engine, "COPY destination TO STDOUT"), "");
    }
}
