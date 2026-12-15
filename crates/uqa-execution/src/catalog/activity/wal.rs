//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Transport-independent observations published by a host's WAL workers.
//! Times are Unix microseconds, lag values are durations, and positions
//! refer to the indicated producer's log.

use super::ClientConnection;
use serde::{Deserialize, Serialize};
use std::{
    num::{NonZeroI32, NonZeroU32, TryFromIntError},
    sync::Arc,
    time::Duration,
};
use uqa_core::{replication_slot::SlotName, LogSequenceNumber};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WALSenderState {
    #[default]
    Startup,
    Catchup,
    Streaming,
    Stopping,
}

impl WALSenderState {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Catchup => "catchup",
            Self::Streaming => "streaming",
            Self::Stopping => "stopping",
        }
    }
}

/// The positive `PostgreSQL` integer assigned to a synchronous standby.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NonZeroU32")]
pub struct WALSyncPriority(NonZeroI32);

impl TryFrom<NonZeroU32> for WALSyncPriority {
    type Error = TryFromIntError;

    fn try_from(value: NonZeroU32) -> Result<Self, Self::Error> {
        NonZeroI32::try_from(value).map(Self)
    }
}

impl WALSyncPriority {
    pub const fn get(self) -> i32 {
        self.0.get()
    }
}

/// How the sending backend participates in synchronous replication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WALSyncState {
    #[default]
    Asynchronous,
    Potential(WALSyncPriority),
    Synchronous(WALSyncPriority),
    Quorum(WALSyncPriority),
}

impl WALSyncState {
    pub(crate) const fn fields(self) -> (i32, &'static str) {
        match self {
            Self::Asynchronous => (0, "async"),
            Self::Potential(priority) => (priority.get(), "potential"),
            Self::Synchronous(priority) => (priority.get(), "sync"),
            Self::Quorum(priority) => (priority.get(), "quorum"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WALSenderProgress {
    pub state: WALSenderState,
    pub sent: Option<LogSequenceNumber>,
    pub written: Option<LogSequenceNumber>,
    pub flushed: Option<LogSequenceNumber>,
    pub replayed: Option<LogSequenceNumber>,
    pub write_lag: Option<Duration>,
    pub flush_lag: Option<Duration>,
    pub replay_lag: Option<Duration>,
    pub sync: WALSyncState,
    pub reply_time: Option<i64>,
}

/// The start record identifies a slot even if its name is later reused.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sender {
    pub client: Arc<ClientConnection>,
    pub progress: WALSenderProgress,
    pub(crate) slot: Option<uqa_storage::replication_log::slots::Slot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WALReceiverState {
    #[default]
    Starting,
    Streaming,
    Waiting,
    Restarting,
    Stopping,
}

impl WALReceiverState {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Streaming => "streaming",
            Self::Waiting => "waiting",
            Self::Restarting => "restarting",
            Self::Stopping => "stopping",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WALReceiverProgress {
    pub state: WALReceiverState,
    pub written: Option<LogSequenceNumber>,
    pub flushed: Option<LogSequenceNumber>,
    pub timeline: Option<NonZeroU32>,
    pub last_sent: Option<i64>,
    pub last_received: Option<i64>,
    pub latest_end: Option<LogSequenceNumber>,
    pub latest_end_time: Option<i64>,
}

/// Only public connection attributes enter the activity registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WALReceiverSource {
    pub host: String,
    pub port: u16,
    pub slot: Option<SlotName>,
    pub start: LogSequenceNumber,
    pub timeline: NonZeroU32,
}

impl WALReceiverSource {
    pub(crate) fn connection_info(&self) -> String {
        let host = self.host.replace('\\', "\\\\").replace('\'', "\\'");
        format!("host='{host}' port={}", self.port)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receiver {
    pub source: Arc<WALReceiverSource>,
    pub progress: WALReceiverProgress,
}
