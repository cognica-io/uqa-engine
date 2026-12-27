//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed catalog domains borrow declaration literals and project only the requested identity.

use crate::ColumnType;
use uqa_core::{
    memory::{Produced, ProductionControl},
    ValueRetentionError,
};

/// These `PostgreSQL` extension types carry a physical representation in
/// the SQL type system. They keep their own OIDs on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AGEBaseType {
    Value,
    GraphID,
}

impl AGEBaseType {
    pub const ALL: [Self; 2] = [Self::Value, Self::GraphID];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::GraphID => uqa_core::agtype::CypherResultType::GraphID.name(),
            Self::Value => uqa_core::agtype::CypherResultType::AGType.name(),
        }
    }

    #[must_use]
    pub const fn storage_type(self) -> ColumnType {
        match self {
            Self::GraphID => ColumnType::BigInteger,
            Self::Value => ColumnType::JSONB,
        }
    }
    #[must_use]
    pub fn oid(self) -> u32 {
        super::super::ag_catalog_type_oid(self.name())
    }
    #[must_use]
    pub fn array_oid(self) -> u32 {
        super::super::age_array_type_oid(self.name())
    }
    #[must_use]
    pub fn column_type(self) -> ColumnType {
        super::super::system_catalog_domain(self.oid()).expect("AGE catalog type declaration")
    }

    #[must_use]
    pub fn from_oid(oid: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|ty| ty.oid() == oid)
    }
}

struct Domain {
    schema: &'static str,
    name: &'static str,
    oid: u32,
    array: Option<u32>,
    base: ColumnType,
}

fn domains() -> impl Iterator<Item = Domain> {
    [
        (13_307, "cardinal_number", ColumnType::Integer),
        (13_310, "character_data", ColumnType::Varchar(None)),
        (13_312, "sql_identifier", ColumnType::Name),
        (13_318, "time_stamp", ColumnType::TimestampTz),
        (13_320, "yes_or_no", ColumnType::Varchar(Some(3))),
    ]
    .into_iter()
    .map(|(oid, name, base)| Domain {
        schema: "information_schema",
        name,
        oid,
        array: Some(oid - 1),
        base,
    })
    .chain(
        [
            (super::super::LABEL_ID, ColumnType::Integer),
            (super::super::LABEL_KIND, ColumnType::InternalChar),
        ]
        .into_iter()
        .map(|(name, base)| Domain {
            schema: super::super::AG_CATALOG_SCHEMA,
            name,
            oid: super::super::ag_catalog_type_oid(name),
            array: None,
            base,
        }),
    )
    .chain(AGEBaseType::ALL.into_iter().map(|ty| Domain {
        schema: super::super::AG_CATALOG_SCHEMA,
        name: ty.name(),
        oid: ty.oid(),
        array: Some(ty.array_oid()),
        base: ty.storage_type(),
    }))
}

pub(crate) fn is_system_catalog_type_oid(oid: u32) -> bool {
    domains().any(|domain| {
        domain.oid == oid
            || super::super::type_metadata::pg_domain_array_oid(domain.oid, domain.array)
                == i64::from(oid)
    })
}

pub(crate) fn is_system_catalog_type_name(schema: &str, name: &str) -> bool {
    domains().any(|domain| {
        domain.schema == schema
            && (domain.name == name
                || super::super::array_type_names::default_array_type_name_matches(
                    domain.name,
                    name,
                ))
    })
}

pub fn system_catalog_domain_with_control(
    oid: u32,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, ValueRetentionError> {
    control.check()?;
    for domain in domains() {
        control.check()?;
        if domain.oid == oid {
            return ColumnType::domain_with_control(
                domain.schema,
                domain.name,
                oid,
                domain.array,
                None,
                &domain.base,
                control,
            )
            .map(Some);
        }
    }
    Ok(None)
}
