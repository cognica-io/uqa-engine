//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Whole-row namespaces survive empty rows independently of named type identity.

use super::{Arc, ColumnIdentity, ColumnType, RowSchema, SchemaMap};
use crate::SQLError;

mod production;
mod retirement;

/// Absent namespaces allocate no map; copies of a retained scope share its identities.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct RelationRowTypes(Option<Arc<RelationRows>>);

impl uqa_core::memory::ObserveAllocations for RelationRowTypes {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.0)
    }
}
super::observation::fields!(RelationRows, [types, source], [_memory]);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct RelationRows {
    types: SchemaMap<Box<str>, SourceRow>,
    /// The complete local row denotes this one source. A join or an outer-only namespace has no such identity.
    source: Option<Box<str>>,
    _memory: super::production::lease::SchemaMemory,
}

/// A table alias hides the relation from schema-qualified lookup while
/// preserving its whole-row type, even when its spelling is unchanged.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(in crate::schema) struct SourceRow {
    ty: Option<ColumnType>,
    relation_visible: bool,
}

super::observation::fields!(SourceRow, [ty], [relation_visible]);

impl RelationRowTypes {
    pub(super) fn get(&self, qualifier: &str) -> Option<&ColumnType> {
        self.0.as_ref()?.types.get(qualifier)?.ty.as_ref()
    }

    pub(super) fn contains(&self, qualifier: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|rows| rows.types.contains_key(qualifier))
    }

    pub(super) fn anonymous(qualifier: &str) -> Self {
        let mut result = Self::default();
        result.insert(qualifier, SourceRow::default());
        Arc::make_mut(result.0.as_mut().unwrap()).source = Some(qualifier.into());
        result
    }

    pub(super) fn qualifiers(&self) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .flat_map(|rows| rows.types.keys().map(std::convert::AsRef::as_ref))
    }

    fn insert(&mut self, qualifier: &str, ty: SourceRow) {
        let rows = self
            .0
            .get_or_insert_with(|| Arc::new(RelationRows::default()));
        Arc::make_mut(rows).types.insert(qualifier.into(), ty);
    }

    /// An alias of one retained relation keeps that relation's named type. A boundary over several relations produces an anonymous row.
    pub(super) fn requalified(&self, input: &RowSchema, qualifier: &str) -> Self {
        let anonymous = || {
            if input.is_empty() {
                Self::anonymous(qualifier)
            } else {
                Self::default()
            }
        };
        let Some(rows) = self.0.as_ref() else {
            return anonymous();
        };
        let Some(source) = rows.source.as_deref() else {
            return anonymous();
        };
        if input
            .identities()
            .iter()
            .enumerate()
            .any(|(position, column)| {
                input.wildcard_position_visible(position) && column.qualifier() != Some(source)
            })
        {
            return anonymous();
        }
        let mut result = Self::default();
        result.insert(
            qualifier,
            SourceRow {
                ty: rows.types[source].ty.clone(),
                relation_visible: false,
            },
        );
        Arc::make_mut(result.0.as_mut().unwrap()).source = Some(qualifier.into());
        result
    }

    pub(super) fn joined(left: &RowSchema, right: &RowSchema) -> Self {
        if left.index.cold.row_types.0.is_none() && right.index.cold.row_types.0.is_none() {
            return Self::default();
        }
        let mut result = Self::default();
        for (source, other) in [(left, right), (right, left)] {
            if let Some(rows) = &source.index.cold.row_types.0 {
                for (qualifier, ty) in &rows.types {
                    if !other.has_qualifier(qualifier) {
                        result.insert(qualifier, ty.clone());
                    }
                }
            }
        }
        result
    }

    pub(super) fn with_outer(input: &RowSchema, outer: &RowSchema) -> Self {
        let mut result = input.index.cold.row_types.clone();
        if let Some(rows) = &outer.index.cold.row_types.0 {
            for (qualifier, ty) in &rows.types {
                if !input.has_qualifier(qualifier) {
                    result.insert(qualifier, ty.clone());
                }
            }
        }
        result
    }
}

impl RowSchema {
    /// Assignment columns lose their qualifiers before system attributes
    /// and RETURNING images are added. Keep the catalog range and explicit
    /// alias visibility while changing only the column layout.
    pub fn with_target_range(mut self, target: &Self) -> Self {
        let source = &target.index.cold;
        let output = &mut Arc::make_mut(&mut self.index).cold;
        output.row_types = source.row_types.clone();
        output
            .lateral_restrictions
            .clone_from(&source.lateral_restrictions);
        self
    }

    /// A target declaration carries the catalog range independently of the
    /// layout used to read assignments, evaluate predicates or project images.
    pub fn with_mutation_range(
        mut self,
        qualifier: &str,
        ty: Option<crate::ast::CompositeTypeReference>,
        aliased: bool,
    ) -> Self {
        if let Some(ty) = ty {
            self.set_source_row(qualifier, ColumnType::Composite(ty), !aliased);
        }
        self
    }

    /// Check the original three-part reference before a wildcard becomes
    /// individual columns and loses the written namespace.
    pub fn resolve_star_namespace(
        &self,
        qualifier: &crate::ast::ReferenceName,
    ) -> Result<(), SQLError> {
        if let Some(owner) = qualifier.namespace()? {
            if !self.names_relation_in_schema(owner, qualifier) {
                return Err(self.unknown_range(Some(owner), qualifier, None));
            }
        }
        Ok(())
    }

    pub(super) fn exposed_relation(
        &self,
        qualifier: &str,
    ) -> Option<&crate::ast::CompositeTypeReference> {
        let row = self.index.cold.row_types.0.as_ref()?.types.get(qualifier)?;
        match &row.ty {
            Some(ColumnType::Composite(ty)) if row.relation_visible => Some(ty),
            _ => None,
        }
    }

    pub(super) fn exposed_relation_oid(&self, qualifier: &str) -> Option<std::num::NonZeroU32> {
        std::num::NonZeroU32::new(self.exposed_relation(qualifier)?.relation_oid)
    }

    /// Use the catalog name for an unaliased relation, including a range
    /// assigned a private physical qualifier during binding.
    pub(super) fn range_display_name<'a>(&'a self, qualifier: &'a str) -> &'a str {
        self.exposed_relation(qualifier)
            .map_or(qualifier, |ty| &ty.name)
    }

    /// A bare word names a column before it can name the entire local row.
    pub fn selected_row_range(&self, name: &str) -> Option<&str> {
        if self.has_unqualified_column(name)
            || self.column_is_ambiguous(name)
            || self.has_qualifier(name)
        {
            return None;
        }
        let mut candidates = self.local_ranges(name);
        let candidate = candidates.next()?;
        candidates.next().is_none().then_some(candidate)
    }

    pub(super) fn local_ranges<'a, 'n>(
        &'a self,
        name: &'n str,
    ) -> impl Iterator<Item = &'a str> + use<'a, 'n> {
        self.index
            .cold
            .row_types
            .qualifiers()
            .filter(move |qualifier| {
                self.exposed_relation(qualifier)
                    .is_some_and(|ty| ty.name == name)
            })
    }

    pub fn names_relation_in_schema(&self, namespace: &str, name: &str) -> bool {
        self.exposed_relation(name)
            .is_some_and(|ty| ty.schema == namespace && ty.name == name)
    }

    pub fn relation_qualifiers(&self) -> impl Iterator<Item = &str> {
        self.index
            .qualified
            .keys()
            .chain(self.index.aliases.keys())
            .filter_map(ColumnIdentity::qualifier)
            .chain(self.index.cold.row_types.qualifiers())
            .chain(self.whole_row_presences().map(|(qualifier, _)| qualifier))
    }

    /// Retain a relation's actual named composite identity without adding an ordinary column or a physical value slot. The existing source namespace must belong to that relation; a zero-column relation acquires its namespace here.
    pub fn with_relation_row_type(
        mut self,
        qualifier: &str,
        ty: ColumnType,
    ) -> Result<Self, SQLError> {
        if !matches!(ty, ColumnType::Composite(_))
            || (!self.is_empty() && !self.has_qualifier(qualifier))
        {
            return Err(SQLError::Internal(
                "a relation row type requires its named composite and source namespace".into(),
            ));
        }
        self.set_source_row(qualifier, ty, true);
        Ok(self)
    }

    fn set_source_row(&mut self, qualifier: &str, ty: ColumnType, relation_visible: bool) {
        let rows = &mut Arc::make_mut(&mut self.index).cold.row_types;
        rows.insert(
            qualifier,
            SourceRow {
                ty: Some(ty),
                relation_visible,
            },
        );
        let rows = Arc::make_mut(rows.0.as_mut().unwrap());
        rows.source = (rows.types.len() == 1).then(|| qualifier.into());
    }
}

impl RowSchema {
    /// Declared row type of a named input, independent of its visible column count.
    pub fn relation_row_type(&self, qualifier: &str) -> Option<&ColumnType> {
        self.index.cold.row_types.get(qualifier)
    }

    pub fn alias_identities(&self) -> impl Iterator<Item = &ColumnIdentity> {
        self.index.aliases.keys()
    }
}

#[test]
fn ordinary_rows_need_no_extra_relation_descriptors() {
    assert!(RowSchema::default().index.cold.row_types.0.is_none());
    let ordinary = RowSchema::with_qualified_types("q", vec!["k".into()], vec![None]);
    assert!(ordinary.index.cold.row_types.0.is_none());
}
