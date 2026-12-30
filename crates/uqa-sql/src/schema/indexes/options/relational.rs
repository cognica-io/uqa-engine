//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` relation-option declarations, independent of physical index construction.

use super::IndexBuilder;
use crate::SQLError;

use crate::schema::relation_options::{self, invalid};

const FILL_FACTOR: &str = "fillfactor";
const MINIMUM_FILL: i32 = 10;
const MAXIMUM_FILL: i32 = 100;

/// The leaf-page fill target stored with a B-tree declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BTreeFillFactor(u8);

impl Default for BTreeFillFactor {
    fn default() -> Self {
        // BTREE_DEFAULT_FILLFACTOR in the PostgreSQL B-tree access method.
        Self(90)
    }
}

impl BTreeFillFactor {
    pub const fn percent(self) -> u8 {
        self.0
    }

    pub fn from_parameters(parameters: &str) -> Result<Self, SQLError> {
        Self::from_options(&crate::catalog::index::stored::parameters(parameters)?)
    }

    pub fn from_options(options: &[(String, String)]) -> Result<Self, SQLError> {
        let Some((_, value)) = options.iter().find(|(name, _)| name == FILL_FACTOR) else {
            return Ok(Self::default());
        };
        let percent = relation_options::integer_value(value)
            .filter(|value| (MINIMUM_FILL..=MAXIMUM_FILL).contains(value))
            .and_then(|value| u8::try_from(value).ok())
            .ok_or_else(|| SQLError::Internal("invalid stored B-tree fill factor".into()))?;
        Ok(Self(percent))
    }
}

pub(super) fn validate(
    options: &[(String, String)],
    builder: IndexBuilder,
) -> Result<(), SQLError> {
    let mut seen = std::collections::BTreeSet::new();
    for (name, value) in options {
        let kind = match (builder, name.as_str()) {
            (IndexBuilder::BTree | IndexBuilder::Hash, FILL_FACTOR) => {
                Kind::Integer(MINIMUM_FILL, MAXIMUM_FILL)
            }
            (IndexBuilder::BTree, "deduplicate_items") | (IndexBuilder::GIN, "fastupdate") => {
                Kind::Boolean
            }
            (IndexBuilder::BTree, "vacuum_cleanup_index_scale_factor") => Kind::Real,
            (IndexBuilder::GIN, "gin_pending_list_limit") => Kind::Integer(64, i32::MAX),
            (IndexBuilder::GIN, name) if name.eq_ignore_ascii_case("analyzer") => Kind::Analyzer,
            _ => return Err(invalid(format!("unrecognized parameter \"{name}\""))),
        };
        let identity = if matches!(kind, Kind::Analyzer) {
            "analyzer"
        } else {
            name.as_str()
        };
        if !seen.insert(identity) {
            return Err(relation_options::duplicate(name));
        }
        match kind {
            Kind::Boolean => {
                relation_options::boolean(name, value)?;
            }
            Kind::Integer(min, max) => {
                relation_options::integer(name, value, min, max)?;
            }
            Kind::Real => {
                relation_options::real(name, value, 0.0, 1e10)?;
            }
            Kind::Analyzer => {}
        }
    }
    Ok(())
}

enum Kind {
    Boolean,
    Integer(i32, i32),
    Real,
    Analyzer,
}

#[cfg(test)]
mod tests;
