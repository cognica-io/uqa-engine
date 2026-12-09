//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Inspect the database, adjacent files and database-owned directories while storage is live.

use std::{fs, io, path::Path};

/// Check every database file in a fixture, including files nested inside an auxiliary directory.
pub fn assert_no_plaintext(database: &Path, markers: &[impl AsRef<[u8]>]) {
    let root = database.parent().expect("fixture database parent");
    let prefix = database
        .file_name()
        .expect("fixture database filename")
        .as_encoded_bytes();
    let mut pending = vec![root.to_path_buf()];
    let mut inspected_database = false;
    let mut inspected_adjacent = false;
    while let Some(directory) = pending.pop() {
        let Some(entries) = existing(fs::read_dir(&directory), &directory) else {
            continue;
        };
        for entry in entries {
            let Some(entry) = existing(entry, &directory) else {
                continue;
            };
            if directory == root && !entry.file_name().as_encoded_bytes().starts_with(prefix) {
                continue;
            }
            let path = entry.path();
            let Some(kind) = existing(entry.file_type(), &path) else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            assert!(
                kind.is_file(),
                "unexpected database file type at {}",
                path.display()
            );
            let Some(bytes) = existing(fs::read(&path), &path) else {
                continue;
            };
            for marker in markers {
                let marker = marker.as_ref();
                assert!(
                    !bytes.windows(marker.len()).any(|window| window == marker),
                    "plaintext marker found in {}",
                    path.display()
                );
            }
            inspected_database |= path == database;
            inspected_adjacent |= directory == root && path != database;
        }
    }
    assert!(inspected_database, "inspect the main database file");
    assert!(inspected_adjacent, "inspect adjacent database state");
}

// A live provider can unlink a transient file between listing and opening it.
fn existing<T>(result: io::Result<T>, path: &Path) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => panic!("inspect {}: {error}", path.display()),
    }
}
