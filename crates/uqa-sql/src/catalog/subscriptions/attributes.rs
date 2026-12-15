//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Column identity, type, nullability and initial PUBLIC read permission share
//! the same order as the subscription tuple.

use super::super::schema_production::CatalogColumnType;
use crate::ColumnType;

macro_rules! attributes {
    ($($field:ident => ($name:literal, $kind:ident($ty:ident), $required:literal, $public:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum SubscriptionAttribute { $($field),+ }
        impl SubscriptionAttribute {
            pub const ALL: &'static [Self] = &[$(Self::$field),+];
            pub const fn name(self) -> &'static str {
                match self { $(Self::$field => $name,)+ }
            }
            pub(in crate::catalog) fn column_type(self) -> CatalogColumnType {
                match self { $(Self::$field => CatalogColumnType::$kind(ColumnType::$ty),)+ }
            }
            pub(in crate::catalog) const fn public_select(self) -> bool {
                match self { $(Self::$field => $public,)+ }
            }
            pub(in crate::catalog) const REQUIRED: u64 =
                0 $(| (($required as u64) << (Self::$field as usize)))+;
        }
    }
}

attributes! {
    OID => ("oid", Inline(Oid), true, true),
    Database => ("subdbid", Inline(Oid), true, true),
    SkipLSN => ("subskiplsn", Inline(LogSequenceNumber), true, true),
    Name => ("subname", Inline(Name), true, true),
    Owner => ("subowner", Inline(Oid), true, true),
    Enabled => ("subenabled", Inline(Boolean), true, true),
    Binary => ("subbinary", Inline(Boolean), true, true),
    Streaming => ("substream", Inline(InternalChar), true, true),
    TwoPhase => ("subtwophasestate", Inline(InternalChar), true, true),
    DisableOnError => ("subdisableonerr", Inline(Boolean), true, true),
    PasswordRequired => ("subpasswordrequired", Inline(Boolean), true, true),
    RunAsOwner => ("subrunasowner", Inline(Boolean), true, true),
    Failover => ("subfailover", Inline(Boolean), true, true),
    Connection => ("subconninfo", Inline(Text), true, false),
    Slot => ("subslotname", Inline(Name), false, true),
    SynchronousCommit => ("subsynccommit", Inline(Text), true, true),
    Publications => ("subpublications", Array(Text), true, true),
    Origin => ("suborigin", Inline(Text), false, true),
}
