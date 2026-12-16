//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::instrumented::{Failure, Instrumented};
use super::*;

#[rstest::rstest]
fn private_effects_are_discarded_at_the_second_secondary_insert(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKV,
        Provider::Redb
    )]
    provider: Provider,
) {
    let dir = tempfile::tempdir().unwrap();
    let hook = Instrumented::default();
    let config = hook.startup();
    let db = provider.open(&dir.path().join("fault"), config).unwrap();
    rows(&db, INSTALL);
    rows(&db, CREATE);
    let empty = observed(&db);
    *hook.failure.lock().unwrap() = Some((2, Failure::Index));
    fails(&db, PUT, "22023");
    assert_eq!(hook.failure.lock().unwrap().take().unwrap().0, 0);
    assert_eq!(observed(&db), empty);
    rows(&db, PUT);
    rows(&db, ANALYZE);
    let before = observed(&db);
    for (fault, state) in [
        (Failure::Index, "22023"),
        (Failure::ExhaustMemory, "53200"),
        (Failure::Cancel(db.cancellation_token()), "57014"),
    ] {
        rows(&db, "BEGIN; SAVEPOINT old_format");
        *hook.failure.lock().unwrap() = Some((2, fault));
        fails(&db, UPGRADE, state);
        assert_eq!(hook.failure.lock().unwrap().take().unwrap().0, 0);
        if db.is_cancelled() {
            db.reset_cancellation();
        }
        rows(&db, "ROLLBACK TO old_format; COMMIT");
        assert_eq!(observed(&db), before);
    }
    rows(&db, UPGRADE);
    rows(&db, GRADED);
    assert_eq!(observed(&db).0.len(), 3);
}
