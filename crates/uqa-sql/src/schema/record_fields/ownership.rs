//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Field arrays and selectable record descriptors retain their own leases independently of every schema that references them.

use super::{ColumnType, RecordDescriptor, RecordFieldMetadata};
use crate::SQLError;
use std::sync::Arc;
use uqa_core::memory::{MemoryReservation, Produced, ProductionControl, ProductionVec};

#[derive(Clone)]
pub struct RecordFields(pub(super) Option<Storage>);
#[derive(Clone)]
pub(super) enum Storage {
    Ordinary(Arc<[Option<ColumnType>]>),
    Owned(Arc<Vec<Option<ColumnType>>>),
    Produced(Arc<Produced<Vec<Option<ColumnType>>>>),
}
impl uqa_core::memory::ObserveAllocations for RecordFields {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        match self.0.as_ref() {
            Some(Storage::Ordinary(fields)) => observer.child(fields),
            Some(Storage::Owned(fields)) => observer.child(fields),
            Some(Storage::Produced(fields)) => observer.child(fields),
            None => Ok(()),
        }
    }
}
impl RecordFields {
    pub fn from_produced(
        types: Produced<Vec<Option<ColumnType>>>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Ok(Self(Some(Storage::Produced(types.into_shared(control)?))))
    }
    pub fn from_types_with_control<'a>(
        types: impl IntoIterator<Item = Option<&'a ColumnType>>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        crate::catalog::work::inline(Self::from_types_with_work(types, control, &mut ()))
    }

    pub(crate) async fn from_types_with_work<'a, W: crate::catalog::work::Work + Send>(
        types: impl IntoIterator<Item = Option<&'a ColumnType>>,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let mut output = ProductionVec::new(*control);
        let mut input = crate::catalog::work::ReferenceWork { control, work };
        for ty in types {
            input.checkpoint().await?;
            let ty = if let Some(ty) = ty {
                let (ty, memory) = ty
                    .clone_with_input_work(control, &mut input)
                    .await?
                    .into_parts();
                control.finish(Some(ty), memory)?
            } else {
                control.finish(None, control.empty_reservation())?
            };
            output.push_produced(ty)?;
        }
        Self::from_produced(output.finish()?, control)
    }
    pub fn shares_storage(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(Storage::Ordinary(left)), Some(Storage::Ordinary(right))) => {
                Arc::ptr_eq(left, right)
            }
            (Some(Storage::Owned(left)), Some(Storage::Owned(right))) => Arc::ptr_eq(left, right),
            (Some(Storage::Produced(left)), Some(Storage::Produced(right))) => {
                Arc::ptr_eq(left, right)
            }
            _ => false,
        }
    }
}
impl std::ops::Deref for RecordFields {
    type Target = [Option<ColumnType>];
    fn deref(&self) -> &Self::Target {
        match self.0.as_ref().expect("live record field types") {
            Storage::Ordinary(types) => types,
            Storage::Owned(types) => types,
            Storage::Produced(types) => types,
        }
    }
}
impl AsRef<[Option<ColumnType>]> for RecordFields {
    fn as_ref(&self) -> &[Option<ColumnType>] {
        self
    }
}
impl std::fmt::Debug for RecordFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_ref().fmt(f)
    }
}
impl PartialEq for RecordFields {
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}
impl Eq for RecordFields {}
impl From<Vec<Option<ColumnType>>> for RecordFields {
    fn from(types: Vec<Option<ColumnType>>) -> Self {
        Self(Some(Storage::Owned(Arc::new(types))))
    }
}
impl From<Arc<[Option<ColumnType>]>> for RecordFields {
    fn from(types: Arc<[Option<ColumnType>]>) -> Self {
        Self(Some(Storage::Ordinary(types)))
    }
}
impl FromIterator<Option<ColumnType>> for RecordFields {
    fn from_iter<I: IntoIterator<Item = Option<ColumnType>>>(types: I) -> Self {
        types.into_iter().collect::<Vec<_>>().into()
    }
}

#[derive(Debug, Default)]
pub(crate) struct RecordMemory {
    _memory: Option<MemoryReservation>,
}
impl PartialEq for RecordMemory {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for RecordMemory {}

impl RecordDescriptor {
    pub(crate) fn from_parts_with_control(
        types: RecordFields,
        names: Option<Produced<Vec<String>>>,
        fields: Produced<Vec<RecordFieldMetadata>>,
        control: &ProductionControl<'_>,
    ) -> Result<Arc<Self>, SQLError> {
        control.check()?;
        let names = names
            .map(|names| crate::schema::production::lease::boxed_slice(names, control))
            .transpose()?;
        let fields = crate::schema::production::lease::boxed_slice(fields, control)?;
        let header = control.reserve(size_of::<Self>())?;
        let (names, names_memory) = match names {
            Some(names) => {
                let (names, memory) = names.into_parts();
                (Some(names), memory)
            }
            None => (None, control.empty_reservation()),
        };
        let (fields, fields_memory) = fields.into_parts();
        Ok(Arc::new(Self {
            types,
            names,
            fields,
            memory: RecordMemory {
                _memory: control.combine(header, control.combine(names_memory, fields_memory)),
            },
        }))
    }
}
