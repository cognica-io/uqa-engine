//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Command identities shared by SQL completion and event trigger filters.

use serde::{Deserialize, Serialize};

struct Definition {
    tag: CommandTag,
    name: &'static str,
    event_trigger: bool,
    table_rewrite: bool,
}

macro_rules! command_tags {
    ($($tag:ident, $name:literal, $event:literal, $rewrite:literal;)+) => {
        /// A recognized `PostgreSQL` command tag. Persisted filters use the canonical SQL spelling.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[repr(u8)]
        pub enum CommandTag {
            $(#[serde(rename = $name)] $tag,)+
        }

        const DEFINITIONS: &[Definition] = &[
            $(Definition { tag: CommandTag::$tag, name: $name, event_trigger: $event, table_rewrite: $rewrite },)+
        ];
    };
}

include!("command_tag/postgresql.rs");

impl CommandTag {
    /// Resolve a TAG filter using the case-insensitive lookup of `GetCommandTagEnum`.
    pub fn from_name(name: &str) -> Option<Self> {
        DEFINITIONS
            .binary_search_by(|entry| {
                entry
                    .name
                    .bytes()
                    .cmp(name.bytes().map(|byte| byte.to_ascii_uppercase()))
            })
            .ok()
            .map(|index| DEFINITIONS[index].tag)
    }

    pub const fn name(self) -> &'static str {
        DEFINITIONS[self as usize].name
    }

    pub const fn supports_event_triggers(self) -> bool {
        DEFINITIONS[self as usize].event_trigger
    }

    pub const fn supports_table_rewrite(self) -> bool {
        DEFINITIONS[self as usize].table_rewrite
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandTag, DEFINITIONS};

    #[test]
    fn every_tag_uses_its_postgresql_spelling_for_lookup_and_storage() {
        for definition in DEFINITIONS {
            let lowercase = definition.name.to_ascii_lowercase();
            assert_eq!(CommandTag::from_name(&lowercase), Some(definition.tag));
            assert_eq!(definition.tag.name(), definition.name);
            let stored = serde_json::to_value(definition.tag).unwrap();
            assert_eq!(stored.as_str(), Some(definition.name));
            assert_eq!(
                serde_json::from_value::<CommandTag>(stored).unwrap(),
                definition.tag
            );
        }
        for unknown in ["", "???", "CREATE  TABLE", "ALTER TABLE ", "unrecognized"] {
            assert_eq!(CommandTag::from_name(unknown), None);
        }
    }

    #[test]
    fn event_filters_distinguish_ordinary_ddl_table_rewrites_and_ineligible_commands() {
        assert!(CommandTag::CreateTable.supports_event_triggers());
        assert!(!CommandTag::CreateTable.supports_table_rewrite());
        assert!(CommandTag::AlterTable.supports_event_triggers());
        assert!(CommandTag::AlterTable.supports_table_rewrite());
        assert!(!CommandTag::CreateEventTrigger.supports_event_triggers());
        assert!(!CommandTag::Select.supports_event_triggers());
    }
}
