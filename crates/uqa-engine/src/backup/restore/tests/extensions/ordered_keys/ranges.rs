//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A range and its multirange share one immutable choice of subtype class.
use super::*;

fn create(db: &Engine) {
    schema(db);
    for sql in [
        "SET search_path=public,custom",
        "CREATE TYPE countdown AS RANGE(SUBTYPE=int,SUBTYPE_OPCLASS=rev,MULTIRANGE_TYPE_NAME=countdowns)",
        "RESET search_path",
        "CREATE TABLE periods(n int, span countdown)",
        "INSERT INTO periods VALUES (1,'[8,4)'),(2,'[6,3)'),(3,'[4,0)')",
        "CREATE UNIQUE INDEX unique_span ON periods(span)",
        "CREATE VIEW period_edges AS SELECT n, span, lower(span) AS first, upper(span) AS last, span @> 4 AS covers, range_merge(multirange(span)) AS envelope FROM periods",
    ] {
        execute(db, sql);
    }
}

fn observe(db: &Engine) -> (Vec<ResultRow>, Vec<ResultRow>) {
    let identities = execute(
        db,
        "SELECT oc.opcname, r.rngtypid, r.rngmultitypid, t.typarray AS ra,
                m.typarray AS ma, r.rngsubopc
           FROM pg_range r JOIN pg_opclass oc ON r.rngsubopc=oc.oid
           JOIN pg_type t ON t.oid=r.rngtypid
           JOIN pg_type m ON m.oid=r.rngmultitypid
          WHERE t.typname='countdown'",
    );
    let rows = execute(
        db,
        "SELECT n,span::text AS bounds, first, last, covers, envelope::text AS contents FROM period_edges ORDER BY period_edges.span",
    );
    assert_eq!(
        execute(
            db,
            "SELECT countdowns(countdown(5,3),countdown(8,5))::text AS v"
        )[0]["v"],
        Value::Str("{[8,3)}".into())
    );
    // The fixture's distinct single-digit lower bounds sort in opposite
    // directions as text and under the descending subtype class.
    let printed = execute(
        db,
        "SELECT n,span::text AS printed FROM periods ORDER BY printed",
    );
    assert_eq!(printed.len(), rows.len());
    for (row, expected) in printed.iter().zip(rows.iter().rev()) {
        assert_eq!(row["n"], expected["n"]);
        assert_eq!(row["printed"], expected["bounds"]);
        assert_eq!(expected["bounds"], expected["contents"]);
        let (Value::Int(first), Value::Int(last)) = (&expected["first"], &expected["last"]) else {
            panic!("integer endpoints expected")
        };
        assert_eq!(expected["bounds"], Value::Str(format!("[{first},{last})")));
    }
    fails(db, "INSERT INTO periods VALUES(4,'[8,4)')", "23505");
    fails(db, "SELECT countdown(0,8)", "22000");
    (identities, rows)
}

#[rstest::rstest]
fn selected_subtype_class_survives_every_backup_cut(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let ((before, old), (after, new)) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open(path);
            create(&db);
            (db, ())
        },
        |db| {
            replace_class(db);
            execute(db, "UPDATE periods SET span='[7,4)' WHERE n=2");
            execute(db, "DELETE FROM periods WHERE n=3");
            execute(db, "INSERT INTO periods VALUES (5,'[9,7)')");
        },
        |db, _| observe(db),
    );
    assert_eq!(before.len(), 1);
    assert_eq!(after.len(), 1);
    for name in ["rngtypid", "rngmultitypid", "ra", "ma", "rngsubopc"] {
        assert_eq!(before[0][name], after[0][name]);
    }
    assert_eq!(before[0]["opcname"], Value::Str("rev".into()));
    assert_eq!(after[0]["opcname"], Value::Str("other_order".into()));
    for (rows, ids, contained) in [
        (old, [1, 2, 3], [false, true, true]),
        (new, [5, 1, 2], [false, false, false]),
    ] {
        assert_eq!(rows.len(), ids.len());
        for ((row, id), hit) in rows.iter().zip(ids).zip(contained) {
            assert_eq!(row["n"], Value::Int(id));
            assert_eq!(row["covers"], Value::Bool(hit));
        }
    }
}

#[test]
fn cascading_a_selected_class_removes_the_range_column_and_its_index() {
    let db = DatabaseStartup::default().in_memory().unwrap();
    create(&db);
    replace_class(&db);
    fails(
        &db,
        "DROP OPERATOR CLASS custom.other_order USING btree",
        "2BP01",
    );
    execute(
        &db,
        "DROP OPERATOR CLASS custom.other_order USING btree CASCADE",
    );
    let rows = execute(&db, "SELECT * FROM periods ORDER BY n");
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .all(|row| row.len() == 1 && row.contains_key("n")));
    assert!(execute(&db, "SELECT oid FROM pg_class WHERE relname='unique_span'").is_empty());
    assert!(execute(&db,"SELECT oid FROM pg_type WHERE typname IN ('countdown','countdowns','_countdown','_countdowns')").is_empty());
    db.close().unwrap();
}
