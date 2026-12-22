//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve event names once for the statement's trigger descriptor.
use super::TriggerInput;
use crate::{
    ast::{Expr, InternalColumnRef, InternalRelationId},
    plpgsql::{bind_expr, ResolvedVariable, VariableResolver},
    schema::columns::SystemAttribute,
    SQLError,
};

#[derive(Clone, Debug)]
pub enum TriggerField {
    Whole,
    Declared(String),
    System(SystemAttribute),
}

#[derive(Clone, Debug)]
pub struct TriggerReference {
    pub input: TriggerInput,
    pub field: TriggerField,
}

/// Only SQL syntax is durable. The cached descriptor uses a process-local
/// relation with one slot per reference in expression traversal order.
#[derive(Clone, Debug)]
pub struct TriggerPredicate {
    expression: Expr,
    inputs: Inputs,
}

impl TriggerPredicate {
    /// Assign a typed input to every event-row reference in a WHEN expression.
    pub fn bind(expression: &Expr) -> Result<Self, SQLError> {
        let mut inputs = Inputs {
            relation: InternalRelationId::allocate(),
            references: Vec::new(),
        };
        let expression = bind_expr(expression, &mut inputs)?;
        Ok(Self { expression, inputs })
    }

    pub fn expression(&self) -> &Expr {
        &self.expression
    }

    pub fn reference(&self, slot: InternalColumnRef) -> Result<&TriggerReference, SQLError> {
        self.inputs
            .references
            .get(slot.attribute())
            .filter(|_| slot.relation() == self.inputs.relation)
            .ok_or_else(|| SQLError::Internal("invalid trigger predicate input".into()))
    }

    pub(crate) fn references(&self) -> &[TriggerReference] {
        &self.inputs.references
    }
}

#[derive(Clone, Debug)]
struct Inputs {
    relation: InternalRelationId,
    references: Vec<TriggerReference>,
}
impl Inputs {
    fn select(&mut self, qualifier: &str, field: TriggerField) -> Result<Option<Expr>, SQLError> {
        let input = TriggerInput::resolve(qualifier)
            .ok_or_else(|| SQLError::missing_from_entry(qualifier))?;
        let column = self.relation.column(self.references.len());
        self.references.push(TriggerReference { input, field });
        Ok(Some(Expr::InternalColumn(column)))
    }
}

impl VariableResolver for Inputs {
    fn resolve_name(&mut self, _: &str) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }
    fn resolve_qualified(
        &mut self,
        _: &str,
        _: &str,
    ) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }
    fn resolve_param(&mut self, index: usize) -> Result<Option<ResolvedVariable>, SQLError> {
        Err(SQLError::Routine {
            sqlstate: "42P02".into(),
            message: format!("there is no parameter ${index}"),
        })
    }
    fn rewrite_name(&mut self, name: &str) -> Result<Option<Expr>, SQLError> {
        if TriggerInput::resolve(name).is_none() {
            return Err(SQLError::UnknownColumn(name.into()));
        }
        self.select(name, TriggerField::Whole)
    }
    fn rewrite_qualified_whole_row(&mut self, qualifier: &str) -> Result<Option<Expr>, SQLError> {
        self.select(qualifier, TriggerField::Whole)
    }
    fn rewrite_qualified(
        &mut self,
        qualifier: &str,
        column: &str,
    ) -> Result<Option<Expr>, SQLError> {
        let field = SystemAttribute::from_name(column).map_or_else(
            || TriggerField::Declared(column.to_owned()),
            TriggerField::System,
        );
        self.select(qualifier, field)
    }
}
