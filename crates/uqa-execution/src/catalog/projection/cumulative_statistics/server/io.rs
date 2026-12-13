//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` I/O dimensions. An absent operation is SQL NULL. A supported
//! operation with no observations in the current interval has count zero.

use super::{number, timestamp, BlockCounts, Value};
use crate::catalog::activity::BackendType as Backend;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Object {
    Relation,
    TemporaryRelation,
    WAL,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    BulkRead,
    BulkWrite,
    Init,
    Normal,
    Vacuum,
}

impl Object {
    const fn name(self) -> &'static str {
        match self {
            Self::Relation => "relation",
            Self::TemporaryRelation => "temp relation",
            Self::WAL => "wal",
        }
    }

    fn available(self, backend: Backend) -> bool {
        use Backend as B;
        match self {
            Self::WAL => true,
            Self::Relation => !matches!(backend, B::WALReceiver | B::WALSummarizer | B::WALWriter),
            Self::TemporaryRelation => matches!(
                backend,
                B::Client | B::BackgroundWorker | B::IOWorker | B::SlotSyncWorker | B::WALSender
            ),
        }
    }

    fn admits(self, context: Context, backend: Backend) -> bool {
        use Backend as B;
        match context {
            Context::Normal => true,
            Context::Init => self != Self::TemporaryRelation,
            Context::BulkRead | Context::BulkWrite | Context::Vacuum => {
                self == Self::Relation
                    && match backend {
                        B::BackgroundWriter | B::Checkpointer => false,
                        B::AutovacuumLauncher => context == Context::BulkRead,
                        B::AutovacuumWorker => context != Context::BulkWrite,
                        _ => true,
                    }
            }
        }
    }
}

impl Context {
    const fn name(self) -> &'static str {
        match self {
            Self::BulkRead => "bulkread",
            Self::BulkWrite => "bulkwrite",
            Self::Init => "init",
            Self::Normal => "normal",
            Self::Vacuum => "vacuum",
        }
    }
}

pub(super) fn rows(
    backend: Backend,
    blocks: BlockCounts,
    reset: Option<i64>,
) -> impl Iterator<Item = Vec<Value>> {
    [Object::Relation, Object::TemporaryRelation, Object::WAL]
        .into_iter()
        .filter(move |object| object.available(backend))
        .flat_map(move |object| {
            [
                Context::BulkRead,
                Context::BulkWrite,
                Context::Init,
                Context::Normal,
                Context::Vacuum,
            ]
            .into_iter()
            .filter(move |&context| object.admits(context, backend))
            .map(move |context| {
                let observed = if (object, context) == (Object::Relation, Context::Normal) {
                    blocks
                } else {
                    BlockCounts::default()
                };
                values(backend, object, context, observed, reset)
            })
        })
}

fn values(
    backend: Backend,
    object: Object,
    context: Context,
    blocks: BlockCounts,
    reset: Option<i64>,
) -> Vec<Value> {
    use Backend as B;
    let wal = object == Object::WAL;
    let shared = object == Object::Relation;
    let writer = matches!(backend, B::BackgroundWriter | B::Checkpointer);
    let can_read = if wal {
        context != Context::Init
            && !matches!(
                backend,
                B::AutovacuumLauncher
                    | B::AutovacuumWorker
                    | B::BackgroundWriter
                    | B::WALReceiver
                    | B::WALWriter
            )
    } else {
        !writer
    };
    let buffered = !wal && !writer;
    let extends = buffered && backend != B::AutovacuumLauncher && context != Context::BulkRead;
    let reuses = matches!(
        context,
        Context::BulkRead | Context::BulkWrite | Context::Vacuum
    );
    let fsync = wal || (shared && !reuses);
    let field = |applicable: bool, value| if applicable { value } else { Value::Null };
    vec![
        Value::Str(backend.name().into()),
        Value::Str(object.name().into()),
        Value::Str(context.name().into()),
        field(can_read, Value::Int(blocks.reads)),
        field(can_read, number(blocks.read_bytes)),
        field(can_read, super::super::milliseconds(blocks.read_time)),
        Value::Int(0),
        number(0),
        Value::Float(0.0),
        field(shared, Value::Int(0)),
        field(shared, Value::Float(0.0)),
        field(extends, Value::Int(0)),
        field(extends, number(0)),
        field(extends, Value::Float(0.0)),
        field(buffered, Value::Int(blocks.hits)),
        field(buffered, Value::Int(blocks.evictions)),
        field(reuses, Value::Int(0)),
        field(fsync, Value::Int(0)),
        field(fsync, Value::Float(0.0)),
        reset.map_or(Value::Null, timestamp),
    ]
}
