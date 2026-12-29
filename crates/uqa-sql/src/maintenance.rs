//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Interpret VACUUM options and bind target relation metadata before storage maintenance.
use crate::{
    ast::{VacuumOption, VacuumOptionValue, VacuumStmt},
    SQLError,
};
use std::collections::BTreeSet;
use uqa_core::memory::{ProductionControl, ProductionMap, ProductionVec};
pub struct VacuumOptions {
    flags: VacuumFlags,
    pub index_cleanup: IndexCleanup,
}

/// The index maintenance policy selected by VACUUM.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IndexCleanup {
    #[default]
    Auto,
    On,
    Off,
}

impl IndexCleanup {
    fn from_option(option: &VacuumOption) -> Result<Self, SQLError> {
        match &option.value {
            None => Ok(Self::Auto),
            Some(VacuumOptionValue::String(value)) if value.eq_ignore_ascii_case("auto") => {
                Ok(Self::Auto)
            }
            _ => Ok(if boolean_option(option)? {
                Self::On
            } else {
                Self::Off
            }),
        }
    }
}
pub trait VacuumPrivileges {
    fn permits_maintenance(
        &self,
        table: &str,
        command: MaintenanceCommand,
    ) -> Result<bool, SQLError>;
}
#[derive(Clone, Copy)]
pub enum MaintenanceCommand {
    Analyze,
    Vacuum,
    Cluster,
    Reindex,
}

#[derive(Clone, Copy)]
pub struct MaintenanceRequest {
    pub command: MaintenanceCommand,
    pub skip_locked: bool,
}

impl From<MaintenanceCommand> for MaintenanceRequest {
    fn from(command: MaintenanceCommand) -> Self {
        command.with_skip_locked(false)
    }
}

impl MaintenanceCommand {
    pub const fn with_skip_locked(self, skip_locked: bool) -> MaintenanceRequest {
        MaintenanceRequest {
            command: self,
            skip_locked,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Analyze => "analyze",
            Self::Vacuum => "vacuum",
            Self::Cluster => "cluster",
            Self::Reindex => "reindex",
        }
    }

    pub fn permission_warning(self, name: &str) -> crate::SQLNotice {
        crate::SQLNotice::warning(format!(
            "permission denied to {} \"{name}\", skipping it",
            self.name()
        ))
    }
}
#[derive(Clone, Copy, Default)]
struct VacuumFlags(u8);

impl VacuumFlags {
    const ANALYZE: u8 = 1 << 0;
    const FULL: u8 = 1 << 1;
    const DISABLE_PAGE_SKIPPING: u8 = 1 << 2;
    const PROCESS_TOAST: u8 = 1 << 3;
    const ONLY_DATABASE_STATS: u8 = 1 << 4;
    const ONLY_DATABASE_STATS_CONFLICT: u8 = 1 << 5;
    const SKIP_LOCKED: u8 = 1 << 6;

    fn insert(&mut self, flag: u8, enabled: bool) {
        if enabled {
            self.0 |= flag;
        }
    }

    pub const fn contains(self, flag: u8) -> bool {
        self.0 & flag != 0
    }
}

impl VacuumOptions {
    pub const fn request(&self) -> MaintenanceRequest {
        MaintenanceCommand::Vacuum.with_skip_locked(self.flags.contains(VacuumFlags::SKIP_LOCKED))
    }

    pub const fn analyze(&self) -> bool {
        self.flags.contains(VacuumFlags::ANALYZE)
    }

    pub const fn full(&self) -> bool {
        self.flags.contains(VacuumFlags::FULL)
    }

    pub const fn disable_page_skipping(&self) -> bool {
        self.flags.contains(VacuumFlags::DISABLE_PAGE_SKIPPING)
    }

    pub const fn process_toast(&self) -> bool {
        self.flags.contains(VacuumFlags::PROCESS_TOAST)
    }

    pub const fn only_database_stats(&self) -> bool {
        self.flags.contains(VacuumFlags::ONLY_DATABASE_STATS)
    }

    pub const fn has_only_database_stats_conflict(&self) -> bool {
        self.flags
            .contains(VacuumFlags::ONLY_DATABASE_STATS_CONFLICT)
    }
}

fn vacuum_syntax_error(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "42601".into(),
        message: message.into(),
    }
}

fn invalid_buffer_usage_limit() -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: "BUFFER_USAGE_LIMIT option must be 0 or between 128 kB and 16777216 kB".into(),
    }
}

fn vacuum_feature_error(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "0A000".into(),
        message: message.into(),
    }
}

fn buffer_usage_limit_kib(value: &VacuumOptionValue) -> Result<u64, SQLError> {
    let (amount, multiplier) = match value {
        VacuumOptionValue::Integer(value) => {
            let amount = u64::try_from(*value).map_err(|_| invalid_buffer_usage_limit())?;
            return Ok(amount);
        }
        VacuumOptionValue::String(value) => {
            let value = value.trim();
            let split = value
                .find(|character: char| !(character.is_ascii_digit() || character == '.'))
                .unwrap_or(value.len());
            let amount = value[..split]
                .parse::<f64>()
                .map_err(|_| invalid_buffer_usage_limit())?;
            let unit = value[split..].trim().to_ascii_lowercase();
            let multiplier = match unit.as_str() {
                "" | "kb" => 1_f64,
                "mb" => 1024_f64,
                "gb" => 1024_f64 * 1024_f64,
                "tb" => 1024_f64 * 1024_f64 * 1024_f64,
                _ => return Err(invalid_buffer_usage_limit()),
            };
            (amount, multiplier)
        }
        VacuumOptionValue::Boolean(_) => return Err(invalid_buffer_usage_limit()),
    };
    let kib = amount * multiplier;
    if !kib.is_finite() || kib < 0.0 || kib.round() > u64::MAX as f64 {
        return Err(invalid_buffer_usage_limit());
    }
    Ok(kib.round() as u64)
}

pub(crate) fn analyze_skip_locked(options: &[VacuumOption]) -> Result<bool, SQLError> {
    let mut skip_locked = false;
    for option in options {
        match option.name.as_str() {
            "skip_locked" => skip_locked = boolean_option(option)?,
            "verbose" | "buffer_usage_limit" => {
                return Err(SQLError::Unsupported(format!(
                    "ANALYZE option \"{}\" is not implemented",
                    option.name
                )));
            }
            name => {
                return Err(vacuum_syntax_error(format!(
                    "unrecognized ANALYZE option \"{name}\""
                )))
            }
        }
    }
    Ok(skip_locked)
}

pub(crate) fn reindex_options(
    target: crate::ast::ReindexTarget,
    options: Vec<VacuumOption>,
) -> Result<crate::ast::ReindexStmt, SQLError> {
    let mut command = crate::ast::ReindexStmt {
        target,
        mode: crate::ast::IndexBuildMode::Ordinary,
        verbose: false,
        tablespace: None,
    };
    for option in options {
        match option.name.as_str() {
            "verbose" => command.verbose = boolean_option(&option)?,
            "concurrently" => command.mode = boolean_option(&option)?.into(),
            "tablespace" => {
                command.tablespace = Some(match option.value {
                    Some(VacuumOptionValue::String(name)) => name,
                    Some(VacuumOptionValue::Integer(value)) => value.to_string(),
                    Some(VacuumOptionValue::Boolean(value)) => value.to_string(),
                    None => return Err(vacuum_syntax_error("tablespace requires a parameter")),
                });
            }
            name => {
                return Err(vacuum_syntax_error(format!(
                    "unrecognized REINDEX option \"{name}\""
                )))
            }
        }
    }
    Ok(command)
}

pub(crate) fn cluster_verbose(options: &[VacuumOption]) -> Result<bool, SQLError> {
    let mut verbose = false;
    for option in options {
        if option.name != "verbose" {
            return Err(vacuum_syntax_error(format!(
                "unrecognized CLUSTER option \"{}\"",
                option.name
            )));
        }
        verbose = boolean_option(option)?;
    }
    Ok(verbose)
}

fn boolean_option(option: &VacuumOption) -> Result<bool, SQLError> {
    let Some(value) = option.value.as_ref() else {
        return Ok(true);
    };
    match value {
        VacuumOptionValue::Boolean(value) => Ok(*value),
        VacuumOptionValue::String(value) => match value.to_ascii_lowercase().as_str() {
            "true" | "on" => Ok(true),
            "false" | "off" => Ok(false),
            _ => Err(vacuum_syntax_error(format!(
                "{} requires a Boolean value",
                option.name
            ))),
        },
        VacuumOptionValue::Integer(0) => Ok(false),
        VacuumOptionValue::Integer(1) => Ok(true),
        VacuumOptionValue::Integer(_) => Err(vacuum_syntax_error(format!(
            "{} requires a Boolean value",
            option.name
        ))),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "preserves VACUUM option validation order"
)]
fn validate_options(options: &[VacuumOption]) -> Result<VacuumOptions, SQLError> {
    let mut analyze = false;
    let mut full = false;
    let mut parallel = 0_i64;
    let mut buffer_usage_limit_specified = false;
    let mut disable_page_skipping = false;
    let mut skip_locked = false;
    let mut process_toast = true;
    let mut index_cleanup = IndexCleanup::default();
    let mut only_database_stats = false;
    let mut effective_options = BTreeSet::new();
    for option in options {
        match option.name.as_str() {
            "analyze" => {
                analyze = boolean_option(option)?;
                if analyze {
                    effective_options.insert(option.name.as_str());
                } else {
                    effective_options.remove(option.name.as_str());
                }
            }
            "full" => {
                full = boolean_option(option)?;
                if full {
                    effective_options.insert(option.name.as_str());
                } else {
                    effective_options.remove(option.name.as_str());
                }
            }
            "only_database_stats" => only_database_stats = boolean_option(option)?,
            "skip_locked" => skip_locked = boolean_option(option)?,
            "freeze" | "skip_database_stats" => {
                if boolean_option(option)? {
                    effective_options.insert(option.name.as_str());
                } else {
                    effective_options.remove(option.name.as_str());
                }
            }
            "disable_page_skipping" => {
                disable_page_skipping = boolean_option(option)?;
                if disable_page_skipping {
                    effective_options.insert(option.name.as_str());
                } else {
                    effective_options.remove(option.name.as_str());
                }
            }
            "process_toast" => process_toast = boolean_option(option)?,
            // PostgreSQL 18 permits these with ONLY_DATABASE_STATS; they are not part of the VACOPT conflict mask used by that check.
            "verbose" | "process_main" | "truncate" => {
                boolean_option(option)?;
            }
            "index_cleanup" => index_cleanup = IndexCleanup::from_option(option)?,
            "parallel" => {
                let Some(VacuumOptionValue::Integer(workers)) = option.value.as_ref() else {
                    return Err(vacuum_syntax_error(
                        "parallel requires a non-negative integer value",
                    ));
                };
                if !(0..=1024).contains(workers) {
                    return Err(vacuum_syntax_error(
                        "parallel workers for vacuum must be between 0 and 1024",
                    ));
                }
                parallel = i64::from(*workers);
            }
            "buffer_usage_limit" => {
                buffer_usage_limit_specified = true;
                let kib = option
                    .value
                    .as_ref()
                    .ok_or_else(invalid_buffer_usage_limit)
                    .and_then(buffer_usage_limit_kib)?;
                if kib != 0 && !(128..=16_777_216).contains(&kib) {
                    return Err(invalid_buffer_usage_limit());
                }
            }
            name => {
                return Err(vacuum_syntax_error(format!(
                    "unrecognized VACUUM option \"{name}\""
                )));
            }
        }
    }
    if full && parallel > 0 {
        return Err(vacuum_feature_error(
            "VACUUM FULL cannot be performed in parallel",
        ));
    }
    if buffer_usage_limit_specified && full && !analyze {
        return Err(vacuum_feature_error(
            "BUFFER_USAGE_LIMIT cannot be specified for VACUUM FULL",
        ));
    }
    let mut flags = VacuumFlags::default();
    flags.insert(VacuumFlags::ANALYZE, analyze);
    flags.insert(VacuumFlags::FULL, full);
    flags.insert(VacuumFlags::DISABLE_PAGE_SKIPPING, disable_page_skipping);
    flags.insert(VacuumFlags::PROCESS_TOAST, process_toast);
    flags.insert(VacuumFlags::SKIP_LOCKED, skip_locked);
    flags.insert(VacuumFlags::ONLY_DATABASE_STATS, only_database_stats);
    flags.insert(
        VacuumFlags::ONLY_DATABASE_STATS_CONFLICT,
        skip_locked || !effective_options.is_empty(),
    );
    Ok(VacuumOptions {
        flags,
        index_cleanup,
    })
}

pub fn analyze_vacuum(statement: &VacuumStmt) -> Result<VacuumOptions, SQLError> {
    let execution = validate_options(&statement.options)?;
    if !execution.analyze()
        && statement
            .targets
            .iter()
            .any(|target| !target.columns.is_empty())
    {
        return Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "ANALYZE option must be specified when a column list is provided".into(),
        });
    }
    if execution.full() && execution.disable_page_skipping() {
        return Err(vacuum_feature_error(
            "VACUUM option DISABLE_PAGE_SKIPPING cannot be used with FULL",
        ));
    }
    if execution.full() && !execution.process_toast() {
        return Err(vacuum_feature_error(
            "PROCESS_TOAST required with VACUUM FULL",
        ));
    }
    if execution.only_database_stats() && !statement.targets.is_empty() {
        return Err(vacuum_feature_error(
            "ONLY_DATABASE_STATS cannot be specified with a list of tables",
        ));
    }
    if execution.only_database_stats() && execution.has_only_database_stats_conflict() {
        return Err(vacuum_feature_error(
            "ONLY_DATABASE_STATS cannot be specified with other VACUUM options",
        ));
    }

    Ok(execution)
}

/// Virtual generated attributes are valid column selections and have no stored values to sample.
pub fn analyze_stored_column(column: &crate::ast::ColumnDef) -> bool {
    column.statistics_target != Some(0)
        && !column
            .generated
            .as_ref()
            .is_some_and(|generated| generated.kind == crate::ast::GeneratedColumnKind::Virtual)
}

pub fn select_analyze_columns<'a>(
    table: &str,
    declared: &[crate::ast::ColumnDef],
    requested: Option<&[String]>,
    control: ProductionControl<'a>,
) -> Result<ProductionVec<'a, String>, SQLError> {
    let mut selected = ProductionVec::new(control);
    let mut add = |column: &crate::ast::ColumnDef| -> Result<(), SQLError> {
        if analyze_stored_column(column) {
            selected.push_produced(control.copy_text(&column.name)?)?;
        }
        Ok(())
    };
    if let Some(requested) = requested {
        let mut seen = ProductionMap::new(control);
        for name in requested {
            let column = declared
                .iter()
                .find(|column| &column.name == name)
                .ok_or_else(|| crate::schema::columns::undefined_relation_column(table, name))?;
            if seen.insert_copy(name.as_str(), ())?.is_some() {
                let relation = uqa_core::RelationIdentity::from_legacy_name(table)
                    .map_err(SQLError::Internal)?;
                return Err(SQLError::Routine {
                    sqlstate: "42701".into(),
                    message: format!(
                        "column \"{name}\" of relation \"{}\" appears more than once",
                        relation.name
                    ),
                });
            }
            add(column)?;
        }
    } else {
        for column in declared {
            add(column)?;
        }
    }
    Ok(selected)
}
