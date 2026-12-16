//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Register an independent time-series package before opening the database.
mod codec;
mod input;
mod layout;
mod reads;
#[cfg(test)]
mod tests;
mod writes;

use std::num::NonZeroU32;
use uqa_core::{memory::MemoryReservation, Value};
use uqa_engine::{
    extensions::{
        models::{
            Action, Definition, Effect, HostResponse, Invocation, ModelCall, ModelControl,
            ModelError, ModelExportKey, ModelImplementation, ModelResult, Section,
        },
        ArtifactIdentity, Deployment, ExtensionRegistryBuilder, PackageManifest, RegistryLimits,
        SQLExtension,
    },
    DatabaseStartup,
};
use uqa_sql::SQLError;

const PACKAGE: &str = "io.cognica.examples.telemetry";
const MODEL: ModelExportKey = ModelExportKey(NonZeroU32::MIN);
const INSTALL: &str = "CREATE EXTENSION telemetry";
const CREATE: &str = "CALL uqa_data_model.create_instance('readings','telemetry.samples','{}')";
const PUT: &str = r#"CALL uqa_data_model.apply('readings','append',
    '[{"series_id":7,"timestamp_ns":100,"sequence":0,"value":21.5},
      {"series_id":7,"timestamp_ns":200,"sequence":0,"value":22.0}]'::jsonb)"#;
const QUERY: &str = "SELECT * FROM uqa_data_model.scan('readings','range',7,100,200)";

fn manifest() -> PackageManifest {
    let mut extension = SQLExtension::new("telemetry", "1.0", "");
    extension.models.push(layout::descriptor());
    PackageManifest::new(PACKAGE, "1", vec![extension])
}

const ARTIFACT: &[u8] = concat!(
    include_str!("series.rs"),
    include_str!("series/layout.rs"),
    include_str!("series/codec.rs"),
    include_str!("series/input.rs"),
    include_str!("series/reads.rs"),
    include_str!("series/writes.rs")
)
.as_bytes();

pub(super) fn startup() -> Result<DatabaseStartup, Box<dyn std::error::Error>> {
    configured(manifest(), Series, ARTIFACT)
}

fn configured(
    manifest: PackageManifest,
    implementation: impl ModelImplementation + 'static,
    code: &[u8],
) -> Result<DatabaseStartup, Box<dyn std::error::Error>> {
    let contract = manifest
        .clone()
        .canonical_digest(RegistryLimits::default())?;
    let artifact = ArtifactIdentity::from_bytes(contract, code);
    let deployed = Deployment::new(&manifest.key, artifact).with_model(MODEL, implementation)?;
    let registry = ExtensionRegistryBuilder::default()
        .register(manifest)?
        .deploy(deployed)?
        .seal()?;
    Ok(DatabaseStartup::default().with_extensions(registry))
}

pub(super) fn run(db: &uqa_engine::Engine) -> Result<(), SQLError> {
    for statement in [INSTALL, CREATE, PUT] {
        db.sql(statement, &[])?;
    }
    let data = db.sql(QUERY, &[])?;
    assert_eq!(data.rows.len(), 1);
    assert_eq!(data.rows[0]["value"], Value::Float(21.5));
    Ok(())
}

struct Series;

// Charge the fixed-size state until the invocation completes or is dropped.
struct Retained<T> {
    state: T,
    _charge: MemoryReservation,
}
impl<T: Invocation> Invocation for Retained<T> {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        self.state.resume(response, control)
    }
}
fn retain<T: Invocation + 'static>(
    state: T,
    control: &ModelControl,
) -> ModelResult<Box<dyn Invocation>> {
    Ok(Box::new(Retained {
        state,
        _charge: control.memory().reserve(size_of::<Retained<T>>())?,
    }))
}

impl ModelImplementation for Series {
    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        _: &ModelControl,
    ) -> ModelResult<()> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Configuration {}
        serde_json::from_str::<input::Object<Configuration>>(definition.configuration.get())
            .map(|_| ())
            .map_err(|_| ModelError::Invalid("expected an empty configuration object"))
    }
    fn validate_record(
        &self,
        definition: Definition<'_>,
        section: &Section,
        key: &[u8],
        value: &[u8],
        _: &ModelControl,
    ) -> ModelResult<()> {
        codec::validate(definition.format.id, section.id, key, value)
    }
    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>> {
        match call.action {
            Action::Scan {
                operation, path, ..
            } => retain(
                reads::Scan::new(
                    call.definition.format.id,
                    operation.id,
                    path,
                    call.arguments,
                )?,
                control,
            ),
            Action::Create | Action::Migrate { .. } | Action::Apply { .. } => {
                retain(writes::Writer::new(&call, control)?, control)
            }
        }
    }
}
