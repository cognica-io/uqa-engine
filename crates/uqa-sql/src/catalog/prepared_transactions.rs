//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The prepared transaction function exposes identifiers. Its view resolves
//! the last two columns through the role and database catalogs.

use super::record_function::fields::report;
use crate::ColumnType;

report!(TRANSACTIONS, Field, 1065,"pg_prepared_xact",[],[
    Transaction => "transaction": Xid(Xid),
    GlobalID => "gid": Text(Text),
    Prepared => "prepared": TimestampTz(TimestampTz),
    OwnerID => "ownerid": Oid(Oid),
    DatabaseID => "dbid": Oid(Oid),
]);

impl Field {
    #[must_use]
    pub const fn view_column(self) -> (&'static str, ColumnType) {
        match self {
            Self::OwnerID => ("owner", ColumnType::Name),
            Self::DatabaseID => ("database", ColumnType::Name),
            Self::Transaction | Self::GlobalID | Self::Prepared => {
                (self.name(), self.column_type())
            }
        }
    }
}
