//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid_grant, DefaultAclObject, DefaultRights, SQLError};
use crate::ast::TablePrivilegeSpec;
use crate::catalog::security::rights::Privilege;
use uqa_core::{
    catalog_acl::TablePrivileges, catalog_schema::SchemaPrivileges,
    catalog_sequence::SequencePrivileges,
};

impl DefaultRights {
    pub(super) fn table(self) -> TablePrivileges {
        TablePrivileges {
            select: self.contains(Privilege::Select),
            insert: self.contains(Privilege::Insert),
            update: self.contains(Privilege::Update),
            delete: self.contains(Privilege::Delete),
            truncate: self.contains(Privilege::Truncate),
            references: self.contains(Privilege::References),
            trigger: self.contains(Privilege::Trigger),
            maintain: self.contains(Privilege::Maintain),
        }
    }
    pub(super) fn sequence(self) -> SequencePrivileges {
        SequencePrivileges {
            select: self.contains(Privilege::Select),
            update: self.contains(Privilege::Update),
            usage: self.contains(Privilege::Usage),
        }
    }
    pub(super) fn schema(self) -> SchemaPrivileges {
        SchemaPrivileges {
            create: self.contains(Privilege::Create),
            usage: self.contains(Privilege::Usage),
        }
    }
}

impl From<super::super::large_objects::LargeObjectPrivileges> for DefaultRights {
    fn from(value: super::super::large_objects::LargeObjectPrivileges) -> Self {
        Self(
            (u16::from(value.select) * Privilege::Select as u16)
                | (u16::from(value.update) * Privilege::Update as u16),
        )
    }
}

impl DefaultAclObject {
    pub const fn code(self) -> char {
        match self {
            Self::Table => 'r',
            Self::Sequence => 'S',
            Self::Routine => 'f',
            Self::Type => 'T',
            Self::Schema => 'n',
            Self::LargeObject => 'L',
        }
    }
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Table => "relation",
            Self::Sequence => "sequence",
            Self::Routine => "function",
            Self::Type => "type",
            Self::Schema => "schema",
            Self::LargeObject => "large object",
        }
    }
    pub const fn rights(self) -> DefaultRights {
        use Privilege::{
            Create, Delete, Execute, Insert, Maintain, References, Select, Trigger, Truncate,
            Update, Usage,
        };
        DefaultRights::of(match self {
            Self::Table => &[
                Insert, Select, Update, Delete, Truncate, References, Trigger, Maintain,
            ],
            Self::Sequence => &[Select, Update, Usage],
            Self::Routine => &[Execute],
            Self::Type => &[Usage],
            Self::Schema => &[Usage, Create],
            Self::LargeObject => &[Select, Update],
        })
    }
    pub fn requested(self, input: &[TablePrivilegeSpec]) -> Result<DefaultRights, SQLError> {
        self.rights().requested(
            input,
            self.noun(),
            "default privileges cannot be set for columns",
        )
    }
    pub fn check_namespace(self, namespace: u32) -> Result<(), SQLError> {
        let name = match self {
            Self::Schema => "SCHEMAS",
            Self::LargeObject => "LARGE OBJECTS",
            _ => return Ok(()),
        };
        if namespace != 0 {
            return Err(invalid_grant(format!(
                "cannot use IN SCHEMA clause when using GRANT/REVOKE ON {name}"
            )));
        }
        Ok(())
    }
}
