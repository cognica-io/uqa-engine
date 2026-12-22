//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! FROM namespaces which are forbidden or invisible at a particular binding boundary.

use super::{RowSchema, SchemaMap, SchemaSet};
use crate::SQLError;
use std::sync::Arc;

mod columns;
mod production;
mod retirement;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Denial {
    Join,
    MutationTarget,
}

/// A hidden range can also be found by its original relation name. The
/// diagnostic still identifies the entry by the alias in the query.
/// A preceding item belongs to the same FROM list as a join condition.
/// A non-lateral subquery has its own namespace and searches that first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnavailableSource {
    EarlierFrom,
    NonLateral,
    Mutation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnavailableQualifier<T> {
    Range {
        source: UnavailableSource,
    },
    Aliased {
        alias: T,
        schema: Option<T>,
        visible: bool,
        source: UnavailableSource,
    },
}

impl UnavailableQualifier<Box<str>> {
    fn borrowed(&self) -> UnavailableQualifier<&str> {
        match self {
            Self::Range { source } => UnavailableQualifier::Range { source: *source },
            Self::Aliased {
                alias,
                schema,
                visible,
                source,
            } => UnavailableQualifier::Aliased {
                alias,
                schema: schema.as_deref(),
                visible: *visible,
                source: *source,
            },
        }
    }
}

impl uqa_core::memory::ObserveAllocations for UnavailableQualifier<Box<str>> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        match self {
            Self::Range { .. } => Ok(()),
            Self::Aliased { alias, schema, .. } => {
                alias.observe_allocations(observer)?;
                schema.observe_allocations(observer)
            }
        }
    }
}

impl uqa_core::memory::ObserveAllocations for Denial {
    fn observe_allocations<'a>(
        &'a self,
        _: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        match self {
            Self::Join | Self::MutationTarget => Ok(()),
        }
    }
}
super::observation::fields!(
    DiagnosticNamespace,
    [name, columns, original, schema],
    [memory, visible, exposed_relation]
);
super::observation::fields!(
    LateralRestrictions,
    [
        qualifiers,
        columns,
        ambiguous_qualifiers,
        namespaces,
        column_namespaces,
        unavailable_ambiguous_columns,
        unavailable_qualifiers,
        unavailable_columns
    ],
    [memory]
);

/// The original range entry and the result of resolving its unqualified name
/// at this query level. A CTE has no catalog namespace.
#[derive(Clone, Copy, Default)]
pub(crate) struct RangeOrigin<'a> {
    pub name: Option<&'a str>,
    pub schema: Option<&'a str>,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiagnosticNamespace {
    name: Box<str>,
    original: Option<Box<str>>,
    /// Only unaliased catalog ranges can share their local name. Retain
    /// each OID through joins even when the whole-row name is ambiguous.
    exposed_relation: Option<std::num::NonZeroU32>,
    schema: Option<Box<str>>,
    visible: bool,
    columns: Vec<Box<str>>,
    memory: super::production::lease::SchemaMemory,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct LateralRestrictions {
    qualifiers: SchemaMap<Box<str>, Denial>,
    columns: SchemaMap<Box<str>, (Box<str>, Denial)>,
    ambiguous_qualifiers: SchemaSet<Box<str>>,
    namespaces: Vec<Arc<DiagnosticNamespace>>,
    column_namespaces: Vec<Arc<DiagnosticNamespace>>,
    unavailable_ambiguous_columns: SchemaSet<Box<str>>,
    unavailable_qualifiers: SchemaMap<Box<str>, UnavailableQualifier<Box<str>>>,
    unavailable_columns: SchemaMap<Box<str>, Vec<(Box<str>, bool)>>,
    memory: super::production::lease::SchemaMemory,
}

impl RowSchema {
    fn peer_names(&self) -> &[Arc<DiagnosticNamespace>] {
        self.index
            .cold
            .lateral_restrictions
            .as_deref()
            .map_or(&[], |scope| &scope.namespaces)
    }

    /// Check visible ranges in FROM order, before analyzing the join condition.
    pub(crate) fn check_peer_names(
        &self,
        other: &Self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        for left in self.peer_names() {
            control.check()?;
            if !self.has_qualifier(&left.name) {
                continue;
            }
            let name = self.range_display_name(&left.name);
            for right in other.peer_names() {
                control.check()?;
                if other.has_qualifier(&right.name)
                    && name == other.range_display_name(&right.name)
                    && left
                        .exposed_relation
                        .zip(right.exposed_relation)
                        .is_none_or(|(a, b)| a == b)
                {
                    return Err(SQLError::duplicate_alias(name));
                }
            }
        }
        Ok(())
    }

    pub(super) fn lateral_qualifier_is_ambiguous(&self, qualifier: &str) -> bool {
        self.index
            .cold
            .lateral_restrictions
            .as_ref()
            .is_some_and(|r| r.ambiguous_qualifiers.contains(qualifier))
    }

    pub(super) fn joined_diagnostic_names(
        left: &Self,
        right: &Self,
    ) -> Option<Arc<LateralRestrictions>> {
        let mut restrictions = LateralRestrictions::default();
        for input in [left, right] {
            if let Some(input) = input.index.cold.lateral_restrictions.as_ref() {
                restrictions
                    .namespaces
                    .extend(input.namespaces.iter().cloned());
                restrictions
                    .column_namespaces
                    .extend(input.column_namespaces.iter().cloned());
            }
        }
        (!restrictions.namespaces.is_empty() || !restrictions.column_namespaces.is_empty())
            .then(|| Arc::new(restrictions))
    }

    pub(super) fn requalified_column_names(input: &Self) -> Option<Arc<LateralRestrictions>> {
        let column_namespaces = input
            .index
            .cold
            .lateral_restrictions
            .as_ref()?
            .column_namespaces
            .clone();
        (!column_namespaces.is_empty()).then(|| {
            Arc::new(LateralRestrictions {
                column_namespaces,
                qualifiers: SchemaMap::default(),
                columns: SchemaMap::default(),
                ambiguous_qualifiers: SchemaSet::default(),
                namespaces: Vec::new(),
                unavailable_ambiguous_columns: SchemaSet::default(),
                unavailable_qualifiers: SchemaMap::default(),
                unavailable_columns: SchemaMap::default(),
                memory: super::production::lease::SchemaMemory::default(),
            })
        })
    }

    /// Retain the left namespace while rejecting its use by the right input of a RIGHT or FULL join. The namespace must remain present so even an unknown qualified column reports the forbidden relation first.
    pub(crate) fn without_lateral_access(input: &Self, namespace: &str) -> Self {
        Self::with_lateral_denial(input, namespace, Denial::Join)
    }

    pub(crate) fn without_target_lateral_access(input: &Self, namespace: &str) -> Self {
        Self::with_lateral_denial(input, namespace, Denial::MutationTarget)
    }

    fn with_lateral_denial(input: &Self, namespace: &str, reason: Denial) -> Self {
        let mut restrictions = input.restrictions();
        for qualifier in input.relation_qualifiers() {
            restrictions.qualifiers.insert(qualifier.into(), reason);
        }
        for identity in input
            .identities()
            .iter()
            .chain(input.index.aliases.keys())
            .chain(input.index.cold.binding_only.keys())
        {
            restrictions
                .columns
                .insert(identity.column().into(), (namespace.into(), reason));
        }
        input.with_restrictions(restrictions)
    }

    /// Combine namespaces at the same query level. A preceding FROM item does not become a shadowable lexical ancestor merely because the next item contains a join.
    pub(crate) fn with_peer_scope(left: &Self, right: &Self) -> Self {
        let mut restrictions = Self::merged_restrictions(left, right, false);
        for qualifier in left.relation_qualifiers() {
            if right.has_qualifier(qualifier) {
                restrictions.ambiguous_qualifiers.insert(qualifier.into());
            }
        }
        Self::join(left, right, std::iter::empty::<String>()).with_restrictions(restrictions)
    }

    pub(crate) fn with_source_diagnostic_namespace(input: &Self, namespace: &str) -> Self {
        Self::with_named_diagnostic_namespace(input, namespace, false)
    }

    pub(crate) fn with_join_diagnostic_namespace(input: &Self, namespace: &str) -> Self {
        Self::with_named_diagnostic_namespace(input, namespace, true)
    }

    fn with_named_diagnostic_namespace(input: &Self, namespace: &str, joined: bool) -> Self {
        let mut restrictions = input.restrictions();
        restrictions.namespaces = vec![Arc::new(DiagnosticNamespace {
            name: namespace.into(),
            original: None,
            exposed_relation: input.exposed_relation_oid(namespace),
            schema: None,
            visible: false,
            columns: input
                .identities()
                .iter()
                .map(|identity| identity.column().into())
                .collect(),
            memory: crate::schema::production::lease::SchemaMemory::default(),
        })];
        // Missing-column hints search range entries, excluding the synthetic join entry. A derived relation starts its own range entry instead of exposing its body's namespaces.
        if !joined {
            restrictions
                .column_namespaces
                .clone_from(&restrictions.namespaces);
        }
        input.with_restrictions(restrictions)
    }

    /// Keep unavailable names only for diagnostics; they never gain value slots, wildcard columns or successful lookup identities.
    pub(crate) fn with_unavailable_names(
        input: &Self,
        unavailable: &Self,
        source: UnavailableSource,
    ) -> Self {
        Self::with_unavailable_names_with_control(
            input,
            unavailable,
            source,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .expect("ordinary unavailable names")
    }

    pub(crate) fn require_lateral_qualifier(&self, qualifier: &str) -> Result<(), SQLError> {
        if !self.has_qualifier(qualifier) && self.local_ranges(qualifier).nth(1).is_some() {
            return Err(SQLError::ambiguous_range(qualifier));
        }
        if let Some(restrictions) = self.index.cold.lateral_restrictions.as_ref() {
            if restrictions.ambiguous_qualifiers.contains(qualifier) {
                return Err(SQLError::ambiguous_range(qualifier));
            }
            if let Some(reason) = restrictions.qualifiers.get(qualifier) {
                return Err(forbidden_reference(qualifier, *reason));
            }
        }
        Ok(())
    }

    pub(crate) fn require_lateral_column(&self, column: &str) -> Result<(), SQLError> {
        if let Some(restrictions) = self.index.cold.lateral_restrictions.as_ref() {
            if let Some((qualifier, reason)) = restrictions.columns.get(column) {
                return Err(forbidden_reference(qualifier, *reason));
            }
            if !self.has_unqualified_column(column) {
                self.require_lateral_qualifier(column)?;
            }
        }
        Ok(())
    }

    fn unavailable_qualifier<'a>(
        &'a self,
        namespace: Option<&str>,
        qualifier: &'a str,
    ) -> Option<(UnavailableSource, &'a str)> {
        let entry = self
            .index
            .cold
            .lateral_restrictions
            .as_ref()?
            .unavailable_qualifiers
            .get(qualifier)?;
        let (display, source) = match entry {
            UnavailableQualifier::Range { source } => (qualifier, *source),
            UnavailableQualifier::Aliased {
                alias,
                schema,
                visible,
                source,
            } => {
                if !namespace.map_or(*visible, |owner| schema.as_deref() == Some(owner)) {
                    return None;
                }
                (alias.as_ref(), *source)
            }
        };
        Some((source, display))
    }

    pub(crate) fn unknown_qualifier(&self, qualifier: &str, fallback: Option<&Self>) -> SQLError {
        self.unknown_range(None, qualifier, fallback)
    }

    pub(crate) fn has_range(&self, namespace: Option<&str>, qualifier: &str) -> bool {
        namespace.map_or_else(
            || self.has_qualifier(qualifier),
            |owner| self.names_relation_in_schema(owner, qualifier),
        )
    }

    pub(crate) fn unknown_range(
        &self,
        namespace: Option<&str>,
        qualifier: &str,
        fallback: Option<&Self>,
    ) -> SQLError {
        self.range_diagnostic(namespace, qualifier, None)
            .or_else(|| fallback?.range_diagnostic(namespace, qualifier, Some(self)))
            .unwrap_or_else(|| SQLError::missing_from_entry(qualifier))
    }

    fn range_diagnostic(
        &self,
        namespace: Option<&str>,
        qualifier: &str,
        inner: Option<&Self>,
    ) -> Option<SQLError> {
        let unavailable = self.unavailable_qualifier(namespace, qualifier);
        if let Some((UnavailableSource::EarlierFrom, display)) = unavailable {
            return Some(Self::inaccessible_reference(qualifier, display, false));
        }
        if let Some(entries) = self.index.cold.lateral_restrictions.as_ref() {
            // Search the underlying ranges in FROM order, including the
            // inputs of an aliased join. Only a visible alias can be suggested.
            for entry in &entries.column_namespaces {
                if entry.original.as_deref() == Some(qualifier)
                    && namespace.map_or(entry.visible, |owner| {
                        entry.schema.as_deref() == Some(owner)
                    })
                {
                    if entry.exposed_relation.is_some() {
                        return Some(Self::inaccessible_qualifier(qualifier, false));
                    }
                    if entry.name.as_ref() != qualifier
                        && !inner.is_some_and(|scope| scope.has_qualifier(&entry.name))
                        && entries
                            .namespaces
                            .iter()
                            .find(|visible| visible.name == entry.name)
                            .is_some_and(|visible| Arc::ptr_eq(visible, entry))
                    {
                        return Some(SQLError::Diagnostic {
                            sqlstate: "42P01".into(),
                            message: Self::invalid_range_message(qualifier),
                            detail: None,
                            hint: Some(format!(
                                "Perhaps you meant to reference the table alias \"{}\".",
                                entry.name
                            )),
                        });
                    }
                    return Some(Self::inaccessible_reference(qualifier, &entry.name, false));
                }
                if entry.name.as_ref() == qualifier
                    && (namespace.is_none() || self.has_qualifier(qualifier))
                {
                    return Some(Self::inaccessible_qualifier(qualifier, false));
                }
            }
        }
        if namespace.is_some()
            && (self.has_qualifier(qualifier) || self.local_ranges(qualifier).next().is_some())
        {
            return Some(Self::inaccessible_qualifier(qualifier, false));
        }
        unavailable.map(|(source, display)| {
            Self::inaccessible_reference(
                qualifier,
                display,
                source == UnavailableSource::NonLateral,
            )
        })
    }

    fn invalid_range_message(qualifier: &str) -> String {
        format!("invalid reference to FROM-clause entry for table \"{qualifier}\"")
    }

    pub(crate) fn inaccessible_qualifier(qualifier: &str, lateral: bool) -> SQLError {
        Self::inaccessible_reference(qualifier, qualifier, lateral)
    }

    fn inaccessible_reference(qualifier: &str, display: &str, lateral: bool) -> SQLError {
        SQLError::Diagnostic {
            sqlstate: "42P01".into(),
            message: Self::invalid_range_message(qualifier),
            detail: Some(unavailable_entry(display)),
            hint: lateral.then(|| {
                "To reference that table, you must mark this subquery with LATERAL.".into()
            }),
        }
    }

    pub(crate) fn unavailable_column_error(&self, column: &str) -> Option<SQLError> {
        if self
            .index
            .cold
            .lateral_restrictions
            .as_ref()?
            .unavailable_ambiguous_columns
            .contains(column)
        {
            return Some(SQLError::AmbiguousColumn(column.to_owned()));
        }
        let names = self
            .index
            .cold
            .lateral_restrictions
            .as_ref()?
            .unavailable_columns
            .get(column)?;
        let (qualifier, lateral) = names.first()?;
        Some(Self::inaccessible_column_error(
            column,
            qualifier,
            names.len() > 1,
            lateral.then(|| {
                "To reference that column, you must mark this subquery with LATERAL.".into()
            }),
        ))
    }

    fn restrictions(&self) -> LateralRestrictions {
        self.index
            .cold
            .lateral_restrictions
            .as_deref()
            .cloned()
            .unwrap_or_default()
    }

    fn with_restrictions(&self, restrictions: LateralRestrictions) -> Self {
        if restrictions == LateralRestrictions::default() {
            return self.clone();
        }
        let mut schema = self.clone();
        Arc::make_mut(&mut schema.index).cold.lateral_restrictions = Some(Arc::new(restrictions));
        schema
    }

    fn merged_restrictions(input: &Self, outer: &Self, shadows: bool) -> LateralRestrictions {
        let mut restrictions = input.restrictions();
        if restrictions.column_namespaces.is_empty() {
            restrictions.column_namespaces = columns::namespaces(input);
        }
        for namespace in columns::namespaces(outer) {
            if !restrictions
                .column_namespaces
                .iter()
                .any(|current| Arc::ptr_eq(current, &namespace))
            {
                restrictions.column_namespaces.push(namespace);
            }
        }
        if let Some(outer) = outer.index.cold.lateral_restrictions.as_deref() {
            restrictions.qualifiers.extend(
                outer
                    .qualifiers
                    .iter()
                    .filter(|(name, _)| !shadows || !input.has_qualifier(name))
                    .map(|(name, reason)| (name.clone(), *reason)),
            );
            restrictions.columns.extend(
                outer
                    .columns
                    .iter()
                    .filter(|(name, _)| {
                        !shadows
                            || (!input.has_unqualified_column(name)
                                && !input.column_is_ambiguous(name)
                                && !input.has_qualifier(name))
                    })
                    .map(|(name, value)| (name.clone(), value.clone())),
            );
            restrictions.ambiguous_qualifiers.extend(
                outer
                    .ambiguous_qualifiers
                    .iter()
                    .filter(|name| !shadows || !input.has_qualifier(name))
                    .cloned(),
            );
            restrictions.namespaces.extend(
                outer
                    .namespaces
                    .iter()
                    .filter(|entry| !shadows || !input.has_qualifier(&entry.name))
                    .cloned(),
            );
            restrictions
                .unavailable_ambiguous_columns
                .extend(outer.unavailable_ambiguous_columns.iter().cloned());
            for (name, entry) in &outer.unavailable_qualifiers {
                restrictions
                    .unavailable_qualifiers
                    .entry(name.clone())
                    .or_insert_with(|| entry.clone());
            }
            for (name, values) in &outer.unavailable_columns {
                restrictions
                    .unavailable_columns
                    .entry(name.clone())
                    .or_insert_with(|| values.clone());
            }
        }
        restrictions
    }

    pub(super) fn outer_lateral_restrictions(
        input: &Self,
        outer: &Self,
    ) -> Option<Arc<LateralRestrictions>> {
        if outer.index.cold.lateral_restrictions.is_none()
            && outer.relation_qualifiers().next().is_none()
        {
            return input.index.cold.lateral_restrictions.clone();
        }
        let restrictions = Self::merged_restrictions(input, outer, true);
        (restrictions != LateralRestrictions::default()).then(|| Arc::new(restrictions))
    }
}

fn unavailable_entry(qualifier: &str) -> String {
    format!(
        "There is an entry for table \"{qualifier}\", but it cannot be referenced from this part of the query."
    )
}

fn forbidden_reference(qualifier: &str, reason: Denial) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "42P10".into(),
        message: RowSchema::invalid_range_message(qualifier),
        detail: (reason == Denial::Join).then(|| {
            "The combining JOIN type must be INNER or LEFT for a LATERAL reference.".into()
        }),
        hint: (reason == Denial::MutationTarget).then(|| unavailable_entry(qualifier)),
    }
}
