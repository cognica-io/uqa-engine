//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed model inputs. Native values stay owned by Execution during the
//! callback. Plan inputs distinguish unevaluated positions from SQL NULL.
use super::id;
use crate::{
    abi::{
        UQABytesView, UQAStringView, UQA_MODEL_ARGUMENT_EXPRESSION, UQA_MODEL_ARGUMENT_KNOWN,
        UQA_MODEL_ARGUMENT_OUTER, UQA_MODEL_ARGUMENT_PARAMETER, UQA_MODEL_PREDICATE_EQUAL,
        UQA_MODEL_PREDICATE_HALF_OPEN, UQA_MODEL_PREDICATE_NONE,
    },
    boundary,
    error::UQAError,
    value::UQAValue,
};
use uqa_core::memory::{BudgetedVec, MemoryBudget, ProductionControl};
use uqa_engine::extensions::models::{
    AccessPathID, AccessProposal, CandidateCondition, CandidatePredicate, Definition, FieldDomain,
    ModelArgument, ModelField, ModelLimits, Record,
};

#[repr(C)]
#[derive(Default)]
pub struct UQAModelDefinition {
    pub(super) format: u32,
    pub(super) configuration: UQAStringView,
}
impl From<Definition<'_>> for UQAModelDefinition {
    fn from(value: Definition<'_>) -> Self {
        Self {
            format: value.format.id.0.get(),
            configuration: value.configuration.get().into(),
        }
    }
}

#[repr(C)]
pub struct UQAModelLimits {
    configuration_bytes: u32,
    invocation_bytes: u32,
    batch_rows: u32,
    batch_bytes: u32,
    steps: u32,
}
impl From<ModelLimits> for UQAModelLimits {
    fn from(limits: ModelLimits) -> Self {
        Self {
            configuration_bytes: limits.configuration_bytes.get(),
            invocation_bytes: limits.invocation_bytes.get(),
            batch_rows: limits.batch_rows.get(),
            batch_bytes: limits.batch_bytes.get(),
            steps: limits.steps.get(),
        }
    }
}

#[repr(C)]
pub struct UQAModelRecord {
    pub(super) key: UQABytesView,
    pub(super) value: UQABytesView,
}
impl From<&Record> for UQAModelRecord {
    fn from(record: &Record) -> Self {
        Self {
            key: record.key().into(),
            value: record.value().into(),
        }
    }
}

#[repr(C)]
pub struct UQAModelArgument {
    kind: u32,
    builtin_oid: u32,
    export_id: u32,
    value: *const UQAValue,
}

pub(super) struct Arguments {
    _values: BudgetedVec<Box<UQAValue>>,
    pub(super) slots: BudgetedVec<UQAModelArgument>,
}
impl Arguments {
    pub(super) fn new<'a>(
        fields: &[ModelField],
        values: impl ExactSizeIterator<Item = ModelArgument<'a>>,
        control: ProductionControl<'_>,
        memory: &MemoryBudget,
    ) -> boundary::Result<Self> {
        if fields.len() != values.len() {
            return Err(UQAError::state(
                "model argument count differs from its declaration",
            ));
        }
        let mut views = BudgetedVec::new(memory);
        let mut slots = BudgetedVec::new(memory);
        for (field, argument) in fields.iter().zip(values) {
            let (builtin_oid, export_id, declared) = match field.domain {
                FieldDomain::Export(key) => (0, key.0.get(), None),
                domain => {
                    let ty = domain
                        .builtin_type()
                        .ok_or_else(|| UQAError::state("unknown built-in model argument type"))?;
                    let oid = u32::try_from(uqa_sql::catalog::type_metadata::pg_type_oid(&ty))
                        .map_err(|_| UQAError::state("model argument type OID is out of range"))?;
                    (oid, 0, Some(ty))
                }
            };
            control.check()?;
            let mut value = std::ptr::null();
            let kind = match argument {
                ModelArgument::Known(native) => {
                    let ty = declared
                        .map(|ty| ty.clone_with_control(&control))
                        .transpose()?;
                    let view = UQAValue::argument(native, ty, None, &control)?;
                    value = std::ptr::from_ref(&*view);
                    views.push(view)?;
                    UQA_MODEL_ARGUMENT_KNOWN
                }
                ModelArgument::Parameter => UQA_MODEL_ARGUMENT_PARAMETER,
                ModelArgument::Outer => UQA_MODEL_ARGUMENT_OUTER,
                ModelArgument::Expression => UQA_MODEL_ARGUMENT_EXPRESSION,
            };
            slots.push(UQAModelArgument {
                kind,
                builtin_oid,
                export_id,
                value,
            })?;
        }
        Ok(Self {
            _values: views,
            slots,
        })
    }
}

#[repr(C)]
#[derive(Default)]
pub struct UQAModelPredicate {
    kind: u32,
    rule: u32,
    column: u32,
    first: u32,
    last: u32,
}

impl UQAModelPredicate {
    fn native(&self) -> boundary::Result<Option<CandidatePredicate>> {
        let condition = match self.kind {
            UQA_MODEL_PREDICATE_NONE
                if self.rule == 0 && self.column == 0 && self.first == 0 && self.last == 0 =>
            {
                return Ok(None)
            }
            UQA_MODEL_PREDICATE_EQUAL if self.last == 0 => CandidateCondition::Equal {
                argument: self.first,
            },
            UQA_MODEL_PREDICATE_HALF_OPEN => CandidateCondition::HalfOpen {
                start: self.first,
                end: self.last,
            },
            _ => return Err(UQAError::invalid("invalid model predicate")),
        };
        Ok(Some(CandidatePredicate {
            condition,
            rule: id(self.rule)?,
            column: self.column,
        }))
    }
}
impl From<CandidatePredicate> for UQAModelPredicate {
    fn from(p: CandidatePredicate) -> Self {
        let (kind, first, last) = match p.condition {
            CandidateCondition::Equal { argument } => (UQA_MODEL_PREDICATE_EQUAL, argument, 0),
            CandidateCondition::HalfOpen { start, end } => {
                (UQA_MODEL_PREDICATE_HALF_OPEN, start, end)
            }
        };
        Self {
            kind,
            first,
            last,
            rule: p.rule.get(),
            column: p.column,
        }
    }
}

#[repr(C)]
#[derive(Default)]
pub struct UQAModelAccess {
    path: u32,
    revision: u32,
    predicate: UQAModelPredicate,
    payload: UQABytesView,
}
impl UQAModelAccess {
    /// The caller keeps the payload alive for the synchronous emit call.
    #[allow(unsafe_code)]
    pub(super) unsafe fn native(&self) -> boundary::Result<AccessProposal<'_>> {
        Ok(AccessProposal {
            path: AccessPathID(id(self.path)?),
            revision: id(self.revision)?,
            predicate: self.predicate.native()?,
            payload: boundary::span(self.payload.data, self.payload.size)?,
        })
    }
}
impl From<AccessProposal<'_>> for UQAModelAccess {
    fn from(p: AccessProposal<'_>) -> Self {
        Self {
            path: p.path.0.get(),
            revision: p.revision.get(),
            predicate: p.predicate.map(Into::into).unwrap_or_default(),
            payload: p.payload.into(),
        }
    }
}
