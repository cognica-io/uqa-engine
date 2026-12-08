//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The live backend status consumed by the activity and transport views.

use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, sync::Arc};
use uqa_core::catalog_role::RoleIdentity;

/// Peer information known to the embedding connection manager at authentication.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum ClientPeer {
    #[default]
    Local,
    TCP {
        peer: SocketAddr,
        hostname: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SSLConnection {
    pub version: String,
    pub cipher: String,
    pub bits: i32,
    pub client_dn: Option<String>,
    pub client_serial: Option<uqa_core::DecimalValue>,
    pub issuer_dn: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GSSAPIConnection {
    pub authenticated: bool,
    pub principal: Option<String>,
    pub encrypted: bool,
    pub credentials_delegated: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClientConnection {
    pub peer: ClientPeer,
    pub ssl: Option<SSLConnection>,
    pub gssapi: GSSAPIConnection,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum BackendConnection {
    Client(Arc<ClientConnection>),
    AutomaticAnalyze,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendState {
    Active,
    Idle,
    IdleInTransaction,
    IdleInFailedTransaction,
    Disabled,
}

impl BackendState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Idle => "idle",
            Self::IdleInTransaction => "idle in transaction",
            Self::IdleInFailedTransaction => "idle in transaction (aborted)",
            Self::Disabled => "disabled",
        }
    }

    pub const fn awaits_command(self) -> bool {
        matches!(
            self,
            Self::Idle | Self::IdleInTransaction | Self::IdleInFailedTransaction
        )
    }
}

/// One live session's command. Its SQL text belongs to the outermost client message, including when a routine runs nested SQL.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackendCommand {
    pub state: BackendState,
    pub query: Arc<String>,
    pub query_start: Option<i64>,
    pub transaction_start: Option<i64>,
    pub state_change: Option<i64>,
}

impl BackendCommand {
    pub fn connected(now: i64) -> Self {
        Self {
            state: BackendState::Idle,
            query: Arc::default(),
            query_start: None,
            transaction_start: None,
            state_change: Some(now),
        }
    }

    /// A transition without a new command retains the last query and its start timestamp.
    pub fn report(
        &mut self,
        state: BackendState,
        now: i64,
        transaction_start: Option<i64>,
        query: Option<(&str, usize)>,
    ) {
        self.state = state;
        self.transaction_start = match state {
            BackendState::Disabled | BackendState::IdleInFailedTransaction => None,
            _ => transaction_start,
        };
        if state == BackendState::Disabled {
            self.replace_query("");
            self.query_start = None;
            self.state_change = None;
            return;
        }
        self.state_change = Some(now);
        if let Some((sql, buffer_bytes)) = query {
            // PostgreSQL reserves one byte of the activity buffer for the terminator.
            let mut end = sql.len().min(buffer_bytes.saturating_sub(1));
            while !sql.is_char_boundary(end) {
                end -= 1;
            }
            self.replace_query(&sql[..end]);
            self.query_start = Some(now);
        }
    }

    fn replace_query(&mut self, sql: &str) {
        if let Some(buffer) = Arc::get_mut(&mut self.query) {
            buffer.clear();
            buffer.push_str(sql);
        } else {
            self.query = Arc::new(sql.to_owned());
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackendStatus {
    pub authenticated: Option<RoleIdentity>,
    pub backend_start: i64,
    pub command: BackendCommand,
    pub connection: BackendConnection,
}

#[derive(Clone, Debug)]
pub struct BackendActivity {
    pub status: BackendStatus,
    pub application_name: Arc<str>,
    pub transaction_id: Option<u32>,
    pub snapshot_xmin: Option<u32>,
}

/// The backend registry borrows a live source for each session and drops the registration on disconnect.
pub trait BackendActivitySource: Send + Sync {
    /// Bind a session to the database's cross-process status registration when one exists.
    fn bind_publication(
        &self,
        _publication: Option<Arc<crate::row_locks::BackendActivityPublisher>>,
    ) {
    }

    fn activity(
        &self,
        transaction_id: Option<u32>,
        snapshot_xmin: Option<u32>,
    ) -> Option<BackendActivity>;
    fn wait_event(&self) -> Option<uqa_sql::catalog::wait_events::BackendWait>;
}
