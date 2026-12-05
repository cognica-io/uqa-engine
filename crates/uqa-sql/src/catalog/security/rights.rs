//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` ACL mode bits shared by privilege commands, stored catalog entries and SQL output.

use crate::SQLError;
use serde::{Deserialize, Serialize};

macro_rules! privileges {
    ($($right:ident = $bit:literal, $letter:literal, $name:literal $(| $alias:literal)?;)+) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #[repr(u16)]
        pub enum Privilege {
            $($right = 1 << $bit,)+
        }

        impl Privilege {
            /// In `PostgreSQL`'s ACL mode bit order.
            pub const ALL: &'static [Self] = &[$(Self::$right,)+];

            pub const fn letter(self) -> char {
                match self { $(Self::$right => $letter,)+ }
            }

            pub const fn name(self) -> &'static str {
                match self { $(Self::$right => $name,)+ }
            }

            fn from_name(name: &str) -> Option<Self> {
                $(if name.eq_ignore_ascii_case($name) $(|| name.eq_ignore_ascii_case($alias))? {
                    return Some(Self::$right);
                })+
                None
            }
        }
    };
}

privileges! {
    Insert = 0, 'a', "INSERT";
    Select = 1, 'r', "SELECT";
    Update = 2, 'w', "UPDATE";
    Delete = 3, 'd', "DELETE";
    Truncate = 4, 'D', "TRUNCATE";
    References = 5, 'x', "REFERENCES";
    Trigger = 6, 't', "TRIGGER";
    Execute = 7, 'X', "EXECUTE";
    Usage = 8, 'U', "USAGE";
    Create = 9, 'C', "CREATE";
    Temporary = 10, 'T', "TEMPORARY" | "TEMP";
    Connect = 11, 'c', "CONNECT";
    Set = 12, 's', "SET";
    AlterSystem = 13, 'A', "ALTER SYSTEM";
    Maintain = 14, 'm', "MAINTAIN";
}

/// A set of ordinary privileges or grant options in `PostgreSQL`'s ACL mode layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ObjectRights(pub u16);

/// Read one item of a privilege inquiry using the object's supported rights.
pub(crate) fn parse_privilege_check<P>(
    item: &str,
    select: impl FnOnce(Privilege) -> Option<P>,
) -> Result<(P, bool), SQLError> {
    const SUFFIX: &str = " WITH GRANT OPTION";
    let item = item.trim_matches(crate::lexical::is_c_space);
    let split = item.len().saturating_sub(SUFFIX.len());
    let grant_option = item
        .get(split..)
        .is_some_and(|end| end.eq_ignore_ascii_case(SUFFIX));
    let name = if grant_option { &item[..split] } else { item };
    Privilege::from_name(name)
        .and_then(select)
        .map(|right| (right, grant_option))
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("unrecognized privilege type: \"{item}\""),
        })
}

impl Privilege {
    /// Parse the grant-option checks for an object with one privilege.
    pub(crate) fn inquiry_options(self, value: &str) -> Result<Vec<bool>, SQLError> {
        value
            .split(',')
            .map(|item| {
                parse_privilege_check(item, |right| (right == self).then_some(()))
                    .map(|((), option)| option)
            })
            .collect()
    }
}

impl ObjectRights {
    pub const fn of(rights: &[Privilege]) -> Self {
        let mut bits = 0;
        let mut index = 0;
        while index < rights.len() {
            bits |= rights[index] as u16;
            index += 1;
        }
        Self(bits)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, right: Privilege) -> bool {
        self.0 & right as u16 != 0
    }

    pub(super) fn iter(self) -> impl Iterator<Item = Privilege> {
        Privilege::ALL
            .iter()
            .copied()
            .filter(move |right| self.contains(*right))
    }

    pub(super) const fn with(self, right: Privilege, granted: bool) -> Self {
        if granted {
            Self(self.0 | right as u16)
        } else {
            Self(self.0 & !(right as u16))
        }
    }

    /// Resolve each named right against the target's allowed modes in declaration order.
    pub(super) fn requested(
        self,
        input: &[crate::ast::TablePrivilegeSpec],
        kind: &str,
        column_error: &str,
    ) -> Result<Self, SQLError> {
        if input.is_empty() {
            return Ok(self);
        }
        let mut requested = Self::default();
        for spec in input {
            if !spec.columns.is_empty() {
                return Err(super::default_acl::invalid_grant(column_error));
            }
            if let crate::ast::TablePrivilege::Unrecognized(name) = &spec.privilege {
                return Err(super::table::unrecognized_privilege(name));
            }
            let name = super::table::table_privilege_name(&spec.privilege);
            let right = Privilege::from_name(name)
                .ok_or_else(|| super::table::unrecognized_privilege(&name.to_ascii_lowercase()))?;
            if !self.contains(right) {
                return Err(super::default_acl::invalid_grant(format!(
                    "invalid privilege type {name} for {kind}"
                )));
            }
            requested = requested.with(right, true);
        }
        Ok(requested)
    }

    /// A privilege inquiry accepts a comma-separated disjunction of rights and grant options.
    pub(super) fn inquiry(
        self,
        list: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(Self, Self), SQLError> {
        let mut rights = Self::default();
        let mut options = Self::default();
        for item in list.split(',') {
            control.check()?;
            let (right, grant_option) =
                parse_privilege_check(item, |right| self.contains(right).then_some(right))?;
            let field = if grant_option {
                &mut options
            } else {
                &mut rights
            };
            *field = field.with(right, true);
        }
        Ok((rights, options))
    }

    pub(in crate::catalog) fn admits_entry(
        self,
        entry: &uqa_core::catalog_role::BoundAclEntry<Self>,
    ) -> bool {
        entry.grantor.is_valid()
            && entry
                .role
                .is_none_or(uqa_core::catalog_role::RoleIdentity::is_valid)
            && !entry.privileges.is_empty()
            && entry.privileges.0 & !self.0 == 0
            && entry.grant_options.0 & !entry.privileges.0 == 0
            && (entry.role.is_some() || entry.grant_options.is_empty())
    }

    pub(super) fn insert(&mut self, rights: Self) {
        self.0 |= rights.0;
    }

    pub(super) fn remove(&mut self, rights: Self) {
        self.0 &= !rights.0;
    }

    pub fn letters(self, options: Self) -> String {
        let mut output = String::new();
        for &right in Privilege::ALL {
            if self.contains(right) {
                output.push(right.letter());
                if options.contains(right) {
                    output.push('*');
                }
            }
        }
        output
    }

    /// Repeated letters union their rights. Each asterisk grants the most recent mode, if present.
    pub fn from_letters(input: &str) -> Result<(Self, Self), SQLError> {
        let mut privileges = Self::default();
        let mut options = Self::default();
        let mut last = Self::default();
        for letter in input.chars() {
            if letter == '*' {
                options.insert(last);
            } else {
                let right = Privilege::ALL
                    .iter()
                    .find(|right| right.letter() == letter)
                    .ok_or_else(|| {
                        let allowed: String =
                            Privilege::ALL.iter().map(|right| right.letter()).collect();
                        SQLError::Routine {
                            sqlstate: "22P02".into(),
                            message: format!(
                                "invalid mode character: must be one of \"{allowed}\""
                            ),
                        }
                    })?;
                last = Self(*right as u16);
                privileges.insert(last);
            }
        }
        Ok((privileges, options))
    }
}
