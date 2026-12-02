//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed shared-catalog addresses use the existing transaction lock lifecycle.

use super::{RelationLockMode, ScopedRelationLock};
use uqa_sql::SQLError;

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
    pub fn description(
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
            class_id: u32::try_from(VirtualRelation::PgDbRoleSetting.oid()).expect("catalog OID"),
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
            ) {
                let Some(Value::Int(sub)) = row.get("objsubid") else {
                    return Err(invalid("objsubid"));
                };
                object.sub_id = i32::try_from(*sub).map_err(|_| invalid("objsubid"))?;
            }
            if matches!(
                relation,
                uqa_sql::catalog::VirtualRelation::PgDescription
                    | uqa_sql::catalog::VirtualRelation::PgShDescription
            ) {
                return Ok(Self::description(relation, object));
            }
            let Some(Value::Str(provider)) = row.get("provider") else {
                return Err(invalid("provider"));
            };
            return Ok(Self::security_label(relation, object, provider));
        }
        if relation == uqa_sql::catalog::VirtualRelation::PgDbRoleSetting {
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
