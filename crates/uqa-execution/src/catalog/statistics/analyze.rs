//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep ANALYZE observations separate from the visible definitions until
//! the maintenance writer admits the sampled relation and its generation.

use super::{StatisticsContext, StatisticsObjects, StoredDefinition};
use crate::maintenance::analyze::extended::{ObservationSource, ObservedDimension};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    RelationIdentity,
};
use uqa_sql::{
    catalog::statistics::{StatisticsObject, StatisticsSample},
    schema::SchemaBindingContext,
    SQLError, SQLNotice,
};

#[derive(Debug)]
struct Collected {
    oid: NonZeroU32,
    sample: StatisticsSample,
}

#[derive(Debug)]
pub struct ExtendedAnalysis {
    table_oid: u32,
    definitions: StatisticsObjects,
    local: Option<Produced<Vec<Collected>>>,
    inherited: Option<Produced<Vec<Collected>>>,
}

impl ExtendedAnalysis {
    pub fn new(table_oid: u32, definitions: StatisticsObjects) -> Self {
        Self {
            table_oid,
            definitions,
            local: None,
            inherited: None,
        }
    }

    pub fn has_targets(&self) -> bool {
        self.definitions
            .values()
            .any(|row| row.table_oid == self.table_oid)
    }

    pub fn collect(
        &mut self,
        context: &StatisticsContext<'_>,
        source: &ObservationSource<'_>,
        inherited: bool,
        mut progress: impl FnMut(usize, usize) -> Result<(), SQLError>,
        mut build: impl FnMut(
            &StatisticsObject,
            &[ObservedDimension<'_>],
        ) -> Result<Produced<StatisticsSample>, SQLError>,
    ) -> Result<(), SQLError> {
        let targets = self
            .definitions
            .iter()
            .filter(|(_, row)| row.table_oid == self.table_oid);
        let total = self
            .definitions
            .values()
            .filter(|row| row.table_oid == self.table_oid)
            .count();
        if total == 0 {
            return Ok(());
        }
        let control = source.expressions.control;
        let scope = context.bindings.binding_scope()?;
        let binding = scope.context();
        let schema = SchemaBindingContext {
            catalog: context.schema,
            binding: &binding,
        };
        let mut results = ProductionVec::new(control);
        progress(total, 0)?;
        for (name, object) in targets {
            control.check()?;
            if object.target == Some(0) {
                continue;
            }
            let Some(observed) = source.observe(&object.keys, &schema)? else {
                let table =
                    RelationIdentity::from_legacy_name(source.table).map_err(SQLError::Internal)?;
                context.notices.notice(
                    SQLNotice::warning(format!(
                        "statistics object \"{}.{}\" could not be computed for relation \"{}.{}\"",
                        name.schema, name.name, table.schema, table.name
                    ))
                    .with_sqlstate("42P17"),
                );
                continue;
            };
            let (sample, memory) = build(object, &observed)?.into_parts();
            results.push_produced(control.finish(
                Collected {
                    oid: object.oid,
                    sample,
                },
                memory,
            )?)?;
            progress(total, results.len())?;
        }
        if !results.is_empty() {
            let target = if inherited {
                &mut self.inherited
            } else {
                &mut self.local
            };
            *target = Some(results.finish()?);
        }
        Ok(())
    }
}

impl StatisticsContext<'_> {
    pub fn publish_samples(&self, analysis: ExtendedAnalysis) -> Result<(), SQLError> {
        if analysis.local.is_none() && analysis.inherited.is_none() {
            return Ok(());
        }
        let mut rows = self.publication.statistics_objects();
        let control = ProductionControl::new(
            analysis.definitions.budget(),
            self.cancellation,
            self.cancellation,
        );
        let mut changed = false;
        // Both collections are subsequences of the immutable definition snapshot.
        // Move one sample at a time while retaining the two production reservations.
        let (local, _local_memory) = analysis.local.map(Produced::into_parts).unzip();
        let (inherited, _inherited_memory) = analysis.inherited.map(Produced::into_parts).unzip();
        let mut local = local.into_iter().flatten().peekable();
        let mut inherited = inherited.into_iter().flatten().peekable();
        for (name, original) in analysis
            .definitions
            .iter()
            .filter(|(_, row)| row.table_oid == analysis.table_oid)
        {
            let local = local.next_if(|entry| entry.oid == original.oid);
            let inherited = inherited.next_if(|entry| entry.oid == original.oid);
            if local.is_none() && inherited.is_none() {
                continue;
            }
            // An automatic pass may have released its transaction between sampling
            // and publication. Never overwrite a replaced or newly analyzed object.
            if rows.get(name) != Some(original) {
                continue;
            }
            let (mut row, _memory) = original.copy_definition(&control)?.into_parts();
            for (inherited, entry) in [(false, local), (true, inherited)] {
                if let Some(item) = entry {
                    row.samples.replace(inherited, item.sample);
                }
            }
            self.stage(&mut rows, Some(name), name.clone(), row)?;
            changed = true;
        }
        if changed {
            self.publication.publish_statistics_objects(rows);
        }
        Ok(())
    }
}
