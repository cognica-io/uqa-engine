//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The live backend status consumed by the activity and transport views.

pub mod wal;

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
    PhysicalBackup(Arc<ClientConnection>),
    WALSender(Arc<wal::Sender>),
    WALReceiver(Arc<wal::Receiver>),
}

/// Activity and cumulative I/O use the same backend identities, including
/// the groups for which an embedded database has no running worker.
macro_rules! backend_types {
    ($($variant:ident => $label:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum BackendType { $($variant,)+ }
        impl BackendType {
            pub(crate) const ALL: &'static [Self] = &[$(Self::$variant,)+];
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $label,)+ }
            }
        }
    };
}

backend_types! {
    Client => "client backend",
    AutovacuumLauncher => "autovacuum launcher",
    AutovacuumWorker => "autovacuum worker",
    BackgroundWorker => "background worker",
    WALSender => "walsender",
    SlotSyncWorker => "slotsync worker",
    Standalone => "standalone backend",
    BackgroundWriter => "background writer",
    Checkpointer => "checkpointer",
    IOWorker => "io worker",
    Startup => "startup",
    WALReceiver => "walreceiver",
    WALSummarizer => "walsummarizer",
    WALWriter => "walwriter",
}

impl BackendConnection {
    pub fn database(&self) -> Option<(i64, &'static str)> {
        match self {
            Self::Client(_) | Self::AutomaticAnalyze => Some((
                uqa_sql::catalog::DATABASE_OID,
                uqa_sql::catalog::DATABASE_NAME,
            )),
            Self::PhysicalBackup(_) | Self::WALSender(_) | Self::WALReceiver(_) => None,
        }
    }

    pub fn client(&self) -> Option<&ClientConnection> {
        match self {
            Self::Client(client) | Self::PhysicalBackup(client) => Some(client),
            Self::WALSender(sender) => Some(&sender.client),
            Self::AutomaticAnalyze | Self::WALReceiver(_) => None,
        }
    }

    pub const fn kind(&self) -> BackendType {
        match self {
            Self::Client(_) => BackendType::Client,
            Self::AutomaticAnalyze => BackendType::AutovacuumWorker,
            Self::PhysicalBackup(_) | Self::WALSender(_) => BackendType::WALSender,
            Self::WALReceiver(_) => BackendType::WALReceiver,
        }
    }

    pub const fn backend_type(&self) -> &'static str {
        self.kind().name()
    }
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
    /// The coordination store updates progress independently from the potentially long SQL text.
    #[serde(skip)]
    pub progress: Option<Arc<CommandProgress>>,
    pub state: BackendState,
    pub query: Arc<String>,
    pub query_start: Option<i64>,
    pub transaction_start: Option<i64>,
    pub state_change: Option<i64>,
}

impl BackendCommand {
    pub fn connected(now: i64) -> Self {
        Self {
            progress: None,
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
            self.progress = None;
            self.replace_query("");
            self.query_start = None;
            self.state_change = None;
            return;
        }
        self.state_change = Some(now);
        if let Some((sql, buffer_bytes)) = query {
            self.replace_query(super::display_buffer_text(sql, buffer_bytes));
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

/// One command's progress as captured with the backend status snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandProgress {
    pub command: uqa_sql::catalog::backend_progress::ProgressCommand,
    pub relation: u32,
    pub parameters: [i64; uqa_sql::catalog::backend_progress::PARAMETER_COUNT],
}

impl CommandProgress {
    pub fn new(
        command: uqa_sql::catalog::backend_progress::ProgressCommand,
        relation: u32,
    ) -> Self {
        Self {
            command,
            relation,
            parameters: [0; uqa_sql::catalog::backend_progress::PARAMETER_COUNT],
        }
    }

    pub fn copy(direction: uqa_sql::copy::CopyDirection, target: Option<u32>) -> Self {
        use uqa_sql::catalog::backend_progress::{
            copy::{Parameter, PIPE},
            ProgressCommand,
        };
        let mut progress = Self::new(ProgressCommand::Copy, target.unwrap_or_default());
        progress.parameters[Parameter::Command as usize] = direction.progress_code();
        progress.parameters[Parameter::Type as usize] = PIPE;
        progress
    }

    pub fn received_copy_bytes(&mut self, bytes: usize) {
        use uqa_sql::catalog::backend_progress::copy::Parameter;
        let count = &mut self.parameters[Parameter::BytesProcessed as usize];
        *count = count.wrapping_add((bytes as u64).cast_signed());
    }

    pub fn excluded_copy_row(&mut self) {
        use uqa_sql::catalog::backend_progress::copy::Parameter;
        let count = &mut self.parameters[Parameter::TuplesExcluded as usize];
        *count = count.wrapping_add(1);
    }

    pub fn inserted_copy_rows(&mut self, tuples: u64) {
        use uqa_sql::catalog::backend_progress::copy::Parameter;
        self.parameters[Parameter::TuplesProcessed as usize] = tuples.cast_signed();
    }

    pub fn sent_copy_record(&mut self, bytes: u64, tuples: u64) {
        use uqa_sql::catalog::backend_progress::copy::Parameter;
        self.parameters[Parameter::BytesProcessed as usize] = bytes.cast_signed();
        self.inserted_copy_rows(tuples);
    }
}

/// The backend registry borrows a live source for each session and drops the registration on disconnect.
pub trait BackendActivitySource: Send + Sync {
    /// A lock request from this backend was selected as the victim of a wait cycle.
    fn deadlock_victim(&self) {}

    /// Bind a session to the database's cross-process status registration when one exists.
    fn bind_publication(
        &self,
        _publication: Option<Arc<crate::row_locks::BackendActivityPublisher>>,
    ) -> Result<(), uqa_sql::SQLError> {
        Ok(())
    }

    fn activity(
        &self,
        transaction_id: Option<u32>,
        snapshot_xmin: Option<u32>,
    ) -> Option<BackendActivity>;
    fn wait_event(&self) -> Option<uqa_sql::catalog::wait_events::BackendWait>;
}
