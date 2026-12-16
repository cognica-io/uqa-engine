//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exercise callback validation with synthetic responses and captured records.
//! Only a completed command can return its private writes.

mod records;

use super::*;
use crate::catalog::extensions::runtime::{
    ArtifactIdentity, Deployment, ExtensionRegistry, ExtensionRegistryBuilder,
};
use std::{
    num::NonZeroU32,
    ops::Bound,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use uqa_sql::catalog::extensions::{
    models::{AccessPathID, ModelExportKey},
    PackageManifest, RegistryLimits, SQLExtension,
};

const PACKAGE: &str = "org.example.instruments";
const KEY: ModelExportKey = ModelExportKey(NonZeroU32::MIN);
const FIRST: ModelFormatID = ModelFormatID(NonZeroU32::MIN);
const SECOND: NonZeroU32 = NonZeroU32::new(2).unwrap();
const ENTITY: SectionID = SectionID(NonZeroU32::MIN);
const INDEX: SectionID = SectionID(SECOND);
const SCAN: Request<'static> = Request::Scan {
    projection: Projection::Rows,
    operation: OperationID(NonZeroU32::MIN),
    access: AccessProposal::complete(AccessPathID(NonZeroU32::MIN)),
    arguments: &[],
};
const COMMAND: Request<'static> = Request::Apply {
    operation: OperationID(SECOND),
    arguments: &[],
};

fn manifest() -> PackageManifest {
    let bigint = uqa_sql::catalog::type_metadata::pg_type_oid(&uqa_sql::ColumnType::BigInteger);
    let field = serde_json::json!({"name":"n","domain":{"builtin":bigint},"nullable":false});
    let mut extension = SQLExtension::new("instruments", "1", "");
    let format = serde_json::json!({
    "id":1,
    "sections":[{"id":1,"kind":"entities","key_bytes":2,"value_bytes":1},{"id":2,"kind":"index","key_bytes":2,"value_bytes":1}],
    "operations":[{"id":1,"name":"read","arguments":[],"effect":{"scan":{"columns":[field],"paths":[{"id":1,"section":1,"maximum_rows":1}],"default_path":1}}},
    {"id":2,"name":"write","arguments":[],"effect":{"command":{"result":field}}}]
    });
    let mut next = format.clone();
    next["id"] = serde_json::json!(2);
    extension.models.push(serde_json::from_value(serde_json::json!({
 "id":1,"name":"sensors","semantic_revision":"1","formats":[format,next],"default_format":1,
 "limits":{"batch_rows":2,"batch_bytes":1024,"invocation_bytes":8192,"configuration_bytes":64,"steps":4},
 "migrations":[{"from":1,"to":2}]
 })).unwrap());
    PackageManifest::new(PACKAGE, "1", vec![extension])
}

fn identity(package: &PackageManifest) -> ArtifactIdentity {
    ArtifactIdentity::from_bytes(
        package
            .clone()
            .canonical_digest(RegistryLimits::default())
            .unwrap(),
        b"instrument implementation",
    )
}

fn registry(script: Script) -> ExtensionRegistry {
    register(manifest(), script)
}

fn register(package: PackageManifest, script: Script) -> ExtensionRegistry {
    ExtensionRegistryBuilder::default()
        .deploy(
            Deployment::new(PACKAGE, identity(&package))
                .with_model(KEY, script)
                .unwrap(),
        )
        .unwrap()
        .register(package)
        .unwrap()
        .seal()
        .unwrap()
}

#[test]
fn deployment_requires_an_exact_descriptor_and_implementation_pair() {
    let package = manifest();
    let artifact = identity(&package);
    assert!(ExtensionRegistryBuilder::default()
        .register(package.clone())
        .unwrap()
        .seal()
        .is_err());
    assert!(Deployment::new(PACKAGE, artifact)
        .with_model(KEY, Script::Read)
        .unwrap()
        .with_model(KEY, Script::Read)
        .is_err());
    let mut mismatch = artifact;
    mismatch.contract[0] ^= 1;
    for (key, identity) in [(KEY, mismatch), (ModelExportKey(SECOND), artifact)] {
        assert!(ExtensionRegistryBuilder::default()
            .deploy(
                Deployment::new(PACKAGE, identity)
                    .with_model(key, Script::Read)
                    .unwrap()
            )
            .unwrap()
            .register(package.clone())
            .unwrap()
            .seal()
            .is_err());
    }
    assert_eq!(registry(Script::Read).artifact(PACKAGE), Some(artifact));
}

#[derive(Clone, Copy)]
enum Script {
    EmptyBatch,
    Read,
    WrongPath,
    Write,
    InvalidBatch,
    Null,
    Extra,
    Loop,
    Panic,
    Migration,
    Documents,
}

impl ModelImplementation for Script {
    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        _: &ModelControl,
    ) -> ModelResult<()> {
        if definition.configuration.get() != "{}" {
            return Err(ModelError::Invalid("configuration"));
        }
        Ok(())
    }
    fn validate_record(
        &self,
        _: Definition<'_>,
        _: &Section,
        _: &[u8],
        value: &[u8],
        _: &ModelControl,
    ) -> ModelResult<()> {
        if value == b"!" {
            return Err(ModelError::Corrupt("sample"));
        }
        Ok(())
    }
    fn begin(&self, call: ModelCall<'_>, _: &ModelControl) -> ModelResult<Box<dyn Invocation>> {
        if let Action::Migrate { source } = call.action {
            assert_eq!(source.format.id, FIRST);
            assert_eq!(call.definition.format.id, ModelFormatID(SECOND));
        }
        Ok(Box::new(*self))
    }
}

const CHANGES: [Change<'static>; 2] = [
    Change::Replace {
        section: ENTITY,
        key: b"a",
        expected: None,
        replacement: Some(b"1"),
    },
    Change::Replace {
        section: INDEX,
        key: b"b",
        expected: None,
        replacement: Some(b"!"),
    },
];
static RESULT: Value = Value::Int(1);
static NULL: Value = Value::Null;

impl Invocation for Script {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        match (*self, response) {
            (Self::Panic, _) => panic!("injected model panic"),
            (Self::Write, HostResponse::Begin) | (Self::Migration, HostResponse::Page(_)) => {
                Effect::stage(&CHANGES[..1], control)
            }
            (Self::Write, HostResponse::Staged) => Ok(Effect::Complete(Some(&RESULT))),
            (Self::InvalidBatch, _) => Effect::stage(&CHANGES, control),
            (Self::Documents, _) => Ok(Effect::Documents(&[1])),
            (Self::EmptyBatch, _) => Ok(Effect::Rows(&[])),
            (Self::Null, _) => Ok(Effect::Rows(std::slice::from_ref(&NULL))),
            (Self::Extra, _) => Ok(Effect::Rows(std::slice::from_ref(&RESULT))),
            (Self::Loop, _)
            | (Self::Read | Self::WrongPath | Self::Migration, HostResponse::Begin) => {
                Ok(Effect::Read(Read {
                    section: if matches!(self, Self::WrongPath) {
                        INDEX
                    } else {
                        ENTITY
                    },
                    selection: Selection::Range {
                        start: Bound::Included(b"a"),
                        end: Bound::Excluded(b"z"),
                    },
                    maximum_rows: NonZeroU32::MIN,
                }))
            }
            (Self::Read, HostResponse::Page(page)) => {
                assert!(page.has_more());
                assert_eq!(page.records().len(), 1);
                assert_eq!(page.records()[0].key(), b"a");
                Ok(Effect::Rows(std::slice::from_ref(&RESULT)))
            }
            (Self::Read, HostResponse::Consumed) | (Self::Migration, HostResponse::Staged) => {
                Ok(Effect::Complete(None))
            }
            _ => Err(ModelError::Protocol("unexpected response")),
        }
    }
}

#[derive(Default)]
struct Host {
    reads: Arc<AtomicUsize>,
    writes: Arc<AtomicUsize>,
    corrupt: bool,
}

impl ModelHost for Host {
    fn check_value(&self, _: &ModelField, value: &Value, _: &ModelControl) -> Result<(), SQLError> {
        if matches!(value, Value::Int(_)) {
            Ok(())
        } else {
            Err(ModelError::Invalid("not an integer").into())
        }
    }
    fn read(&mut self, request: Read<'_>, writer: &mut PageWriter<'_>) -> Result<(), SQLError> {
        assert_eq!(request.section, ENTITY);
        self.reads.fetch_add(1, Ordering::Relaxed);
        assert!(writer.push(b"a", if self.corrupt { b"!" } else { b"1" })?);
        assert!(!writer.push(b"b", b"2")?);
        Ok(())
    }
    fn stage(&mut self, batch: EvaluatedBatch<'_>) -> Result<(), SQLError> {
        self.writes
            .fetch_add(batch.edits().len(), Ordering::Relaxed);
        Ok(())
    }
}

fn configuration() -> &'static RawValue {
    serde_json::from_str("{}").unwrap()
}

fn start<'a>(
    registry: &'a ExtensionRegistry,
    request: Request<'a>,
    host: Host,
    memory: &MemoryBudget,
    cancel: &CancellationToken,
) -> ModelCursor<'a, Host> {
    registry
        .model_runtime(PACKAGE, KEY)
        .unwrap()
        .begin(FIRST, configuration(), request, host, memory, cancel)
        .unwrap()
}

#[test]
fn read_yield_complete_and_cancel_release_all_invocation_leases() {
    let registry = registry(Script::Read);
    for cancel in [false, true] {
        let memory = MemoryBudget::new(16384);
        let token = CancellationToken::default();
        let first = start(&registry, SCAN, Host::default(), &memory, &token)
            .advance()
            .unwrap();
        let ModelStep::Rows { batch, cursor } = first else {
            panic!("expected one row")
        };
        assert_eq!(*batch.rows().next().unwrap()[0], RESULT);
        assert!(memory.used() > 0);
        drop(batch);
        if cancel {
            token.cancel();
            assert!(matches!(cursor.advance(),Err(error) if error.sqlstate()==Some("57014")));
        } else {
            assert!(matches!(
                cursor.advance(),
                Ok(ModelStep::Complete { result: None, .. })
            ));
        }
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn invalid_effects_cannot_reach_the_host_or_return_partial_rows() {
    for (script, request, expected_reads, state) in [
        (Script::Write, SCAN, 0, "XX000"),
        (Script::Documents, SCAN, 0, "XX000"),
        (Script::WrongPath, SCAN, 0, "XX000"),
        (Script::InvalidBatch, COMMAND, 0, "XX001"),
        (Script::EmptyBatch, SCAN, 0, "XX000"),
        (Script::Null, SCAN, 0, "22023"),
        (Script::Loop, SCAN, 4, "54000"),
        (Script::Panic, SCAN, 0, "XX000"),
        (Script::Read, SCAN, 1, "XX001"),
    ] {
        let registry = registry(script);
        let host = Host {
            corrupt: matches!(script, Script::Read),
            ..Host::default()
        };
        let reads = Arc::clone(&host.reads);
        let writes = Arc::clone(&host.writes);
        let memory = MemoryBudget::new(16384);
        let result = start(
            &registry,
            request,
            host,
            &memory,
            &CancellationToken::default(),
        )
        .advance();
        let Err(error) = result else {
            panic!("expected protocol failure")
        };
        assert_eq!(error.sqlstate(), Some(state), "{error}");
        assert_eq!(reads.load(Ordering::Relaxed), expected_reads);
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn cardinality_covers_the_complete_invocation() {
    let registry = registry(Script::Extra);
    let memory = MemoryBudget::new(16384);
    let ModelStep::Rows { cursor, batch } = start(
        &registry,
        SCAN,
        Host::default(),
        &memory,
        &CancellationToken::default(),
    )
    .advance()
    .unwrap() else {
        panic!()
    };
    drop(batch);
    assert!(matches!(cursor.advance(),Err(error) if error.sqlstate()==Some("XX000")));
    assert_eq!(memory.used(), 0);
}

#[test]
fn commands_and_declared_migrations_complete_only_after_staging() {
    let registry = registry(Script::Write);
    let memory = MemoryBudget::new(16384);
    let cancellation = CancellationToken::default();
    let result = start(&registry, COMMAND, Host::default(), &memory, &cancellation)
        .advance()
        .unwrap();
    let ModelStep::Complete {
        host,
        result: Some(value),
    } = result
    else {
        panic!()
    };
    assert_eq!(*value, RESULT);
    assert_eq!(host.writes.load(Ordering::Relaxed), 1);
    drop(value);
    let migration = Script::Migration;
    let migrants = self::registry(migration);
    let runtime = migrants.model_runtime(PACKAGE, KEY).unwrap();
    let request = |from| Request::Migrate {
        from,
        configuration: configuration(),
    };
    let current = ModelFormatID(SECOND);
    assert!(runtime
        .begin(
            FIRST,
            configuration(),
            request(current),
            Host::default(),
            &memory,
            &cancellation
        )
        .is_err());
    let result = runtime
        .begin(
            current,
            configuration(),
            request(FIRST),
            Host::default(),
            &memory,
            &cancellation,
        )
        .unwrap()
        .advance()
        .unwrap();
    let ModelStep::Complete { host, result: None } = result else {
        panic!()
    };
    assert_eq!(host.reads.load(Ordering::Relaxed), 1);
    assert_eq!(host.writes.load(Ordering::Relaxed), 1);
    assert_eq!(memory.used(), 0);
}

#[test]
fn document_projection_checks_the_population_and_order_across_yields() {
    use uqa_sql::catalog::extensions::models::DocumentProjection;
    let request = Request::Scan {
        operation: OperationID(NonZeroU32::MIN),
        access: AccessProposal::complete(AccessPathID(NonZeroU32::MIN)),
        projection: Projection::Documents,
        arguments: &[],
    };
    let memory = MemoryBudget::new(16384);
    let token = CancellationToken::default();
    let undeclared = registry(Script::Documents);
    assert!(undeclared
        .model_runtime(PACKAGE, KEY)
        .unwrap()
        .begin(
            FIRST,
            configuration(),
            request,
            Host::default(),
            &memory,
            &token
        )
        .is_err());
    let mut package = manifest();
    let op = &mut package.extensions[0].models[0].formats[0].operations[0];
    op.documents = Some(DocumentProjection {
        population: "sensors".into(),
        mapping: "sensor_identity".into(),
    });
    let OperationEffect::Scan { paths, .. } = &mut op.effect else {
        panic!()
    };
    paths[0].maximum_rows = None;
    let registry = register(package, Script::Documents);
    let ModelStep::Documents { batch, cursor } =
        start(&registry, request, Host::default(), &memory, &token)
            .advance()
            .unwrap()
    else {
        panic!()
    };
    assert_eq!(&batch[..], &[1]);
    drop(batch);
    let Err(error) = cursor.advance() else {
        panic!("accepted duplicate across batches")
    };
    assert!(error.to_string().contains("strictly increasing"), "{error}");
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_nullable_export_does_not_require_an_encoded_output_binding() {
    use uqa_sql::catalog::extensions::{models::FieldDomain, TypeExportKey};
    let mut package = manifest();
    let model = &mut package.extensions[0].models[0];
    let OperationEffect::Scan { columns, .. } = &mut model.formats[0].operations[0].effect else {
        unreachable!()
    };
    columns[0].nullable = true;
    columns[0].domain = FieldDomain::Export(TypeExportKey(NonZeroU32::MIN));
    let memory = MemoryBudget::new(1 << 16);
    let cancel = CancellationToken::new();
    let cursor = ModelRuntime::new(model, &Script::Null)
        .begin(
            FIRST,
            configuration(),
            SCAN,
            Host::default(),
            &memory,
            &cancel,
        )
        .unwrap();
    let ModelStep::Rows { batch, .. } = cursor.advance().unwrap() else {
        panic!("expected a native NULL field")
    };
    assert!(matches!(*batch.rows().next().unwrap()[0], Value::Null));
    drop(batch);
    assert_eq!(memory.used(), 0);
}
