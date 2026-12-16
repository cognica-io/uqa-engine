//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{
    catalog_identity::DatabaseId,
    memory::{BudgetedVec, MemoryBudget},
    CancellationToken,
};
use uqa_engine::extensions::{ExtensionFrame, ExtensionTypeIdentity, TypeRequest};

fn ty() -> ExtensionTypeIdentity {
    ExtensionTypeIdentity::new(DatabaseId::from_bytes([1; 16]), [2; 16]).unwrap()
}

#[test]
fn exact_text_uses_the_public_registration_and_host_codec() {
    let setup = registry().unwrap();
    let runtime = setup.type_runtime(PACKAGE, TYPE, ty()).unwrap();
    let memory = MemoryBudget::new(32 * 1024 * 1024);
    let token = CancellationToken::new();
    let request = TypeRequest {
        memory: &memory,
        cancellation: &token,
        typmod: None,
    };
    let oracle = include_str!("../../postgresql/reference.out");
    for row in oracle.lines() {
        let (encoded, expected) = row.split_once('|').unwrap();
        let bytes = (0..encoded.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let text = str::from_utf8(&bytes).unwrap();
        match runtime.input(request, text) {
            Ok(value) => {
                assert_eq!(
                    &*runtime.output(request, &value).unwrap(),
                    expected,
                    "{text:?}"
                );
                assert_ne!(value.payload(), expected.as_bytes());
                let again = runtime.input(request, expected).unwrap();
                assert_eq!(again.payload(), value.payload());
            }
            Err(error) => {
                let error = error.into_sql(uqa_engine::extensions::TypeFunction::Input);
                assert_eq!(error.sqlstate(), Some(expected), "{text:?}: {error}");
            }
        }
    }
    assert_eq!(memory.used(), 0);
}

#[test]
fn storage_reads_require_framed_reduced_integers() {
    let setup = registry().unwrap();
    let runtime = setup.type_runtime(PACKAGE, TYPE, ty()).unwrap();
    let memory = MemoryBudget::new(32 * 1024 * 1024);
    let token = CancellationToken::new();
    let request = TypeRequest {
        memory: &memory,
        cancellation: &token,
        typmod: None,
    };
    for payload in [
        &b"1/2"[..],
        b"\0\0\0\x012\0\0\0\x014",
        b"\0\0\0\x011\0\0\0\x010",
        b"\0\0\0\x010\0\0\0\x013",
        b"\0\0\0\x0201\0\0\0\x013",
        b"\0\0\0\x011\0\0\0\x02-3",
        b"\0\0\0\x011\0\0\0\x013!",
        b"\xff\xff\xff\xff",
    ] {
        let mut bytes = BudgetedVec::new(&memory);
        bytes.extend_from_slice(payload).unwrap();
        let frame = ExtensionFrame::encoded(runtime.layout(FORMAT).unwrap(), bytes).unwrap();
        assert!(runtime.decode(request, frame).is_err());
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn registration_and_sql_installation_have_distinct_lifetimes() {
    let registry = registry().unwrap();
    let artifact = registry.artifact(PACKAGE).unwrap();
    let engine = DatabaseStartup::default()
        .with_extensions(registry)
        .in_memory()
        .unwrap();
    let installed = || {
        engine
            .sql(
                "SELECT extversion FROM pg_extension WHERE extname='rational'",
                &[],
            )
            .unwrap()
            .rows
    };
    assert!(installed().is_empty());
    engine.sql("CREATE EXTENSION rational", &[]).unwrap();
    assert_eq!(
        installed()[0]["extversion"],
        uqa_core::Value::Str("1.0".into())
    );
    engine.sql("DROP EXTENSION rational", &[]).unwrap();
    assert!(installed().is_empty());
    assert_eq!(
        engine.database_startup().extensions().artifact(PACKAGE),
        Some(artifact)
    );
    engine.close().unwrap();
}
