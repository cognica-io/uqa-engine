//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve the event and WHEN filters of a database event trigger at catalog creation.

mod stored;

use crate::ast::{CommandTag, EventEnableMode, EventTriggerFilter};
use crate::catalog::named_definitions::{
    sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition,
};
use crate::catalog::roles::RoleIdentity;
use crate::plan::copy::SyntaxProduction;
use crate::SQLError;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uqa_core::memory::{Produced, ProductionControl};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DatabaseEvent {
    DDLCommandStart,
    DDLCommandEnd,
    SQLDrop,
    TableRewrite,
    Login,
}

impl DatabaseEvent {
    pub const fn name(self) -> &'static str {
        match self {
            Self::DDLCommandStart => "ddl_command_start",
            Self::DDLCommandEnd => "ddl_command_end",
            Self::SQLDrop => "sql_drop",
            Self::TableRewrite => "table_rewrite",
            Self::Login => "login",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::DDLCommandStart,
            Self::DDLCommandEnd,
            Self::SQLDrop,
            Self::TableRewrite,
            Self::Login,
        ]
        .into_iter()
        .find(|event| event.name() == name)
    }

    pub(crate) const fn permits_tag(self, tag: CommandTag) -> bool {
        match self {
            Self::DDLCommandStart | Self::DDLCommandEnd | Self::SQLDrop => {
                tag.supports_event_triggers()
            }
            Self::TableRewrite => tag.supports_table_rewrite(),
            Self::Login => false,
        }
    }

    pub(crate) fn stored_tag(self, name: &str) -> Option<CommandTag> {
        CommandTag::from_name(name).filter(|tag| tag.name() == name && self.permits_tag(*tag))
    }

    fn filter_tag(self, value: &str, variable: &str) -> Result<CommandTag, SQLError> {
        match CommandTag::from_name(value) {
            Some(tag) if self.permits_tag(tag) => Ok(tag),
            None if self != Self::TableRewrite => Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: format!(
                    "filter value \"{value}\" not recognized for filter variable \"{variable}\""
                ),
            }),
            _ => Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: format!("event triggers are not supported for {value}"),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTriggerSelection {
    pub event: DatabaseEvent,
    pub tags: Option<Vec<CommandTag>>,
}

impl EventTriggerSelection {
    pub fn resolve(
        name: &str,
        filters: &[EventTriggerFilter],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        output.check()?;
        let event = DatabaseEvent::from_name(name).ok_or_else(|| SQLError::Routine {
            sqlstate: "42601".into(),
            message: format!("unrecognized event name \"{name}\""),
        })?;
        let mut tag_filter = None;
        for filter in filters {
            output.check()?;
            if filter.variable != "tag" {
                return Err(SQLError::Routine {
                    sqlstate: "42601".into(),
                    message: format!("unrecognized filter variable \"{}\"", filter.variable),
                });
            }
            if tag_filter.replace(filter).is_some() {
                return Err(SQLError::Routine {
                    sqlstate: "42601".into(),
                    message: format!(
                        "filter variable \"{}\" specified more than once",
                        filter.variable
                    ),
                });
            }
        }
        let tags = tag_filter
            .map(|filter| {
                if event == DatabaseEvent::Login {
                    return Err(SQLError::Routine {
                        sqlstate: "0A000".into(),
                        message: "tag filtering is not supported for login event triggers".into(),
                    });
                }
                let mut values = output.vector(filter.values.len())?;
                for value in &filter.values {
                    values.push(event.filter_tag(value, &filter.variable)?)?;
                }
                values.finish()
            })
            .transpose()?;
        output.finish(Self { event, tags })
    }

    pub fn matches(
        &self,
        event: DatabaseEvent,
        tag: CommandTag,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        if self.event != event {
            return Ok(false);
        }
        let Some(tags) = &self.tags else {
            return Ok(true);
        };
        for &candidate in tags {
            control.check()?;
            if candidate == tag {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub type EventTriggers = DefinitionRegistry<String, StoredEventTrigger>;
pub type CapturedEventTriggers = CapturedDefinitions<String, StoredEventTrigger>;

/// One database-local `pg_event_trigger` tuple with its bound owner and routine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredEventTrigger {
    pub oid: NonZeroU32,
    pub owner: RoleIdentity,
    pub function_oid: NonZeroU32,
    pub enabled: EventEnableMode,
    pub selection: EventTriggerSelection,
}

impl StoredEventTrigger {
    pub(crate) fn valid_name(name: &str) -> bool {
        !name.is_empty() && name.len() <= crate::catalog::name::MAX_BYTES && !name.contains('\0')
    }
}

impl sealed::Definition for StoredEventTrigger {}
impl StoredDefinition<str> for StoredEventTrigger {
    fn is_temporary(&self, _: &str) -> bool {
        false
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let tags = self
            .selection
            .tags
            .as_deref()
            .map(|tags| {
                let mut copied = output.vector(tags.len())?;
                for &tag in tags {
                    copied.push(tag)?;
                }
                copied.finish()
            })
            .transpose()?;
        output.finish(Self {
            oid: self.oid,
            owner: self.owner,
            function_oid: self.function_oid,
            enabled: self.enabled,
            selection: EventTriggerSelection {
                event: self.selection.event,
                tags,
            },
        })
    }
}
