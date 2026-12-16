//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Register an independent time-series package before opening the database.
mod codec;
mod input;
mod layout;
mod number;
pub(super) use layout::rational_descriptor;
mod optimizer;
mod reads;
#[cfg(test)]
mod tests;
mod writes;

use crate::model_support::{configured, retain};
use std::num::NonZeroU32;
use uqa_core::Value;
use uqa_engine::{
    extensions::{
        models::{
            Action, Definition, Effect, HostResponse, Invocation, ModelCall, ModelControl,
            ModelError, ModelExportKey, ModelImplementation, ModelResult, Section,
        },
        PackageManifest, SQLExtension,
    },
    DatabaseStartup,
};
use uqa_sql::SQLError;

const PACKAGE: &str = "io.cognica.examples.telemetry";
pub(super) const MODEL: ModelExportKey = ModelExportKey(NonZeroU32::MIN);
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

pub(super) const ARTIFACT: &[u8] = concat!(
    include_str!("series.rs"),
    include_str!("rational.rs"),
    include_str!("rational/order.rs"),
    include_str!("series/number.rs"),
    include_str!("model_support.rs"),
    include_str!("series/layout.rs"),
    include_str!("series/optimizer.rs"),
    include_str!("series/codec.rs"),
    include_str!("series/input.rs"),
    include_str!("series/reads.rs"),
    include_str!("series/writes.rs")
)
.as_bytes();

pub(super) fn startup() -> Result<DatabaseStartup, Box<dyn std::error::Error>> {
    configured(MODEL, manifest(), Series, ARTIFACT)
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

pub(super) fn run_exact(db: &uqa_engine::Engine) -> Result<(), SQLError> {
    for statement in [
        "CREATE EXTENSION rational",
        crate::rational::ORDER_SQL,
        "CALL uqa_data_model.create_instance('gauges','rational.samples','{}')",
        "CALL uqa_data_model.upgrade_instance('gauges',3,'{}')",
        r#"CALL uqa_data_model.apply('gauges','append','[{"series_id":7,"timestamp_ns":100,"sequence":0,"value":"-14/-6"}]')"#,
    ] {
        db.sql(statement, &[])?;
    }
    let data = db.sql("SELECT value::text AS exact FROM uqa_data_model.scan('gauges','by_value',7,100,200,'2'::rational,'3'::rational) ORDER BY value", &[])?;
    assert_eq!(data.rows[0]["exact"], Value::Str("7/3".into()));
    Ok(())
}

pub(super) struct Series;

impl ModelImplementation for Series {
    fn optimizer(&self) -> Option<&dyn uqa_engine::extensions::models::ModelOptimizer> {
        Some(self)
    }

    fn validate_configuration(
        &self,
        definition: Definition<'_>,
        _: &ModelControl,
    ) -> ModelResult<()> {
        optimizer::Configuration::read(definition.configuration.get()).map(|_| ())
    }
    fn validate_record(
        &self,
        definition: Definition<'_>,
        section: &Section,
        key: &[u8],
        value: &[u8],
        control: &ModelControl,
    ) -> ModelResult<()> {
        codec::validate(definition.format.id, section.id, key, value, control)
    }
    fn begin(
        &self,
        call: ModelCall<'_>,
        control: &ModelControl,
    ) -> ModelResult<Box<dyn Invocation>> {
        match call.action {
            Action::Scan {
                operation,
                path,
                access,
                ..
            } => retain(
                reads::Scan::new(
                    call.definition.format.id,
                    operation.id,
                    path,
                    access,
                    call.arguments,
                    control,
                )?,
                control,
            ),
            Action::Create | Action::Migrate { .. } | Action::Apply { .. } => {
                retain(writes::Writer::new(&call, control)?, control)
            }
        }
    }
}
