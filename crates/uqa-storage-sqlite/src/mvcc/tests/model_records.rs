//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_storage::key_value::conformance::{verify_model_records, verify_model_reopen};
use uqa_storage::PersistentStorageProvider;

#[rstest::rstest]
#[case::native(true, 0)]
#[case::native_encrypted(true, 1)]
#[case::native_compressed(true, 2)]
#[case::native_compressed_encrypted(true, 3)]
#[case::kv(false, 0)]
#[case::kv_encrypted(false, 1)]
#[case::kv_compressed(false, 2)]
#[case::kv_compressed_encrypted(false, 3)]
fn private_model_records_rebase_and_reopen(#[case] native: bool, #[case] mode: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("models.sqlite");
    let open = || -> Box<dyn PersistentStorageProvider> {
        let conn = super::file_connection(&path, mode);
        if native {
            Box::new(crate::SQLiteStorageProvider::new(conn))
        } else {
            Box::new(crate::SQLiteKeyValueStorage::from_connection(conn).unwrap())
        }
    };
    {
        let owner = open();
        let first = owner.open_session().unwrap();
        let second = owner.open_session().unwrap();
        verify_model_records(first.backend.as_ref(), second.backend.as_ref()).unwrap();
    }
    let owner = open();
    verify_model_reopen(owner.open_session().unwrap().backend.as_ref()).unwrap();
}
