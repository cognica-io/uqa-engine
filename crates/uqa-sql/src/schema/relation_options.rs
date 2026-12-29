//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve table storage parameters at the catalog boundary. Keep the entered order and spelling for `pg_class`.

use crate::SQLError;
use serde::{Deserialize, Serialize};

mod values;

pub(crate) use values::{integer as integer_value, real as real_value};

pub(crate) fn invalid(message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message,
    }
}

fn bounds(name: &str, value: &str, detail: String) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "22023".into(),
        message: format!("value {value} out of bounds for option \"{name}\""),
        detail: Some(detail),
        hint: None,
    }
}

pub(crate) fn boolean(name: &str, value: &str) -> Result<bool, SQLError> {
    crate::semantics::parameters::value::parse_bool(value).ok_or_else(|| {
        invalid(format!(
            "invalid value for boolean option \"{name}\": {value}"
        ))
    })
}

pub(crate) fn integer(name: &str, value: &str, min: i32, max: i32) -> Result<i32, SQLError> {
    let parsed = values::integer(value).ok_or_else(|| {
        invalid(format!(
            "invalid value for integer option \"{name}\": {value}"
        ))
    })?;
    if !(min..=max).contains(&parsed) {
        return Err(bounds(
            name,
            value,
            format!("Valid values are between \"{min}\" and \"{max}\"."),
        ));
    }
    Ok(parsed)
}

pub(crate) fn real(name: &str, value: &str, min: f64, max: f64) -> Result<f64, SQLError> {
    let parsed = values::real(value).ok_or_else(|| {
        invalid(format!(
            "invalid value for floating point option \"{name}\": {value}"
        ))
    })?;
    if !(min..=max).contains(&parsed) {
        return Err(bounds(
            name,
            value,
            format!("Valid values are between \"{min:.6}\" and \"{max:.6}\"."),
        ));
    }
    Ok(parsed)
}

pub(crate) fn duplicate(name: &str) -> SQLError {
    invalid(format!("parameter \"{name}\" specified more than once"))
}

/// Only the catalog strings cross a storage boundary. The scheduler consumes the resolved values.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(transparent)]
pub struct TableOptions {
    entries: Vec<String>,
    #[serde(skip)]
    enabled: Option<bool>,
    #[serde(skip)]
    threshold: Option<i32>,
    #[serde(skip)]
    scale_factor: Option<f64>,
}

impl<'de> Deserialize<'de> for TableOptions {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(Vec::<String>::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

enum Parameter {
    Enabled,
    Threshold,
    ScaleFactor,
}

fn parameter(name: &str) -> Result<Parameter, SQLError> {
    match name {
        "autovacuum_enabled" => Ok(Parameter::Enabled),
        crate::semantics::parameters::catalog::ANALYZE_THRESHOLD_SETTING => {
            Ok(Parameter::Threshold)
        }
        crate::semantics::parameters::catalog::ANALYZE_SCALE_FACTOR_SETTING => {
            Ok(Parameter::ScaleFactor)
        }
        _ => Err(SQLError::Unsupported(format!(
            "table storage options do not support parameter \"{name}\""
        ))),
    }
}

impl TryFrom<Vec<String>> for TableOptions {
    type Error = SQLError;
    fn try_from(entries: Vec<String>) -> Result<Self, SQLError> {
        let mut result = Self::default();
        for entry in &entries {
            let (name, value) = entry
                .split_once('=')
                .ok_or_else(|| invalid("invalid stored table option".into()))?;
            match parameter(name)? {
                Parameter::Enabled if result.enabled.is_none() => {
                    result.enabled = Some(boolean(name, value)?);
                }
                Parameter::Threshold if result.threshold.is_none() => {
                    result.threshold = Some(integer(name, value, 0, i32::MAX)?);
                }
                Parameter::ScaleFactor if result.scale_factor.is_none() => {
                    result.scale_factor = Some(real(
                        name,
                        value,
                        0.0,
                        uqa_core::catalog_statistics::MAX_ANALYZE_SCALE_FACTOR,
                    )?);
                }
                _ => return Err(duplicate(name)),
            }
        }
        result.entries = entries;
        Ok(result)
    }
}

impl TableOptions {
    pub fn enabled(&self) -> bool {
        self.enabled
            .unwrap_or(uqa_core::catalog_statistics::AUTOMATIC_ANALYZE_ENABLED)
    }
    pub fn threshold(&self) -> Option<i32> {
        self.threshold
    }
    pub fn scale_factor(&self) -> Option<f64> {
        self.scale_factor
    }
    pub(crate) fn storage(&self) -> &Vec<String> {
        &self.entries
    }
    pub fn entries(&self) -> &[String] {
        &self.entries
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn check_target(partitioned: bool) -> Result<(), SQLError> {
        if partitioned {
            return Err(SQLError::Routine {
                sqlstate: "42809".into(),
                message: "cannot specify storage parameters for a partitioned table".into(),
            });
        }
        Ok(())
    }

    pub fn for_table(options: &[(String, String)], partitioned: bool) -> Result<Self, SQLError> {
        if options.is_empty() {
            return Ok(Self::default());
        }
        Self::check_target(partitioned)?;
        Self::try_from(
            options
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>(),
        )
    }

    pub fn alter(
        self,
        set: &[(String, String)],
        reset: &[String],
        partitioned: bool,
    ) -> Result<Self, SQLError> {
        Self::check_target(partitioned)?;
        let mut entries = self.entries;
        entries.retain(|entry| {
            let (name, _) = entry.split_once('=').expect("resolved storage option");
            !reset.iter().any(|item| item == name) && !set.iter().any(|(key, _)| key == name)
        });
        entries.extend(set.iter().map(|(name, value)| format!("{name}={value}")));
        Self::try_from(entries)
    }
}

pub(crate) fn check_table_parameter(name: &str) -> Result<(), SQLError> {
    parameter(name).map(|_| ())
}
