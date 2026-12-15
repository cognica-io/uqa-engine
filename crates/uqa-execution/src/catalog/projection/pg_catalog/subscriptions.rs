//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve database identity at observation time. Attribute access is checked
//! by the same catalog ACLs used by information schema and privilege inquiries.

use super::super::helpers::rows::{bool_value, catalog_array, int_value, row, str_value};
use crate::catalog::CatalogReadView;
use uqa_core::{LogSequenceNumber, Value};
use uqa_sql::{
    catalog::{databases, subscriptions::SubscriptionAttribute as Attribute},
    ResultRow, SQLError,
};

pub(super) fn rows(catalog: &CatalogReadView) -> Result<Vec<ResultRow>, SQLError> {
    catalog
        .snapshot()
        .definitions
        .subscriptions
        .iter()
        .map(|(name, sub)| {
            Attribute::ALL
                .iter()
                .copied()
                .map(|attribute| {
                    let value = match attribute {
                        Attribute::OID => int_value(i64::from(sub.oid.get())),
                        Attribute::Database => int_value(i64::from(databases::CURRENT.oid)),
                        Attribute::SkipLSN => {
                            Value::LogSequenceNumber(LogSequenceNumber(sub.skip_lsn))
                        }
                        Attribute::Name => str_value(name),
                        Attribute::Owner => int_value(sub.owner.oid),
                        Attribute::Enabled => bool_value(sub.enabled),
                        Attribute::Binary => bool_value(sub.binary),
                        Attribute::Streaming => str_value(char::from(sub.streaming.catalog_code())),
                        Attribute::TwoPhase => str_value(char::from(sub.two_phase.catalog_code())),
                        Attribute::DisableOnError => bool_value(sub.disable_on_error),
                        Attribute::PasswordRequired => bool_value(sub.password_required),
                        Attribute::RunAsOwner => bool_value(sub.run_as_owner),
                        Attribute::Failover => bool_value(sub.failover),
                        Attribute::Connection => str_value(&sub.connection),
                        Attribute::Slot => sub.slot_name.as_ref().map_or(Value::Null, str_value),
                        Attribute::SynchronousCommit => str_value(&sub.synchronous_commit),
                        Attribute::Publications => catalog_array(
                            sub.publications.iter().map(str_value).collect(),
                            attribute.name(),
                        )?,
                        Attribute::Origin => str_value(&sub.origin),
                    };
                    Ok((attribute.name().to_owned(), value))
                })
                .collect()
        })
        .collect()
}

pub(super) fn relations(catalog: &CatalogReadView) -> Vec<ResultRow> {
    catalog
        .snapshot()
        .definitions
        .subscriptions
        .iter()
        .flat_map(|(_, sub)| {
            sub.relations.iter().map(move |relation| {
                row([
                    ("srsubid", int_value(i64::from(sub.oid.get()))),
                    ("srrelid", int_value(i64::from(relation.relation.get()))),
                    (
                        "srsubstate",
                        str_value(char::from(relation.state().catalog_code())),
                    ),
                    (
                        "srsublsn",
                        relation
                            .position()
                            .map_or(Value::Null, Value::LogSequenceNumber),
                    ),
                ])
            })
        })
        .collect()
}
