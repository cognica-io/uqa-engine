//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Buffer prepared COPY rows until they enter the INSERT command's mutation overlay.

use super::{
    codec::{
        decode_prepared_insert_spill_row, encode_prepared_insert_spill_row, PreparedInsertSpillRow,
    },
    source::{InsertSelectConsumerState, InsertSourceContext},
};
use crate::{
    copy::{CopyProgress, CopyRows},
    mutation::{
        assignment::insert_defaults_need_visible_rows,
        policies::MutationPolicies,
        returning::ReturningDestination,
        statement::context::MutationStatementContext,
        triggers::{context::TriggerContext, has_before_row_triggers},
    },
    physical::physical_exec_error,
    query::projection::physical_work_mem_bytes,
    spill::BufferedIndexedSpill,
    OwnedPhysicalRow, RowSchema,
};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    ast::{TriggerEvent, TriggerTiming},
    SQLError,
};

// PostgreSQL copyfrom.c counts input records and their encoded bytes across all target partitions.
const MAX_BUFFERED_TUPLES: u64 = 1000;
const MAX_BUFFERED_BYTES: usize = 65_535;
const MAX_PARTITION_BUFFERS: usize = 32;

fn requires_row_insert(triggers: &TriggerContext<'_>, table: &str) -> Result<bool, SQLError> {
    Ok(
        has_before_row_triggers(triggers, table, TriggerEvent::Insert)?
            || triggers.catalog.has_trigger_definition(
                table,
                TriggerTiming::InsteadOf,
                TriggerEvent::Insert,
                true,
            )?,
    )
}

enum InsertMethod {
    Single,
    Multiple,
    Partitioned,
}

pub(super) fn run<S: Clone + 'static>(
    context: &MutationStatementContext<'_, S>,
    state: &mut InsertSelectConsumerState<S>,
    rows: &mut CopyRows<'_>,
    policies: &MutationPolicies<'_>,
    destination: Option<ReturningDestination<'_>>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let services = &context.insert_source();
    let referential = &services.rows.referential;
    let triggers = &referential.triggers;
    let table = &state.stmt.table;
    let hierarchy = referential
        .constraints
        .partitions
        .catalog
        .try_table_hierarchy(table)
        .map_err(|error| SQLError::Internal(format!("read COPY target hierarchy: {error}")))?;
    let partitioned = hierarchy.partition_spec.is_some();
    let volatile_condition = rows.condition.as_ref().is_some_and(|filter| {
        uqa_sql::semantics::volatility::expr_contains_volatile_function(
            context.query.source.volatility,
            &filter.expression,
        )
    });
    let method = if volatile_condition
        || requires_row_insert(triggers, table)?
        || (partitioned && triggers.catalog.insert_declares_transition_table(table)?)
        || insert_defaults_need_visible_rows(
            services
                .rows
                .with_domain_defaults(state.stmt.prepared_domain_defaults.as_deref())
                .referential
                .assignment,
            &state.stmt,
            context.query.source.volatility,
            context.query.source.types,
            control,
        )? {
        InsertMethod::Single
    } else if partitioned {
        InsertMethod::Partitioned
    } else {
        InsertMethod::Multiple
    };
    let mut batch = CopyBatch::new(
        state.prepared_schema.clone(),
        physical_work_mem_bytes(services.runtime)?,
    );
    let mut last_partition = None::<(String, bool)>;
    while let Some((row, bytes)) = rows.read()? {
        let tuple = state.form_input(services, row)?;
        if let Some(filter) = &rows.condition {
            if !qualifies(referential.assignment, state, filter, &tuple)? {
                if let Some(progress) = rows.progress {
                    progress.excluded();
                }
                continue;
            }
        }
        let routed = state.route(services, tuple, control)?;
        let buffer = match method {
            InsertMethod::Single => false,
            InsertMethod::Multiple => true,
            InsertMethod::Partitioned => match &last_partition {
                Some((table, buffer)) if *table == routed.target_table => *buffer,
                _ => {
                    let buffer = !requires_row_insert(triggers, &routed.target_table)?;
                    last_partition = Some((routed.target_table.clone(), buffer));
                    buffer
                }
            },
        };
        if !buffer && !batch.rows.is_empty() {
            batch.flush(
                state,
                services,
                destination,
                rows.progress,
                Some(&routed.target_table),
            )?;
        }
        if let Some(input) = state.prepare(services, routed, policies)? {
            if buffer {
                if let Some(current) = batch.push(input, bytes)? {
                    batch.flush(state, services, destination, rows.progress, Some(&current))?;
                }
            } else {
                state.stage(services, input, destination)?;
                if let Some(progress) = rows.progress {
                    progress.inserted(state.affected);
                }
            }
        }
    }
    batch.flush(state, services, destination, rows.progress, None)
}

/// One spill store shares `work_mem` across partitions. Each position belongs to one destination in creation order.
struct CopyBatch {
    rows: BufferedIndexedSpill,
    order: VecDeque<Arc<str>>,
    positions: BTreeMap<Arc<str>, Vec<u64>>,
    bytes: usize,
}

impl CopyBatch {
    fn new(schema: RowSchema, memory: usize) -> Self {
        Self {
            rows: BufferedIndexedSpill::new(schema, memory),
            order: VecDeque::new(),
            positions: BTreeMap::new(),
            bytes: 0,
        }
    }

    fn push(
        &mut self,
        input: PreparedInsertSpillRow,
        bytes: usize,
    ) -> Result<Option<String>, SQLError> {
        let position = self.rows.len();
        self.bytes = self.bytes.saturating_add(bytes);
        let full = position + 1 >= MAX_BUFFERED_TUPLES || self.bytes >= MAX_BUFFERED_BYTES;
        let current = full.then(|| input.target_table.clone());
        if let Some(positions) = self.positions.get_mut(input.target_table.as_str()) {
            positions.push(position);
        } else {
            let name = Arc::<str>::from(input.target_table.as_str());
            self.order.push_back(Arc::clone(&name));
            self.positions.insert(name, vec![position]);
        }
        self.rows
            .push(&encode_prepared_insert_spill_row(input))
            .map_err(physical_exec_error)?;
        Ok(current)
    }

    fn flush<S: Clone + 'static>(
        &mut self,
        state: &mut InsertSelectConsumerState<S>,
        services: &InsertSourceContext<'_, S>,
        destination: Option<ReturningDestination<'_>>,
        progress: Option<&dyn CopyProgress>,
        current: Option<&str>,
    ) -> Result<(), SQLError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        for table in &self.order {
            let positions = self
                .positions
                .get_mut(table)
                .expect("ordered COPY destination");
            if positions.is_empty() {
                continue;
            }
            for position in std::mem::take(positions) {
                services.runtime.check_cancelled()?;
                let row = self.rows.get(position).map_err(physical_exec_error)?;
                let input = decode_prepared_insert_spill_row(OwnedPhysicalRow::new(
                    state.prepared_schema.clone(),
                    row,
                ))?;
                state.stage(services, input, destination)?;
            }
            if let Some(progress) = progress {
                progress.inserted(state.affected);
            }
        }
        self.rows =
            BufferedIndexedSpill::with_memory(state.prepared_schema.clone(), self.rows.memory());
        self.bytes = 0;
        while self.order.len() > MAX_PARTITION_BUFFERS {
            let oldest = self
                .order
                .pop_front()
                .expect("nonempty COPY destination order");
            if Some(oldest.as_ref()) == current {
                self.order.push_back(oldest);
            } else {
                self.positions.remove(&oldest);
            }
        }
        Ok(())
    }
}

/// COPY tests the logical input tuple before choosing a partition. No generated
/// value or stored tuple version is available at this point.
fn qualifies<S: Clone + 'static>(
    assignment: crate::mutation::assignment::MutationAssignmentContext<'_, S>,
    state: &InsertSelectConsumerState<S>,
    filter: &uqa_sql::copy::stream::CopyCondition,
    tuple: &super::source::InsertTuple,
) -> Result<bool, SQLError> {
    let mut row = crate::mutation::rows::target_row_for_storage_optional(
        assignment.rows,
        &state.stmt.table,
        None,
        &state.stmt.target_qualifier,
        None,
        &tuple.document,
        Some(&std::collections::BTreeSet::new()),
    )?;
    row.schema = filter.schema.clone();
    let value = crate::mutation::expressions::eval_mutation_expr(
        assignment.expressions,
        &state.snapshot_scope,
        &filter.expression,
        Some(&row),
        &state.params,
    )?;
    uqa_sql::expr::truthy(&value)
}
