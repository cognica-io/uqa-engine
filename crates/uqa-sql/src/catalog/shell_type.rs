//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A base type reserves its name and OID before any value layout or array exists. Completion attaches its definition to the same catalog object.

use serde::{Deserialize, Serialize};
use uqa_core::{catalog_role::RoleIdentity, RelationIdentity};

use crate::ast::ObjectACLEntry;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredShellType {
    pub object_id: [u8; 16],
    pub oid: u32,
    pub identity: RelationIdentity,
    pub owner: RoleIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_acl: Option<Vec<ObjectACLEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<Box<super::base_type::BaseTypeDefinition>>,
}

impl StoredShellType {
    #[must_use]
    pub fn has_type_name(&self, requested: &RelationIdentity) -> bool {
        self.identity == *requested
            || (self.identity.schema == requested.schema
                && self
                    .definition
                    .as_ref()
                    .is_some_and(|base| base.array_name == requested.name))
    }

    pub fn type_oids(&self) -> impl Iterator<Item = u32> {
        std::iter::once(self.oid).chain(self.array_oid())
    }

    #[must_use]
    pub fn array_oid(&self) -> Option<u32> {
        self.definition.as_ref().map(|base| base.metadata.array_oid)
    }

    pub fn column_type_with_control(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<crate::ColumnType>, uqa_core::ValueRetentionError> {
        let schema = control.copy_text(&self.identity.schema)?;
        let name = control.copy_text(&self.identity.name)?;
        if let Some(definition) = &self.definition {
            return crate::ColumnType::base_with_control(
                schema,
                name,
                self.oid,
                self.object_id,
                definition.metadata,
                control,
            );
        }
        let (schema, left) = schema.into_parts();
        let (name, right) = name.into_parts();
        control.finish(
            crate::ColumnType::Shell(crate::ast::ShellTypeReference {
                oid: self.oid,
                object_id: self.object_id,
                schema,
                name,
            }),
            control.combine(left, right),
        )
    }
}

mod validation;
pub use validation::{
    validate_shell_registry, validate_shell_registry_from_input,
    validate_shell_registry_with_control,
};

#[cfg(test)]
mod tests {
    use crate::catalog::roles::{RoleDefinition, RoleDefinitions};
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn retained_shells_reject_aliasing_corrupt_names_and_retired_owners() {
        let roles =
            RoleDefinitions::try_from_iter([("uqa".into(), RoleDefinition::bootstrap())]).unwrap();
        let shell = StoredShellType {
            object_id: [1; 16],
            oid: 20_000,
            identity: RelationIdentity::new("public", "pending"),
            owner: RoleIdentity::BOOTSTRAP,
            usage_acl: None,
            definition: None,
        };
        let registry = BTreeMap::from([("public.pending".into(), shell.clone())]);
        validate_shell_registry(&registry, &roles).unwrap();
        let encoded = serde_json::to_string(&registry).unwrap();
        let decoded: BTreeMap<String, StoredShellType> = serde_json::from_str(&encoded).unwrap();
        validate_shell_registry(&decoded, &roles).unwrap();
        for corrupt in 0..5 {
            let mut changed = shell.clone();
            match corrupt {
                0 => changed.object_id = [0; 16],
                1 => changed.oid = 0,
                2 => changed.identity.name = "another".into(),
                3 => changed.identity.schema.clear(),
                _ => changed.owner.oid = 21_000,
            }
            assert!(validate_shell_registry(
                &BTreeMap::from([("public.pending".into(), changed)]),
                &roles
            )
            .is_err());
        }
        for duplicate_oid in [true, false] {
            let mut other = shell.clone();
            other.identity.name = "another".into();
            if duplicate_oid {
                other.object_id = [2; 16];
            } else {
                other.oid += 1;
            }
            let mut duplicate = registry.clone();
            duplicate.insert("public.another".into(), other);
            assert!(validate_shell_registry(&duplicate, &roles).is_err());
        }
    }
}
