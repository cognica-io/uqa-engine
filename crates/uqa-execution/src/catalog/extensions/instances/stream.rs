//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A SQL row source pins its exact catalog and record session. The cursor
//! borrows this owner and can yield a new bounded batch only after consumption.
use super::{
    super::runtime::models::{ModelCursor, ModelStep, Projection, Request},
    error,
    records::{namespace, Host, Records},
    ExtensionPublication,
};
use crate::{
    catalog::CatalogReadView,
    routines::invocation::context::RoutineInvocationSession,
    row_locks::{
        shared_objects::{SharedCatalogLock, SharedObjectLockSession},
        RelationLockMode,
    },
    PhysicalProjectRows, PhysicalRow, SQLRowSource, SQLRowStream,
};
use uqa_core::{
    memory::{MemoryReservation, Produced},
    Value,
};
use uqa_sql::{
    catalog::{
        dependencies::MODEL_INSTANCE_CLASS,
        extensions::{models::AccessProposal, ModelScanBinding},
    },
    routines::security::RoutineExecutionAuthority,
    SQLError,
};

struct Owner {
    scan: ModelScanBinding,
    view: CatalogReadView,
    arguments: Produced<Vec<Value>>,
}
type Cursor<'a> = Option<ModelCursor<'a, Host<'a>>>;
self_cell::self_cell!(
    struct Source {
        owner: Owner,
        #[not_covariant]
        dependent: Cursor,
    }
);

pub struct ModelScanContext<'a> {
    pub registry: &'a dyn ExtensionPublication,
    pub locks: &'a dyn SharedObjectLockSession,
    pub authority: &'a dyn RoutineExecutionAuthority,
    pub session: &'a dyn RoutineInvocationSession,
}

impl ModelScanContext<'_> {
    pub fn open(
        &self,
        view: CatalogReadView,
        binding: &ModelScanBinding,
        arguments: Produced<Vec<Value>>,
    ) -> Result<PhysicalProjectRows, SQLError> {
        let target = binding.target;
        let guard = self.locks.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: MODEL_INSTANCE_CLASS,
                oid: target.oid.get(),
            },
            RelationLockMode::AccessShare,
        )?;
        let owner = Owner {
            view,
            arguments,
            scan: binding.clone(),
        };
        let resources = self.registry.model_resources()?;
        let reservation = resources
            .production_control()
            .reserve(size_of::<Owner>() + size_of::<Cursor>() + size_of::<Rows>())?;
        let source = Source::try_new(owner, |owner| -> Result<_, SQLError> {
            let catalog = &owner.view;
            let (_, row, scan) = catalog.bound_scan(target)?;
            let operation = scan.operation.id;
            row.require_operation(operation, self.authority)?;
            let access = if let Some(selected) = &owner.scan.access {
                let definition = catalog.planning_definition(target, row, &scan)?;
                if definition.generations != selected.generations {
                    return Err(error("0A000", "model access plan has expired"));
                }
                AccessProposal {
                    path: selected.path,
                    predicate: selected.predicate,
                    revision: selected.revision,
                    payload: &selected.payload,
                }
            } else {
                AccessProposal::complete(scan.default_path)
            };
            let request = Request::Scan {
                operation,
                access,
                projection: Projection::Rows,
                arguments: &owner.arguments,
            };
            let namespace = namespace(row)?;
            let host = Host {
                records: Records::current(self.registry),
                source: namespace,
                target: namespace,
                package: scan.package,
                catalog,
                database: self.session.database_identity()?,
            };
            scan.runtime
                .begin(
                    row.format_id(),
                    row.configuration()?,
                    request,
                    host,
                    resources.memory(),
                    resources.cancellation(),
                )
                .map(Some)
        })?;
        guard.retain();
        Ok(SQLRowStream::from_source(Rows {
            source: Some(source),
            batch: None,
            reservation,
        }))
    }
}

struct Rows {
    source: Option<Source>,
    batch: Option<Batch>,
    reservation: Option<MemoryReservation>,
}

impl SQLRowSource<PhysicalRow> for Rows {
    fn next_row(&mut self) -> Result<Option<PhysicalRow>, SQLError> {
        if let Some(batch) = &mut self.batch {
            if let Some(row) = batch.take_row() {
                return Ok(Some(row));
            }
        }
        self.batch = None;
        let Some(source) = self.source.as_mut() else {
            return Ok(None);
        };
        self.batch = source.with_dependent_mut(|_, cursor| -> Result<_, SQLError> {
            let current = cursor
                .take()
                .ok_or_else(|| error("XX000", "model cursor has already completed"))?;
            match current.advance()? {
                ModelStep::Complete { .. } => Ok(None),
                ModelStep::Rows {
                    batch,
                    cursor: next,
                } => {
                    *cursor = Some(next);
                    Ok(Some(Batch::new(batch)))
                }
                ModelStep::Documents { .. } => Err(error(
                    "XX000",
                    "model returned documents for a row projection",
                )),
            }
        })?;
        if let Some(batch) = &mut self.batch {
            return Ok(batch.take_row());
        }
        self.close()?;
        Ok(None)
    }
    fn close(&mut self) -> Result<(), SQLError> {
        self.batch = None;
        self.source = None;
        self.reservation = None;
        Ok(())
    }
}
struct Batch {
    cells: std::vec::IntoIter<Produced<Value>>,
    width: usize,
    _reservation: MemoryReservation,
}

impl Batch {
    fn new(batch: super::super::runtime::models::OutputBatch) -> Self {
        let (cells, width) = batch.into_cells();
        let (cells, memory) = cells.into_parts();
        Self {
            cells: cells.into_iter(),
            width,
            _reservation: memory,
        }
    }
    fn take_row(&mut self) -> Option<PhysicalRow> {
        if self.cells.len() == 0 {
            return None;
        }
        Some(PhysicalRow::from_values(
            self.cells
                .by_ref()
                .take(self.width)
                .map(|value| value.into_parts().0)
                .collect(),
        ))
    }
}
