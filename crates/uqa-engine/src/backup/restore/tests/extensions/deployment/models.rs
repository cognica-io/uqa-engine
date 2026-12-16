//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The descriptor is durable. Opening and restoring the database must not
//! invoke model code while admitting an installation.

use super::{Arc, AtomicUsize, Ordering, Probe, Provider, KEY};
use crate::extensions::models::{
    Definition, Invocation, ModelCall, ModelControl, ModelError, ModelExport, ModelExportKey,
    ModelImplementation, ModelResult, Section,
};
use std::num::NonZeroU32;

pub(super) const MODEL: ModelExportKey = ModelExportKey(NonZeroU32::MIN);

pub(super) fn descriptor(revision: &str) -> ModelExport {
    serde_json::from_value(serde_json::json!({
 "id":MODEL, "name":"host_readings", "semantic_revision":revision,
 "limits":{"configuration_bytes":256,"batch_rows":32,"batch_bytes":4096,"invocation_bytes":16384,"steps":100},
 "default_format":1,
 "formats":[{
 "id":1, "sections":[{"id":1,"kind":"entities","key_bytes":24,"value_bytes":64}],
 "operations":[{"id":1,"name":"scan","arguments":[],"effect":{"scan":{
 "columns":[{"name":"sample","domain":{"export":KEY},"nullable":false}],
 "paths":[{"id":1,"section":1}],"default_path":1}}}]
 }]
 })).unwrap()
}

impl ModelImplementation for Probe {
    fn validate_configuration(&self, _: Definition<'_>, _: &ModelControl) -> ModelResult<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn validate_record(
        &self,
        _: Definition<'_>,
        _: &Section,
        _: &[u8],
        _: &[u8],
        _: &ModelControl,
    ) -> ModelResult<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn begin(&self, call: ModelCall<'_>, _: &ModelControl) -> ModelResult<Box<dyn Invocation>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        if !matches!(call.action, Action::Create) {
            return Err(ModelError::Invalid("unexpected model invocation"));
        }
        Ok(Box::new(Create {
            seed: [Change::Replace {
                section: SectionID(NonZeroU32::MIN),
                key: b"seed",
                expected: None,
                replacement: Some(b"value"),
            }],
            fail: call.definition.configuration.get() == "false",
        }))
    }
}

#[rstest::rstest]
fn model_contract_change_requires_an_explicit_update(
    #[values(Provider::SQLiteNative, Provider::SQLiteKeyValue, Provider::Redb)] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("models");
    let calls = Arc::new(AtomicUsize::new(0));
    let startup = |revision| super::with_model("1", revision, b"unchanged", &calls);
    let db = provider.open_with_startup(&path, startup("a"));
    super::execute(&db, "CREATE EXTENSION host_values");
    drop(db);
    let error = provider
        .try_with_startup(&path, startup("b"))
        .err()
        .unwrap();
    assert!(error.to_string().contains("extension"), "{error}");
    let db = provider.open_with_startup(&path, startup("a"));
    super::execute(&db, "DROP EXTENSION host_values");
    drop(db);
    drop(provider.open(&path));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

use crate::extensions::models::{Action, Change, Effect, HostResponse, SectionID};

struct Create {
    seed: [Change<'static>; 1],
    fail: bool,
}

impl Invocation for Create {
    fn resume(&mut self, response: HostResponse<'_>, _: &ModelControl) -> ModelResult<Effect<'_>> {
        match response {
            HostResponse::Begin => Ok(Effect::Stage(&self.seed)),
            HostResponse::Staged if self.fail => {
                Err(ModelError::Invalid("late initialization failure"))
            }
            HostResponse::Staged => Ok(Effect::Complete(None)),
            _ => Err(ModelError::Protocol("unexpected initialization response")),
        }
    }
}

mod instances;
