//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed output of PostgreSQL's pg_stat_get_activity and the views that select its fields.

use super::{builtin_routines::BuiltinRoutineIdentity, operators::OperandType};
use crate::ColumnType;

pub const ROUTINE: BuiltinRoutineIdentity = BuiltinRoutineIdentity {
    oid: 2022,
    name: "pg_stat_get_activity",
    kind: 'f',
    argument_types: &[OperandType::Int4 as i64],
};

macro_rules! output {
    ($($field:ident => ($name:literal, $oid:ident, $ty:expr)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(usize)]
        pub enum Field { $($field),+ }
        pub const ALL_FIELDS: &[Field] = &[$(Field::$field),+];
        pub const ALL_NAMES: &[&str] = &["pid", $($name),+];
        pub const ALL_OIDS: &[i64] = &[OperandType::Int4 as i64, $(OperandType::$oid as i64),+];
        pub const OUTPUT_TYPES: &[ColumnType] = &[$($ty),+];
        impl Field {
            pub const fn name(self) -> &'static str { ALL_NAMES[1 + self as usize] }
        }
    }
}

use ColumnType::{BigInteger, Boolean, Inet, Integer, Numeric, Oid, Text, TimestampTz, Xid};

output! {
    DatabaseOID => ("datid", Oid, Oid),
    PID => ("pid", Int4, Integer),
    UserOID => ("usesysid", Oid, Oid),
    ApplicationName => ("application_name", Text, Text),
    State => ("state", Text, Text),
    Query => ("query", Text, Text),
    WaitEventType => ("wait_event_type", Text, Text),
    WaitEvent => ("wait_event", Text, Text),
    TransactionStart => ("xact_start", TimestampTz, TimestampTz),
    QueryStart => ("query_start", TimestampTz, TimestampTz),
    BackendStart => ("backend_start", TimestampTz, TimestampTz),
    StateChange => ("state_change", TimestampTz, TimestampTz),
    ClientAddress => ("client_addr", Inet, Inet),
    ClientHostname => ("client_hostname", Text, Text),
    ClientPort => ("client_port", Int4, Integer),
    BackendXID => ("backend_xid", Xid, Xid),
    BackendXmin => ("backend_xmin", Xid, Xid),
    BackendType => ("backend_type", Text, Text),
    SSL => ("ssl", Bool, Boolean),
    SSLVersion => ("sslversion", Text, Text),
    SSLCipher => ("sslcipher", Text, Text),
    SSLBits => ("sslbits", Int4, Integer),
    SSLClientDN => ("ssl_client_dn", Text, Text),
    SSLClientSerial => ("ssl_client_serial", Numeric, Numeric { precision: None, scale: None }),
    SSLIssuerDN => ("ssl_issuer_dn", Text, Text),
    GSSAuthenticated => ("gss_auth", Bool, Boolean),
    GSSPrincipal => ("gss_princ", Text, Text),
    GSSEncrypted => ("gss_enc", Bool, Boolean),
    GSSDelegation => ("gss_delegation", Bool, Boolean),
    LeaderPID => ("leader_pid", Int4, Integer),
    QueryID => ("query_id", Int8, BigInteger),
}

pub const MODES: &[&str] = &{
    let mut modes = ["o"; ALL_NAMES.len()];
    modes[0] = "i";
    modes
};

#[derive(Clone, Copy)]
pub enum ViewColumn {
    Output(Field),
    Alias(Field, &'static str),
    DatabaseName,
    UserName,
}

impl ViewColumn {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Output(field) => field.name(),
            Self::Alias(_, name) => name,
            Self::DatabaseName => "datname",
            Self::UserName => "usename",
        }
    }

    pub const fn ty(self) -> &'static ColumnType {
        match self {
            Self::Output(field) | Self::Alias(field, _) => &OUTPUT_TYPES[field as usize],
            Self::DatabaseName | Self::UserName => const { &ColumnType::Name },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityView {
    Activity,
    SSL,
    GSSAPI,
}

impl ActivityView {
    pub const fn columns(self) -> &'static [ViewColumn] {
        use Field as F;
        use ViewColumn::{Alias, DatabaseName, Output, UserName};
        match self {
            Self::Activity => &[
                Output(F::DatabaseOID),
                DatabaseName,
                Output(F::PID),
                Output(F::LeaderPID),
                Output(F::UserOID),
                UserName,
                Output(F::ApplicationName),
                Output(F::ClientAddress),
                Output(F::ClientHostname),
                Output(F::ClientPort),
                Output(F::BackendStart),
                Output(F::TransactionStart),
                Output(F::QueryStart),
                Output(F::StateChange),
                Output(F::WaitEventType),
                Output(F::WaitEvent),
                Output(F::State),
                Output(F::BackendXID),
                Output(F::BackendXmin),
                Output(F::QueryID),
                Output(F::Query),
                Output(F::BackendType),
            ],
            Self::SSL => &[
                Output(F::PID),
                Output(F::SSL),
                Alias(F::SSLVersion, "version"),
                Alias(F::SSLCipher, "cipher"),
                Alias(F::SSLBits, "bits"),
                Alias(F::SSLClientDN, "client_dn"),
                Alias(F::SSLClientSerial, "client_serial"),
                Alias(F::SSLIssuerDN, "issuer_dn"),
            ],
            Self::GSSAPI => &[
                Output(F::PID),
                Alias(F::GSSAuthenticated, "gss_authenticated"),
                Alias(F::GSSPrincipal, "principal"),
                Alias(F::GSSEncrypted, "encrypted"),
                Alias(F::GSSDelegation, "credentials_delegated"),
            ],
        }
    }
}
