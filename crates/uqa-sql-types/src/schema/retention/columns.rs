//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::Result;
use crate::ColumnType;
use uqa_core::{
    memory::{MemoryBudget, MemoryReservation, Produced, ProductionControl},
    CancellationToken,
};

impl ColumnType {
    /// Retain externally supplied values before catalog resolution can allocate their derived names.
    pub fn retain_external_with_control(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        // On admission failure drop the type before releasing its partial reservation.
        let mut output = (self, control.empty_reservation());
        if let Some(reservation) = &mut output.1 {
            output.0.reserve_payload_into(reservation, control)?;
        }
        Ok(control.finish(output.0, output.1)?)
    }

    /// Admit nested type names and boxed base types, excluding this type's inline layout.
    pub fn reserve_retained_payload(
        &self,
        budget: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<MemoryReservation> {
        let mut memory = budget.empty_reservation();
        self.reserve_payload_into(
            &mut memory,
            &ProductionControl::new(budget, cancellation, cancellation),
        )?;
        Ok(memory)
    }

    /// Column types have at most one child, so the next array element or domain base is the entire pending traversal.
    #[expect(
        clippy::too_many_lines,
        reason = "the exhaustive type match accounts for every owned field and rejects new unclassified variants"
    )]
    pub fn reserve_payload_into(
        &self,
        memory: &mut MemoryReservation,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        let mut ty = self;
        let mut charge = |bytes| -> Result<()> {
            control.check_cancellation()?;
            memory.grow(bytes)?;
            Ok(())
        };
        loop {
            control.check_cancellation()?;
            return match ty {
                ColumnType::Named(name) => charge(name.capacity()),
                ColumnType::Shell(reference) => {
                    charge(reference.schema.capacity())?;
                    charge(reference.name.capacity())
                }
                ColumnType::Base(reference) => {
                    charge(size_of::<crate::ast::BaseTypeReference>())?;
                    {
                        charge(reference.schema.capacity())?;
                        charge(reference.name.capacity())
                    }
                }
                ColumnType::Enum(reference) => {
                    charge(reference.schema.capacity())?;
                    charge(reference.name.capacity())
                }
                ColumnType::Composite(reference) => {
                    charge(reference.schema.capacity())?;
                    charge(reference.name.capacity())
                }
                ColumnType::DeclaredRange(reference)
                | ColumnType::DeclaredMultirange(reference) => {
                    charge(reference.schema.capacity())?;
                    charge(reference.name.capacity())
                }
                ColumnType::Array(element) => {
                    charge(size_of::<Self>())?;
                    ty = element;
                    continue;
                }
                ColumnType::Domain {
                    schema,
                    name,
                    oid: _,
                    array_oid: _,
                    collation_oid: _,
                    base,
                } => {
                    charge(schema.capacity())?;
                    charge(name.capacity())?;
                    {
                        charge(size_of::<Self>())?;
                        ty = base;
                        continue;
                    }
                }
                ColumnType::SmallInteger
                | ColumnType::Integer
                | ColumnType::BigInteger
                | ColumnType::Oid
                | ColumnType::Xid
                | ColumnType::CommandId
                | ColumnType::TupleIdentifier
                | ColumnType::LogSequenceNumber
                | ColumnType::Boolean
                | ColumnType::Void
                | ColumnType::Text
                | ColumnType::RefCursor
                | ColumnType::Name
                | ColumnType::Uuid
                | ColumnType::Inet
                | ColumnType::Point
                | ColumnType::JSONPath
                | ColumnType::Varchar(_)
                | ColumnType::Bpchar
                | ColumnType::Character(_)
                | ColumnType::Real
                | ColumnType::DoublePrecision
                | ColumnType::Numeric {
                    precision: _,
                    scale: _,
                }
                | ColumnType::JSON
                | ColumnType::Xml
                | ColumnType::TSVector
                | ColumnType::TSQuery
                | ColumnType::JSONB
                | ColumnType::Bytea
                | ColumnType::Bit(_)
                | ColumnType::VarBit(_)
                | ColumnType::InternalChar
                | ColumnType::Regproc
                | ColumnType::Regprocedure
                | ColumnType::Regoper
                | ColumnType::Regoperator
                | ColumnType::Regclass
                | ColumnType::Regcollation
                | ColumnType::Regconfig
                | ColumnType::Regdictionary
                | ColumnType::Regnamespace
                | ColumnType::Regrole
                | ColumnType::Regtype
                | ColumnType::PgNodeTree
                | ColumnType::Statistics(_)
                | ColumnType::ACLItem
                | ColumnType::Int2Vector
                | ColumnType::OidVector
                | ColumnType::AnyArray
                | ColumnType::Pseudo(_)
                | ColumnType::Record
                | ColumnType::Date
                | ColumnType::Time
                | ColumnType::TimePrecision(_)
                | ColumnType::TimeTz
                | ColumnType::TimeTzPrecision(_)
                | ColumnType::Timestamp
                | ColumnType::TimestampPrecision(_)
                | ColumnType::TimestampTz
                | ColumnType::TimestampTzPrecision(_)
                | ColumnType::Interval
                | ColumnType::IntervalWithFields {
                    fields: _,
                    precision: _,
                }
                | ColumnType::Range(_)
                | ColumnType::Multirange(_)
                | ColumnType::Vector(_)
                | ColumnType::Tensor(_) => Ok(()),
            };
        }
    }
}
