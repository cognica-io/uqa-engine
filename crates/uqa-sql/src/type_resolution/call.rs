//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Call binding transfers the existing expression allocations and new constructors through one produced owner.

use crate::{ast::FunctionBinding, ColumnType, SQLError, ScalarExpr};
use uqa_core::memory::{MemoryReservation, Produced, ProductionControl, ProductionString};

mod arguments;
mod fields;
pub(super) use arguments::Arguments;
mod errors;
pub use fields::FunctionBindingParts;
mod owned;
pub use owned::OwnedBindingCall;

/// Every moved Func field keeps its incoming reservation until its replacement is returned or destroyed, including decorations whose payloads may share that lease.
#[derive(Debug)]
pub(super) struct BindingCall {
    pub(super) name: crate::ast::CallName,
    pub(super) binding: Option<FunctionBinding>,
    pub(super) arguments: Vec<ScalarExpr>,
    pub(super) distinct: bool,
    pub(super) order_syntax: crate::ast::FunctionOrderSyntax,
    pub(super) order_by: Vec<crate::ScalarOrder>,
    pub(super) filter: Option<Box<ScalarExpr>>,
}

/// The central type resolver supplies this callback so auxiliary binding constructors share the existing inference semantics and resource scope.
pub(super) type InferType<'a> =
    dyn FnMut(&ScalarExpr) -> Result<Option<Produced<ColumnType>>, SQLError> + 'a;

/// A standalone call wrapper drops every field before its complete lease. In-place consumers may instead borrow a larger root expression owner's lease while siblings remain alive.
pub(super) struct CallOwner {
    pub(super) call: BindingCall,
    pub(super) memory: Option<MemoryReservation>,
}

impl CallOwner {
    pub(super) fn new(
        call: Produced<BindingCall>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let call = check_owner(call, control)?;
        let (call, memory) = call.into_parts();
        Ok(Self { call, memory })
    }
    pub(super) fn finish(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<BindingCall>, SQLError> {
        Ok(control.finish(self.call, self.memory)?)
    }
}

/// Validate a borrowed root lease without moving it: cancellation or invariant failure must leave sibling payloads charged until their root owner drops them.
pub(super) fn check_memory(
    memory: Option<&MemoryReservation>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    match (control.budget(), memory) {
        (Some(budget), Some(memory)) => assert!(
            budget.shares_allowance(memory.budget()),
            "binding uses a foreign allowance"
        ),
        (None, None) => {}
        _ => panic!("binding ownership mode differs from its control"),
    }
    control.check()?;
    Ok(())
}

pub(super) fn check_owner<T>(
    value: Produced<T>,
    control: &ProductionControl<'_>,
) -> Result<Produced<T>, SQLError> {
    let (value, memory) = value.into_parts();
    Ok(control.finish(value, memory)?)
}

pub(super) fn infer_with_control(
    expression: &ScalarExpr,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    infer(expression)?
        .map(|ty| check_owner(ty, control))
        .transpose()
}

/// Diagnostics display the parser's identifier components without SQL quoting.
/// Keep the original qualified spelling on the call for subsequent resolution.
fn signature_prefix<'a>(
    name: &str,
    control: &ProductionControl<'a>,
) -> Result<ProductionString<'a>, SQLError> {
    let mut signature = ProductionString::new(*control);
    let components = if name.contains('"') {
        crate::parse_regobject_name_with_control(name, control)?
    } else {
        None
    };
    if let Some(components) = components {
        for (index, component) in components.iter().enumerate() {
            if index != 0 {
                signature.push('.')?;
            }
            signature.push_str(component)?;
        }
    } else {
        signature.push_str(name)?;
    }
    signature.push('(')?;
    Ok(signature)
}

/// Format a call whose argument type names are available only at runtime.
pub(crate) fn diagnostic_signature(name: &str, arguments: &str) -> String {
    let control = ProductionControl::uncontrolled();
    let mut signature = signature_prefix(name, &control).expect("ordinary signature prefix");
    signature
        .push_str(arguments)
        .expect("ordinary argument types");
    signature.push(')').expect("ordinary signature suffix");
    signature
        .finish()
        .expect("ordinary signature")
        .into_uncontrolled()
        .expect("ordinary signature has no reservation")
}

pub(crate) fn unresolved_call_signature(
    name: &str,
    names: &[Option<String>],
    types: &[Option<ColumnType>],
) -> String {
    unresolved_call_signature_with_control(name, names, types, &ProductionControl::uncontrolled())
        .expect("ordinary unresolved signature formatter")
        .into_uncontrolled()
        .expect("ordinary signature has no reservation")
}

pub(super) fn typed_signature<'a, 'b>(
    name: &str,
    arguments: impl Iterator<Item = (Option<&'a str>, Option<&'b ColumnType>)>,
) -> String {
    typed_signature_with_control(name, arguments, &ProductionControl::uncontrolled())
        .expect("ordinary unresolved signature formatter")
        .into_uncontrolled()
        .expect("ordinary signature has no reservation")
}

pub(crate) fn unresolved_call_signature_with_control(
    name: &str,
    names: &[Option<String>],
    types: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    typed_signature_with_control(
        name,
        types
            .iter()
            .enumerate()
            .map(|(index, ty)| (names.get(index).and_then(Option::as_deref), ty.as_ref())),
        control,
    )
}

fn typed_signature_with_control<'a, 'b>(
    name: &str,
    arguments: impl Iterator<Item = (Option<&'a str>, Option<&'b ColumnType>)>,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    let mut signature = signature_prefix(name, control)?;
    for (position, (name, ty)) in arguments.enumerate() {
        control.check()?;
        if position > 0 {
            signature.push_str(", ")?;
        }
        if let Some(name) = name {
            signature.push_str(name)?;
            signature.push_str(" => ")?;
        }
        if let Some(ty) = ty {
            signature.push_str(&ty.regtype_name_with_control(control)?)?;
        } else {
            signature.push_str("unknown")?;
        }
    }
    signature.push(')')?;
    Ok(signature.finish()?)
}

/// Retain an undefined overload as typed metadata without discarding the original argument payloads.
pub(super) fn retain_undefined_call(
    call: &mut BindingCall,
    memory: &mut Option<MemoryReservation>,
    names: &[Option<String>],
    types: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    check_memory(memory.as_ref(), control)?;
    let signature = unresolved_call_signature_with_control(&call.name, names, types, control)?;
    let name = control.copy_text(&call.name)?;
    let error_memory = control.reserve(size_of::<crate::ast::FunctionResolutionError>())?;
    let (signature, extra) = signature.into_parts();
    *memory = control.combine(memory.take(), extra);
    let (name, extra) = name.into_parts();
    *memory = control.combine(memory.take(), extra);
    *memory = control.combine(memory.take(), error_memory);
    call.binding = Some(FunctionBinding::undefined_function(name, signature));
    Ok(())
}

#[cfg(test)]
mod tests;
