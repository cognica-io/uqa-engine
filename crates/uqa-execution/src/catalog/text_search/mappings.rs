//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Alter token chains in parser order while retaining the written sequence of dictionaries.

use super::{duplicate, error, TextSearchContext};
use crate::{catalog::projection::NamespacedObject, row_locks::RelationLockMode};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::{TextSearchMappingChange, TextSearchObjectKind},
    catalog::text_search::{default_token_types, definitions::ConfigurationRef},
    SQLError, SQLNotice,
};

enum DictionaryChange {
    Set(Produced<Vec<u32>>),
    Replace { old: u32, new: u32 },
    Drop,
}

fn selected_tokens(
    tokens: &[String],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<(i32, &'static str)>>, SQLError> {
    let mut seen = 0_u32;
    let mut ordered = ProductionVec::new(*control);
    for token in tokens {
        control.check()?;
        let (id, alias, _) = default_token_types()
            .find(|(_, name, _)| *name == token)
            .ok_or_else(|| error("22023", format!("token type \"{token}\" does not exist")))?;
        if seen & (1 << id) == 0 {
            ordered.push_copy((id, alias))?;
            seen |= 1 << id;
        }
    }
    Ok(ordered.finish()?)
}

impl TextSearchContext<'_> {
    fn dictionary_change(
        &self,
        change: &TextSearchMappingChange,
        control: &ProductionControl<'_>,
    ) -> Result<DictionaryChange, SQLError> {
        let resolve =
            |name: &[String]| self.resolve_object(TextSearchObjectKind::Dictionary, name, control);
        Ok(match change {
            TextSearchMappingChange::Add(names) | TextSearchMappingChange::Set(names) => {
                let mut chain = ProductionVec::new(*control);
                for name in names {
                    chain.push_copy(resolve(name)?)?;
                }
                DictionaryChange::Set(chain.finish()?)
            }
            TextSearchMappingChange::Replace { old, new } => DictionaryChange::Replace {
                old: resolve(old)?,
                new: resolve(new)?,
            },
            TextSearchMappingChange::Drop { .. } => DictionaryChange::Drop,
        })
    }

    fn check_mapping(
        &self,
        config: ConfigurationRef<'_>,
        token: i32,
        alias: &str,
        change: &TextSearchMappingChange,
    ) -> Result<(), SQLError> {
        let exists = config.dictionaries(token).next().is_some();
        match change {
            TextSearchMappingChange::Add(_) if exists => Err(duplicate(
                "pg_ts_config_map_index",
                format!(
                    "Key (mapcfg, maptokentype, mapseqno)=({}, {token}, 1) already exists.",
                    config.oid
                ),
            )),
            TextSearchMappingChange::Drop { if_exists } if !exists => {
                let message = format!("mapping for token type \"{alias}\" does not exist");
                if *if_exists {
                    self.notices
                        .notice(SQLNotice::notice(format!("{message}, skipping")));
                    Ok(())
                } else {
                    Err(error("42704", message))
                }
            }
            _ => Ok(()),
        }
    }

    pub(super) fn change_mappings(
        &self,
        name: &[String],
        tokens: &[String],
        change: &TextSearchMappingChange,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let oid = self.lock_object(
            TextSearchObjectKind::Configuration,
            name,
            RelationLockMode::AccessExclusive,
            control,
        )?;
        let registry = self.publication.text_search_definitions();
        let config = registry
            .configuration(oid)
            .ok_or_else(|| NamespacedObject::Configuration.missing(name, control))?;
        self.require_owner(
            TextSearchObjectKind::Configuration,
            config.object(),
            name,
            false,
            control,
        )?;
        let selected = selected_tokens(tokens, control)?;
        let dictionaries = self.dictionary_change(change, control)?;
        for &(token, alias) in selected.iter() {
            self.check_mapping(config, token, alias, change)?;
        }
        let mut mappings = ProductionVec::new(*control);
        for (token, _, _) in default_token_types() {
            if selected.is_empty() || selected.iter().any(|&(id, _)| id == token) {
                match &dictionaries {
                    DictionaryChange::Set(chain) => {
                        for &dict in chain.iter() {
                            mappings.push_copy((token, dict))?;
                        }
                    }
                    DictionaryChange::Replace { old, new } => {
                        for dict in config.dictionaries(token) {
                            mappings.push_copy((token, if dict == *old { *new } else { dict }))?;
                        }
                    }
                    DictionaryChange::Drop => {}
                }
            } else {
                for dict in config.dictionaries(token) {
                    mappings.push_copy((token, dict))?;
                }
            }
        }
        self.define(
            oid,
            config.identity(),
            config.owner,
            config.parser,
            mappings.finish()?,
        )
    }
}
