//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store the same explicit field selections that were bound at definition
//! time. The original spelling and position of each base survive expansion.

use super::{Actions, BTreeSet, Expr, Reader, SQLError, Statement, Work};
use crate::ast::{FunctionDispatch, Projection};
use uqa_core::memory::ProductionControl;

pub(crate) fn expand_fields(
    statement: &mut Statement,
    fields: Vec<Vec<String>>,
) -> Result<(), SQLError> {
    let mut selections = Selections(fields.into_iter());
    let control = ProductionControl::uncontrolled();
    let mut work = ();
    let mut reader = Reader::new(&mut selections, &control, &mut work);
    crate::catalog::work::inline(reader.bind_statement(statement))?;
    if selections.0.next().is_some() {
        return Err(SQLError::Internal(
            "unmatched stored field selection".into(),
        ));
    }
    Ok(())
}

struct Selections(std::vec::IntoIter<Vec<String>>);

impl Actions<()> for Selections {
    fn expanded_fields(&mut self, item: &Expr) -> Result<Option<Vec<String>>, SQLError> {
        let Expr::Func {
            binding: Some(binding),
            args,
            ..
        } = item
        else {
            return Ok(None);
        };
        if binding.dispatch != Some(FunctionDispatch::FieldSelect)
            || !matches!(args.as_slice(), [_, Expr::Star])
        {
            return Ok(None);
        }
        self.0
            .next()
            .map(Some)
            .ok_or_else(|| SQLError::Internal("unbound stored field selection".into()))
    }
}

pub(super) trait Item: Send {
    fn expression<W>(&mut self, actions: &mut impl Actions<W>) -> Result<&mut Expr, SQLError>;
    fn field(&self, name: String) -> Self;
}

impl Item for Expr {
    fn expression<W>(&mut self, _: &mut impl Actions<W>) -> Result<&mut Expr, SQLError> {
        Ok(self)
    }
    fn field(&self, name: String) -> Self {
        let mut item = self.clone();
        let Self::Func { args, .. } = &mut item else {
            unreachable!("selected field syntax")
        };
        args[1] = Self::Literal(uqa_core::Value::Str(name));
        item
    }
}

impl Item for Projection {
    fn expression<W>(&mut self, actions: &mut impl Actions<W>) -> Result<&mut Expr, SQLError> {
        actions.projection(self)?;
        Ok(&mut self.expr)
    }
    fn field(&self, name: String) -> Self {
        Self {
            expr: self.expr.field(name.clone()),
            alias: Some(name),
        }
    }
}

impl<W: Work + Send, A: Actions<W>> Reader<'_, '_, A, W> {
    pub(super) async fn bind_items<T: Item>(
        &mut self,
        items: &mut Vec<T>,
        ctes: &BTreeSet<String>,
    ) -> Result<(), SQLError> {
        let mut selected = Vec::new();
        for (position, item) in items.iter_mut().enumerate() {
            let expression = item.expression(self.actions)?;
            if let Some(names) = self.actions.expanded_fields(expression)? {
                selected.push((position, names));
            }
            self.bind_expr(expression, ctes).await?;
        }
        if !selected.is_empty() {
            // Expand after descent. A nested selection contributes one syntax
            // site even if its containing expression is copied several times.
            let mut fields = selected.into_iter().peekable();
            for (position, item) in std::mem::take(items).into_iter().enumerate() {
                if let Some((_, names)) = fields.next_if(|(index, _)| *index == position) {
                    items.extend(names.into_iter().map(|name| item.field(name)));
                } else {
                    items.push(item);
                }
            }
        }
        Ok(())
    }
}
