//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The configuration parameters a session sees: what a name refers to, the setting it holds, and the values `SHOW`, `current_setting`, `SHOW ALL` and `pg_settings` report.

use std::sync::LazyLock;
use uqa_sql::catalog::roles::{memberships::role_is_superuser, RoleReference};
use uqa_sql::semantics::parameters::catalog::{
    current_parameter_name, find_parameter, parameter_definitions,
};
use uqa_sql::semantics::parameters::custom::unrecognized_parameter;
use uqa_sql::semantics::parameters::definition::{
    ParameterBehavior, ParameterDefinition, ParameterFlags,
};
use uqa_sql::semantics::parameters::setting::ParameterSetting;
use uqa_sql::semantics::parameters::value::show_setting;
use uqa_sql::SQLError;

use super::{SessionContext, SessionExecutionView};

/// What a parameter name refers to in a session.
pub(crate) enum SessionParameter {
    /// A parameter the engine defines, or one that a library the session has loaded defines.
    Defined(&'static ParameterDefinition),
    /// A custom parameter the session has created, by the name it was created with.
    Placeholder(String),
}

/// The setting the engine starts a session with where it differs from `PostgreSQL`'s boot value: the encodings of the database, the server's time zone, and the engine's working memory.
pub(crate) fn engine_default(definition: &ParameterDefinition) -> Option<&'static str> {
    match definition.behavior {
        ParameterBehavior::ClientEncoding | ParameterBehavior::ServerEncoding => Some("UTF8"),
        ParameterBehavior::TimeZone => Some("UTC"),
        ParameterBehavior::TimeZoneAbbreviations => Some("Default"),
        ParameterBehavior::WorkMem => Some("65536"),
        _ => None,
    }
}

/// The key under which a session keeps the setting of `name`.
pub(crate) fn setting_key(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// The key under which a session keeps the setting of the parameter `name` refers to: a defined parameter's canonical name under any spelling, or the custom name.
pub(crate) fn parameter_key(name: &str) -> String {
    setting_key(current_parameter_name(name))
}

/// Cache the canonical session key and initial value for frequently read temporal settings.
struct TemporalSetting {
    key: String,
    initial: String,
}

impl TemporalSetting {
    fn new(behavior: ParameterBehavior) -> Self {
        let definition = parameter_definitions()
            .iter()
            .find(|definition| definition.behavior == behavior)
            .expect("declared temporal parameter");
        Self {
            key: setting_key(definition.name),
            initial: engine_default(definition)
                .map_or_else(|| definition.boot_setting(), String::from),
        }
    }

    fn read<T>(&self, session: &SessionContext, read: impl FnOnce(&str) -> T) -> T {
        session.read_setting_override(&self.key, |setting| read(setting.unwrap_or(&self.initial)))
    }
}

static TIME_ZONE: LazyLock<TemporalSetting> =
    LazyLock::new(|| TemporalSetting::new(ParameterBehavior::TimeZone));
static ABBREVIATIONS: LazyLock<TemporalSetting> =
    LazyLock::new(|| TemporalSetting::new(ParameterBehavior::TimeZoneAbbreviations));
static INTERVAL_STYLE: LazyLock<TemporalSetting> =
    LazyLock::new(|| TemporalSetting::new(ParameterBehavior::IntervalStyle));

impl SessionContext {
    fn read_setting_override<T>(&self, key: &str, read: impl FnOnce(Option<&str>) -> T) -> T {
        if let Some(setting) = self.state.read().session_vars.get(key) {
            return read(Some(setting));
        }
        read(
            self.parameters
                .lock()
                .startup_setting(key)
                .map(|(value, _)| value),
        )
    }

    pub(crate) fn row_security_mode(&self) -> uqa_sql::catalog::row_security::RowSecurityMode {
        use uqa_sql::semantics::parameters::{
            catalog::{ROW_SECURITY_DEFAULT, ROW_SECURITY_SETTING},
            value::parse_bool,
        };
        self.read_setting_override(ROW_SECURITY_SETTING, |setting| {
            let enabled = setting.map_or(ROW_SECURITY_DEFAULT, |value| {
                parse_bool(value).expect("validated session row_security")
            });
            uqa_sql::catalog::row_security::RowSecurityMode::from_enabled(enabled)
        })
    }

    pub(crate) fn function_tracking(
        &self,
    ) -> uqa_sql::semantics::parameters::statistics::FunctionTracking {
        use uqa_sql::semantics::parameters::statistics::FunctionTracking;
        self.read_setting_override(FunctionTracking::NAME, FunctionTracking::from_setting)
    }

    pub(crate) fn statistics_view<'a>(
        &'a self,
        database: &'a uqa_execution::cumulative::DatabaseStatistics,
    ) -> uqa_execution::cumulative::StatisticsView<'a> {
        use uqa_sql::semantics::parameters::statistics::StatisticsFetch;
        let fetch =
            self.read_setting_override(StatisticsFetch::NAME, StatisticsFetch::from_setting);
        self.cumulative.view(database, fetch)
    }

    pub(crate) fn track_counts(&self) -> bool {
        use uqa_sql::semantics::parameters::catalog::{TRACK_COUNTS_DEFAULT, TRACK_COUNTS_SETTING};
        self.tracking_enabled(TRACK_COUNTS_SETTING, TRACK_COUNTS_DEFAULT)
    }

    pub(crate) fn track_activities(&self) -> bool {
        use uqa_sql::semantics::parameters::catalog::{
            TRACK_ACTIVITIES_DEFAULT, TRACK_ACTIVITIES_SETTING,
        };
        self.tracking_enabled(TRACK_ACTIVITIES_SETTING, TRACK_ACTIVITIES_DEFAULT)
    }

    fn tracking_enabled(&self, name: &str, default: bool) -> bool {
        use uqa_sql::semantics::parameters::value::parse_bool;
        self.read_setting_override(name, |setting| {
            setting.map_or(default, |value| {
                parse_bool(value).expect("validated tracking setting")
            })
        })
    }

    pub(crate) fn activity_query_bytes(&self) -> usize {
        use uqa_sql::semantics::parameters::catalog::{
            TRACK_ACTIVITY_QUERY_SIZE, TRACK_ACTIVITY_QUERY_SIZE_SETTING,
        };
        self.read_setting_override(TRACK_ACTIVITY_QUERY_SIZE_SETTING, |setting| {
            setting.map_or(TRACK_ACTIVITY_QUERY_SIZE as usize, |value| {
                value.parse().expect("validated activity buffer size")
            })
        })
    }

    /// Borrow the validated session zone without allocating a setting string for each operation.
    pub(crate) fn time_zone(&self) -> uqa_core::TemporalTimeZone {
        TIME_ZONE.read(self, |setting| {
            uqa_core::TemporalTimeZone::named(setting).expect("validated session TimeZone")
        })
    }

    pub(crate) fn time_zone_abbreviations(&self) -> uqa_core::TimeZoneAbbreviations {
        let set = ABBREVIATIONS.read(self, |setting| {
            uqa_core::TimeZoneAbbreviationSet::from_setting(setting)
                .expect("validated abbreviation set")
        });
        TIME_ZONE.read(self, |name| {
            uqa_core::TimeZoneAbbreviations::new(set, name).expect("validated session TimeZone")
        })
    }

    /// Borrow the validated interval setting without allocating a SHOW result for each converted value.
    pub(crate) fn interval_style(&self) -> uqa_core::TemporalIntervalStyle {
        INTERVAL_STYLE.read(self, |setting| {
            uqa_sql::semantics::parameters::intervalstyle::style(setting)
                .expect("validated session IntervalStyle")
        })
    }

    /// The setting of the ordinary parameter `name` in base units: the session's own, the effective login setting, the engine's default or the boot value.
    pub(crate) fn setting(&self, name: &str) -> String {
        let definition = find_parameter(name).expect("the engine defines the parameter");
        if let Some(setting) = self
            .state
            .read()
            .session_vars
            .get(&setting_key(definition.name))
        {
            return setting.clone();
        }
        self.reset_setting(definition)
    }

    /// The setting `RESET` restores: the effective login setting, the engine's default or the boot value.
    pub(crate) fn reset_setting(&self, definition: &ParameterDefinition) -> String {
        if let Some((setting, _)) = self.parameters.lock().startup_setting(definition.name) {
            return setting.to_string();
        }
        engine_default(definition).map_or_else(|| definition.boot_setting(), str::to_string)
    }
}

impl SessionExecutionView<'_> {
    /// What `name` refers to: a defined parameter, or an existing placeholder. A parameter of a library the session has not loaded is a placeholder until the library loads.
    pub(crate) fn resolve_parameter(&self, name: &str) -> Option<SessionParameter> {
        let registry = self.session.parameters.lock();
        if let Some(definition) = find_parameter(name) {
            if definition
                .library
                .is_none_or(|library| registry.library_loaded(library))
            {
                return Some(SessionParameter::Defined(definition));
            }
        }
        registry
            .placeholder(name)
            .map(|name| SessionParameter::Placeholder(name.to_string()))
    }

    pub(crate) fn parameter_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, SQLError> {
        control.check()?;
        let registry = self.session.parameters.lock();
        if let Some(definition) = find_parameter(name) {
            if definition
                .library
                .is_none_or(|library| registry.library_loaded(library))
            {
                return Ok(control.copy_text(definition.name)?);
            }
        }
        if let Some(name) = registry.placeholder_with_control(name, control)? {
            return Ok(control.copy_text(name)?);
        }
        Err(SQLError::Routine {
            sqlstate: "42704".into(),
            message: control
                .format(format_args!(
                    "unrecognized configuration parameter \"{name}\""
                ))?
                .into_parts()
                .0,
        })
    }

    /// The setting `RESET` restores: the effective login setting, the engine's default or the boot value.
    pub(crate) fn reset_setting(&self, definition: &ParameterDefinition) -> String {
        self.session.reset_setting(definition)
    }

    /// The setting `definition` holds in base units, with where it came from.
    pub(crate) fn parameter_setting(
        &self,
        definition: &ParameterDefinition,
    ) -> (String, &'static str) {
        if let Some((setting, assigned)) = self.transaction_parameter_setting(definition.behavior) {
            return (setting, if assigned { "session" } else { "override" });
        }
        let state = self.session.state.read();
        match definition.behavior {
            ParameterBehavior::Role => {
                return (state.authorization.show_role().to_owned(), "default")
            }
            ParameterBehavior::SessionAuthorization => {
                return (state.authorization.session().name.clone(), "default");
            }
            ParameterBehavior::IsSuperuser => {
                let outer = RoleReference::Bound(state.authorization.outer().clone());
                let superuser = role_is_superuser(&self.durable.roles.read(), &outer);
                return (if superuser { "on" } else { "off" }.into(), "default");
            }
            _ => {}
        }
        if let Some(setting) = state.session_vars.get(&setting_key(definition.name)) {
            return (setting.clone(), "session");
        }
        drop(state);
        if let Some((setting, source)) = self
            .session
            .parameters
            .lock()
            .startup_setting(definition.name)
        {
            return (setting.to_string(), source.name());
        }
        (self.reset_setting(definition), "default")
    }

    /// The setting of a placeholder, empty until the session assigns one.
    pub(crate) fn placeholder_setting(&self, name: &str) -> String {
        if let Some(setting) = self
            .session
            .state
            .read()
            .session_vars
            .get(&setting_key(name))
        {
            return setting.clone();
        }
        self.session
            .parameters
            .lock()
            .startup_setting(name)
            .map_or_else(String::new, |(value, _)| value.to_owned())
    }

    /// The canonical name of the parameter `name` refers to and its value as `SHOW` reports it.
    pub(crate) fn show_parameter(&self, name: &str) -> Result<(String, String), SQLError> {
        match self.resolve_parameter(name) {
            Some(SessionParameter::Defined(definition)) => {
                let (setting, _) = self.parameter_setting(definition);
                Ok((
                    definition.name.to_string(),
                    show_setting(definition, &setting),
                ))
            }
            Some(SessionParameter::Placeholder(name)) => {
                let setting = self.placeholder_setting(&name);
                Ok((name, setting))
            }
            None => Err(unrecognized_parameter(name)),
        }
    }

    pub(crate) fn show_variable(&self, name: &str) -> Result<String, SQLError> {
        self.show_parameter(name).map(|(_, value)| value)
    }

    /// The value `current_setting(name)` returns, or `None` for a name nothing defines.
    pub(crate) fn runtime_parameter(&self, name: &str) -> Option<String> {
        self.show_parameter(name).ok().map(|(_, value)| value)
    }

    pub(crate) fn explain_settings(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        uqa_core::memory::Produced<uqa_sql::semantics::parameters::explain::ExplainSettings>,
        SQLError,
    > {
        uqa_sql::semantics::parameters::explain::capture(
            &|definition, control| {
                let registry = self.session.parameters.lock();
                if definition
                    .library
                    .is_some_and(|library| !registry.library_loaded(library))
                {
                    return Ok(None);
                }
                drop(registry);
                let memory = control.reserve(definition.name.len())?;
                let key = control.finish(setting_key(definition.name), memory)?;
                if let Some(setting) = self.session.state.read().session_vars.get(key.as_str()) {
                    return Ok(Some(control.copy_text(setting)?));
                }
                if let Some(setting) = self
                    .session
                    .parameters
                    .lock()
                    .startup_setting_with_control(definition.name, control)?
                {
                    return Ok(Some(control.copy_text(setting)?));
                }
                Ok(Some(if let Some(setting) = engine_default(definition) {
                    control.copy_text(setting)?
                } else {
                    definition.boot_setting_with_control(control)?
                }))
            },
            control,
        )
    }

    /// Every parameter that `SHOW ALL` and `pg_settings` report, in name order: the defined parameters other than hidden ones, with those of the libraries the session has loaded.
    pub(crate) fn parameter_settings(&self) -> Vec<ParameterSetting> {
        parameter_definitions()
            .iter()
            .filter(|definition| !definition.has_flag(ParameterFlags::NO_SHOW_ALL))
            .filter(|definition| {
                matches!(
                    self.resolve_parameter(definition.name),
                    Some(SessionParameter::Defined(_))
                )
            })
            .map(|definition| {
                let (setting, source) = self.parameter_setting(definition);
                ParameterSetting {
                    definition,
                    setting,
                    reset_setting: self.reset_setting(definition),
                    source,
                }
            })
            .collect()
    }
}
