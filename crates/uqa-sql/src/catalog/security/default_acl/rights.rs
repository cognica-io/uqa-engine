//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid_grant, DefaultACLObject, DefaultRights, SQLError};
use crate::ast::TablePrivilegeSpec;
use crate::catalog::security::rights::Privilege;
use uqa_core::{
    catalog_acl::TablePrivileges, catalog_schema::SchemaPrivileges,
    catalog_sequence::SequencePrivileges,
};

// A grant's mode and the stored privilege flags have one bidirectional mapping.
macro_rules! privilege_flags {
    ($method:ident, $flags:ident, $($field:ident => $right:ident),+ $(,)?) => {
        impl DefaultRights {
            pub(super) fn $method(self) -> $flags {
                $flags { $($field: self.contains(Privilege::$right)),+ }
            }
        }
        impl From<$flags> for DefaultRights {
            fn from(value:$flags)->Self {
                Self::default()$(.with(Privilege::$right, value.$field))+
            }
        }
    }
}

privilege_flags!(table,TablePrivileges,
    insert=>Insert,select=>Select,update=>Update,delete=>Delete,
    truncate=>Truncate,references=>References,trigger=>Trigger,maintain=>Maintain,
);
privilege_flags!(sequence,SequencePrivileges,select=>Select,update=>Update,usage=>Usage);
privilege_flags!(schema,SchemaPrivileges,usage=>Usage,create=>Create);

impl From<super::super::large_objects::LargeObjectPrivileges> for DefaultRights {
    fn from(value: super::super::large_objects::LargeObjectPrivileges) -> Self {
        Self(
            (u16::from(value.select) * Privilege::Select as u16)
                | (u16::from(value.update) * Privilege::Update as u16),
        )
    }
}

impl DefaultACLObject {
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
