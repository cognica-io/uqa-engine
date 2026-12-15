//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Journal only the changed durable definitions. The native catalog codec preserves
//! bound identities and evaluated plans, including security stored outside a view's AST.

use super::{DefinitionKey, DefinitionRegistry, StoredDefinition};
use crate::{catalog::security::database::DatabaseAuthority, SQLError};
use serde::{Deserialize, Serialize};
use uqa_core::memory::ProductionControl;

#[derive(Serialize, Deserialize)]
pub struct CatalogChange {
    before: Vec<u8>,
    after: Vec<u8>,
}

impl CatalogChange {
    pub fn capture<T: PreparedRegistry>(
        before: &T,
        after: &T,
        encode: impl Fn(&T) -> Result<Vec<u8>, SQLError>,
    ) -> Result<Option<Self>, SQLError> {
        let previous = encode(&before.difference(after)?)?;
        let next = encode(&after.difference(before)?)?;
        Ok((previous != next).then_some(Self {
            before: previous,
            after: next,
        }))
    }

    /// Match only the touched keys. Unrelated objects can change between the
    /// two decisions and temporary objects belong to the finishing session.
    pub fn apply<T: PreparedRegistry>(
        &self,
        live: &mut T,
        control: &ProductionControl<'_>,
        encode: impl Fn(&T) -> Result<Vec<u8>, SQLError>,
        decode: impl Fn(&[u8]) -> Result<T, SQLError>,
    ) -> Result<(), SQLError> {
        let previous = decode(&self.before)?;
        let next = decode(&self.after)?;
        let observed = live.affected(&previous, &next)?;
        if encode(&observed)? != self.before {
            return Err(SQLError::Routine {
                sqlstate: "40001".into(),
                message: "prepared catalog entry was concurrently modified".into(),
            });
        }
        *live = live.replaced(previous, next, control)?;
        Ok(())
    }
}

/// The unit of change is the key in the owning registry. A database ACL
/// and its login trigger flag form a single record.
pub trait PreparedRegistry: Sized {
    fn difference(&self, other: &Self) -> Result<Self, SQLError>;
    fn affected(&self, before: &Self, after: &Self) -> Result<Self, SQLError>;
    fn replaced(
        &self,
        before: Self,
        after: Self,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError>;
}

impl<K: DefinitionKey + Clone, T: StoredDefinition<K::View>> PreparedRegistry
    for DefinitionRegistry<K, T>
{
    fn difference(&self, other: &Self) -> Result<Self, SQLError> {
        let mut selected = self.clone();
        selected.retain(|key, _| !self.shares_definition::<K>(key, other))?;
        Ok(selected)
    }
    fn affected(&self, before: &Self, after: &Self) -> Result<Self, SQLError> {
        let mut selected = self.clone();
        selected.retain(|key, _| before.contains_key::<K>(key) || after.contains_key::<K>(key))?;
        Ok(selected)
    }
    fn replaced(
        &self,
        before: Self,
        after: Self,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut result = self.clone();
        for (name, _) in before.durable_entries() {
            control.check()?;
            result.remove::<K>(name)?;
        }
        for (name, value) in after.durable_entries() {
            control.check()?;
            result.insert_definition(name.clone(), value)?;
        }
        Ok(result)
    }
}

impl PreparedRegistry for DatabaseAuthority {
    fn difference(&self, _: &Self) -> Result<Self, SQLError> {
        Ok(self.clone())
    }
    fn affected(&self, _: &Self, _: &Self) -> Result<Self, SQLError> {
        Ok(self.clone())
    }
    fn replaced(&self, _: Self, after: Self, _: &ProductionControl<'_>) -> Result<Self, SQLError> {
        Ok(after)
    }
}

macro_rules! registry_adapter {
    ($registry:ty, $field:ident) => {
        impl $crate::catalog::named_definitions::prepared::PreparedRegistry for $registry {
            fn difference(&self, other: &Self) -> Result<Self, SQLError> {
                Ok(Self {
                    $field: self.$field.difference(&other.$field)?,
                })
            }
            fn affected(&self, before: &Self, after: &Self) -> Result<Self, SQLError> {
                Ok(Self {
                    $field: self.$field.affected(&before.$field, &after.$field)?,
                })
            }
            fn replaced(
                &self,
                before: Self,
                after: Self,
                control: &ProductionControl<'_>,
            ) -> Result<Self, SQLError> {
                Ok(Self {
                    $field: self.$field.replaced(before.$field, after.$field, control)?,
                })
            }
        }
    };
}
pub(crate) use registry_adapter;
