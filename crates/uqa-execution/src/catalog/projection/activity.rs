//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `pg_stat_get_activity` and its session and transport views share one permission-filtered status record.

use crate::catalog::{
    activity::{BackendActivity, ClientConnection, ClientPeer},
    context::CatalogContext,
    CatalogReadView,
};
use std::collections::HashMap;
use uqa_core::{catalog_role::PredefinedRole, TemporalValue, Value};
use uqa_sql::{
    catalog::{
        backend_activity::{ActivityView, Field, ViewColumn, ALL_FIELDS},
        roles::{identity::RoleSubject, role_inherits},
        wait_events::BackendWait,
    },
    ResultRow, SQLError,
};

struct Status {
    pid: i32,
    backend: BackendActivity,
    details: bool,
    wait: Option<BackendWait>,
}

fn timestamp(micros: i64) -> Value {
    Value::Temporal(TemporalValue::TimestampTz {
        postgres_micros: micros - uqa_core::POSTGRES_EPOCH_MICROS,
    })
}

fn text(value: &str) -> Value {
    Value::Str(value.to_owned())
}

impl Status {
    fn client(&self) -> Option<&ClientConnection> {
        self.backend
            .status
            .connection
            .client()
            .filter(|_| self.details)
    }

    fn field(&self, field: Field) -> Value {
        use Field as F;
        let backend = &self.backend;
        let command = &backend.status.command;
        let client = self.client();
        let ssl = client.and_then(|client| client.ssl.as_ref());
        match field {
            F::DatabaseOID => backend
                .status
                .connection
                .database()
                .map_or(Value::Null, |(oid, _)| Value::Int(oid)),
            F::PID => Value::Int(i64::from(self.pid)),
            F::UserOID => backend
                .status
                .authenticated
                .map_or(Value::Null, |role| Value::Int(role.oid)),
            F::ApplicationName => text(&backend.application_name),
            F::BackendXID => backend
                .transaction_id
                .map_or(Value::Null, |xid| Value::Int(i64::from(xid))),
            F::BackendXmin => backend
                .snapshot_xmin
                .map_or(Value::Null, |xmin| Value::Int(i64::from(xmin))),
            F::Query if !self.details => text("<insufficient privilege>"),
            _ if !self.details => Value::Null,
            F::State => text(command.state.name()),
            F::Query => text(&command.query),
            F::WaitEventType => self.wait.map_or(Value::Null, |wait| text(wait.names().0)),
            F::WaitEvent => self.wait.map_or(Value::Null, |wait| text(wait.names().1)),
            F::TransactionStart => command.transaction_start.map_or(Value::Null, timestamp),
            F::QueryStart => command.query_start.map_or(Value::Null, timestamp),
            F::BackendStart => timestamp(backend.status.backend_start),
            F::StateChange => command.state_change.map_or(Value::Null, timestamp),
            F::ClientAddress => match client.map(|c| &c.peer) {
                Some(ClientPeer::TCP { peer, .. }) => Value::Str(peer.ip().to_string()),
                _ => Value::Null,
            },
            F::ClientHostname => match client.map(|c| &c.peer) {
                Some(ClientPeer::TCP {
                    hostname: Some(hostname),
                    ..
                }) => text(hostname),
                _ => Value::Null,
            },
            F::ClientPort => client.map_or(Value::Null, |c| {
                Value::Int(match &c.peer {
                    ClientPeer::Local => -1,
                    ClientPeer::TCP { peer, .. } => i64::from(peer.port()),
                })
            }),
            F::BackendType => text(backend.status.connection.backend_type()),
            F::SSL => Value::Bool(ssl.is_some()),
            F::SSLVersion => ssl.map_or(Value::Null, |ssl| text(&ssl.version)),
            F::SSLCipher => ssl.map_or(Value::Null, |ssl| text(&ssl.cipher)),
            F::SSLBits => ssl.map_or(Value::Null, |ssl| Value::Int(i64::from(ssl.bits))),
            F::SSLClientDN => ssl
                .and_then(|ssl| ssl.client_dn.as_deref())
                .map_or(Value::Null, text),
            F::SSLClientSerial => ssl
                .and_then(|ssl| ssl.client_serial.clone())
                .map_or(Value::Null, Value::Decimal),
            F::SSLIssuerDN => ssl
                .and_then(|ssl| ssl.issuer_dn.as_deref())
                .map_or(Value::Null, text),
            F::GSSAuthenticated => Value::Bool(client.is_some_and(|c| c.gssapi.authenticated)),
            F::GSSPrincipal => client
                .and_then(|c| c.gssapi.principal.as_deref())
                .map_or(Value::Null, text),
            F::GSSEncrypted => Value::Bool(client.is_some_and(|c| c.gssapi.encrypted)),
            F::GSSDelegation => Value::Bool(client.is_some_and(|c| c.gssapi.credentials_delegated)),
            F::LeaderPID | F::QueryID => Value::Null,
        }
    }
}

pub(super) fn can_read_details<'a>(
    context: &CatalogContext<'_>,
    catalog: &'a CatalogReadView,
) -> impl Fn(Option<uqa_core::catalog_role::RoleIdentity>) -> bool + 'a {
    let definitions = &catalog.snapshot().definitions;
    let current = context.current_role();
    let inherits = move |role| role_inherits(&definitions.roles, definitions, &current, &role);
    let all = inherits(PredefinedRole::READ_ALL_STATS.identity);
    move |role| all || role.is_some_and(&inherits)
}

fn statuses(
    context: &CatalogContext<'_>,
    catalog: &CatalogReadView,
    pid: Option<i32>,
) -> Result<Vec<Status>, SQLError> {
    let can_read = can_read_details(context, catalog);
    let activity = context
        .locks
        .backend_activity(context.session.backend_session_id())?;
    let waits: HashMap<_, _> = context
        .locks
        .observed_locks()?
        .into_iter()
        .filter(|lock| lock.wait_started.is_some())
        .map(|lock| (lock.pid, lock.target.wait_event()))
        .collect();
    activity
        .iter()
        .filter(|record| pid.is_none_or(|pid| pid == record.pid))
        .map(|record| {
            let backend = &record.activity;
            let details = can_read(backend.status.authenticated);
            let wait = if details {
                record.wait_event(context.locks, waits.get(&record.pid).copied())?
            } else {
                None
            };
            Ok(Status {
                pid: record.pid,
                backend: backend.clone(),
                details,
                wait,
            })
        })
        .collect()
}

pub fn stream(
    context: &CatalogContext<'_>,
    pid: Option<i32>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    let statuses = statuses(context, &context.catalog_read_view(), pid)?;
    Ok(crate::SQLRowStream::new(statuses.into_iter().map(
        |status| {
            Ok(crate::PhysicalRow::from_values(
                ALL_FIELDS
                    .iter()
                    .map(|&field| status.field(field))
                    .collect(),
            ))
        },
    )))
}

pub(super) fn rows(
    projection: super::CatalogProjection<'_, '_>,
    relation: super::VirtualRelation,
) -> Result<Vec<ResultRow>, SQLError> {
    let super::CatalogProjection {
        context, catalog, ..
    } = projection;
    let view = relation.activity_view().expect("activity relation");
    let statuses = statuses(context, catalog, None)?;
    Ok(statuses
        .into_iter()
        .filter(|status| view == ActivityView::Activity || status.client().is_some())
        .map(|status| {
            super::helpers::rows::row(view.columns().iter().map(|&column| {
                let value = match column {
                    ViewColumn::Output(field) | ViewColumn::Alias(field, _) => status.field(field),
                    ViewColumn::DatabaseName => status
                        .backend
                        .status
                        .connection
                        .database()
                        .map_or(Value::Null, |(_, name)| text(name)),
                    ViewColumn::UserName => status
                        .backend
                        .status
                        .authenticated
                        .and_then(|id| id.role_definition(&catalog.snapshot().definitions.roles))
                        .map_or(Value::Null, |role| text(&role.name)),
                };
                (column.name(), value)
            }))
        })
        .collect())
}
