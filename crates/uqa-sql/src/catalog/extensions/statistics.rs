//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ANALYZE observations belong to the selected object and index layout.
//! They can be stale relative to data and never justify a semantic rewrite.

use crate::{
    catalog::named_definitions::{CapturedNamedDefinitions, NamedDefinitions},
    SQLError,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

pub type ModelStatistics = NamedDefinitions<StoredModelStatistics>;
pub type CapturedModelStatistics = CapturedNamedDefinitions<StoredModelStatistics>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionStatistics {
    pub section: NonZeroU32,
    pub records: i64,
    pub key_bytes: i64,
    pub value_bytes: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredModelStatistics {
    pub oid: NonZeroU32,
    pub object_id: [u8; 16],
    pub index_generation: [u8; 16],
    pub generation: [u8; 16],
    pub sections: Vec<SectionStatistics>,
}

impl StoredModelStatistics {
    pub(crate) fn valid_key(key: &str) -> bool {
        key.parse::<NonZeroU32>()
            .is_ok_and(|oid| key == oid.to_string())
    }

    pub fn valid_definition(&self) -> bool {
        self.object_id != [0; 16]
            && self.index_generation != [0; 16]
            && self.generation != [0; 16]
            && !self.sections.is_empty()
            && self
                .sections
                .windows(2)
                .all(|pair| pair[0].section < pair[1].section)
            && self.sections.iter().all(|section| {
                section.records >= 0
                    && section.key_bytes >= 0
                    && section.value_bytes >= 0
                    && (section.records > 0 || (section.key_bytes == 0 && section.value_bytes == 0))
            })
    }

    pub(crate) fn validate_record(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        if !self.valid_definition() {
            return Err(crate::ast::stored_input::invalid().into());
        }
        Ok(())
    }
}
