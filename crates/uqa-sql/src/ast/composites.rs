//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Composite type declarations and their bound type references.

use serde::{Deserialize, Serialize};

use super::ColumnType;

/// `CREATE TYPE name AS (attribute type [COLLATE collation], ...)` with attributes in declaration order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateCompositeType {
    /// Rendered qualified type name, resolved against the creation namespace during execution.
    pub name: String,
    pub attributes: Vec<CompositeAttributeDefinition>,
}

/// One declared attribute. The type is a declaration until execution binds it through the catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAttributeDefinition {
    pub name: String,
    pub ty: ColumnType,
    /// The rendered qualified collation name of an explicit `COLLATE` clause.
    pub collation: Option<String>,
    /// `SETOF type`, which the grammar accepts and `BuildDescForRelation` rejects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub setof: bool,
}

/// One ADD ATTRIBUTE declaration. Unlike CREATE TYPE, ALTER applies column declaration lowering, including SERIAL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAttributeAddition {
    pub attribute: CompositeAttributeDefinition,
    pub declaration: super::ColumnDeclaration,
}

/// One DROP ATTRIBUTE action; missing-name handling and dependency behavior remain execution-time decisions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAttributeRemoval {
    pub name: String,
    pub if_exists: bool,
    pub cascade: bool,
}

/// Creation-time positional binding of a stored ROW constructor. Type references use the same canonical-name lifecycle as stored casts; attribute numbers survive additions and dropped slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeRowBinding {
    pub ty: String,
    pub attributes: Vec<i16>,
    /// Physical width and cast syntax captured before the descriptor can change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<CompositeRowLayout>,
    /// Types of the admitted arguments; absent only in predecessor definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_types: Option<Vec<ColumnType>>,
}

impl CompositeRowBinding {
    pub(crate) fn physical_width(&self, arguments: usize) -> Option<i16> {
        let width = self.layout?.width;
        (width >= 0
            && self.valid_positions(arguments)
            && self.attributes.last().is_none_or(|last| *last <= width))
        .then_some(width)
    }

    pub(crate) fn valid_positions(&self, arguments: usize) -> bool {
        self.attributes.len() == arguments
            && self.attributes.first().is_none_or(|first| *first > 0)
            && self.attributes.windows(2).all(|pair| pair[0] < pair[1])
    }

    pub(crate) fn retire_step(&mut self) -> bool {
        let Some(types) = self.argument_types.as_mut() else {
            return true;
        };
        let Some(last) = types.last_mut() else {
            return true;
        };
        if last.retire_step() {
            types.pop();
        }
        false
    }
}

/// Definition-time layout of a typed ROW, including positions that were already dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeRowLayout {
    pub width: i16,
    pub implicit: bool,
}

pub use uqa_sql_types::ast::CompositeTypeReference;
