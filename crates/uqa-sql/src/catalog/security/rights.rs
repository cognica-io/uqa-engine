//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` ACL mode bits shared by privilege commands, stored catalog entries and SQL output.

use crate::SQLError;
use serde::{Deserialize, Serialize};

macro_rules! privileges {
    ($($right:ident = $bit:literal, $letter:literal, $name:literal;)+) => {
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
    Temporary = 10, 'T', "TEMPORARY";
    Connect = 11, 'c', "CONNECT";
    Set = 12, 's', "SET";
    AlterSystem = 13, 'A', "ALTER SYSTEM";
    Maintain = 14, 'm', "MAINTAIN";
}

impl Privilege {
    pub(super) fn for_grant_name(name: &str) -> Option<Self> {
        if name == "TEMP" {
            return Some(Self::Temporary);
        }
        Self::ALL.iter().copied().find(|right| right.name() == name)
    }
}

/// A set of ordinary privileges or grant options in `PostgreSQL`'s ACL mode layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ObjectRights(pub u16);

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
