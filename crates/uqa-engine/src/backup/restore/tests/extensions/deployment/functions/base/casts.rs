//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL casts are catalog objects in the same snapshot as their endpoint types and functions.

use super::{
    compare_live_and_restored, execute, fails, install, startup, Arc, AtomicUsize, Engine,
    Provider, ResultRow, Value, COMPLETE,
};

const FUNCTION: &str = "CREATE FUNCTION read_number(item) RETURNS integer LANGUAGE SQL IMMUTABLE STRICT AS $$ SELECT ($1::text)::integer + 2 $$";
const DECLARE: &str = "CREATE CAST (item AS integer) WITH FUNCTION read_number(item)";
const REMOVE: &str = "DROP CAST (item AS integer)";

#[derive(Debug, Clone, Copy)]
enum Cut {
    Add,
    Replace,
    Rename,
    Drop,
    Unchanged,
    Rollback,
}

fn observe(db: &Engine) -> (Vec<ResultRow>, Option<Value>) {
    let metadata=execute(db,"SELECT c.oid,c.castsource,c.casttarget,c.castcontext,c.castmethod,c.castfunc,c.castfunc::regprocedure::text AS procedure_name FROM pg_cast c WHERE c.castsource='item'::regtype ORDER BY c.oid");
    let query = "SELECT '40'::item::integer AS v";
    let value = if metadata.is_empty() {
        fails(db, query, "42846");
        None
    } else {
        Some(execute(db, query)[0]["v"].clone())
    };
    (metadata, value)
}

#[rstest::rstest]
fn cast_definitions_and_conversions_follow_the_restored_catalog(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(
        Cut::Add,
        Cut::Replace,
        Cut::Rename,
        Cut::Drop,
        Cut::Unchanged,
        Cut::Rollback
    )]
    cut: Cut,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let ((original, before), (current, after)) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, startup("1", b"test", &calls));
            install(&db);
            execute(&db, COMPLETE);
            execute(&db, FUNCTION);
            if !matches!(cut, Cut::Add) {
                execute(&db, DECLARE);
            }
            (db, ())
        },
        |db| match cut {
            Cut::Add => {
                execute(db, DECLARE);
            }
            Cut::Replace => {
                execute(db, REMOVE);
                execute(db, "CREATE CAST (item AS integer) WITH INOUT AS ASSIGNMENT");
            }
            Cut::Rename => {
                execute(db, "ALTER FUNCTION read_number(item) RENAME TO shifted");
            }
            Cut::Drop => {
                execute(db, "DROP FUNCTION read_number(item) CASCADE");
            }
            Cut::Unchanged => {
                execute(db, "CREATE TABLE unrelated(n int)");
            }
            Cut::Rollback => {
                execute(db, "BEGIN");
                execute(db, REMOVE);
                execute(db, "ROLLBACK");
            }
        },
        |db, _| observe(db),
    );
    assert_eq!(before, (!matches!(cut, Cut::Add)).then_some(Value::Int(42)));
    match cut {
        Cut::Drop => assert!(current.is_empty() && after.is_none()),
        Cut::Replace => {
            assert_eq!(after, Some(Value::Int(40)));
            assert_ne!(original[0]["oid"], current[0]["oid"]);
        }
        Cut::Add => {
            assert!(original.is_empty());
            assert_eq!(after, Some(Value::Int(42)));
        }
        Cut::Rename => {
            assert_ne!(original[0]["procedure_name"], current[0]["procedure_name"]);
            assert_eq!(original[0]["castfunc"], current[0]["castfunc"]);
            assert_eq!(before, after);
        }
        Cut::Rollback | Cut::Unchanged => assert_eq!((original, before), (current, after)),
    }
}
