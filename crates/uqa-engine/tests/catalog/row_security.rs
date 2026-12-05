//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::reads(include_str!("../../../../tests/parity/pg18/row_security_oracle.expected.json"))]
#[case::writes(include_str!("../../../../tests/parity/pg18/row_security_writes_oracle.expected.json"))]
fn row_security_matches_postgresql(#[case] reference: &str, #[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(&engine, reference);
}

// Two PostgreSQL 18.4 instances produced the same eight lock schedules, SHA-256 0fee8fb51307e2fe693d9aaa2effd2ebc1b2b7cb024d1f1ab9651545b12a1bde.
#[rstest::rstest]
#[case::locking_read("SELECT v FROM secured WHERE id=1 FOR UPDATE", 20, Some(20))]
#[case::update("UPDATE secured SET v=v+1 WHERE id=1 RETURNING v", 21, Some(21))]
#[case::delete("DELETE FROM secured WHERE id=1 RETURNING v", 20, None)]
#[case::merge("MERGE INTO secured t USING (VALUES (1)) s(id) ON t.id=s.id WHEN MATCHED THEN UPDATE SET v=t.v+1 RETURNING t.v", 21, Some(21))]
fn row_security_rechecks_visibility_of_the_committed_tuple_after_a_lock_wait(
    #[case] statement: &'static str,
    #[case] returned: i64,
    #[case] retained: Option<i64>,
    #[values(false, true)] visible: bool,
    #[values(1, 2, 3)] provider: usize,
) {
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let root = crate::open_test_provider(provider, &directory.path().join("source"));
    root.sql(
        "CREATE ROLE policy_waiter;
         CREATE TABLE secured(id integer PRIMARY KEY, visible boolean, v integer);
         GRANT SELECT, UPDATE, DELETE, INSERT ON secured TO policy_waiter;
         ALTER TABLE secured ENABLE ROW LEVEL SECURITY;
         CREATE POLICY visible ON secured FOR ALL TO policy_waiter USING (visible) WITH CHECK (visible);
         INSERT INTO secured VALUES (1,true,10)",
        &[],
    ).unwrap();
    let holder = root.new_session().unwrap();
    let waiter = root.new_session().unwrap();
    waiter.sql("SET ROLE policy_waiter", &[]).unwrap();
    holder
        .sql("BEGIN; SELECT id FROM secured WHERE id=1 FOR UPDATE", &[])
        .unwrap();
    let wait = crate::waits::LockWait::between(&root, &waiter, &holder);
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || send.send(waiter.sql(statement, &[])).unwrap());
    let blocked = wait.observed(&worker);
    holder
        .sql(
            "UPDATE secured SET visible=$1,v=20 WHERE id=1",
            &[uqa_sql::SQLParam::Scalar(Value::Bool(visible))],
        )
        .unwrap();
    holder.sql("COMMIT", &[]).unwrap();
    let result = receive
        .recv_timeout(crate::waits::COMPLETION)
        .unwrap()
        .unwrap();
    worker.join().unwrap();
    assert!(blocked, "{statement}");
    let returned_values: Vec<_> = result.rows.iter().map(|row| row["v"].clone()).collect();
    assert_eq!(
        returned_values,
        visible
            .then_some(Value::Int(returned))
            .into_iter()
            .collect::<Vec<_>>()
    );
    let stored = root
        .sql("SELECT visible,v FROM secured ORDER BY id", &[])
        .unwrap();
    let rows: Vec<_> = stored
        .rows
        .iter()
        .map(|row| (row["visible"].clone(), row["v"].clone()))
        .collect();
    let value = if visible { retained } else { Some(20) };
    assert_eq!(
        rows,
        value
            .map(|v| (Value::Bool(visible), Value::Int(v)))
            .into_iter()
            .collect::<Vec<_>>()
    );
}
