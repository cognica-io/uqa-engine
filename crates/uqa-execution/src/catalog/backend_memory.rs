//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A statement's observation of session-owned allocations. Context IDs are assigned breadth-first within this snapshot.

use std::cell::Cell;
use uqa_core::memory::{
    AllocationUsage, ObserveAllocations, Produced, ProductionControl, ProductionVec,
};
use uqa_core::Value;
use uqa_sql::SQLError;

/// Exposed extents belonging directly to one owner. Its children report their own allocations.
#[derive(Clone, Copy, Debug, Default)]
pub struct ContextAllocations {
    pub usage: AllocationUsage,
    pub blocks: usize,
    /// Chunks retained on the owner's free list. Owners that release each allocation directly retain none.
    pub free_chunks: usize,
}

impl ContextAllocations {
    /// The directly owned payload of an allocation. Nested allocations belong to their respective owners.
    pub fn block<T: ?Sized>(value: &T) -> Self {
        let bytes = size_of_val(value);
        Self {
            usage: AllocationUsage {
                used_bytes: bytes,
                allocated_bytes: bytes,
            },
            blocks: usize::from(bytes != 0),
            free_chunks: 0,
        }
    }

    pub fn buffer<T>(buffer: &Vec<T>) -> Self {
        let allocated_bytes = buffer.capacity() * size_of::<T>();
        Self {
            usage: AllocationUsage {
                used_bytes: size_of_val(buffer.as_slice()),
                allocated_bytes,
            },
            blocks: usize::from(allocated_bytes != 0),
            free_chunks: 0,
        }
    }

    /// Ordered-map values can own separate child contexts. The parent retains the physical nodes and lookup keys.
    pub fn map_index<K: ObserveAllocations, V>(
        map: &uqa_core::memory::OwnedMap<K, V>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let bytes = map.allocated_bytes();
        let mut index = Self {
            usage: AllocationUsage {
                used_bytes: bytes,
                allocated_bytes: bytes,
            },
            blocks: map.len(),
            free_chunks: 0,
        };
        for key in map.keys() {
            index.include(Self::measure(key, control)?)?;
        }
        Ok(index)
    }

    pub fn include(&mut self, other: Self) -> Result<(), SQLError> {
        let add = |a: usize, b: usize| {
            a.checked_add(b)
                .ok_or(uqa_core::memory::MemoryError::SizeOverflow)
        };
        *self = Self {
            usage: AllocationUsage {
                used_bytes: add(self.usage.used_bytes, other.usage.used_bytes)?,
                allocated_bytes: add(self.usage.allocated_bytes, other.usage.allocated_bytes)?,
            },
            blocks: add(self.blocks, other.blocks)?,
            free_chunks: add(self.free_chunks, other.free_chunks)?,
        };
        Ok(())
    }

    pub fn measure(
        owner: &dyn ObserveAllocations,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let (usage, blocks) = AllocationUsage::measure_with_block_count(owner, control)?;
        Ok(Self {
            usage,
            blocks,
            ..Self::default()
        })
    }
}

impl From<(AllocationUsage, usize)> for ContextAllocations {
    fn from((usage, blocks): (AllocationUsage, usize)) -> Self {
        Self {
            usage,
            blocks,
            free_chunks: 0,
        }
    }
}

/// Names of the `PostgreSQL` contexts that own the corresponding session resources.
#[derive(Clone, Copy)]
pub enum MemoryContextKind {
    Top,
    Cache,
    CachedPlanSource,
    CachedPlan,
    Portals,
    PortalIndex,
    Portal,
    PortalHold,
    Executor,
    Transaction,
    Subtransaction,
    Parameters,
    ParameterIndex,
    RegexCache,
    RegexPattern,
}

impl MemoryContextKind {
    fn name(self) -> &'static str {
        match self {
            Self::Top => "TopMemoryContext",
            Self::Cache => "CacheMemoryContext",
            Self::CachedPlanSource => "CachedPlanSource",
            Self::CachedPlan => "CachedPlan",
            Self::Portals => "TopPortalContext",
            Self::PortalIndex => "Portal hash",
            Self::Portal => "PortalContext",
            Self::PortalHold => "PortalHoldContext",
            Self::Executor => "ExecutorState",
            Self::Transaction => "TopTransactionContext",
            Self::Subtransaction => "CurTransactionContext",
            Self::Parameters => "GUCMemoryContext",
            Self::ParameterIndex => "GUC hash table",
            Self::RegexCache => "RegexpCacheMemoryContext",
            Self::RegexPattern => "RegexpMemoryContext",
        }
    }
}

#[derive(Clone, Copy)]
pub struct MemoryContextId(usize);

#[derive(Clone, Copy)]
struct Links {
    parent: Option<MemoryContextId>,
    first_child: Option<MemoryContextId>,
    next_sibling: Option<MemoryContextId>,
    ordinal: i32,
}

struct Context {
    name: &'static str,
    ident: Option<String>,
    allocations: Cell<ContextAllocations>,
    links: Cell<Links>,
}

/// Build the tree while the session borrows the resources that supply its observations.
pub struct BackendMemoryContexts<'a> {
    control: ProductionControl<'a>,
    entries: ProductionVec<'a, Context>,
}

/// The projected strings, extents and family links remain independent of subsequent session operations.
pub struct BackendMemorySnapshot {
    entries: Produced<Vec<Context>>,
    order: Produced<Vec<MemoryContextId>>,
}

impl<'a> BackendMemoryContexts<'a> {
    pub const ROOT: MemoryContextId = MemoryContextId(0);

    /// Attribute the extents reached by a borrowed owner to its existing context.
    pub fn include(
        &self,
        id: MemoryContextId,
        additional: ContextAllocations,
    ) -> Result<(), SQLError> {
        let allocations = &self.entries[id.0].allocations;
        let mut total = allocations.get();
        total.include(additional)?;
        allocations.set(total);
        Ok(())
    }

    pub fn new(root: ContextAllocations, control: ProductionControl<'a>) -> Result<Self, SQLError> {
        let mut tree = Self {
            control,
            entries: ProductionVec::new(control),
        };
        tree.insert(None, MemoryContextKind::Top.name(), None, root)?;
        Ok(tree)
    }

    pub fn child(
        &mut self,
        parent: MemoryContextId,
        kind: MemoryContextKind,
        ident: Option<&str>,
        allocations: ContextAllocations,
    ) -> Result<MemoryContextId, SQLError> {
        self.insert(Some(parent), kind.name(), ident, allocations)
    }

    fn insert(
        &mut self,
        parent: Option<MemoryContextId>,
        name: &'static str,
        ident: Option<&str>,
        allocations: ContextAllocations,
    ) -> Result<MemoryContextId, SQLError> {
        // PostgreSQL's MEMORY_CONTEXT_IDENT_DISPLAY_SIZE includes the terminating NUL.
        const IDENT_BUFFER_BYTES: usize = 1024;
        let id = MemoryContextId(self.entries.len());
        let next_sibling = parent.and_then(|p| self.entries[p.0].links.get().first_child);
        let ident = ident
            .map(|ident| {
                self.control
                    .copy_text(super::display_buffer_text(ident, IDENT_BUFFER_BYTES))
            })
            .transpose()?;
        let (ident, memory) = ident.map_or((None, self.control.empty_reservation()), |text| {
            let (text, memory) = text.into_parts();
            (Some(text), memory)
        });
        let links = Cell::new(Links {
            parent,
            first_child: None,
            next_sibling,
            ordinal: 0,
        });
        self.entries.push_produced(self.control.finish(
            Context {
                name,
                ident,
                allocations: Cell::new(allocations),
                links,
            },
            memory,
        )?)?;
        if let Some(parent) = parent {
            self.entries[parent.0].links.update(|links| Links {
                first_child: Some(id),
                ..links
            });
        }
        Ok(id)
    }

    pub fn finish(self) -> Result<BackendMemorySnapshot, SQLError> {
        let mut order = ProductionVec::new(self.control);
        order.push_copy(Self::ROOT)?;
        let mut next = 0;
        while next < order.len() {
            self.control.check()?;
            let index = order[next].0;
            next += 1;
            let ordinal =
                i32::try_from(next).map_err(|_| uqa_core::memory::MemoryError::SizeOverflow)?;
            self.entries[index]
                .links
                .update(|links| Links { ordinal, ..links });
            let mut sibling = self.entries[index].links.get().first_child;
            while let Some(child) = sibling {
                order.push_copy(child)?;
                sibling = self.entries[child.0].links.get().next_sibling;
            }
        }
        Ok(BackendMemorySnapshot {
            entries: self.entries.finish()?,
            order: order.finish()?,
        })
    }
}

impl BackendMemorySnapshot {
    pub(super) fn into_rows(self) -> impl Iterator<Item = Result<[Value; 10], SQLError>> + Send {
        let (mut entries, entry_memory) = self.entries.into_parts();
        let (order, order_memory) = self.order.into_parts();
        order.into_iter().map(move |id| {
            let _retained = (&entry_memory, &order_memory);
            let mut path = Vec::new();
            let mut ancestor = Some(id);
            while let Some(index) = ancestor {
                let links = entries[index.0].links.get();
                path.push(Value::Int(i64::from(links.ordinal)));
                ancestor = links.parent;
            }
            path.reverse();
            let integer = |value: usize| {
                i64::try_from(value)
                    .map(Value::Int)
                    .map_err(|_| uqa_core::memory::MemoryError::SizeOverflow)
            };
            let level = integer(path.len())?;
            let path = super::projection::catalog_array(path, "memory context path")?;
            let entry = &mut entries[id.0];
            let ContextAllocations {
                usage,
                blocks,
                free_chunks,
            } = entry.allocations.get();
            Ok([
                Value::Str(entry.name.into()),
                entry.ident.take().map_or(Value::Null, Value::Str),
                // These contexts own individually allocated and released blocks.
                Value::Str("AllocSet".into()),
                level,
                path,
                integer(usage.allocated_bytes)?,
                integer(blocks)?,
                integer(usage.allocated_bytes - usage.used_bytes)?,
                integer(free_chunks)?,
                integer(usage.used_bytes)?,
            ])
        })
    }
}

pub(crate) fn catalog_rows(
    session: &dyn super::services::CatalogSession,
) -> Result<Vec<uqa_sql::ResultRow>, SQLError> {
    let resources = session.catalog_row_resources()?;
    let snapshot = session.backend_memory_contexts(&resources.control())?;
    snapshot
        .into_iter()
        .flat_map(BackendMemorySnapshot::into_rows)
        .map(|fields| {
            session.check_interrupt()?;
            Ok(uqa_sql::catalog::backend_memory_contexts::NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .zip(fields?)
                .collect())
        })
        .collect()
}

pub fn stream(
    session: &dyn super::services::CatalogSession,
    control: &ProductionControl<'_>,
) -> Result<crate::PhysicalProjectRows, SQLError> {
    let snapshot = session.backend_memory_contexts(control)?;
    Ok(crate::SQLRowStream::new(
        snapshot
            .into_iter()
            .flat_map(BackendMemorySnapshot::into_rows)
            .map(|fields| Ok(crate::PhysicalRow::from_values(Vec::from(fields?)))),
    ))
}
