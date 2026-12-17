//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Proposals cannot add expressions, read another scope, reorder argument
//! evaluation or remove residuals. Only non-null, type-identical
//! argument positions can restrict a declared index's leading column.
use super::{
    invalid, AccessPath, AccessPathID, AccessProposal, ModelOptimizer, ModelPlanning,
    OperationEffect, ProductionVec, SQLError,
};
use std::num::NonZeroU32;
use uqa_core::memory::Produced;
use uqa_sql::catalog::extensions::models::{CandidateCondition, CandidatePredicate};

pub(super) struct Proposal {
    pub path: AccessPathID,
    predicate: Option<CandidatePredicate>,
    revision: NonZeroU32,
    payload: Vec<u8>,
}

impl Proposal {
    pub(super) fn borrowed(&self) -> AccessProposal<'_> {
        AccessProposal {
            path: self.path,
            predicate: self.predicate,
            revision: self.revision,
            payload: &self.payload,
        }
    }
}

struct Proposals<'a> {
    paths: &'a [AccessPath],
    choices: ProductionVec<'a, Proposal>,
    remaining: u32,
    bytes: usize,
}

impl Proposals<'_> {
    fn admit(
        &mut self,
        input: &ModelPlanning<'_>,
        access: AccessProposal<'_>,
    ) -> Result<(), SQLError> {
        let control = input.control;
        control.check()?;
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or_else(|| invalid("proposal visit limit exceeded"))?;
        self.bytes = self
            .bytes
            .checked_sub(access.payload.len())
            .ok_or_else(|| invalid("access payload limit exceeded"))?;
        let path = self
            .paths
            .iter()
            .find(|path| path.id == access.path)
            .ok_or_else(|| invalid("undeclared access path"))?;
        if let Some(predicate) = access.predicate {
            check_predicate(input, path, predicate)?;
        }
        for choice in self.choices.iter() {
            control.check()?;
            if choice.borrowed() == access {
                return Ok(());
            }
        }
        let mut bytes = ProductionVec::new(*control);
        bytes.extend_from_slice(access.payload)?;
        let (payload, memory) = bytes.finish()?.into_parts();
        self.choices.push_produced(control.finish(
            Proposal {
                path: path.id,
                predicate: access.predicate,
                revision: access.revision,
                payload,
            },
            memory,
        )?)?;
        Ok(())
    }
}

fn check_predicate(
    input: &ModelPlanning<'_>,
    path: &AccessPath,
    predicate: CandidatePredicate,
) -> Result<(), SQLError> {
    let operation = input.definition.operation;
    let OperationEffect::Scan { columns, .. } = &operation.effect else {
        return Err(invalid("predicate on command"));
    };
    let Some(field) = columns.get(predicate.column as usize) else {
        return Err(invalid("unbound predicate output"));
    };
    if field.nullable || path.ordering.first().map(|order| order.position) != Some(predicate.column)
    {
        return Err(invalid("predicate does not match ordered output"));
    }
    let check = |index: u32| {
        let Some(argument) = operation.arguments.get(index as usize) else {
            return Err(invalid("unbound predicate argument"));
        };
        if !path.required_arguments.contains(&index)
            || argument.domain != field.domain
            || argument.nullable
        {
            return Err(invalid("incompatible predicate argument"));
        }
        Ok(())
    };
    match predicate.condition {
        CandidateCondition::Equal { argument } => check(argument),
        CandidateCondition::HalfOpen { start, end } => {
            if start == end {
                return Err(invalid("repeated predicate argument"));
            }
            check(start)?;
            check(end)
        }
    }
}

pub(super) fn enumerate(
    input: &ModelPlanning<'_>,
    hook: &dyn ModelOptimizer,
    paths: &[AccessPath],
    default: AccessPathID,
) -> Result<Produced<Vec<Proposal>>, SQLError> {
    let limits = input.definition.model.limits;
    let mut options = Proposals {
        paths,
        choices: ProductionVec::new(*input.control),
        remaining: limits.steps.get(),
        bytes: limits.invocation_bytes.get() as usize,
    };
    options.admit(input, AccessProposal::complete(default))?;
    // A foreign bridge can return normally after swallowing an emitter error.
    // Keep the original diagnostic and reject the entire proposal set.
    let mut failure = None;
    let result = hook.propose(input, &mut |access| {
        if failure.is_none() {
            failure = options.admit(input, access).err();
            if failure.is_none() {
                return Ok(());
            }
        }
        Err(invalid("proposal admission failed"))
    });
    if let Some(error) = failure {
        return Err(error);
    }
    result?;
    Ok(options.choices.finish()?)
}
