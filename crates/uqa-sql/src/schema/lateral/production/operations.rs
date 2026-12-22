//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::{RangeOrigin, UnavailableSource};
use super::{
    boxed_text, inline, namespaces, Arc, Denial, LateralRestrictions, ProductionControl,
    ProductionMap, ProductionVec, RowSchema, SQLError, Selection, UnavailableQualifier,
};

impl<'a, 'c> Selection<'a, 'c> {
    fn hide_alias(
        &mut self,
        entry: &'a super::DiagnosticNamespace,
        source: UnavailableSource,
    ) -> Result<(), SQLError> {
        if entry.exposed_relation.is_some() {
            return Ok(());
        }
        if let Some(original) = entry.original.as_deref() {
            if self.unavailable_qualifiers.get(original).is_none() {
                self.unavailable_qualifiers.insert_copy(
                    original,
                    UnavailableQualifier::Aliased {
                        alias: &entry.name,
                        schema: entry.schema.as_deref(),
                        visible: entry.visible,
                        source,
                    },
                )?;
            }
        }
        Ok(())
    }

    fn hide_columns(
        &mut self,
        namespace: &'a str,
        columns: impl Iterator<Item = &'a str>,
        hint: bool,
        control: &ProductionControl<'c>,
    ) -> Result<(), SQLError> {
        let mut seen = ProductionMap::new(*control);
        for column in columns {
            if seen.insert_copy(column, ())?.is_some() {
                self.unavailable_ambiguous_columns.insert_copy(column, ())?;
            } else {
                self.append_unavailable(column, namespace, hint)?;
            }
        }
        Ok(())
    }
}

impl RowSchema {
    /// Preserve a hidden relation's names without adding value slots, including
    /// its original name when a diagnostic must point to its range alias.
    pub(crate) fn with_unavailable_relation(
        input: &Self,
        relation: &Self,
        qualifier: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let original = relation
            .index
            .cold
            .lateral_restrictions
            .as_deref()
            .and_then(|scope| {
                scope
                    .namespaces
                    .iter()
                    .find(|entry| entry.name.as_ref() == qualifier)
            });
        let mut selected = Selection::new(input, control)?;
        selected.unavailable_qualifiers.insert_copy(
            qualifier,
            UnavailableQualifier::Range {
                source: UnavailableSource::Mutation,
            },
        )?;
        if let Some(entry) = original {
            selected.hide_alias(entry, UnavailableSource::Mutation)?;
        }
        selected.hide_columns(
            qualifier,
            relation
                .identities()
                .iter()
                .map(|identity| identity.column()),
            false,
            control,
        )?;
        input.with_restrictions_with_control(selected.finish(control)?, control)
    }

    /// The range table can contain entries excluded from name resolution.
    /// Diagnose references to the underlying relations in range table order.
    pub(crate) fn with_diagnostic_range_order(
        &self,
        ranges: &[&Self],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = Selection::new(self, control)?;
        selected.column_namespaces = ProductionVec::new(*control);
        for range in ranges {
            if let Some(names) = &range.index.cold.lateral_restrictions {
                for namespace in &names.column_namespaces {
                    selected
                        .column_namespaces
                        .push_produced(inline(namespace.clone(), control)?)?;
                }
            }
        }
        self.with_restrictions_with_control(selected.finish(control)?, control)
    }

    pub(in crate::schema) fn joined_diagnostic_names_with_control(
        left: &Self,
        right: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Arc<LateralRestrictions>>, SQLError> {
        let mut selected = Selection::empty(control);
        for input in [left, right] {
            if let Some(input) = &input.index.cold.lateral_restrictions {
                for namespace in &input.namespaces {
                    selected
                        .namespaces
                        .push_produced(inline(namespace.clone(), control)?)?;
                }
                for namespace in &input.column_namespaces {
                    selected
                        .column_namespaces
                        .push_produced(inline(namespace.clone(), control)?)?;
                }
            }
        }
        selected.finish(control)
    }
    pub(in crate::schema) fn requalified_column_names_with_control(
        input: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Arc<LateralRestrictions>>, SQLError> {
        let mut selected = Selection::empty(control);
        if let Some(input) = &input.index.cold.lateral_restrictions {
            for namespace in &input.column_namespaces {
                selected
                    .column_namespaces
                    .push_produced(inline(namespace.clone(), control)?)?;
            }
        }
        selected.finish(control)
    }
    pub(in crate::schema) fn outer_lateral_restrictions_with_control(
        input: &Self,
        outer: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Arc<LateralRestrictions>>, SQLError> {
        control.check()?;
        if outer.index.cold.lateral_restrictions.is_none()
            && outer.relation_qualifiers().next().is_none()
        {
            return Ok(input.index.cold.lateral_restrictions.clone());
        }
        Selection::merge(input, outer, true, control)?.finish(control)
    }
    pub(crate) fn without_lateral_access_with_control(
        input: &Self,
        namespace: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::with_lateral_denial_with_control(input, namespace, Denial::Join, control)
    }
    pub(crate) fn without_target_lateral_access_with_control(
        input: &Self,
        namespace: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::with_lateral_denial_with_control(input, namespace, Denial::MutationTarget, control)
    }
    fn with_lateral_denial_with_control(
        input: &Self,
        namespace: &str,
        reason: Denial,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = Selection::new(input, control)?;
        for qualifier in input.relation_qualifiers() {
            selected.qualifiers.insert_copy(qualifier, reason)?;
        }
        for identity in input
            .identities()
            .iter()
            .chain(input.index.aliases.keys())
            .chain(input.index.cold.binding_only.keys())
        {
            selected
                .columns
                .insert_copy(identity.column(), (namespace, reason))?;
        }
        input.with_restrictions_with_control(selected.finish(control)?, control)
    }
    pub(crate) fn with_peer_scope_with_control(
        left: &Self,
        right: &Self,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = Selection::merge(left, right, false, control)?;
        for qualifier in left.relation_qualifiers() {
            control.check()?;
            if right.has_qualifier(qualifier) {
                selected.ambiguous_qualifiers.insert_copy(qualifier, ())?;
            }
        }
        let restrictions = selected.finish(control)?;
        Self::join_with_control(left, right, [], control)?
            .with_restrictions_with_control(restrictions, control)
    }
    pub(crate) fn with_unavailable_names_with_control(
        input: &Self,
        unavailable: &Self,
        source: UnavailableSource,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = Selection::new(input, control)?;
        let denied = unavailable.index.cold.lateral_restrictions.as_deref();
        for qualifier in unavailable.relation_qualifiers() {
            let target = denied.is_some_and(|denied| {
                denied.qualifiers.get(qualifier) == Some(&Denial::MutationTarget)
            });
            selected.unavailable_qualifiers.insert_copy(
                unavailable.range_display_name(qualifier),
                UnavailableQualifier::Range {
                    source: if target {
                        UnavailableSource::Mutation
                    } else {
                        source
                    },
                },
            )?;
        }
        if let Some(denied) = denied {
            for namespace in &denied.namespaces {
                let target =
                    denied.qualifiers.get(&namespace.name) == Some(&Denial::MutationTarget);
                let source = if target {
                    UnavailableSource::Mutation
                } else {
                    source
                };
                selected.hide_alias(namespace, source)?;
                selected.hide_columns(
                    unavailable.range_display_name(&namespace.name),
                    namespace.columns.iter().map(AsRef::as_ref),
                    source == UnavailableSource::NonLateral,
                    control,
                )?;
            }
        }
        input.with_restrictions_with_control(selected.finish(control)?, control)
    }
    pub(crate) fn with_source_diagnostic_namespace_with_control(
        input: &Self,
        namespace: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let origin = input
            .exposed_relation(namespace)
            .filter(|row| row.name != namespace)
            .map(|row| RangeOrigin {
                name: Some(&row.name),
                schema: Some(&row.schema),
                visible: true,
            })
            .unwrap_or_default();
        Self::with_relation_diagnostic_namespace(input, namespace, origin, control)
    }
    pub(crate) fn with_relation_diagnostic_namespace(
        input: &Self,
        namespace: &str,
        origin: RangeOrigin<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::with_named_diagnostic_namespace_with_control(input, namespace, false, origin, control)
    }
    pub(crate) fn with_join_diagnostic_namespace_with_control(
        input: &Self,
        namespace: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::with_named_diagnostic_namespace_with_control(
            input,
            namespace,
            true,
            RangeOrigin::default(),
            control,
        )
    }
    fn with_named_diagnostic_namespace_with_control(
        input: &Self,
        namespace: &str,
        joined: bool,
        origin: RangeOrigin<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut selected = Selection::new(input, control)?;
        let mut columns = ProductionVec::new(*control);
        for identity in input.identities() {
            columns.push_produced(boxed_text(identity.column(), control)?)?;
        }
        let namespace = namespaces::produce(input, namespace, columns, origin, control)?;
        selected.namespaces = ProductionVec::new(*control);
        selected
            .namespaces
            .push_produced(inline(namespace.clone(), control)?)?;
        if !joined {
            selected.column_namespaces = ProductionVec::new(*control);
            selected
                .column_namespaces
                .push_produced(inline(namespace, control)?)?;
        }
        input.with_restrictions_with_control(selected.finish(control)?, control)
    }
    fn with_restrictions_with_control(
        &self,
        restrictions: Option<Arc<LateralRestrictions>>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        if restrictions.is_none() {
            control.check()?;
            return Ok(self.clone());
        }
        let mut metadata = crate::schema::production::copy::metadata(self, control)?;
        metadata.lateral_restrictions = restrictions;
        crate::schema::production::copy::with_metadata(self, metadata, control)
    }
}
