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

const NARROW: crate::extensions::models::OperationID =
    crate::extensions::models::OperationID(NonZeroU32::new(3).unwrap());

pub(super) fn descriptor(revision: &str) -> ModelExport {
    let json = pg_type_oid(&ColumnType::JsonB);
    let command = |id, name: &str, ty| {
        serde_json::json!({
            "id":id,"name":name,
            "arguments":[{"name":"payload","domain":{"builtin":json},"nullable":false}],
            "effect":{"command":{"result":{"name":"count","domain":{"builtin":pg_type_oid(&ty)},"nullable":false}}}
        })
    };
    let format = serde_json::json!({
        "id":1,"sections":[{"id":1,"kind":"entities","key_bytes":24,"value_bytes":64}],
        "operations":[{"id":1,"name":"scan","arguments":[],"effect":{"scan":{
            "columns":[{"name":"sample","domain":{"export":KEY},"nullable":false}],
            "paths":[{"id":1,"section":1}],"default_path":1}}},
            command(2, "append",ColumnType::BigInteger), command(NARROW.0.get(),"narrow",ColumnType::SmallInteger)]
    });
    let mut next = format.clone();
    next["id"] = serde_json::json!(2);
    serde_json::from_value(serde_json::json!({
        "id":MODEL, "name":"host_readings", "semantic_revision":revision,
        "limits":{"configuration_bytes":256,"batch_rows":32,"batch_bytes":4096,"invocation_bytes":16384,"steps":100},
        "default_format":1,"formats":[format,next],"migrations":[{"from":1,"to":2}]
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
        Ok(Box::new(Write::new(&call)?))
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

use crate::extensions::models::{Action, Change, Effect, HostResponse, Read, SectionID, Selection};
use uqa_core::Value;
use uqa_sql::{catalog::type_metadata::pg_type_oid, ColumnType};

const ENTITIES: SectionID = SectionID(NonZeroU32::MIN);

struct Write {
    changes: [Change<'static>; 1],
    migration: bool,
    fail: bool,
    result: Option<Value>,
}

impl Write {
    fn new(call: &ModelCall<'_>) -> ModelResult<Self> {
        let fail = call.definition.configuration.get() == "false";
        let (key, data, result, fail): (&'static [u8], &'static [u8], _, _) = match call.action {
            Action::Create => (b"seed", b"value", None, fail),
            Action::Apply { operation } => {
                let [Value::JsonB(payload)] = call.arguments else {
                    return Err(ModelError::Invalid("expected JSONB argument"));
                };
                // The same integer carrier must honor the declared SQL width.
                let amount = if operation.id == NARROW {
                    i64::from(i16::MAX) + 1
                } else {
                    1
                };
                (
                    b"item",
                    b"appended",
                    Some(Value::Int(amount)),
                    payload == "false",
                )
            }
            Action::Migrate { .. } => (b"item", b"migrated", None, fail),
            Action::Scan { .. } => return Err(ModelError::Invalid("unexpected model scan")),
        };
        Ok(Self {
            changes: [Change::Replace {
                section: ENTITIES,
                key,
                expected: None,
                replacement: Some(data),
            }],
            migration: matches!(call.action, Action::Migrate { .. }),
            fail,
            result,
        })
    }
}

impl Invocation for Write {
    fn resume(&mut self, response: HostResponse<'_>, _: &ModelControl) -> ModelResult<Effect<'_>> {
        match response {
            HostResponse::Begin if self.migration => Ok(Effect::Read(Read {
                section: ENTITIES,
                selection: Selection::Key(b"item"),
                maximum_rows: NonZeroU32::MIN,
            })),
            HostResponse::Page(page) if self.migration => {
                let [item] = page.records() else {
                    return Err(ModelError::Invalid("missing migration input"));
                };
                if item.key() != b"item" || item.value() != b"appended" || page.has_more() {
                    return Err(ModelError::Invalid("incorrect migration input"));
                }
                Ok(Effect::Stage(&self.changes))
            }
            HostResponse::Begin => Ok(Effect::Stage(&self.changes)),
            HostResponse::Staged if self.fail => Err(ModelError::Invalid("late model failure")),
            HostResponse::Staged => Ok(Effect::Complete(self.result.as_ref())),
            _ => Err(ModelError::Protocol("unexpected model response")),
        }
    }
}

mod instances;
