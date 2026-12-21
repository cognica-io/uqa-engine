//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Rule and trigger selection over pinned query catalogs and live execution registries.

use std::collections::BTreeMap;

use crate::ast::{RuleEvent, TriggerEvent, TriggerTiming};
use crate::SQLError;

use super::EventLookupContext;

use crate::catalog::events::{selection, ResolvedTrigger, StoredRule, StoredTrigger};

impl EventLookupContext<'_> {
    pub fn insert_declares_transition_table(&self, table: &str) -> Result<bool, SQLError> {
        for row in [false, true] {
            let definitions = self.trigger_definitions_for(
                table,
                TriggerTiming::After,
                TriggerEvent::Insert,
                row,
                None,
            )?;
            if definitions
                .iter()
                .any(|trigger| trigger.definition.new_transition_table().is_some())
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn rule_definitions_for(
        &self,
        table: &str,
        event: RuleEvent,
    ) -> Result<Vec<StoredRule>, SQLError> {
        let relation = self.analysis.resolve_rule_relation(table)?;
        if let Some(snapshot) = self.state.query_rules() {
            return Ok(selection::rule_definitions(snapshot, &relation, event));
        }
        Ok(selection::rule_definitions(
            &self.registry.read_rules(),
            &relation,
            event,
        ))
    }

    pub fn rules_for(&self, table: &str, event: RuleEvent) -> Result<Vec<StoredRule>, SQLError> {
        let relation = self.analysis.resolve_rule_relation(table)?;
        let replica = self.state.session_replication_role_is_replica();
        Ok(selection::active_rules(
            &self.registry.read_rules(),
            &relation,
            event,
            replica,
        ))
    }

    pub fn relation_has_rules(&self, table: &str) -> Result<bool, SQLError> {
        let relation = self.analysis.resolve_rule_relation(table)?;
        Ok(self
            .registry
            .read_rules()
            .get(&relation)
            .is_some_and(|entries| !entries.is_empty()))
    }

    pub fn triggers_for(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: &[String],
    ) -> Result<Vec<StoredTrigger>, SQLError> {
        let relation = self.analysis.resolve_trigger_table(table)?;
        let replica = self.state.session_replication_role_is_replica();
        Ok(self
            .matching_triggers(&relation, timing, event, row, Some(updated_columns))?
            .into_iter()
            .map(|selected| selected.trigger)
            .filter(|trigger| trigger.enabled.fires(replica))
            .collect())
    }

    /// The triggers of `table` for a timing, a level and an event, whatever replication role fires them. `PostgreSQL` copies a relation's trigger descriptor when a statement begins to write the relation and reads the replication role at each firing, so a statement takes its triggers from here once and applies the role itself.
    pub fn trigger_definitions_for(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: Option<&[String]>,
    ) -> Result<Vec<StoredTrigger>, SQLError> {
        Ok(self
            .resolved_trigger_definitions_for(table, timing, event, row, updated_columns)?
            .into_iter()
            .map(|selected| selected.trigger)
            .collect())
    }

    /// Preserve the target partition of each inherited trigger through execution.
    pub fn resolved_trigger_definitions_for(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: Option<&[String]>,
    ) -> Result<Vec<ResolvedTrigger>, SQLError> {
        let relation = self.analysis.resolve_trigger_table(table)?;
        let mut triggers =
            self.matching_triggers(&relation, timing, event, row, updated_columns)?;
        if row {
            for selected in &mut triggers {
                selected.predicate = selected
                    .trigger
                    .definition
                    .when
                    .as_ref()
                    .map(crate::catalog::events::TriggerPredicate::bind)
                    .transpose()?;
            }
        }
        Ok(triggers)
    }

    fn matching_triggers(
        &self,
        relation: &uqa_core::RelationIdentity,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
        updated_columns: Option<&[String]>,
    ) -> Result<Vec<ResolvedTrigger>, SQLError> {
        let relations = if row {
            self.partition_trigger_sources(&relation.qualified_name())?
        } else {
            vec![relation.clone()]
        };
        let triggers = self.registry.read_triggers();
        let mut candidates = BTreeMap::new();
        for source in relations {
            for trigger in triggers
                .get(&source)
                .into_iter()
                .flat_map(|entries| entries.values())
            {
                let mut trigger = trigger.clone();
                let cloned_to = (source != *relation).then(|| {
                    trigger.definition.table = relation.qualified_name();
                    relation.clone()
                });
                candidates
                    .entry(trigger.definition.name.clone())
                    .or_insert(ResolvedTrigger {
                        trigger,
                        predicate: None,
                        cloned_to,
                    });
            }
        }
        Ok(candidates
            .into_values()
            .filter(|selected| {
                let trigger = &selected.trigger;
                trigger.definition.timing == timing
                    && trigger.definition.row == row
                    && trigger.definition.events.contains(&event)
                    && (event != TriggerEvent::Update
                        || updated_columns.is_none()
                        || trigger.definition.update_columns.is_empty()
                        || trigger.definition.update_columns.iter().any(|column| {
                            updated_columns.is_some_and(|columns| columns.contains(column))
                        }))
            })
            .collect())
    }

    pub fn has_trigger_definition(
        &self,
        table: &str,
        timing: TriggerTiming,
        event: TriggerEvent,
        row: bool,
    ) -> Result<bool, SQLError> {
        let relation = self.analysis.resolve_trigger_table(table)?;
        if let Some(snapshot) = self.state.query_triggers() {
            return Ok(selection::has_trigger_definition(
                snapshot, &relation, timing, event, row,
            ));
        }
        Ok(selection::has_trigger_definition(
            &self.registry.read_triggers(),
            &relation,
            timing,
            event,
            row,
        ))
    }

    pub fn has_row_triggers(&self, table: &str, event: TriggerEvent) -> Result<bool, SQLError> {
        let relation = self.analysis.resolve_trigger_table(table)?;
        let sources = self.partition_trigger_sources(&relation.qualified_name())?;
        let replica = self.state.session_replication_role_is_replica();
        let triggers = self.registry.read_triggers();
        Ok(sources.iter().any(|source| {
            triggers.get(source).is_some_and(|entries| {
                entries.values().any(|trigger| {
                    (trigger.enabled.fires(replica))
                        && trigger.definition.row
                        && trigger.definition.events.contains(&event)
                })
            })
        }))
    }

    pub fn list_triggers(&self) -> Vec<StoredTrigger> {
        if let Some(snapshot) = self.state.query_triggers() {
            return snapshot
                .values()
                .flat_map(|entries| entries.values())
                .cloned()
                .collect();
        }
        self.registry
            .read_triggers()
            .values()
            .flat_map(|entries| entries.values())
            .cloned()
            .collect()
    }
}
