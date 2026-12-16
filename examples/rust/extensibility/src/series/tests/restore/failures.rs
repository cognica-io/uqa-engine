//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::sync::{Arc, Mutex};
use uqa_core::CancellationToken;

enum Failure {
    Index,
    ExhaustMemory,
    Cancel(CancellationToken),
}

#[derive(Default, Clone)]
struct Instrumented(Arc<Mutex<Option<(usize, Failure)>>>);

impl ModelImplementation for Instrumented {
    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        control: &ModelControl,
    ) -> ModelResult<()> {
        Series.validate_configuration(definition, control)
    }

    fn validate_record(
        &self,
        definition: Definition<'_>,
        section: &Section,
        key: &[u8],
        value: &[u8],
        control: &ModelControl,
    ) -> ModelResult<()> {
        Series.validate_record(definition, section, key, value, control)?;
        if section.id == layout::VALUES {
            let mut scheduled = self.0.lock().unwrap();
            if let Some((remaining, failure)) = scheduled.as_mut() {
                *remaining -= 1;
                if *remaining == 0 {
                    match failure {
                        Failure::Index => {
                            return Err(ModelError::Invalid("failed secondary index"))
                        }
                        Failure::ExhaustMemory => {
                            let _excess = control.memory().reserve(control.memory().limit())?;
                        }
                        Failure::Cancel(token) => token.cancel(),
                    }
                }
            }
        }
        Ok(())
    }

    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>> {
        Series.begin(call, control)
    }
}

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
    let config = configured(manifest(), hook.clone(), include_bytes!("failures.rs")).unwrap();
    let db = provider.open(&dir.path().join("fault"), config).unwrap();
    rows(&db, INSTALL);
    rows(&db, CREATE);
    let empty = observed(&db);
    *hook.0.lock().unwrap() = Some((2, Failure::Index));
    fails(&db, PUT, "22023");
    assert_eq!(hook.0.lock().unwrap().take().unwrap().0, 0);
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
        *hook.0.lock().unwrap() = Some((2, fault));
        fails(&db, UPGRADE, state);
        assert_eq!(hook.0.lock().unwrap().take().unwrap().0, 0);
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
