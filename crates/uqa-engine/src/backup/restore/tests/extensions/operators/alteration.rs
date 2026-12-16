//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Changing support links and ownership never rebinds an existing view.

use super::*;

const EQ: &str =
    "CREATE OPERATOR arithmetic.=? (leftarg=integer,rightarg=integer,function=pg_catalog.int4eq)";
const NE: &str =
    "CREATE OPERATOR arithmetic.<>? (leftarg=integer,rightarg=integer,function=pg_catalog.int4ne)";
const SUPPORT:&str = "ALTER OPERATOR arithmetic.=? (int,int) SET (restrict=eqsel, join=eqjoinsel, hashes, merges, negator=OPERATOR(arithmetic.<>?), commutator=OPERATOR(arithmetic.=?))";
const TRANSFER: &str = "ALTER OPERATOR destination.+#(int,int) OWNER TO arithmetic_owner";
const MOVE: &str = "ALTER OPERATOR arithmetic.+#(int,int) SET SCHEMA destination";

fn sample(db: &Engine) {
    declarations(db);
    execute(db, "CREATE SCHEMA destination");
    execute(db, "CREATE ROLE arithmetic_owner");
    execute(
        db,
        "GRANT USAGE, CREATE ON SCHEMA destination TO arithmetic_owner",
    );
    execute(db, CREATE);
    execute(db, EQ);
    execute(db, NE);
    view(db);
}

fn transfer(db: &Engine) {
    execute(db, MOVE);
    execute(db, TRANSFER);
    execute(db, SUPPORT);
}

fn state(db: &Engine) -> (Vec<ResultRow>, Vec<ResultRow>) {
    value(db, "SELECT max(k) AS v FROM arithmetic.numbers", 90);
    (
        execute(db,"SELECT oid,oprname,oprnamespace,oprowner,oprcode,oprcom,oprnegate,oprrest,oprjoin,oprcanmerge,oprcanhash FROM pg_operator WHERE oprnamespace IN ('arithmetic'::regnamespace,'destination'::regnamespace) ORDER BY oid"),
        execute(db,"SELECT pg_get_viewdef('arithmetic.numbers'::regclass) AS definition")
    )
}

#[test]
fn link_replacement_and_reversible_estimator_settings_observe_catalog_rules() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    sample(&db);
    let before = state(&db);
    for (query, sqlstate) in [
        (
            "ALTER OPERATOR arithmetic.=? (int,int) SET (commutator=OPERATOR(arithmetic.?=))",
            "42883",
        ),
        (
            "ALTER OPERATOR arithmetic.=? (int,int) SET (negator=OPERATOR(arithmetic.=?))",
            "42P13",
        ),
        (
            "ALTER OPERATOR arithmetic.=? (int,int) SET (function=int4ne)",
            "42601",
        ),
        (
            "ALTER OPERATOR arithmetic.+# (int,int) SET (hashes)",
            "42P13",
        ),
        (
            "ALTER OPERATOR arithmetic.+# (int,int) SET (join=eqjoinsel)",
            "42P13",
        ),
        ("DROP OPERATOR arithmetic.!! (int,NONE)", "42601"),
    ] {
        fails(&db, query, sqlstate);
    }
    assert_eq!(state(&db), before);
    execute(&db, SUPPORT);
    let changed = state(&db);
    assert_ne!(changed, before);
    execute(&db, SUPPORT);
    fails(
        &db,
        "ALTER OPERATOR arithmetic.=? (int,int) SET (hashes=false)",
        "42P13",
    );
    fails(
        &db,
        "ALTER OPERATOR arithmetic.=? (int,int) SET (negator=OPERATOR(pg_catalog.<>))",
        "42P13",
    );
    assert_eq!(state(&db), changed);
    let flags=execute(&db,"SELECT oprcom=oid AND oprnegate<>0 AND oprrest='eqsel'::regproc AND oprjoin='eqjoinsel'::regproc AND oprcanmerge AND oprcanhash AS v FROM pg_operator WHERE oprnamespace='arithmetic'::regnamespace AND oprname='=?'");
    assert_eq!(flags[0]["v"], Value::Bool(true));
    execute(
        &db,
        "ALTER OPERATOR arithmetic.=? (int,int) SET (restrict=none,join=none)",
    );
    let flags=execute(&db,"SELECT oprrest=0 AND oprjoin=0 AND oprcanmerge AND oprcanhash AS v FROM pg_operator WHERE oprnamespace='arithmetic'::regnamespace AND oprname='=?'");
    assert_eq!(flags[0]["v"], Value::Bool(true));
    db.close().unwrap();
}

#[test]
fn reassign_and_drop_owned_use_the_current_operator_owner() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    sample(&db);
    transfer(&db);
    fails(&db, READ, "42883");
    let read = "SELECT 4 OPERATOR(destination.+#) 2 AS v";
    value(&db, read, 42);
    fails(&db, "DROP ROLE arithmetic_owner", "2BP01");
    execute(&db, "REASSIGN OWNED BY arithmetic_owner TO CURRENT_USER");
    execute(&db, "DROP OWNED BY arithmetic_owner");
    execute(&db, "DROP ROLE arithmetic_owner");
    value(&db, read, 42);
    execute(&db, "CREATE ROLE other_owner");
    execute(
        &db,
        "ALTER OPERATOR destination.+#(int,int) OWNER TO other_owner",
    );
    execute(&db, "DROP OWNED BY other_owner CASCADE");
    fails(&db, read, "42883");
    fails(&db, "SELECT * FROM arithmetic.numbers", "42P01");
    db.close().unwrap();
}

#[rstest::rstest]
fn relocation_transfer_and_selectivity_support_restore_together(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(false, true)] rollback: bool,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            sample(&db);
            (db, ())
        },
        |db| {
            execute(db, "BEGIN");
            transfer(db);
            execute(db, if rollback { "ROLLBACK" } else { "COMMIT" });
        },
        |db, _| state(db),
    );
    assert_eq!(before == after, rollback);
    if !rollback {
        assert_ne!(before.1, after.1);
        assert_eq!(before.0.len(), after.0.len());
        for (left, right) in before.0.iter().zip(&after.0) {
            assert_eq!(left["oid"], right["oid"]);
        }
    }
}
