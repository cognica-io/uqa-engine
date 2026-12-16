//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed shared-catalog addresses use the existing transaction lock lifecycle.

use super::{RelationLockMode, ScopedRelationLock};
use uqa_sql::SQLError;

/// The primary key of a `pg_attribute` row in the transaction row-lock table.
pub(crate) fn attribute_row_id(relation: u32, number: i16) -> u64 {
    (u64::from(relation) << 16) | u64::from(number.cast_unsigned())
}

pub(crate) fn attribute_row_key(row: u64) -> Option<(u32, i16)> {
    let oid = u32::try_from(row >> 16).ok()?;
    let number = u16::try_from(row & u64::from(u16::MAX))
        .expect("low 16 bits")
        .cast_signed();
    Some((oid, number))
}

/// The same address is used by catalog writers and locking SQL scans. Composite catalog keys keep every field in primary-key order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CatalogTupleKey {
    Oid {
        class_id: u32,
        oid: u32,
    },
    Named {
        class_id: u32,
        name: std::sync::Arc<str>,
    },
}

impl CatalogTupleKey {
    pub fn object_address(
        relation: uqa_sql::catalog::VirtualRelation,
        object: uqa_sql::catalog::dependencies::ObjectAddress,
    ) -> Self {
        let name = if relation == uqa_sql::catalog::VirtualRelation::PgShDescription {
            format!("{}:{}", object.object_id, object.class_id)
        } else {
            format!("{}:{}:{}", object.object_id, object.class_id, object.sub_id)
        };
        Self::Named {
            class_id: u32::try_from(relation.oid()).expect("catalog OID"),
            name: name.into(),
        }
    }

    pub fn security_label(
        relation: uqa_sql::catalog::VirtualRelation,
        object: uqa_sql::catalog::dependencies::ObjectAddress,
        provider: &str,
    ) -> Self {
        let name = if relation == uqa_sql::catalog::VirtualRelation::PgShSecLabel {
            format!("{}:{}:{provider}", object.object_id, object.class_id)
        } else {
            format!(
                "{}:{}:{}:{provider}",
                object.object_id, object.class_id, object.sub_id
            )
        };
        Self::Named {
            class_id: u32::try_from(relation.oid()).expect("catalog OID"),
            name: name.into(),
        }
    }

    pub fn role_setting(database: u32, role: u32) -> Self {
        use uqa_sql::catalog::VirtualRelation;
        Self::Named {
            class_id: u32::try_from(VirtualRelation::PgDatabaseRoleSetting.oid())
                .expect("catalog OID"),
            name: format!("{database}:{role}").into(),
        }
    }

    pub fn lock(&self) -> SharedCatalogLock<'_> {
        match self {
            Self::Oid { class_id, oid } => SharedCatalogLock::Tuple {
                class_id: *class_id,
                oid: *oid,
            },
            Self::Named { class_id, name } => SharedCatalogLock::Name {
                class_id: *class_id,
                name,
            },
        }
    }

    /// Projected scans and schema or ACL writers must acquire the same transaction row mark.
    pub fn writable_row(
        &self,
    ) -> Result<Option<(uqa_sql::catalog::VirtualRelation, u64)>, SQLError> {
        use uqa_sql::catalog::{
            dependencies::{NAMESPACE_CLASS, RELATION_CLASS},
            VirtualRelation,
        };
        match self {
            Self::Oid {
                class_id: NAMESPACE_CLASS,
                oid,
            } => Ok(Some((VirtualRelation::PgNamespace, u64::from(*oid)))),
            Self::Oid {
                class_id: RELATION_CLASS,
                oid,
            } => Ok(Some((VirtualRelation::PgClass, u64::from(*oid)))),
            Self::Named { class_id, name }
                if i64::from(*class_id) == VirtualRelation::PgAttribute.oid() =>
            {
                // Composite keys retain their declared fields in primary-key order, including after spill.
                let (relation, number) = name
                    .split_once(':')
                    .and_then(|(relation, number)| {
                        Some((relation.parse().ok()?, number.parse().ok()?))
                    })
                    .ok_or_else(|| {
                        SQLError::Internal(format!("invalid pg_attribute tuple key {name}"))
                    })?;
                Ok(Some((
                    VirtualRelation::PgAttribute,
                    attribute_row_id(relation, number),
                )))
            }
            _ => Ok(None),
        }
    }

    pub fn from_row(
        relation: uqa_sql::catalog::VirtualRelation,
        columns: &[&str],
        row: &uqa_sql::result::ResultRow,
    ) -> Result<Self, SQLError> {
        use std::fmt::Write;
        use uqa_core::Value;
        let class_id = u32::try_from(relation.oid())
            .map_err(|_| SQLError::Internal("invalid system catalog OID".into()))?;
        let invalid = |column: &str| {
            SQLError::Internal(format!(
                "invalid tuple key column {}.{column}",
                relation.name()
            ))
        };
        let oid = |column: &str| match row.get(column) {
            Some(Value::Int(id)) => u32::try_from(*id).map_err(|_| invalid(column)),
            _ => Err(invalid(column)),
        };
        if matches!(
            relation,
            uqa_sql::catalog::VirtualRelation::PgSecLabel
                | uqa_sql::catalog::VirtualRelation::PgShSecLabel
                | uqa_sql::catalog::VirtualRelation::PgDescription
                | uqa_sql::catalog::VirtualRelation::PgInitPrivs
                | uqa_sql::catalog::VirtualRelation::PgShDescription
        ) {
            let mut object = uqa_sql::catalog::dependencies::ObjectAddress::whole(
                oid("classoid")?,
                oid("objoid")?,
            );
            if matches!(
                relation,
                uqa_sql::catalog::VirtualRelation::PgSecLabel
                    | uqa_sql::catalog::VirtualRelation::PgDescription
                    | uqa_sql::catalog::VirtualRelation::PgInitPrivs
            ) {
                let Some(Value::Int(sub)) = row.get("objsubid") else {
                    return Err(invalid("objsubid"));
                };
                object.sub_id = i32::try_from(*sub).map_err(|_| invalid("objsubid"))?;
            }
            if matches!(
                relation,
                uqa_sql::catalog::VirtualRelation::PgDescription
                    | uqa_sql::catalog::VirtualRelation::PgInitPrivs
                    | uqa_sql::catalog::VirtualRelation::PgShDescription
            ) {
                return Ok(Self::object_address(relation, object));
            }
            let Some(Value::Str(provider)) = row.get("provider") else {
                return Err(invalid("provider"));
            };
            return Ok(Self::security_label(relation, object, provider));
        }
        if relation == uqa_sql::catalog::VirtualRelation::PgDatabaseRoleSetting {
            return Ok(Self::role_setting(oid("setdatabase")?, oid("setrole")?));
        }
        if let [column] = columns {
            if let Some(Value::Int(value)) = row.get(*column) {
                if let Ok(oid) = u32::try_from(*value) {
                    return Ok(Self::Oid { class_id, oid });
                }
            }
        }
        let mut name = String::new();
        for &column in columns {
            if !name.is_empty() {
                name.push(':');
            }
            match row.get(column) {
                Some(Value::Int(value)) => write!(name, "{value}").expect("String writer"),
                Some(Value::Bool(value)) => name.push_str(if *value { "t" } else { "f" }),
                Some(Value::Str(value)) if !value.is_empty() && !value.contains(':') => {
                    name.push_str(value);
                }
                _ => return Err(invalid(column)),
            }
        }
        Ok(Self::Named {
            class_id,
            name: name.into(),
        })
    }
}

impl uqa_core::memory::ObserveAllocations for CatalogTupleKey {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        match self {
            Self::Oid {
                class_id: _,
                oid: _,
            } => Ok(()),
            Self::Named { class_id: _, name } => observer.child(name),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum SharedCatalogLock<'a> {
    Object {
        class_id: u32,
        oid: u32,
    },
    Name {
        class_id: u32,
        name: &'a str,
    },
    MemberName {
        class_id: u32,
        owner_class_id: u32,
        owner_object_id: [u8; 16],
        name: &'a str,
    },
    Tuple {
        class_id: u32,
        oid: u32,
    },
}

pub trait SharedObjectLockSession {
    fn acquire_shared_catalog(
        &self,
        target: SharedCatalogLock<'_>,
        mode: RelationLockMode,
    ) -> Result<ScopedRelationLock<'_>, SQLError>;
    fn refresh_shared_catalog(&self) -> Result<(), SQLError>;
    /// The next OID of the database's counter, as [`crate::catalog::identity::CatalogOidCounter::next_oid`] advances it.
    fn next_catalog_oid(&self) -> Result<u32, SQLError>;
}

#[cfg(test)]
mod tests;
