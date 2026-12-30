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

use super::oids;

pub mod information_schema;

#[cfg(test)]
mod tests;

/// Namespace of the Apache AGE catalog relations, types, and functions.
pub const AG_CATALOG_SCHEMA: &str = "ag_catalog";

/// Stable OID of a type declared by the Apache AGE extension.
pub const fn ag_catalog_type_oid(name: &str) -> u32 {
    oids::qualified_type_oid(AG_CATALOG_SCHEMA, name, false)
}

pub const fn age_array_type_oid(name: &str) -> u32 {
    oids::qualified_type_oid(AG_CATALOG_SCHEMA, name, true)
}

pub const LABEL_ID: &str = "label_id";
pub const LABEL_KIND: &str = "label_kind";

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
            // The graph value carries annotations on numbers and entities.
            // Its canonical text must survive tuple encoding unchanged.
            Self::Value => ColumnType::Text,
        }
    }
    #[must_use]
    pub const fn oid(self) -> u32 {
        ag_catalog_type_oid(self.name())
    }
    #[must_use]
    pub fn array_oid(self) -> u32 {
        age_array_type_oid(self.name())
    }
    #[must_use]
    pub fn column_type(self) -> ColumnType {
        system_catalog_domain(self.oid()).expect("AGE catalog type declaration")
    }

    #[must_use]
    pub fn from_column(ty: &ColumnType) -> Option<Self> {
        match ty {
            ColumnType::Domain { oid, .. } => Self::from_oid(*oid),
            _ => None,
        }
    }

    #[must_use]
    pub fn from_oid(oid: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|ty| ty.oid() == oid)
    }
}

/// Fixed type metadata shared by SQL type inference and catalog projections.
#[derive(Clone)]
pub struct SystemDomain {
    pub schema: &'static str,
    pub name: &'static str,
    pub oid: u32,
    pub array: Option<u32>,
    base: ColumnType,
    collation_oid: Option<u32>,
}

pub fn system_domains() -> impl Iterator<Item = SystemDomain> {
    information_schema::ALL
        .into_iter()
        .cloned()
        .chain(
            [
                (LABEL_ID, ColumnType::Integer),
                (LABEL_KIND, ColumnType::InternalChar),
            ]
            .into_iter()
            .map(|(name, base)| SystemDomain {
                schema: AG_CATALOG_SCHEMA,
                name,
                oid: ag_catalog_type_oid(name),
                array: None,
                base,
                collation_oid: None,
            }),
        )
        .chain(AGEBaseType::ALL.into_iter().map(|ty| SystemDomain {
            schema: AG_CATALOG_SCHEMA,
            name: ty.name(),
            oid: ty.oid(),
            array: Some(ty.array_oid()),
            base: ty.storage_type(),
            collation_oid: None,
        }))
}

/// The fixed system catalog domain with this OID: the `information_schema` domains and the AGE catalog types.
#[must_use]
pub fn system_catalog_domain(oid: u32) -> Option<ColumnType> {
    system_catalog_domain_with_control(oid, &uqa_core::memory::ProductionControl::uncontrolled())
        .expect("ordinary system domain projection cannot be cancelled or limited")
        .map(|ty| {
            ty.into_uncontrolled()
                .expect("ordinary system domain projection")
        })
}

pub fn system_catalog_domain_with_control(
    oid: u32,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, ValueRetentionError> {
    control.check()?;
    for domain in system_domains() {
        control.check()?;
        if domain.oid == oid {
            return domain.column_type(control).map(Some);
        }
    }
    Ok(None)
}

impl SystemDomain {
    #[must_use]
    pub fn project(&self) -> ColumnType {
        self.column_type(&ProductionControl::uncontrolled())
            .expect("ordinary system domain projection")
            .into_uncontrolled()
            .expect("ordinary system domain owner")
    }

    pub fn column_type(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<ColumnType>, ValueRetentionError> {
        ColumnType::domain_with_control(
            self.schema,
            self.name,
            self.oid,
            self.array,
            None,
            &self.base,
            control,
        )
    }
}
