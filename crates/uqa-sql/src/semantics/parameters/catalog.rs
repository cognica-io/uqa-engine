//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The configuration parameters the engine defines, with the types, bounds, contexts and descriptions of `PostgreSQL` 18's `guc_tables.c`, in the case-insensitive name order of `SHOW ALL`.

use super::definition::{
    EnumOption, ParameterBehavior, ParameterContext, ParameterDefinition, ParameterFlags,
    ParameterKind,
};
use super::statistics::{FunctionTracking, StatisticsFetch};
use super::units::ParameterUnit;
use super::SettingName;
use std::sync::LazyLock;

pub const MAINTENANCE_WORK_MEM_SETTING: &str = "maintenance_work_mem";
pub const DEFAULT_STATISTICS_TARGET_SETTING: &str = "default_statistics_target";
pub const ANALYZE_THRESHOLD_SETTING: &str = "autovacuum_analyze_threshold";
pub const ANALYZE_SCALE_FACTOR_SETTING: &str = "autovacuum_analyze_scale_factor";
const AUTOMATIC_VACUUMING: &str = "Vacuuming / Automatic Vacuuming";
pub const DEFAULT_TABLESPACE_SETTING: &str = "default_tablespace";
pub const EVENT_TRIGGERS_SETTING: &str = "event_triggers";
pub const DEFAULT_TABLE_ACCESS_METHOD_SETTING: &str = "default_table_access_method";
pub const ROW_SECURITY_SETTING: &str = "row_security";
pub const ROW_SECURITY_DEFAULT: bool = true;
pub const TRACK_COUNTS_SETTING: &str = "track_counts";
pub const TRACK_COUNTS_DEFAULT: bool = true;
pub const TRACK_ACTIVITIES_SETTING: &str = "track_activities";
pub const TRACK_ACTIVITIES_DEFAULT: bool = true;
pub const MAX_PREPARED_TRANSACTIONS_SETTING: &str = "max_prepared_transactions";
pub const DEFAULT_MAX_PREPARED_TRANSACTIONS: i32 = 0;
pub const MAX_REPLICATION_SLOTS_SETTING: &str = "max_replication_slots";
pub const MAX_ACTIVE_REPLICATION_ORIGINS_SETTING: &str = "max_active_replication_origins";
pub const DEFAULT_MAX_ACTIVE_REPLICATION_ORIGINS: i32 = 10;
// PostgreSQL limits MAX_BACKENDS to the buffer reference count width (storage/procnumber.h).
const MAX_BACKENDS: i32 = (1 << 18) - 1;
pub const TRACK_ACTIVITY_QUERY_SIZE: i32 = 1024;
pub const TRACK_ACTIVITY_QUERY_SIZE_SETTING: &str = "track_activity_query_size";

const AUTHENTICATION: &str = "Connections and Authentication / Authentication";
const STATEMENT_BEHAVIOR: &str = "Client Connection Defaults / Statement Behavior";
const LOCALE_AND_FORMATTING: &str = "Client Connection Defaults / Locale and Formatting";
const PREVIOUS_VERSIONS: &str = "Version and Platform Compatibility / Previous PostgreSQL Versions";
const PRESET_OPTIONS: &str = "Preset Options";
const CUMULATIVE_STATISTICS: &str = "Statistics / Cumulative Query and Index Statistics";
const TIMEOUT_DISABLED: Option<&str> = Some("0 disables the timeout.");

/// The message levels of `PostgreSQL`'s `elog.h`, which order `client_min_messages`.
pub mod message_levels {
    pub const DEBUG5: u8 = 10;
    pub const DEBUG4: u8 = 11;
    pub const DEBUG3: u8 = 12;
    pub const DEBUG2: u8 = 13;
    pub const DEBUG1: u8 = 14;
    pub const LOG: u8 = 15;
    pub const INFO: u8 = 17;
    pub const NOTICE: u8 = 18;
    pub const WARNING: u8 = 19;
    pub const ERROR: u8 = 21;
}

const BACKSLASH_QUOTE_OPTIONS: &[EnumOption] = &[
    EnumOption::listed("safe_encoding", 2),
    EnumOption::listed("on", 1),
    EnumOption::listed("off", 0),
    EnumOption::hidden("true", 1),
    EnumOption::hidden("false", 0),
    EnumOption::hidden("yes", 1),
    EnumOption::hidden("no", 0),
    EnumOption::hidden("1", 1),
    EnumOption::hidden("0", 0),
];

const CLIENT_MESSAGE_LEVELS: &[EnumOption] = &[
    EnumOption::listed("debug5", message_levels::DEBUG5),
    EnumOption::listed("debug4", message_levels::DEBUG4),
    EnumOption::listed("debug3", message_levels::DEBUG3),
    EnumOption::listed("debug2", message_levels::DEBUG2),
    EnumOption::listed("debug1", message_levels::DEBUG1),
    EnumOption::hidden("debug", message_levels::DEBUG2),
    EnumOption::listed("log", message_levels::LOG),
    EnumOption::hidden("info", message_levels::INFO),
    EnumOption::listed("notice", message_levels::NOTICE),
    EnumOption::listed("warning", message_levels::WARNING),
    EnumOption::listed("error", message_levels::ERROR),
];

const ISOLATION_LEVELS: &[EnumOption] = &[
    EnumOption::listed("serializable", 3),
    EnumOption::listed("repeatable read", 2),
    EnumOption::listed("read committed", 1),
    EnumOption::listed("read uncommitted", 0),
];

const PLAN_CACHE_MODES: &[EnumOption] = &[
    EnumOption::listed("auto", 0),
    EnumOption::listed("force_generic_plan", 1),
    EnumOption::listed("force_custom_plan", 2),
];

/// The values of `plpgsql.variable_conflict`, as `plpgsql_variable_conflict` lists them.
const VARIABLE_CONFLICTS: &[EnumOption] = &[
    EnumOption::listed("error", 0),
    EnumOption::listed("use_variable", 1),
    EnumOption::listed("use_column", 2),
];
const REPLICATION_ROLES: &[EnumOption] = &[
    EnumOption::listed("origin", 0),
    EnumOption::listed("replica", 1),
    EnumOption::listed("local", 2),
];

const XML_OPTIONS: &[EnumOption] = &[
    EnumOption::listed("content", 1),
    EnumOption::listed("document", 0),
];

const INTERVAL_STYLES: &[EnumOption] = &[
    EnumOption::listed("postgres", 0),
    EnumOption::listed("postgres_verbose", 1),
    EnumOption::listed("sql_standard", 2),
    EnumOption::listed("iso_8601", 3),
];

/// The version the engine reports as `server_version_num`.
pub const SERVER_VERSION_NUM: i32 = 180_000;

const fn define(
    name: &'static str,
    kind: ParameterKind,
    context: ParameterContext,
    category: &'static str,
    short_desc: &'static str,
    extra_desc: Option<&'static str>,
    flags: ParameterFlags,
) -> ParameterDefinition {
    ParameterDefinition {
        name,
        behavior: ParameterBehavior::Plain,
        kind,
        context,
        category,
        short_desc,
        extra_desc,
        flags,
        library: None,
    }
}

/// Logical apply sessions default to asynchronous commit. Retain the option's
/// original spelling in the subscription and validate it as a session setting.
pub const SUBSCRIPTION_COMMIT_DEFAULT: &str = "off";
pub const SYNCHRONOUS_COMMIT: ParameterDefinition = {
    #[repr(u8)]
    enum Level {
        Off,
        Local,
        RemoteWrite,
        On,
        RemoteApply,
    }
    define(
        "synchronous_commit",
        enumerated(
            Level::On as u8,
            &[
                EnumOption::listed("local", Level::Local as u8),
                EnumOption::listed("remote_write", Level::RemoteWrite as u8),
                EnumOption::listed("remote_apply", Level::RemoteApply as u8),
                EnumOption::listed("on", Level::On as u8),
                EnumOption::listed(SUBSCRIPTION_COMMIT_DEFAULT, Level::Off as u8),
                EnumOption::hidden("true", Level::On as u8),
                EnumOption::hidden("false", Level::Off as u8),
                EnumOption::hidden("yes", Level::On as u8),
                EnumOption::hidden("no", Level::Off as u8),
                EnumOption::hidden("1", Level::On as u8),
                EnumOption::hidden("0", Level::Off as u8),
            ],
        ),
        ParameterContext::User,
        "Write-Ahead Log / Settings",
        "Sets the current transaction's synchronization level.",
        None,
        ParameterFlags::NONE,
    )
};

const fn timeout(name: &'static str, short_desc: &'static str) -> ParameterDefinition {
    define(
        name,
        ParameterKind::Integer {
            boot: 0,
            min: 0,
            max: i32::MAX,
            unit: Some(ParameterUnit::Milliseconds),
        },
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        short_desc,
        TIMEOUT_DISABLED,
        ParameterFlags::NONE,
    )
}

const fn boolean(boot: bool) -> ParameterKind {
    ParameterKind::Bool { boot }
}

const fn string(boot: &'static str) -> ParameterKind {
    ParameterKind::String { boot: Some(boot) }
}

const fn enumerated(boot: u8, options: &'static [EnumOption]) -> ParameterKind {
    ParameterKind::Enum { boot, options }
}

const NO_RESET: ParameterFlags = ParameterFlags::NO_RESET.union(ParameterFlags::NO_RESET_ALL);
const AUTHORIZATION: ParameterFlags = ParameterFlags::IS_NAME
    .union(ParameterFlags::NO_SHOW_ALL)
    .union(ParameterFlags::NO_RESET_ALL);

const DECLARATIONS: &[ParameterDefinition] = &[
    define(
        "application_name",
        string(""),
        ParameterContext::User,
        "Reporting and Logging / What to Log",
        "Sets the application name to be reported in statistics and logs.",
        None,
        ParameterFlags::IS_NAME.union(ParameterFlags::REPORT),
    ).with_behavior(ParameterBehavior::ApplicationName),
    define(
        "autovacuum",
        boolean(uqa_core::catalog_statistics::AUTOMATIC_ANALYZE_ENABLED),
        ParameterContext::Reload,
        AUTOMATIC_VACUUMING,
        "Starts the autovacuum subprocess.",
        None,ParameterFlags::NONE,
    ),
    define(
        ANALYZE_SCALE_FACTOR_SETTING,
        ParameterKind::Real{boot:uqa_core::catalog_statistics::ANALYZE_SCALE_FACTOR,min:0.0,max:uqa_core::catalog_statistics::MAX_ANALYZE_SCALE_FACTOR},
        ParameterContext::Reload,AUTOMATIC_VACUUMING,
        "Number of tuple inserts, updates, or deletes prior to analyze as a fraction of reltuples.",
        None,ParameterFlags::NONE,
    ),
    define(
        ANALYZE_THRESHOLD_SETTING,
        ParameterKind::Integer{boot:uqa_core::catalog_statistics::ANALYZE_THRESHOLD,min:0,max:i32::MAX,unit:None},
        ParameterContext::Reload,AUTOMATIC_VACUUMING,
        "Minimum number of tuple inserts, updates, or deletes prior to analyze.",
        None,ParameterFlags::NONE,
    ),
    define(
        "backslash_quote",
        enumerated(2, BACKSLASH_QUOTE_OPTIONS),
        ParameterContext::User,
        PREVIOUS_VERSIONS,
        "Sets whether \"\\'\" is allowed in string literals.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        "check_function_bodies",
        boolean(true),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Check routine bodies during CREATE FUNCTION and CREATE PROCEDURE.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        "client_encoding",
        string("SQL_ASCII"),
        ParameterContext::User,
        LOCALE_AND_FORMATTING,
        "Sets the client's character set encoding.",
        None,
        ParameterFlags::IS_NAME.union(ParameterFlags::REPORT),
    ).with_behavior(ParameterBehavior::ClientEncoding),
    define(
        "client_min_messages",
        enumerated(message_levels::NOTICE, CLIENT_MESSAGE_LEVELS),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the message levels that are sent to the client.",
        Some("Each level includes all the levels that follow it. The later the level, the fewer messages are sent."),
        ParameterFlags::NONE,
    ).with_behavior(ParameterBehavior::ClientMinMessages),
    define(
        "DateStyle",
        string("ISO, MDY"),
        ParameterContext::User,
        LOCALE_AND_FORMATTING,
        "Sets the display format for date and time values.",
        Some("Also controls interpretation of ambiguous date inputs."),
        ParameterFlags::LIST_INPUT.union(ParameterFlags::REPORT),
    ).with_behavior(ParameterBehavior::DateStyle),
    define(
        DEFAULT_TABLE_ACCESS_METHOD_SETTING,
        string(crate::catalog::access_methods::HEAP.name),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the default table access method for new tables.",
        None,
        ParameterFlags::IS_NAME,
    ).with_behavior(ParameterBehavior::DefaultTableAccessMethod),
    define(
        DEFAULT_TABLESPACE_SETTING,
        string(""),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the default tablespace to create tables and indexes in.",
        Some("An empty string means use the database's default tablespace."),
        ParameterFlags::IS_NAME,
    ).with_behavior(ParameterBehavior::DefaultTablespace),
    define(
        DEFAULT_STATISTICS_TARGET_SETTING,
        ParameterKind::Integer{boot:crate::schema::statistics::DEFAULT_TARGET as i32,min:1,max:crate::schema::statistics::MAX_TARGET as i32,unit:None},
        ParameterContext::User,"Query Tuning / Other Planner Options",
        "Sets the default statistics target.",
        Some("This applies to table columns that have not had a column-specific target set via ALTER TABLE SET STATISTICS."),ParameterFlags::NONE,
    ),
    define(
        "default_transaction_deferrable",
        boolean(false),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the default deferrable status of new transactions.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        "default_transaction_isolation",
        enumerated(1, ISOLATION_LEVELS),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the transaction isolation level of each new transaction.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        "default_transaction_read_only",
        boolean(false),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the default read-only status of new transactions.",
        None,
        ParameterFlags::REPORT,
    ),
    define(
        "default_with_oids",
        boolean(false),
        ParameterContext::User,
        PREVIOUS_VERSIONS,
        "WITH OIDS is no longer supported; this can only be false.",
        None,
        ParameterFlags::NO_SHOW_ALL,
    ).with_behavior(ParameterBehavior::DefaultWithOIDs),
    define(
        "enable_indexonlyscan",
        boolean(true),
        ParameterContext::User,
        "Query Tuning / Planner Method Configuration",
        "Enables the planner's use of index-only-scan plans.",
        None,
        ParameterFlags::EXPLAIN,
    ),
    define(
        "escape_string_warning",
        boolean(true),
        ParameterContext::User,
        PREVIOUS_VERSIONS,
        "Warn about backslash escapes in ordinary string literals.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        EVENT_TRIGGERS_SETTING,
        boolean(true),
        ParameterContext::Superuser,
        STATEMENT_BEHAVIOR,
        "Enables event triggers.",
        Some("When enabled, event triggers will fire for all applicable statements."),
        ParameterFlags::NONE,
    ),
    timeout(
        "idle_in_transaction_session_timeout",
        "Sets the maximum allowed idle time between queries, when in a transaction.",
    ).with_behavior(ParameterBehavior::IdleDeadline),
    timeout(
        "idle_session_timeout",
        "Sets the maximum allowed idle time between queries, when not in a transaction.",
    ).with_behavior(ParameterBehavior::IdleDeadline),
    define(
        "in_hot_standby",
        boolean(false),
        ParameterContext::Internal,
        PRESET_OPTIONS,
        "Shows whether hot standby is currently active.",
        None,
        ParameterFlags::REPORT,
    ),
    define(
        "integer_datetimes",
        boolean(true),
        ParameterContext::Internal,
        PRESET_OPTIONS,
        "Shows whether datetimes are integer based.",
        None,
        ParameterFlags::REPORT,
    ),
    define(
        "IntervalStyle",
        enumerated(0, INTERVAL_STYLES),
        ParameterContext::User,
        LOCALE_AND_FORMATTING,
        "Sets the display format for interval values.",
        None,
        ParameterFlags::REPORT,
    ).with_behavior(ParameterBehavior::IntervalStyle),
    define(
        "is_superuser",
        boolean(false),
        ParameterContext::Internal,
        PRESET_OPTIONS,
        "Shows whether the current user is a superuser.",
        None,
        ParameterFlags::REPORT
            .union(ParameterFlags::NO_SHOW_ALL)
            .union(ParameterFlags::NO_RESET_ALL),
    ).with_behavior(ParameterBehavior::IsSuperuser),
    define(
        "lo_compat_privileges", boolean(false), ParameterContext::Superuser, PREVIOUS_VERSIONS,
        "Enables backward compatibility mode for privilege checks on large objects.",
        Some("Skips privilege checks when reading or modifying large objects, for compatibility with PostgreSQL releases prior to 9.0."),
        ParameterFlags::NONE,
    ),
    timeout(
        "lock_timeout",
        "Sets the maximum allowed duration of any wait for a lock.",
    ).with_behavior(ParameterBehavior::LockTimeout),
    define(
        MAINTENANCE_WORK_MEM_SETTING,
        ParameterKind::Integer { boot: 65_536, min: 64, max: i32::MAX, unit: Some(ParameterUnit::Kilobytes) },
        ParameterContext::User,
        "Resource Usage / Memory",
        "Sets the maximum memory to be used for maintenance operations.",
        Some("This includes operations such as VACUUM and CREATE INDEX."),
        ParameterFlags::NONE,
    ),
    define(
        MAX_PREPARED_TRANSACTIONS_SETTING,
        ParameterKind::Integer { boot: DEFAULT_MAX_PREPARED_TRANSACTIONS, min: 0, max: MAX_BACKENDS, unit: None },
        ParameterContext::Postmaster,
        "Resource Usage / Memory",
        "Sets the maximum number of simultaneously prepared transactions.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        MAX_REPLICATION_SLOTS_SETTING,
        ParameterKind::Integer { boot: uqa_core::replication_slot::DEFAULT_MAX_REPLICATION_SLOTS as i32, min: 0, max: MAX_BACKENDS, unit: None },
        ParameterContext::Postmaster,
        "Replication / Sending Servers",
        "Sets the maximum number of simultaneously defined replication slots.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        MAX_ACTIVE_REPLICATION_ORIGINS_SETTING,
        ParameterKind::Integer { boot: DEFAULT_MAX_ACTIVE_REPLICATION_ORIGINS, min: 0, max: MAX_BACKENDS, unit: None },
        ParameterContext::Postmaster,
        "Replication / Subscribers",
        "Sets the maximum number of active replication origins.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        "md5_password_warnings", boolean(true), ParameterContext::User, AUTHENTICATION,
        "Enables deprecation warnings for MD5 passwords.", None, ParameterFlags::NONE,
    ),
    define(
        "password_encryption", enumerated(1, &[EnumOption::listed("md5", 0), EnumOption::listed("scram-sha-256", 1)]),
        ParameterContext::User, AUTHENTICATION, "Chooses the algorithm for encrypting passwords.", None, ParameterFlags::NONE,
    ),
    define(
        "plan_cache_mode",
        enumerated(0, PLAN_CACHE_MODES),
        ParameterContext::User,
        "Query Tuning / Other Planner Options",
        "Controls the planner's selection of custom or generic plan.",
        Some("Prepared statements can have custom and generic plans, and the planner will attempt to choose which is better.  This can be set to override the default behavior."),
        ParameterFlags::EXPLAIN,
    ),
    ParameterDefinition {
        library: Some("plpgsql"),
        ..define(
            "plpgsql.check_asserts",
            boolean(true),
            ParameterContext::User,
            "Customized Options",
            "Perform checks given in ASSERT statements.",
            None,
            ParameterFlags::NONE,
        )
    },
    ParameterDefinition {
        library: Some("plpgsql"),
        ..define(
            "plpgsql.variable_conflict",
            enumerated(0, VARIABLE_CONFLICTS),
            ParameterContext::Superuser,
            "Customized Options",
            "Sets handling of conflicts between PL/pgSQL variable names and table column names.",
            None,
            ParameterFlags::NONE,
        )
    },
    define(
        "role",
        string("none"),
        ParameterContext::User,
        "Ungrouped",
        "Sets the current role.",
        None,
        AUTHORIZATION,
    ).with_behavior(ParameterBehavior::Role),
    define(
        ROW_SECURITY_SETTING,
        boolean(ROW_SECURITY_DEFAULT),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Enables row security.",
        Some("When enabled, row security will be applied to all users."),
        ParameterFlags::NONE,
    ).with_behavior(ParameterBehavior::RowSecurity),
    define(
        "scram_iterations", ParameterKind::Integer { boot: 4096, min: 1, max: i32::MAX, unit: None },
        ParameterContext::User, AUTHENTICATION, "Sets the iteration count for SCRAM secret generation.", None, ParameterFlags::REPORT,
    ),
    define(
        "search_path",
        string("\"$user\", public"),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the schema search order for names that are not schema-qualified.",
        None,
        ParameterFlags::LIST_INPUT
            .union(ParameterFlags::LIST_QUOTE)
            .union(ParameterFlags::REPORT)
            .union(ParameterFlags::EXPLAIN),
    ).with_behavior(ParameterBehavior::SearchPath),
    define(
        "server_encoding",
        string("SQL_ASCII"),
        ParameterContext::Internal,
        PRESET_OPTIONS,
        "Shows the server (database) character set encoding.",
        None,
        ParameterFlags::IS_NAME.union(ParameterFlags::REPORT),
    ).with_behavior(ParameterBehavior::ServerEncoding),
    define(
        "server_version",
        string("18.0-uqa"),
        ParameterContext::Internal,
        PRESET_OPTIONS,
        "Shows the server version.",
        None,
        ParameterFlags::REPORT,
    ),
    ParameterDefinition {
        name: "server_version_num",
        behavior:ParameterBehavior::Plain,
        kind: ParameterKind::Integer {
            boot: SERVER_VERSION_NUM,
            min: SERVER_VERSION_NUM,
            max: SERVER_VERSION_NUM,
            unit: None,
        },
        context: ParameterContext::Internal,
        category: PRESET_OPTIONS,
        short_desc: "Shows the server version as an integer.",
        extra_desc: None,
        flags: ParameterFlags::NONE,
        library: None,
    },
    define(
        "session_authorization",
        string(""),
        ParameterContext::User,
        "Ungrouped",
        "Sets the session user name.",
        None,
        AUTHORIZATION.union(ParameterFlags::REPORT),
    ).with_behavior(ParameterBehavior::SessionAuthorization),
    define(
        "session_replication_role",
        enumerated(0, REPLICATION_ROLES),
        ParameterContext::Superuser,
        STATEMENT_BEHAVIOR,
        "Sets the session's behavior for triggers and rewrite rules.",
        None,
        ParameterFlags::NONE,
    ).with_behavior(ParameterBehavior::SessionReplicationRole),
    define(
        "standard_conforming_strings",
        boolean(true),
        ParameterContext::User,
        PREVIOUS_VERSIONS,
        "Causes '...' strings to treat backslashes literally.",
        None,
        ParameterFlags::REPORT,
    ),
    timeout(
        "statement_timeout",
        "Sets the maximum allowed duration of any statement.",
    ),
    define(
        StatisticsFetch::NAME,
        StatisticsFetch::KIND,
        ParameterContext::User,
        CUMULATIVE_STATISTICS,
        "Sets the consistency of accesses to statistics data.",
        None,
        ParameterFlags::NONE,
    ).with_behavior(ParameterBehavior::StatisticsFetch),
    define(
        "TimeZone",
        string("GMT"),
        ParameterContext::User,
        LOCALE_AND_FORMATTING,
        "Sets the time zone for displaying and interpreting time stamps.",
        None,
        ParameterFlags::REPORT,
    ).with_behavior(ParameterBehavior::TimeZone),
    define(
        "timezone_abbreviations",
        ParameterKind::String { boot: None },
        ParameterContext::User,
        LOCALE_AND_FORMATTING,
        "Selects a file of time zone abbreviations.",
        None,
        ParameterFlags::NONE,
    ).with_behavior(ParameterBehavior::TimeZoneAbbreviations),
    define(
        TRACK_ACTIVITIES_SETTING,
        boolean(TRACK_ACTIVITIES_DEFAULT),
        ParameterContext::Superuser,
        CUMULATIVE_STATISTICS,
        "Collects information about executing commands.",
        Some("Enables the collection of information on the currently executing command of each session, along with the time at which that command began execution."),
        ParameterFlags::NONE,
    ),
    define(
        TRACK_ACTIVITY_QUERY_SIZE_SETTING,
        ParameterKind::Integer {
            boot: TRACK_ACTIVITY_QUERY_SIZE,
            min: 100,
            max: 1_048_576,
            unit: Some(ParameterUnit::Bytes),
        },
        ParameterContext::Postmaster,
        CUMULATIVE_STATISTICS,
        "Sets the size reserved for pg_stat_activity.query, in bytes.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        TRACK_COUNTS_SETTING,
        boolean(TRACK_COUNTS_DEFAULT),
        ParameterContext::Superuser,
        CUMULATIVE_STATISTICS,
        "Collects statistics on database activity.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        FunctionTracking::NAME,
        FunctionTracking::KIND,
        ParameterContext::Superuser,
        CUMULATIVE_STATISTICS,
        "Collects function-level statistics on database activity.",
        None,
        ParameterFlags::NONE,
    ),
    define(
        "track_io_timing",
        boolean(false),
        ParameterContext::Superuser,
        CUMULATIVE_STATISTICS,
        "Collects timing statistics for database I/O activity.",
        None,
        ParameterFlags::NONE,
    ).with_behavior(ParameterBehavior::TrackIOTiming),
    define(
        "transaction_deferrable",
        boolean(false),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Whether to defer a read-only serializable transaction until it can be executed with no possible serialization failures.",
        None,
        NO_RESET,
    ).with_behavior(ParameterBehavior::TransactionDeferrable),
    define(
        "transaction_isolation",
        enumerated(1, ISOLATION_LEVELS),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the current transaction's isolation level.",
        None,
        NO_RESET,
    ).with_behavior(ParameterBehavior::TransactionIsolation),
    define(
        "transaction_read_only",
        boolean(false),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets the current transaction's read-only status.",
        None,
        NO_RESET,
    ).with_behavior(ParameterBehavior::TransactionReadOnly),
    timeout(
        "transaction_timeout",
        "Sets the maximum allowed duration of any transaction within a session (not a prepared transaction).",
    ).with_behavior(ParameterBehavior::IdleDeadline),
    ParameterDefinition {
        name: "work_mem",
        behavior:ParameterBehavior::WorkMem,
        kind: ParameterKind::Integer {
            boot: 4096,
            min: 64,
            max: i32::MAX,
            unit: Some(ParameterUnit::Kilobytes),
        },
        context: ParameterContext::User,
        category: "Resource Usage / Memory",
        short_desc: "Sets the maximum memory to be used for query workspaces.",
        extra_desc: Some("This much memory can be used by each internal sort operation and hash table before switching to temporary disk files."),
        flags: ParameterFlags::EXPLAIN,
        library: None,
    },
    define(
        "xmloption",
        enumerated(1, XML_OPTIONS),
        ParameterContext::User,
        STATEMENT_BEHAVIOR,
        "Sets whether XML data in implicit parsing and serialization operations is to be considered as documents or content fragments.",
        None,
        ParameterFlags::NONE,
    ),
];

/// The names that `PostgreSQL` still accepts for renamed parameters (`map_old_guc_names`).
const OLD_NAMES: &[(&str, &str)] = &[
    ("sort_mem", "work_mem"),
    ("vacuum_mem", MAINTENANCE_WORK_MEM_SETTING),
    ("ssl_ecdh_curve", "ssl_groups"),
];

/// Resolve a former configuration name before definition lookup or ACL key folding.
pub fn current_parameter_name(name: &str) -> &str {
    OLD_NAMES
        .iter()
        .find(|(old, _)| old.eq_ignore_ascii_case(name))
        .map_or(name, |(_, current)| *current)
}

/// The shared privilege catalog uses the same ASCII case folding for defined and custom names.
pub fn parameter_key_with_control<'a>(
    name: &'a str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<crate::semantics::names::FoldedName<'a>, uqa_core::ValueRetentionError> {
    crate::semantics::names::lowercase_name_with_control(current_parameter_name(name), control)
}

// Declarations may be grouped by feature. Publish one ordered catalog for
// lookup, session defaults and the rows of SHOW ALL and pg_settings.
static PARAMETERS: LazyLock<[ParameterDefinition; DECLARATIONS.len()]> = LazyLock::new(|| {
    let mut entries = std::array::from_fn(|i| DECLARATIONS[i]);
    entries.sort_unstable_by_key(|entry| SettingName(entry.name));
    entries
});

/// Every parameter the engine defines, in `SHOW ALL` order.
pub fn parameter_definitions() -> &'static [ParameterDefinition] {
    &*PARAMETERS
}

/// The parameter `name` refers to, in any case and under a former name.
pub fn find_parameter(name: &str) -> Option<&'static ParameterDefinition> {
    let definitions = parameter_definitions();
    let name = SettingName(current_parameter_name(name));
    let index = definitions
        .binary_search_by_key(&name, |definition| SettingName(definition.name))
        .ok()?;
    Some(&definitions[index])
}
