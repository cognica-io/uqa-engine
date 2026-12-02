//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Public attribute order for built-in relation authorization.

use super::{BoundTableAclEntry, SystemRelation, TablePrivileges};
use crate::catalog::{roles::RoleIdentity, security::table::TableAclPrivilege};
use std::sync::LazyLock;

const SUBSCRIPTION_COLUMNS: &[&str] = &[
    "oid",
    "subdbid",
    "subskiplsn",
    "subname",
    "subowner",
    "subenabled",
    "subbinary",
    "substream",
    "subtwophasestate",
    "subdisableonerr",
    "subpasswordrequired",
    "subrunasowner",
    "subfailover",
    "subconninfo",
    "subslotname",
    "subsynccommit",
    "subpublications",
    "suborigin",
];

static PUBLIC_ATTRIBUTE_SELECT: LazyLock<[BoundTableAclEntry; 1]> = LazyLock::new(|| {
    [BoundTableAclEntry {
        role: None,
        grantor: RoleIdentity::BOOTSTRAP,
        privileges: TableAclPrivilege::Select.mask(),
        grant_options: TablePrivileges::default(),
    }]
});

impl SystemRelation {
    /// `PostgreSQL` grants PUBLIC column-level SELECT on the subscription attributes that exclude its connection string.
    pub(in crate::catalog) fn bootstrap_column_acls<'a>(
        self,
    ) -> impl Iterator<Item = (&'a str, &'a [BoundTableAclEntry])> {
        let columns: &'a [&'a str] = if self == Self::PgSubscription {
            SUBSCRIPTION_COLUMNS
        } else {
            &[]
        };
        columns
            .iter()
            .copied()
            .filter(|column| *column != "subconninfo")
            .map(|column| -> (&'a str, &'a [BoundTableAclEntry]) {
                (column, PUBLIC_ATTRIBUTE_SELECT.as_slice())
            })
    }

    pub fn column_names(self) -> Vec<String> {
        self.column_names_with_control(&uqa_core::memory::ProductionControl::uncontrolled())
            .expect("ordinary system column production")
            .into_uncontrolled()
            .expect("ordinary columns")
    }

    pub fn column_names_with_control(
        self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Vec<String>>, crate::SQLError> {
        control.check()?;
        let names: &[&str] = match self {
            Self::Projected(relation) => return relation.column_names_with_control(control),
            Self::PgEventTrigger => &[
                "oid",
                "evtname",
                "evtevent",
                "evtowner",
                "evtfoid",
                "evtenabled",
                "evttags",
            ],
            Self::PgLargeObjectMetadata => &["oid", "lomowner", "lomacl"],
            Self::PgPublication => &[
                "oid",
                "pubname",
                "pubowner",
                "puballtables",
                "pubinsert",
                "pubupdate",
                "pubdelete",
                "pubtruncate",
                "pubviaroot",
                "pubgencols",
            ],
            Self::PgSubscription => SUBSCRIPTION_COLUMNS,
            Self::InformationEnabledRoles => &["role_name"],
        };
        let mut output = uqa_core::memory::ProductionVec::new(*control);
        for name in names {
            output.push_produced(control.copy_text(name)?)?;
        }
        Ok(output.finish()?)
    }
}
