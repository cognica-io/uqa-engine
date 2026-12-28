//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Adapt the command's captured relation and planner distributions to ANALYZE.

use super::{AnalyzeCommand, Engine, LocalIndexes, StorageBackendError, StorageBackendResult};
use uqa_execution::{
    catalog::{projection::expression_statistic, statistics::analyze::ExtendedAnalysis},
    maintenance::analyze::{extended::ObservationSource, sample::AnalyzeSample},
};
use uqa_planner::cardinality::analyze::{build_sample_with_defaults, StatisticsInput};

pub(super) struct AnalyzePopulation<'a> {
    pub(super) table: &'a str,
    pub(super) inherited: bool,
    pub(super) indexes: Option<LocalIndexes<'a>>,
    pub(super) extended: Option<&'a mut ExtendedAnalysis>,
}

impl AnalyzePopulation<'_> {
    pub(super) fn collect_extended(
        self,
        engine: &Engine,
        command: &AnalyzeCommand<'_>,
        columns: &[String],
        sample: AnalyzeSample<'_>,
        population: u64,
    ) -> StorageBackendResult<()> {
        let Some(analysis) = self.extended.filter(|_| population > 0) else {
            return Ok(());
        };
        let default_target = engine.default_statistics_target()?;
        let control = command.reads.production_control();
        let expressions = engine
            .constraint_execution_context()
            .index_expressions()
            .with_control(control);
        let source = ObservationSource {
            table: self.table,
            expressions,
            sample,
            reads: command.reads,
            columns,
        };
        analysis
            .collect(
                &engine.statistics_context(),
                &source,
                self.inherited,
                |total, computed| command.extended(total, computed),
                |object, observed| {
                    let inputs = observed
                        .iter()
                        .map(|key| StatisticsInput {
                            attribute: key.attribute,
                            stored_datum: key.stored_datum,
                            ty: &key.ty,
                            collation: key.collation,
                            values: &key.values,
                        })
                        .collect::<Vec<_>>();
                    let column_target = observed
                        .iter()
                        .filter(|key| key.attribute > 0)
                        .map(|key| {
                            key.statistics_target
                                .map_or(default_target, |n| usize::from(n.get()))
                        })
                        .max()
                        .unwrap_or(default_target);
                    build_sample_with_defaults(
                        object,
                        &inputs,
                        population,
                        expressions
                            .values
                            .map(|values| values as &dyn uqa_sql::expr::SQLValueCatalog),
                        control,
                        column_target,
                        |ty, collation, stats| {
                            let column =
                                Engine::project_column_statistics("", &stats.distribution, false);
                            expression_statistic(ty, collation, &column)
                        },
                    )
                },
            )
            .map_err(|error| StorageBackendError::backend("ANALYZE extended statistics", error))
    }
}

impl Engine {
    pub(super) fn publish_extended(
        &self,
        extended: Option<ExtendedAnalysis>,
    ) -> StorageBackendResult<()> {
        if let Some(analysis) = extended {
            self.statistics_context()
                .publish_samples(analysis)
                .map_err(|error| {
                    StorageBackendError::backend("publish extended statistics", error)
                })?;
        }
        Ok(())
    }
}
