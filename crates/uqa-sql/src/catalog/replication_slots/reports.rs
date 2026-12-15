//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Signatures shared by slot administration, monitoring functions and views.

use super::super::{record_function::fields::report, record_function::CatalogRecord};

report!(SLOTS, SlotField, 3781, "pg_get_replication_slots", [], [
    Name => "slot_name": Name(Name),
    Plugin => "plugin": Name(Name),
    Kind => "slot_type": Text(Text),
    Database => "datoid": Oid(Oid),
    Temporary => "temporary": Boolean(Bool),
    Active => "active": Boolean(Bool),
    PID => "active_pid": Integer(Int4),
    Xmin => "xmin": Xid(Xid),
    CatalogXmin => "catalog_xmin": Xid(Xid),
    Restart => "restart_lsn": LogSequenceNumber(LogSequenceNumber),
    Confirmed => "confirmed_flush_lsn": LogSequenceNumber(LogSequenceNumber),
    WALStatus => "wal_status": Text(Text),
    SafeWALSize => "safe_wal_size": BigInteger(Int8),
    TwoPhase => "two_phase": Boolean(Bool),
    TwoPhaseAt => "two_phase_at": LogSequenceNumber(LogSequenceNumber),
    InactiveSince => "inactive_since": TimestampTz(TimestampTz),
    Conflicting => "conflicting": Boolean(Bool),
    InvalidationReason => "invalidation_reason": Text(Text),
    Failover => "failover": Boolean(Bool),
    Synced => "synced": Boolean(Bool),
]);

pub const DATABASE_NAME_COLUMN: &str = "database";

report!(COUNTERS, CounterField, 6169, "pg_stat_get_replication_slot", [SlotField::Name.name() => Text], [
    Name => "slot_name": Text(Text),
    SpilledTransactions => "spill_txns": BigInteger(Int8),
    Spills => "spill_count": BigInteger(Int8),
    SpilledBytes => "spill_bytes": BigInteger(Int8),
    StreamedTransactions => "stream_txns": BigInteger(Int8),
    Streams => "stream_count": BigInteger(Int8),
    StreamedBytes => "stream_bytes": BigInteger(Int8),
    TotalTransactions => "total_txns": BigInteger(Int8),
    TotalBytes => "total_bytes": BigInteger(Int8),
    Reset => "stats_reset": TimestampTz(TimestampTz),
]);

macro_rules! administration {
    ($constant:ident, $oid:literal, $function:literal, [$($name:literal => $input:ident),+], $position:literal) => {
        pub(in crate::catalog) const $constant: super::super::record_function::fields::Fields = {
            report!(@fields RESULT,  $oid, $function, [$($name => $input),+], [
                Name => "slot_name": Name(Name),
                Position => $position: LogSequenceNumber(LogSequenceNumber),
            ]);
            RESULT
        };
    };
}

administration!(CREATE_PHYSICAL,3779,"pg_create_physical_replication_slot",
    ["slot_name"=>Name, "immediately_reserve"=>Bool, "temporary"=>Bool],"lsn");
administration!(CREATE_LOGICAL,3786,"pg_create_logical_replication_slot",
    ["slot_name"=>Name, "plugin"=>Name, "temporary"=>Bool, "twophase"=>Bool, "failover"=>Bool],"lsn");
administration!(ADVANCE,3878,"pg_replication_slot_advance",
    ["slot_name"=>Name, "upto_lsn"=>LogSequenceNumber],"end_lsn");
administration!(COPY_PHYSICAL,4221,"pg_copy_physical_replication_slot",
    ["src_slot_name"=>Name, "dst_slot_name"=>Name],"lsn");
administration!(COPY_PHYSICAL_TEMPORARY,4220,"pg_copy_physical_replication_slot",
    ["src_slot_name"=>Name, "dst_slot_name"=>Name, "temporary"=>Bool],"lsn");
administration!(COPY_LOGICAL,4224,"pg_copy_logical_replication_slot",
    ["src_slot_name"=>Name, "dst_slot_name"=>Name],"lsn");
administration!(COPY_LOGICAL_TEMPORARY,4223,"pg_copy_logical_replication_slot",
    ["src_slot_name"=>Name, "dst_slot_name"=>Name, "temporary"=>Bool],"lsn");
administration!(COPY_LOGICAL_PLUGIN,4222,"pg_copy_logical_replication_slot",
    ["src_slot_name"=>Name, "dst_slot_name"=>Name, "temporary"=>Bool,"plugin"=>Name],"lsn");

impl CatalogRecord {
    pub const fn slot_administration(self) -> bool {
        matches!(
            self,
            Self::CreatePhysicalSlot
                | Self::CreateLogicalSlot
                | Self::AdvanceSlot
                | Self::CopyPhysicalSlot
                | Self::CopyPhysicalSlotTemporary
                | Self::CopyLogicalSlot
                | Self::CopyLogicalSlotTemporary
                | Self::CopyLogicalSlotPlugin
        )
    }
}
