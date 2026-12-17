//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_storage::key_value::conformance::{verify_model_records, verify_model_reopen};
use uqa_storage::PersistentStorageProvider;

#[test]
fn private_model_records_rebase_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("models.redb");
    {
        let owner = crate::RedbStorage::open(&path).unwrap();
        let first = owner.open_session().unwrap();
        let second = owner.open_session().unwrap();
        verify_model_records(first.backend.as_ref(), second.backend.as_ref()).unwrap();
    }
    let owner = crate::RedbStorage::open(path).unwrap();
    verify_model_reopen(owner.open_session().unwrap().backend.as_ref()).unwrap();
}
